//! Formatting, document links and the per-class replication overview. A child module of
//! `server` so it can use the server's state.

use super::*;
use uc_syntax::format::{format_lines, FormatOptions};

impl<'c> Server<'c> {
    /// textDocument/formatting and rangeFormatting: one edit per re-indented line
    pub(super) fn formatting(&self, req: &Request, ranged: bool) -> Result<Value, String> {
        let uri: Uri = serde_json::from_value(req.params["textDocument"]["uri"].clone())
            .map_err(|e| e.to_string())?;
        let f = self.file_of(&uri)?;
        let o = &req.params["options"];
        let opt = FormatOptions {
            tab_size: o["tabSize"].as_u64().unwrap_or(4).max(1) as usize,
            insert_spaces: o["insertSpaces"].as_bool().unwrap_or(false),
        };
        let lines_range = if ranged {
            let r: Range =
                serde_json::from_value(req.params["range"].clone()).map_err(|e| e.to_string())?;
            let end = if r.end.character == 0 && r.end.line > r.start.line {
                r.end.line - 1
            } else {
                r.end.line
            };
            Some((r.start.line as usize, end as usize))
        } else {
            None
        };
        let t = self.text(f);
        let l = Lines::new(&t);
        // byte offset where each line starts
        let mut starts = vec![0usize];
        starts.extend(t.match_indices('\n').map(|(i, _)| i + 1));
        let mut edits = vec![];
        for (li, new) in format_lines(&t, opt) {
            if let Some((a, b)) = lines_range {
                if li < a || li > b {
                    continue;
                }
            }
            let s = starts[li];
            let mut e = starts.get(li + 1).map(|x| x - 1).unwrap_or(t.len());
            if t[..e].ends_with('\r') {
                e -= 1;
            }
            edits.push(TextEdit::new(l.range(Span::new(s as u32, e as u32)), new));
        }
        Ok(json!(edits))
    }

    /// textDocument/documentLink: `include(...)` targets and URLs in comments
    pub(super) fn document_links(&self, req: &Request) -> Result<Value, String> {
        let p: DocumentLinkParams = params(req)?;
        let f = self.file_of(&p.text_document.uri)?;
        let t = self.text(f);
        let l = Lines::new(&t);
        let mut out = vec![];
        for (name, span) in uc_sema::macros::scan_includes(&t) {
            if let Some(target) = self.ws.resolve_include(f, &name) {
                out.push(DocumentLink {
                    range: l.range(span),
                    target: Some(path_to_uri(&self.ws.file(target).path)),
                    tooltip: Some(self.ws.file(target).path.display().to_string()),
                    data: None,
                });
            }
        }
        for c in uc_syntax::lexer::lex(&t).comments {
            let (cs, ce) = (c.start as usize, c.end as usize);
            let body = &t[cs..ce];
            let mut from = 0;
            while let Some(i) = body[from..].find("http").map(|i| i + from) {
                let rest = &body[i..];
                if !(rest.starts_with("http://") || rest.starts_with("https://")) {
                    from = i + 4;
                    continue;
                }
                let mut n = rest
                    .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '<' | '>' | '`'))
                    .unwrap_or(rest.len());
                if let Some(k) = rest[..n].find("*/") {
                    n = k;
                }
                // a URL does not end with the punctuation of the sentence around it
                while n > 0
                    && matches!(
                        rest.as_bytes()[n - 1],
                        b'.' | b',' | b')' | b';' | b':' | b'\''
                    )
                {
                    n -= 1;
                }
                if let Ok(u) = rest[..n].parse::<Uri>() {
                    let s = (cs + i) as u32;
                    out.push(DocumentLink {
                        range: l.range(Span::new(s, s + n as u32)),
                        target: Some(u),
                        tooltip: None,
                        data: None,
                    });
                }
                from = i + n.max(4);
            }
        }
        Ok(json!(out))
    }

    /// unrealscript/replication: markdown overview of what a class replicates, through its parents
    pub(super) fn replication_request(&self, req: &Request) -> Result<Value, String> {
        use uc_syntax::ast::Item;
        let uri: Uri =
            serde_json::from_value(req.params["uri"].clone()).map_err(|e| e.to_string())?;
        let f = self.file_of(&uri)?;
        let Some(c) = self.ws.class_of(f) else {
            return Err("not a class file".into());
        };
        let link = |vf: FileId, off: u32, label: &str| {
            let t = self.text(vf);
            let line = t[..off as usize].matches('\n').count() + 1;
            format!(
                "[{}]({}#L{})",
                label,
                path_to_uri(&self.ws.file(vf).path).as_str(),
                line
            )
        };
        let has = |specs: &[String], s: &str| specs.iter().any(|x| x.eq_ignore_ascii_case(s));
        let mut md = format!("# Replication of {}\n\n", c.name);
        md.push_str("Nearest class first. A variable is sent when its condition is true on the server and its value changed; `bNetInitial` is the first time an actor is sent, `bNetOwner` only to the owning client.\n\n");
        let (mut nvars, mut nrpcs) = (0, 0);
        let mut notify: Vec<String> = vec![];
        for cf in self.ws.chain(&c.lname) {
            let Some(cc) = self.ws.class_of(cf) else {
                continue;
            };
            let t = self.text(cf);
            let file = self.ws.parsed(cf);
            let mut sec = String::new();
            for it in &file.items {
                let Item::Replication(r) = it else { continue };
                for e in &r.entries {
                    let cond: String = t[e.cond.span().start as usize..e.cond.span().end as usize]
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    // a parenthesised sub-expression's span leaves out its closing paren
                    let open = cond
                        .matches('(')
                        .count()
                        .saturating_sub(cond.matches(')').count());
                    let cond = cond + &")".repeat(open);
                    let names: Vec<String> = e
                        .names
                        .iter()
                        .map(|n| {
                            let v = cc.vars.iter().find(|v| v.lname == n.lower());
                            let mut s = match v {
                                Some(v) => link(cf, v.name_span.start, &v.name),
                                None => n.name.clone(),
                            };
                            if let Some(v) = v {
                                if has(&v.specs, "repnotify") {
                                    s.push_str(" *(RepNotify)*");
                                    notify.push(format!("{} ({})", v.name, cc.name));
                                }
                            }
                            s
                        })
                        .collect();
                    nvars += names.len();
                    sec.push_str(&format!("- `if ({})`: {}\n", cond, names.join(", ")));
                }
            }
            let mut rpcs = vec![];
            for fu in &cc.funcs {
                let rel = if has(&fu.specs, "reliable") {
                    "reliable"
                } else if has(&fu.specs, "unreliable") {
                    "unreliable"
                } else {
                    continue;
                };
                let dir = if has(&fu.specs, "server") {
                    "client → server"
                } else if has(&fu.specs, "client") {
                    "server → owning client"
                } else {
                    ""
                };
                rpcs.push(format!(
                    "- {} ({} {})",
                    link(cf, fu.name_span.start, &fu.name),
                    rel,
                    dir
                ));
            }
            nrpcs += rpcs.len();
            if sec.is_empty() && rpcs.is_empty() {
                continue;
            }
            md.push_str(&format!(
                "## {}\n\n",
                link(cf, cc.name_span.start, &cc.name)
            ));
            if !sec.is_empty() {
                md.push_str("**Variables**\n\n");
                md.push_str(&sec);
                md.push('\n');
            }
            if !rpcs.is_empty() {
                md.push_str("**Functions (RPC)**\n\n");
                md.push_str(&rpcs.join("\n"));
                md.push_str("\n\n");
            }
        }
        if !notify.is_empty() {
            md.push_str(&format!("## RepNotify\n\nThese call `ReplicatedEvent(VarName)` on clients when they arrive: {}.\n\n", notify.join(", ")));
        }
        md.push_str(&format!(
            "---\n{} replicated variables, {} RPCs across {} classes.\n",
            nvars,
            nrpcs,
            self.ws.chain(&c.lname).len()
        ));
        Ok(json!({ "class": c.name, "markdown": md }))
    }
}

impl Server<'_> {
    /// `unrealscript/attackSurface`: markdown list of every server function a client can call,
    /// its unchecked parameters and the taint findings in it
    pub(super) fn attack_surface_request(&self) -> Result<Value, String> {
        let md = self.ws.attack_surface_markdown(&|f, off, label| {
            let t = self.text(f);
            let line = t[..off as usize].matches('\n').count() + 1;
            format!("[{}]({}#L{})", label, path_to_uri(&self.ws.file(f).path).as_str(), line)
        });
        Ok(json!({ "markdown": md }))
    }

    /// `unrealscript/crashReport {paths}`: a markdown crash report for a minidump and/or Launch
    /// log, with the script functions from the log linked to their .uc lines
    pub(super) fn crash_request(&self, req: &Request) -> Result<Value, String> {
        let paths: Vec<std::path::PathBuf> = req.params["paths"]
            .as_array()
            .ok_or("paths missing")?
            .iter()
            .filter_map(|p| p.as_str().map(Into::into))
            .collect();
        let report = uc_crash::Report::open(&paths)?;
        let resolve = |f: &uc_crash::ScriptFn, name: Option<&str>| -> Option<uc_crash::Location> {
            let cf = self.ws.class_file(&f.class.to_ascii_lowercase())?;
            let c = self.ws.class_of(cf)?;
            let lf = f.func.to_ascii_lowercase();
            let ls = f.state.as_ref().map(|s| s.to_ascii_lowercase());
            // the state's version first, then the class's; walk up the chain for inherited code
            let mut found = None;
            for file in self.ws.chain(&c.lname) {
                let Some(cc) = self.ws.class_of(file) else { continue };
                let hit = cc
                    .funcs
                    .iter()
                    .find(|x| x.lname == lf && x.state == ls)
                    .or_else(|| cc.funcs.iter().find(|x| x.lname == lf && x.state.is_none()));
                if let Some(fs) = hit {
                    found = Some((file, fs.name_span.start, fs.span));
                    break;
                }
            }
            let (file, mut off, span) = found?;
            let t = self.text(file);
            // "Accessed None 'X'": the first line in the function that dereferences X
            if let Some(n) = name.filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
                let body = t.get(span.start as usize..span.end as usize).unwrap_or("").to_ascii_lowercase();
                let ln = n.to_ascii_lowercase();
                let b = body.as_bytes();
                let mut st = 0;
                while let Some(p) = body[st..].find(&ln) {
                    let a = st + p;
                    let e = a + ln.len();
                    st = e;
                    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
                    if (a > 0 && word(b[a - 1])) || (e < b.len() && word(b[e])) {
                        continue;
                    }
                    if body[e..].trim_start().starts_with('.') {
                        off = span.start + a as u32;
                        break;
                    }
                }
            }
            let line = t[..off as usize].matches('\n').count() as u32;
            Some(uc_crash::Location { path: self.ws.file(file).path.clone(), line })
        };
        let link = |l: &uc_crash::Location| format!("{}#L{}", path_to_uri(&l.path).as_str(), l.line + 1);
        Ok(json!({ "markdown": report.markdown(&resolve, &link) }))
    }
}
