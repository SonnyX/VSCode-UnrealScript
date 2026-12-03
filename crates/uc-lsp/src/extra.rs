//! Macros, call hierarchy, code lens, Override function..., create-missing-symbol and
//! fix-all actions. A child module of `server` so it can use the server's state.

use super::*;
use uc_sema::macros::{self, BUILTIN_MACROS};
use uc_syntax::ast::FuncKind;

/// text of a builtin macro's hover
fn builtin_doc(name: &str) -> Option<&'static str> {
    Some(match name {
        "log" => "`log(msg, cond, tag)`: writes `msg` to the log (with `tag`), only when `cond` is true. Built into the compiler; compiled out with -final_release.",
        "logd" => "`logd(msg, cond, tag)`: like `log`, but only in -debug builds. Built into the compiler.",
        "warn" => "`warn(msg, cond)`: logs a script warning with the call stack. Built into the compiler.",
        "assert" => "`assert(cond)`: stops with a script error when `cond` is false. Built into the compiler; compiled out in final release builds.",
        "if" | "else" | "endif" => "Conditional compilation: `` `if(`isdefined(X)) ... `else ... `endif ``.",
        "isdefined" | "notdefined" => "`isdefined(X)` / `notdefined(X)`: true when macro X is (not) defined. Use inside `if(...).",
        "define" => "`define Name(Params) Body`: defines a macro. Continue long bodies with `\\` at the end of a line.",
        "undefine" => "`undefine(Name)`: removes a macro definition.",
        "include" => "`include(File.uci)`: pastes the file in. Paths are relative to the package folder.",
        "debug" => "Defined when compiling with -debug.",
        "final_release" => "Defined when compiling with -final_release.",
        _ => return None,
    })
}

impl<'c> Server<'c> {
    // ------------------------------------------------------------------ config and defaults
    /// the class whose view of `vf`'s variable matters: the hovering class when it inherits it
    fn view_class(&self, f: FileId, vf: FileId) -> String {
        let owner = self
            .ws
            .class_of(vf)
            .map(|c| c.lname.clone())
            .unwrap_or_default();
        match self.ws.class_of(f) {
            Some(c) if self.ws.is_subclass(&c.lname, &owner) => c.lname.clone(),
            _ => owner,
        }
    }

    fn ini_entries(
        &self,
        f: FileId,
        vf: FileId,
        vi: usize,
    ) -> Vec<(&'static str, String, Vec<uc_sema::config::IniEntry>)> {
        let Some(v) = self.ws.class_of(vf).and_then(|c| c.vars.get(vi)) else {
            return vec![];
        };
        let class = self.view_class(f, vf);
        let mut out = vec![];
        if v.specs.iter().any(|s| s == "config" || s == "globalconfig") {
            if let Some((c, es)) = self.ws.config_values(&class, &v.lname) {
                out.push(("config", c, es.into_iter().cloned().collect()));
            }
        }
        if v.specs.iter().any(|s| s == "localized") {
            if let Some((c, es)) = self.ws.localized_values(&class, &v.lname) {
                out.push(("localized", c, es.into_iter().cloned().collect()));
            }
        }
        out
    }

    /// config/localization values and the effective default, appended to a variable's hover
    pub(super) fn var_hover_extra(&self, f: FileId, vf: FileId, vi: usize) -> String {
        let Some(v) = self.ws.class_of(vf).and_then(|c| c.vars.get(vi)) else {
            return String::new();
        };
        let class = self.view_class(f, vf);
        let cname = self
            .ws
            .class(&class)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let mut md = String::new();
        if let Some((df, lines)) = self.ws.effective_defaults(&class, &v.lname) {
            let from = self
                .ws
                .class_of(df)
                .map(|c| c.name.clone())
                .unwrap_or_default();
            md.push_str(&format!(
                "\n\n---\n**Default in {}** (from {}):\n```unrealscript\n",
                cname, from
            ));
            for (_, l) in lines.iter().take(8) {
                md.push_str(l);
                md.push('\n');
            }
            if lines.len() > 8 {
                md.push_str(&format!("... {} more\n", lines.len() - 8));
            }
            md.push_str("```");
        } else if self.ws.class_of(vf).is_some() {
            md.push_str(&format!("\n\n---\n**Default in {}**: not set anywhere in the class chain (zero / None / empty)", cname));
        }
        for (kind, from, es) in self.ini_entries(f, vf, vi) {
            md.push_str(&format!(
                "\n\n**{} value** ([{}]):\n",
                if kind == "config" {
                    "Config"
                } else {
                    "Localized"
                },
                from
            ));
            for e in es.iter().take(8) {
                let file = self.ws.config.files[e.file as usize]
                    .file_name()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_default();
                let mut val = e.value.clone();
                if val.len() > 160 {
                    val.truncate(160);
                    val.push_str("...");
                }
                md.push_str(&format!(
                    "- ``{}={}`` ({}:{})\n",
                    e.key,
                    val,
                    file,
                    e.line + 1
                ));
            }
            if es.len() > 8 {
                md.push_str(&format!("- ... {} more\n", es.len() - 8));
            }
        }
        if v.specs.iter().any(|s| s == "config" || s == "globalconfig")
            && self.ini_entries(f, vf, vi).iter().all(|x| x.0 != "config")
            && !self.ws.config.files.is_empty()
        {
            md.push_str("\n\n**Config value**: no .ini sets it; the default above is used");
        }
        md
    }

    /// ini/int lines for a config or localized variable (extra go-to-definition targets)
    pub(super) fn var_ini_locations(&self, f: FileId, vf: FileId, vi: usize) -> Vec<Location> {
        let mut out = vec![];
        for (_, _, es) in self.ini_entries(f, vf, vi) {
            for e in es {
                let p = &self.ws.config.files[e.file as usize];
                let pos = Position::new(e.line, 0);
                out.push(Location::new(path_to_uri(p), Range::new(pos, pos)));
            }
        }
        out
    }

    // ------------------------------------------------------------------ macros
    /// hover for a `` `macro`` under the cursor
    pub(super) fn macro_hover(&self, f: FileId, off: u32) -> Option<Value> {
        let t = self.text(f);
        let (sp, name) = macros::macro_ref_at(&t, off)?;
        let md = match self.ws.find_macro(f, &name) {
            Some(d) => {
                let df = self.ws.file(d.file);
                let line = Lines::new(&df.text).pos(d.name_span.start).line + 1;
                let file = df
                    .path
                    .file_name()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_default();
                let mut body = d.body.clone();
                if body.len() > 1200 {
                    body.truncate(1200);
                    body.push_str(" ...");
                }
                format!(
                    "```unrealscript\n`define {}{} {}\n```\nDefined in {} line {}",
                    d.name,
                    d.params.clone().unwrap_or_default(),
                    body,
                    file,
                    line
                )
            }
            None => match builtin_doc(&name) {
                Some(d) => d.to_string(),
                None => format!("`{} is not defined anywhere this file can see", name),
            },
        };
        Some(json!(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: md
            }),
            range: Some(Lines::new(&t).range(sp)),
        }))
    }

    /// the macro under the cursor: a `` `Name`` use, or the name in a `` `define``
    pub(super) fn macro_at(&self, f: FileId, off: u32) -> Option<macros::MacroDef> {
        let t = self.text(f);
        if let Some(d) = macros::scan_defines(&t, f)
            .into_iter()
            .find(|d| d.name_span.start <= off && off <= d.name_span.end)
        {
            return Some(d);
        }
        let (_, name) = macros::macro_ref_at(&t, off)?;
        self.ws.find_macro(f, &name)
    }

    /// every use of the macro under the cursor (and its `` `define`` when asked)
    pub(super) fn macro_references(&self, f: FileId, off: u32, decl: bool) -> Option<Value> {
        let d = self.macro_at(f, off)?;
        let mut locs = vec![];
        if decl {
            locs.push(self.location(d.file, d.name_span));
        }
        for (uf, sp) in self.ws.macro_uses(&d) {
            locs.push(self.location(uf, sp));
        }
        Some(json!(locs))
    }

    /// go to the `` `define`` of a macro, or the file of an `` `include``
    pub(super) fn macro_definition(&self, f: FileId, off: u32) -> Option<Value> {
        let t = self.text(f);
        for (name, sp) in macros::scan_includes(&t) {
            if sp.start <= off && off <= sp.end {
                let tf = self.ws.resolve_include(f, &name)?;
                return Some(json!(self.location(tf, Span::new(0, 0))));
            }
        }
        let (_, name) = macros::macro_ref_at(&t, off)?;
        let d = self.ws.find_macro(f, &name)?;
        Some(json!(self.location(d.file, d.name_span)))
    }

    /// completion right after a backtick
    pub(super) fn macro_completion(
        &self,
        f: FileId,
        prefix_start: usize,
    ) -> Option<CompletionResponse> {
        let t = self.text(f);
        let b = t.as_bytes();
        let mut k = prefix_start;
        if k > 0 && b[k - 1] == b'{' {
            k -= 1;
        }
        if k == 0 || b[k - 1] != b'`' {
            return None;
        }
        let mut items: Vec<CompletionItem> = self
            .ws
            .visible_macros(f)
            .into_iter()
            .map(|d| CompletionItem {
                label: d.name.clone(),
                kind: Some(CompletionItemKind::CONSTANT),
                detail: Some(format!(
                    "`define {}{}",
                    d.name,
                    d.params.clone().unwrap_or_default()
                )),
                documentation: Some(Documentation::String(d.body.clone())),
                ..Default::default()
            })
            .collect();
        for b in [
            "log",
            "logd",
            "warn",
            "assert",
            "if",
            "else",
            "endif",
            "isdefined",
            "notdefined",
            "define",
            "include",
        ] {
            items.push(CompletionItem {
                label: b.into(),
                kind: Some(CompletionItemKind::KEYWORD),
                documentation: builtin_doc(b).map(|d| Documentation::String(d.into())),
                ..Default::default()
            });
        }
        let _ = BUILTIN_MACROS;
        Some(CompletionResponse::List(CompletionList {
            is_incomplete: false,
            items,
        }))
    }

    // ------------------------------------------------------------------ inlay hints
    /// parameter names before literal arguments (`SetTimer(1.0, bLoop: true, ...)`)
    pub(super) fn inlay_hints(&self, req: &Request) -> Result<Value, String> {
        use uc_syntax::ast::{Expr, Item, Lit};
        let p: InlayHintParams = params(req)?;
        let f = self.file_of(&p.text_document.uri)?;
        let t = self.text(f);
        let l = Lines::new(&t);
        let range = l.span(p.range);
        let file = self.ws.parsed(f);
        let mut occ: HashMap<u32, Sym> = HashMap::new();
        self.ws.occurrences(f, Some(range), &mut |o| {
            if let Some(s) = o.sym {
                occ.insert(o.span.start, s);
            }
        });
        fn collect<'a>(
            stmts: &'a [uc_syntax::ast::Stmt],
            range: Span,
            out: &mut Vec<(&'a Expr, &'a Vec<Option<Expr>>)>,
        ) {
            uc_sema::lint::each_stmt_expr(stmts, &mut |e| {
                if let Expr::Call { callee, args, span } = e {
                    if span.start <= range.end && range.start <= span.end {
                        out.push((&**callee, args));
                    }
                }
            });
        }
        let mut calls: Vec<(&Expr, &Vec<Option<Expr>>)> = vec![];
        for it in &file.items {
            match it {
                Item::Function(fd) => {
                    if let Some(b) = &fd.body {
                        collect(&b.stmts, range, &mut calls);
                    }
                }
                Item::State(s) => {
                    for fd in &s.functions {
                        if let Some(b) = &fd.body {
                            collect(&b.stmts, range, &mut calls);
                        }
                    }
                    collect(&s.code, range, &mut calls);
                }
                _ => {}
            }
        }
        let mut out = vec![];
        for (callee, args) in calls {
            let name_start = match callee {
                Expr::Ident(i) => i.span.start,
                Expr::Member { name, .. } => name.span.start,
                _ => continue,
            };
            let Some(Sym::Func(ff, fi)) = occ.get(&name_start) else {
                continue;
            };
            let Some(fs) = self
                .ws
                .class_of(*ff)
                .and_then(|c| c.funcs.get(*fi as usize))
            else {
                continue;
            };
            if matches!(
                fs.kind,
                FuncKind::Operator | FuncKind::PreOperator | FuncKind::PostOperator
            ) {
                continue;
            }
            for (k, a) in args.iter().enumerate() {
                let Some(a) = a else { continue };
                let lit = match a {
                    Expr::Lit(
                        Lit::Int | Lit::Float | Lit::Bool | Lit::None | Lit::Str | Lit::Name,
                        _,
                    ) => true,
                    Expr::Unary { op, expr, .. } if op == "-" => matches!(**expr, Expr::Lit(..)),
                    _ => false,
                };
                // one-parameter calls read fine without a hint, except for bare bools/None
                let bare = matches!(a, Expr::Lit(Lit::Bool | Lit::None, _));
                if !lit || (fs.params.len() < 2 && !bare) {
                    continue;
                }
                let Some(pm) = fs.params.get(k) else { continue };
                out.push(InlayHint {
                    position: l.pos(a.span().start),
                    label: InlayHintLabel::String(format!("{}:", pm.name)),
                    kind: Some(InlayHintKind::PARAMETER),
                    text_edits: None,
                    tooltip: None,
                    padding_left: None,
                    padding_right: Some(true),
                    data: None,
                });
            }
        }
        Ok(json!(out))
    }

    // ------------------------------------------------------------------ call hierarchy
    fn func_at(&self, f: FileId, off: u32) -> Option<(FileId, usize)> {
        if let Some(Sym::Func(ff, i)) = self.ws.occurrence_at(f, off).and_then(|o| o.sym) {
            return Some((ff, i as usize));
        }
        let c = self.ws.class_of(f)?;
        c.funcs
            .iter()
            .position(|x| x.span.start <= off && off <= x.span.end)
            .map(|i| (f, i))
    }

    fn call_item(&self, f: FileId, i: usize) -> Option<CallHierarchyItem> {
        let c = self.ws.class_of(f)?;
        let fs = c.funcs.get(i)?;
        let t = self.text(f);
        let l = Lines::new(&t);
        let detail = match &fs.state {
            Some(s) => {
                let sn = c
                    .states
                    .iter()
                    .find(|x| &x.lname == s)
                    .map(|x| x.name.clone())
                    .unwrap_or_else(|| s.clone());
                format!("{} (state {})", c.name, sn)
            }
            None => c.name.clone(),
        };
        Some(CallHierarchyItem {
            name: fs.name.clone(),
            kind: if fs.kind == FuncKind::Event {
                SymbolKind::EVENT
            } else {
                SymbolKind::METHOD
            },
            tags: None,
            detail: Some(detail),
            uri: path_to_uri(&self.ws.file(f).path),
            range: l.range(fs.span),
            selection_range: l.range(fs.name_span),
            data: Some(json!({ "f": f.0, "i": i })),
        })
    }

    /// item for code outside any function (state code, defaults): the class itself
    fn class_call_item(&self, f: FileId) -> Option<CallHierarchyItem> {
        let c = self.ws.class_of(f)?;
        let t = self.text(f);
        let l = Lines::new(&t);
        Some(CallHierarchyItem {
            name: format!("{} (state code)", c.name),
            kind: SymbolKind::CLASS,
            tags: None,
            detail: None,
            uri: path_to_uri(&self.ws.file(f).path),
            range: l.range(c.span),
            selection_range: l.range(c.name_span),
            data: Some(json!({ "f": f.0, "i": -1 })),
        })
    }

    fn item_func(v: &Value) -> Option<(FileId, usize)> {
        let d = v.get("item")?.get("data")?;
        let i = d.get("i")?.as_i64()?;
        if i < 0 {
            return None;
        }
        Some((FileId(d.get("f")?.as_u64()? as u32), i as usize))
    }

    pub(super) fn prepare_call_hierarchy(&self, req: &Request) -> Result<Value, String> {
        let p: TextDocumentPositionParams = params(req)?;
        let f = self.file_of(&p.text_document.uri)?;
        let off = self.offset(f, p.position);
        Ok(
            match self
                .func_at(f, off)
                .and_then(|(ff, i)| self.call_item(ff, i))
            {
                Some(it) => json!([it]),
                None => Value::Null,
            },
        )
    }

    /// callers of the function, plus calls to the functions it overrides that can dispatch here
    /// (Super calls only count when they target this exact function)
    pub(super) fn incoming_calls(&self, req: &Request) -> Result<Value, String> {
        let Some((f, i)) = Self::item_func(&req.params) else {
            return Ok(json!([]));
        };
        let Some(lname) = self
            .ws
            .class_of(f)
            .and_then(|c| c.funcs.get(i))
            .map(|x| x.lname.clone())
        else {
            return Ok(json!([]));
        };
        let mut targets: Vec<(FileId, u32)> = vec![(f, i as u32)];
        let (mut a, mut b) = (f, i);
        for _ in 0..64 {
            match self.ws.overridden(a, b) {
                Some((x, y)) => {
                    targets.push((x, y as u32));
                    a = x;
                    b = y;
                }
                None => break,
            }
        }
        let mut groups: Vec<((FileId, i64), Vec<Span>)> = vec![];
        for rf in self.ws.files_mentioning(&lname) {
            let rt = self.text(rf);
            let mut hits = vec![];
            self.ws.occurrences(rf, None, &mut |o| {
                if o.role == uc_sema::Role::Decl {
                    return;
                }
                if let Some(Sym::Func(x, y)) = &o.sym {
                    if !targets.contains(&(*x, *y)) {
                        return;
                    }
                    let before = rt[..o.span.start as usize].trim_end().to_ascii_lowercase();
                    let is_super = before.ends_with("super.")
                        || (before.ends_with(").")
                            && before
                                .rfind("super(")
                                .map(|p| !before[p..].contains(';'))
                                .unwrap_or(false));
                    if is_super && (*x, *y) != (f, i as u32) {
                        return;
                    }
                    hits.push(o.span);
                }
            });
            for sp in hits {
                let caller = self
                    .ws
                    .class_of(rf)
                    .and_then(|c| {
                        c.funcs
                            .iter()
                            .position(|x| x.span.start <= sp.start && sp.end <= x.span.end)
                    })
                    .map(|x| x as i64)
                    .unwrap_or(-1);
                match groups.iter_mut().find(|g| g.0 == (rf, caller)) {
                    Some(g) => g.1.push(sp),
                    None => groups.push(((rf, caller), vec![sp])),
                }
            }
        }
        let mut out = vec![];
        for ((rf, ci), spans) in groups {
            let from = if ci >= 0 {
                self.call_item(rf, ci as usize)
            } else {
                self.class_call_item(rf)
            };
            let Some(from) = from else { continue };
            let t = self.text(rf);
            let l = Lines::new(&t);
            out.push(CallHierarchyIncomingCall {
                from,
                from_ranges: spans.iter().map(|s| l.range(*s)).collect(),
            });
        }
        Ok(json!(out))
    }

    pub(super) fn outgoing_calls(&self, req: &Request) -> Result<Value, String> {
        let Some((f, i)) = Self::item_func(&req.params) else {
            return Ok(json!([]));
        };
        let Some(fs) = self.ws.class_of(f).and_then(|c| c.funcs.get(i)) else {
            return Ok(json!([]));
        };
        let span = fs.span;
        let name_span = fs.name_span;
        let mut groups: Vec<((FileId, u32), Vec<Span>)> = vec![];
        self.ws.occurrences(f, Some(span), &mut |o| {
            if o.span.start < span.start || o.span.end > span.end || o.span == name_span {
                return;
            }
            if let (Some(Sym::Func(tf, ti)), uc_sema::Role::Ref) = (&o.sym, o.role) {
                match groups.iter_mut().find(|g| g.0 == (*tf, *ti)) {
                    Some(g) => g.1.push(o.span),
                    None => groups.push(((*tf, *ti), vec![o.span])),
                }
            }
        });
        let t = self.text(f);
        let l = Lines::new(&t);
        let out: Vec<CallHierarchyOutgoingCall> = groups
            .into_iter()
            .filter_map(|((tf, ti), spans)| {
                Some(CallHierarchyOutgoingCall {
                    to: self.call_item(tf, ti as usize)?,
                    from_ranges: spans.iter().map(|s| l.range(*s)).collect(),
                })
            })
            .collect();
        Ok(json!(out))
    }

    // ------------------------------------------------------------------ code lens
    fn show_locations(&self, title: String, f: FileId, at: Span, locs: Vec<Location>) -> Command {
        let t = self.text(f);
        let pos = Lines::new(&t).pos(at.start);
        Command {
            title,
            command: "unrealscript.showLocations".into(),
            arguments: Some(vec![
                json!(path_to_uri(&self.ws.file(f).path)),
                json!(pos),
                json!(locs),
            ]),
        }
    }

    pub(super) fn code_lens(&self, req: &Request) -> Result<Value, String> {
        let p: CodeLensParams = params(req)?;
        let f = self.file_of(&p.text_document.uri)?;
        let Some(c) = self.ws.class_of(f) else {
            return Ok(json!([]));
        };
        let t = self.text(f);
        let l = Lines::new(&t);
        let mut out = vec![];
        // class: subclasses
        let desc = self.ws.descendants(&c.lname);
        if !desc.is_empty() {
            let locs: Vec<Location> = desc
                .iter()
                .filter_map(|d| Some(self.location(*d, self.ws.class_of(*d)?.name_span)))
                .collect();
            out.push(CodeLens {
                range: l.range(c.name_span),
                command: Some(self.show_locations(
                    format!(
                        "{} subclass{}",
                        locs.len(),
                        if locs.len() == 1 { "" } else { "es" }
                    ),
                    f,
                    c.name_span,
                    locs,
                )),
                data: None,
            });
        }
        for (i, fs) in c.funcs.iter().enumerate() {
            if matches!(
                fs.kind,
                FuncKind::Operator | FuncKind::PreOperator | FuncKind::PostOperator
            ) {
                continue;
            }
            let range = l.range(fs.name_span);
            if let Some((of, oi)) = self.ws.overridden(f, i) {
                if let Some(oc) = self.ws.class_of(of) {
                    let loc = self.location(of, oc.funcs[oi].name_span);
                    out.push(CodeLens {
                        range,
                        command: Some(self.show_locations(
                            format!("overrides {}", oc.name),
                            f,
                            fs.name_span,
                            vec![loc],
                        )),
                        data: None,
                    });
                }
            }
            let ov = self.ws.overriders(f, i);
            if !ov.is_empty() {
                let locs: Vec<Location> = ov
                    .iter()
                    .filter_map(|(of, oi)| {
                        Some(self.location(*of, self.ws.class_of(*of)?.funcs.get(*oi)?.name_span))
                    })
                    .collect();
                out.push(CodeLens {
                    range,
                    command: Some(self.show_locations(
                        format!(
                            "overridden in {} class{}",
                            locs.len(),
                            if locs.len() == 1 { "" } else { "es" }
                        ),
                        f,
                        fs.name_span,
                        locs,
                    )),
                    data: None,
                });
            }
            // reference counts are computed when the lens becomes visible (skipped for names
            // in hundreds of files, like PostBeginPlay: too slow to count on every scroll)
            if self.ws.ident_file_count(&fs.lname) > 300 {
                continue;
            }
            out.push(CodeLens {
                range,
                command: None,
                data: Some(json!({ "f": f.0, "i": i })),
            });
        }
        Ok(json!(out))
    }

    pub(super) fn code_lens_resolve(&self, req: &Request) -> Result<Value, String> {
        let mut lens: CodeLens = params(req)?;
        let d = lens.data.clone().unwrap_or(Value::Null);
        let (Some(f), Some(i)) = (
            d.get("f").and_then(|v| v.as_u64()),
            d.get("i").and_then(|v| v.as_u64()),
        ) else {
            return Ok(json!(lens));
        };
        let f = FileId(f as u32);
        let i = i as usize;
        let Some(fs) = self.ws.class_of(f).and_then(|c| c.funcs.get(i)) else {
            return Ok(json!(lens));
        };
        let name_span = fs.name_span;
        let locs: Vec<Location> = self
            .ws
            .references(&Sym::Func(f, i as u32))
            .into_iter()
            .filter(|(_, _, decl)| !decl)
            .map(|(rf, sp, _)| self.location(rf, sp))
            .collect();
        let title = match locs.len() {
            0 => "no references".to_string(),
            1 => "1 reference".to_string(),
            n => format!("{} references", n),
        };
        lens.command = Some(if locs.is_empty() {
            Command {
                title,
                command: String::new(),
                arguments: None,
            }
        } else {
            self.show_locations(title, f, name_span, locs)
        });
        Ok(json!(lens))
    }

    // ------------------------------------------------------------------ override function
    /// state whose body contains `off` (lower-case name, closing brace offset)
    fn state_at(&self, f: FileId, off: u32) -> Option<(String, u32)> {
        let c = self.ws.class_of(f)?;
        let t = self.text(f);
        c.states
            .iter()
            .find(|s| s.span.start <= off && off < s.span.end)
            .map(|s| {
                let close = t[s.span.start as usize..s.span.end as usize]
                    .rfind('}')
                    .map(|p| s.span.start + p as u32)
                    .unwrap_or(s.span.end);
                (s.lname.clone(), close)
            })
    }

    /// inherited functions that can be overridden at the cursor
    fn overridable(&self, f: FileId, off: u32) -> Vec<(FileId, usize)> {
        let Some(c) = self.ws.class_of(f) else {
            return vec![];
        };
        let state = self.state_at(f, off).map(|s| s.0);
        let mut seen: HashSet<String> = c
            .funcs
            .iter()
            .filter(|x| x.state == state)
            .map(|x| x.lname.clone())
            .collect();
        let mut out = vec![];
        for (k, pf) in self.ws.chain(&c.lname).into_iter().enumerate() {
            let Some(pc) = self.ws.class_of(pf) else {
                continue;
            };
            for (i, fs) in pc.funcs.iter().enumerate() {
                let same_scope =
                    fs.state.is_none() || (state.is_some() && fs.state == state && k > 0);
                if !same_scope
                    || (k == 0 && fs.state == state)
                    || fs.has("final")
                    || fs.has("private")
                    || fs.has("native") && fs.kind != FuncKind::Event
                    || !matches!(fs.kind, FuncKind::Function | FuncKind::Event)
                {
                    continue;
                }
                if k == 0 && fs.state.is_none() && state.is_none() {
                    continue;
                }
                if seen.insert(fs.lname.clone()) {
                    out.push((pf, i));
                }
            }
        }
        out
    }

    pub(super) fn overridable_request(&self, req: &Request) -> Result<Value, String> {
        let p: TextDocumentPositionParams = params(req)?;
        let f = self.file_of(&p.text_document.uri)?;
        let off = self.offset(f, p.position);
        let mut items = vec![];
        for (pf, i) in self.overridable(f, off) {
            let pc = self.ws.class_of(pf).unwrap();
            let fs = &pc.funcs[i];
            let pt = self.text(pf);
            let header: String = pt[fs.header.start as usize..fs.header.end as usize]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            items.push(json!({ "label": fs.name, "description": pc.name, "detail": header, "f": pf.0, "i": i, "event": fs.kind == FuncKind::Event }));
        }
        Ok(json!(items))
    }

    /// stub text overriding `(pf, i)`, with a Super call
    fn override_stub(&self, pf: FileId, i: usize, indent: &str) -> Option<String> {
        let fs = self.ws.class_of(pf)?.funcs.get(i)?;
        let pt = self.text(pf);
        let header = &pt[fs.header.start as usize..fs.header.end as usize];
        // drop specifiers that do not belong on an override
        let mut words: Vec<String> = vec![];
        let flat: String = header.split_whitespace().collect::<Vec<_>>().join(" ");
        let paren = flat.find('(')?;
        let (head, params) = flat.split_at(paren);
        let mut skip_paren = false;
        for w in head.split(' ') {
            let lw = w.to_ascii_lowercase();
            if skip_paren {
                if w.contains(')') {
                    skip_paren = false;
                }
                continue;
            }
            if lw.starts_with("native")
                || lw == "final"
                || lw == "noexport"
                || lw == "noexportheader"
                || lw == "iterator"
                || lw == "latent"
            {
                if lw.contains('(') && !lw.contains(')') {
                    skip_paren = true;
                }
                continue;
            }
            if !w.is_empty() {
                words.push(w.to_string());
            }
        }
        let args: Vec<String> = fs.params.iter().map(|p| p.name.clone()).collect();
        let call = format!("Super.{}({})", fs.name, args.join(", "));
        let body = if fs.ret.is_some() {
            format!("return {};", call)
        } else {
            format!("{};", call)
        };
        Some(format!(
            "{i}{}{}\n{i}{{\n{i}\t{}\n{i}}}\n",
            words.join(" "),
            params,
            body,
            i = indent
        ))
    }

    pub(super) fn override_request(&self, req: &Request) -> Result<Value, String> {
        let p: TextDocumentPositionParams = params(req)?;
        let f = self.file_of(&p.text_document.uri)?;
        let off = self.offset(f, p.position);
        let pf = FileId(
            req.params
                .get("f")
                .and_then(|v| v.as_u64())
                .ok_or("missing f")? as u32,
        );
        let i = req
            .params
            .get("i")
            .and_then(|v| v.as_u64())
            .ok_or("missing i")? as usize;
        let t = self.text(f);
        let c = self.ws.class_of(f).ok_or("not a class file")?;
        let state = self.state_at(f, off);
        let indent = if state.is_some() { "\t" } else { "" };
        let stub = self
            .override_stub(pf, i, indent)
            .ok_or("unknown function")?;
        // insertion point: after the function the cursor is in, before defaultproperties, or at the cursor's line
        let file = self.ws.parsed(f);
        let line_start = |o: u32| {
            t[..o as usize]
                .rfind('\n')
                .map(|x| x as u32 + 1)
                .unwrap_or(0)
        };
        let mut at = line_start(off);
        if let Some(fs) = c
            .funcs
            .iter()
            .find(|x| x.span.start <= off && off <= x.span.end)
        {
            at = t[fs.span.end as usize..]
                .find('\n')
                .map(|x| fs.span.end + x as u32 + 1)
                .unwrap_or(t.len() as u32);
        } else if let Some(cd) = &file.class {
            if off <= cd.span.end {
                at = t[cd.span.end as usize..]
                    .find('\n')
                    .map(|x| cd.span.end + x as u32 + 1)
                    .unwrap_or(t.len() as u32);
            }
        }
        for it in &file.items {
            if let uc_syntax::ast::Item::Defaults(d) = it {
                if at > d.span.start {
                    at = d.span.start;
                }
            }
        }
        if let Some((_, close)) = state {
            at = at.min(line_start(close));
        }
        let text = format!("\n{}", stub);
        Ok(json!(self.workspace_edit(vec![actions::Edit {
            file: f,
            span: Span::new(at, at),
            text
        }])))
    }

    // ------------------------------------------------------------------ extra code actions
    pub(super) fn extra_actions(
        &self,
        f: FileId,
        p: &CodeActionParams,
        out: &mut Vec<CodeActionOrCommand>,
    ) {
        let t = self.text(f);
        let l = Lines::new(&t);
        let span = l.span(p.range);
        let uri = p.text_document.uri.clone();
        // Override function... (anywhere outside a function body)
        if self.ws.class_of(f).is_some() {
            let in_func = self
                .ws
                .class_of(f)
                .unwrap()
                .funcs
                .iter()
                .any(|x| x.span.start < span.start && span.end < x.span.end);
            if !in_func && !self.overridable(f, span.start).is_empty() {
                out.push(CodeActionOrCommand::CodeAction(CodeAction {
                    title: "Override function...".into(),
                    kind: Some(CodeActionKind::REFACTOR),
                    command: Some(Command {
                        title: "Override function...".into(),
                        command: "unrealscript.overrideFunction".into(),
                        arguments: Some(vec![json!(uri), json!(p.range.start)]),
                    }),
                    ..Default::default()
                }));
            }
        }
        self.replication_actions(f, &uri, span, out);
        let mut fixed_all: HashSet<String> = HashSet::new();
        for d in &p.context.diagnostics {
            let Some(NumberOrString::String(code)) = &d.code else {
                continue;
            };
            let dspan = l.span(d.range);
            let name = t
                .get(dspan.start as usize..dspan.end as usize)
                .unwrap_or("")
                .trim_matches('\'')
                .to_string();
            match code.as_str() {
                "unknown-timer" => {
                    if let Some(a) = self.create_function_action(f, &uri, dspan, &name, &[], d) {
                        out.push(a);
                    }
                }
                "unknown-state" => {
                    if let Some(a) = self.create_state_action(f, &uri, &name, d) {
                        out.push(a);
                    }
                }
                "unresolved" if d.message.starts_with("unknown identifier") => {
                    let after = t[dspan.end as usize..].trim_start();
                    if after.starts_with('(') {
                        let args = self.call_arg_types(
                            f,
                            dspan.end as usize + (t[dspan.end as usize..].len() - after.len()),
                        );
                        if let Some(a) =
                            self.create_function_action(f, &uri, dspan, &name, &args, d)
                        {
                            out.push(a);
                        }
                    } else {
                        let ty = self.guess_type(f, dspan);
                        out.extend(self.create_var_actions(f, &uri, dspan, &name, &ty, d));
                    }
                }
                "unresolved" if d.message.starts_with("unknown type") => {
                    if let Some(a) = self.create_class_action(f, &name, d) {
                        out.push(a);
                    }
                }
                _ => {}
            }
            // fix all of this rule in the file
            if d.data.as_ref().and_then(|v| v.get("fix")).is_some()
                && fixed_all.insert(code.clone())
            {
                if let Some(a) = self.fix_all_action(f, &uri, code) {
                    out.push(a);
                }
            }
        }
    }

    /// "Replicate X to clients" on a variable; "Add server/client RPC" on a function header
    fn replication_actions(
        &self,
        f: FileId,
        uri: &Uri,
        span: Span,
        out: &mut Vec<CodeActionOrCommand>,
    ) {
        use uc_syntax::ast::Item;
        let Some(c) = self.ws.class_of(f) else { return };
        if !self.ws.is_subclass(&c.lname, "actor") {
            return;
        }
        let t = self.text(f);
        let l = Lines::new(&t);
        let nl = self.nl(f);
        let file = self.ws.parsed(f);
        let te = |at: u32, s: String| {
            let p = l.pos(at);
            TextEdit::new(Range::new(p, p), s)
        };
        let refactor = |title: String, edits: Vec<TextEdit>| {
            CodeActionOrCommand::CodeAction(CodeAction {
                title,
                kind: Some(CodeActionKind::REFACTOR),
                edit: Some(WorkspaceEdit {
                    changes: Some([(uri.clone(), edits)].into_iter().collect()),
                    ..Default::default()
                }),
                ..Default::default()
            })
        };
        let line_after = |o: u32| {
            t[o as usize..]
                .find('\n')
                .map(|x| o + x as u32 + 1)
                .unwrap_or(t.len() as u32)
        };
        if let Some(v) = c
            .vars
            .iter()
            .find(|v| v.span.start <= span.start && span.start <= v.span.end)
        {
            let skip = c.replicated.contains(&v.lname)
                || v.specs.iter().any(|s| {
                    s == "config" || s == "globalconfig" || s == "localized" || s == "transient"
                });
            if !skip {
                let repl = file.items.iter().find_map(|it| {
                    if let Item::Replication(r) = it {
                        Some(r.span)
                    } else {
                        None
                    }
                });
                let entry = match repl {
                    Some(r) => {
                        let close = t[r.start as usize..r.end as usize]
                            .rfind('}')
                            .map(|p| r.start + p as u32)
                            .unwrap_or(r.end);
                        let ls = t[..close as usize]
                            .rfind('\n')
                            .map(|x| x as u32 + 1)
                            .unwrap_or(close);
                        te(
                            ls,
                            format!("\tif (bNetDirty){nl}\t\t{};{nl}", v.name, nl = nl),
                        )
                    }
                    None => {
                        let at = file
                            .items
                            .iter()
                            .find(|it| {
                                matches!(
                                    it,
                                    Item::Function(_)
                                        | Item::State(_)
                                        | Item::Defaults(_)
                                        | Item::CppText(_)
                                )
                            })
                            .map(|it| it.span().start)
                            .unwrap_or(t.len() as u32);
                        let at = t[..at as usize]
                            .rfind('\n')
                            .map(|x| x as u32 + 1)
                            .unwrap_or(at);
                        te(
                            at,
                            format!(
                                "replication{nl}{{{nl}\tif (bNetDirty){nl}\t\t{};{nl}}}{nl}{nl}",
                                v.name,
                                nl = nl
                            ),
                        )
                    }
                };
                out.push(refactor(
                    format!("Replicate {} to clients", v.name),
                    vec![entry.clone()],
                ));
                // with repnotify: add the specifier and a ReplicatedEvent branch
                let decl = &t[v.span.start as usize..v.span.end as usize];
                let mut spec_at = v.span.start
                    + decl.find(|ch: char| !ch.is_whitespace()).unwrap_or(0) as u32
                    + 3;
                if t[spec_at as usize..].trim_start().starts_with('(') {
                    let open = spec_at as usize + t[spec_at as usize..].find('(').unwrap();
                    spec_at = (open + t[open..].find(')').map(|x| x + 1).unwrap_or(0)) as u32;
                }
                let mut edits = vec![entry, te(spec_at, " repnotify".into())];
                match c
                    .funcs
                    .iter()
                    .find(|x| x.lname == "replicatedevent" && x.state.is_none() && x.has_body)
                {
                    Some(re) => {
                        let pname = re
                            .params
                            .first()
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| "VarName".into());
                        let body = &t[re.span.start as usize..re.span.end as usize];
                        if let Some(ob) = body.find('{') {
                            // after the opening brace and any `local` lines
                            let mut at = line_after(re.span.start + ob as u32);
                            while (at as usize) < t.len()
                                && t[at as usize..]
                                    .trim_start_matches([' ', '\t'])
                                    .to_ascii_lowercase()
                                    .starts_with("local ")
                            {
                                at = line_after(at);
                            }
                            edits.push(te(at, format!("\tif ({} == '{}'){nl}\t{{{nl}\t\t// {} changed on this client{nl}\t}}{nl}", pname, v.name, v.name, nl = nl)));
                        }
                    }
                    None => {
                        let at = self.before_defaults(f);
                        edits.push(te(
                            at,
                            format!(
                                "simulated event ReplicatedEvent(name VarName){nl}{{{nl}\tif (VarName == '{}'){nl}\t{{{nl}\t\t// {} changed on this client{nl}\t}}{nl}\telse{nl}\t{{{nl}\t\tSuper.ReplicatedEvent(VarName);{nl}\t}}{nl}}}{nl}{nl}",
                                v.name,
                                v.name,
                                nl = nl
                            ),
                        ));
                    }
                }
                out.push(refactor(
                    format!("Replicate {} to clients with RepNotify", v.name),
                    edits,
                ));
            }
        }
        // RPC wrappers on a function header
        if let Some(fs) = c
            .funcs
            .iter()
            .find(|x| x.header.start <= span.start && span.start <= x.header.end)
        {
            let rpc = fs.has("server") || fs.has("client");
            if !rpc
                && fs.has_body
                && matches!(fs.kind, FuncKind::Function | FuncKind::Event)
                && fs.state.is_none()
            {
                let header = &t[fs.header.start as usize..fs.header.end as usize];
                let params = header
                    .find('(')
                    .map(|p| header[p..].split_whitespace().collect::<Vec<_>>().join(" "))
                    .unwrap_or_else(|| "()".into());
                let args: Vec<String> = fs.params.iter().map(|p| p.name.clone()).collect();
                let at = line_after(fs.span.end);
                for (kind, prefix, why) in [
                    ("server", "Server", "Client asks the server to run"),
                    ("client", "Client", "Server tells the owning client to run"),
                ] {
                    let name = format!("{}{}", prefix, fs.name);
                    if c.funcs.iter().any(|x| x.lname == name.to_ascii_lowercase()) {
                        continue;
                    }
                    let text = format!(
                        "{nl}/** {} {} */{nl}reliable {} function {}{}{nl}{{{nl}\t{}({});{nl}}}{nl}",
                        why,
                        fs.name,
                        kind,
                        name,
                        params,
                        fs.name,
                        args.join(", "),
                        nl = nl
                    );
                    out.push(refactor(
                        format!("Add {} RPC {}", kind, name),
                        vec![te(at, text)],
                    ));
                }
            }
        }
    }

    fn edit_action(
        &self,
        title: String,
        uri: &Uri,
        edits: Vec<TextEdit>,
        d: &Diagnostic,
    ) -> CodeActionOrCommand {
        CodeActionOrCommand::CodeAction(CodeAction {
            title,
            kind: Some(CodeActionKind::QUICKFIX),
            diagnostics: Some(vec![d.clone()]),
            edit: Some(WorkspaceEdit {
                changes: Some([(uri.clone(), edits)].into_iter().collect()),
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    /// offset after the function containing `sp` (start of the next line), or before defaultproperties
    fn after_function(&self, f: FileId, sp: Span) -> u32 {
        let t = self.text(f);
        if let Some(c) = self.ws.class_of(f) {
            if let Some(fs) = c
                .funcs
                .iter()
                .find(|x| x.span.start <= sp.start && sp.end <= x.span.end)
            {
                return t[fs.span.end as usize..]
                    .find('\n')
                    .map(|x| fs.span.end + x as u32 + 1)
                    .unwrap_or(t.len() as u32);
            }
        }
        self.before_defaults(f)
    }

    fn before_defaults(&self, f: FileId) -> u32 {
        let t = self.text(f);
        let file = self.ws.parsed(f);
        for it in &file.items {
            if let uc_syntax::ast::Item::Defaults(d) = it {
                return d.span.start;
            }
        }
        t.len() as u32
    }

    fn nl(&self, f: FileId) -> &'static str {
        if self.text(f).contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        }
    }

    fn create_function_action(
        &self,
        f: FileId,
        uri: &Uri,
        sp: Span,
        name: &str,
        args: &[String],
        d: &Diagnostic,
    ) -> Option<CodeActionOrCommand> {
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        let at = self.after_function(f, sp);
        let nl = self.nl(f);
        let params: Vec<String> = args
            .iter()
            .enumerate()
            .map(|(k, t)| format!("{} P{}", t, k + 1))
            .collect();
        let text = format!(
            "{nl}function {}({}){nl}{{{nl}}}{nl}",
            name,
            params.join(", "),
            nl = nl
        );
        let t = self.text(f);
        let pos = Lines::new(&t).pos(at);
        Some(self.edit_action(
            format!("Create function {}()", name),
            uri,
            vec![TextEdit::new(Range::new(pos, pos), text)],
            d,
        ))
    }

    fn create_state_action(
        &self,
        f: FileId,
        uri: &Uri,
        name: &str,
        d: &Diagnostic,
    ) -> Option<CodeActionOrCommand> {
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        let at = self.before_defaults(f);
        let nl = self.nl(f);
        let text = format!("state {}{nl}{{{nl}}}{nl}{nl}", name, nl = nl);
        let t = self.text(f);
        let pos = Lines::new(&t).pos(at);
        Some(self.edit_action(
            format!("Create state {}", name),
            uri,
            vec![TextEdit::new(Range::new(pos, pos), text)],
            d,
        ))
    }

    /// types of the arguments of the call whose `(` is at `open`
    fn call_arg_types(&self, f: FileId, open: usize) -> Vec<String> {
        let t = self.text(f);
        let b = t.as_bytes();
        let mut depth = 0;
        let mut args: Vec<(usize, usize)> = vec![];
        let mut start = open + 1;
        let mut i = open;
        while i < b.len() {
            match b[i] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        args.push((start, i));
                        break;
                    }
                }
                b',' if depth == 1 => {
                    args.push((start, i));
                    start = i + 1;
                }
                b';' | b'{' => break,
                _ => {}
            }
            i += 1;
        }
        args.into_iter()
            .filter(|(s, e)| t[*s..*e].trim().len() > 0)
            .map(|(s, e)| {
                let lead = t[s..e].len() - t[s..e].trim_start().len();
                self.type_of_text(f, s + lead, t[s..e].trim())
            })
            .collect()
    }

    /// type name of an expression starting at `at`, guessed from literals and resolved names
    fn type_of_text(&self, f: FileId, at: usize, e: &str) -> String {
        let e = e.trim().trim_end_matches(';').trim();
        if e.starts_with('"') {
            return "string".into();
        }
        if e.starts_with('\'') {
            return "name".into();
        }
        if e.eq_ignore_ascii_case("true") || e.eq_ignore_ascii_case("false") {
            return "bool".into();
        }
        if !e.is_empty() && e.bytes().all(|c| c.is_ascii_digit() || c == b'-') {
            return "int".into();
        }
        if !e.is_empty()
            && e.bytes()
                .all(|c| c.is_ascii_digit() || c == b'-' || c == b'.' || c == b'f')
        {
            return "float".into();
        }
        // the last name of a simple path (A.B.C) tells the type
        if e.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.')
        {
            let last = at + e.rfind('.').map(|p| p + 1).unwrap_or(0);
            if let Some(ty) = self.ws.occurrence_at(f, last as u32).and_then(|o| o.ty) {
                let n = self.ws.ty_name(&ty);
                if !n.is_empty() && n != "?" {
                    return n;
                }
            }
        }
        "int".into()
    }

    /// `Foo = expr` or `x = Foo`: the type on the other side
    fn guess_type(&self, f: FileId, sp: Span) -> String {
        let t = self.text(f);
        let after = &t[sp.end as usize..];
        let at = after.trim_start();
        if at.starts_with('=') && !at.starts_with("==") {
            let rhs_start = sp.end as usize + (after.len() - at.len()) + 1;
            let rhs = &t[rhs_start..];
            let end = rhs.find(';').unwrap_or(rhs.len());
            let lead = rhs[..end].len() - rhs[..end].trim_start().len();
            return self.type_of_text(f, rhs_start + lead, &rhs[..end]);
        }
        let before = t[..sp.start as usize].trim_end();
        if before.ends_with('=') && !before.ends_with("==") && !before.ends_with("!=") {
            let lhs_end = before.len() - 1;
            let lhs = t[..lhs_end].trim_end();
            let ls = lhs
                .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
                .map(|p| p + 1)
                .unwrap_or(0);
            return self.type_of_text(f, ls, &lhs[ls..]);
        }
        if before.ends_with("if (")
            || before.ends_with("if(")
            || before.ends_with('!')
            || before.ends_with("&&")
            || before.ends_with("||")
        {
            return "bool".into();
        }
        "int".into()
    }

    fn create_var_actions(
        &self,
        f: FileId,
        uri: &Uri,
        sp: Span,
        name: &str,
        ty: &str,
        d: &Diagnostic,
    ) -> Vec<CodeActionOrCommand> {
        let mut out = vec![];
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return out;
        }
        let t = self.text(f);
        let l = Lines::new(&t);
        let nl = self.nl(f);
        let Some(c) = self.ws.class_of(f) else {
            return out;
        };
        // local: after the function's existing locals (or its opening brace)
        if let Some(fs) = c
            .funcs
            .iter()
            .find(|x| x.span.start <= sp.start && sp.end <= x.span.end)
        {
            let body = &t[fs.span.start as usize..fs.span.end as usize];
            if let Some(ob) = body.find('{') {
                let mut at = fs.span.start as usize + ob + 1;
                let mut indent = "\t".to_string();
                // skip existing `local` lines
                loop {
                    let rest = &t[at..];
                    let Some(nlp) = rest.find('\n') else { break };
                    let next = &rest[nlp + 1..];
                    let trimmed = next.trim_start_matches([' ', '\t']);
                    if trimmed.to_ascii_lowercase().starts_with("local ") {
                        indent = next[..next.len() - trimmed.len()].to_string();
                        at += nlp + 1;
                        continue;
                    }
                    if !trimmed.is_empty()
                        && !trimmed.starts_with('\r')
                        && !trimmed.starts_with('\n')
                        && !trimmed.starts_with('}')
                    {
                        indent = next[..next.len() - trimmed.len()].to_string();
                    }
                    break;
                }
                let line_end = t[at..].find('\n').map(|x| at + x + 1).unwrap_or(t.len());
                let pos = l.pos(line_end as u32);
                out.push(self.edit_action(
                    format!("Create local {} {}", ty, name),
                    uri,
                    vec![TextEdit::new(
                        Range::new(pos, pos),
                        format!("{}local {} {};{}", indent, ty, name, nl),
                    )],
                    d,
                ));
            }
        }
        // member: after the last `var` line, or after the class declaration
        let at = c
            .vars
            .iter()
            .map(|v| v.span.end)
            .max()
            .or_else(|| self.ws.parsed(f).class.as_ref().map(|cd| cd.span.end))
            .unwrap_or(0);
        let line_end = t[at as usize..]
            .find('\n')
            .map(|x| at as usize + x + 1)
            .unwrap_or(t.len());
        let pos = l.pos(line_end as u32);
        out.push(self.edit_action(
            format!("Create member variable {} {}", ty, name),
            uri,
            vec![TextEdit::new(
                Range::new(pos, pos),
                format!("var {} {};{}", ty, name, nl),
            )],
            d,
        ));
        out
    }

    fn create_class_action(
        &self,
        f: FileId,
        name: &str,
        d: &Diagnostic,
    ) -> Option<CodeActionOrCommand> {
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        let dir = self.ws.file(f).path.parent()?.to_path_buf();
        let path = dir.join(format!("{}.uc", name));
        let uri = path_to_uri(&path);
        let nl = self.nl(f);
        let text = format!(
            "class {} extends Object;{nl}{nl}defaultproperties{nl}{{{nl}}}{nl}",
            name,
            nl = nl
        );
        Some(CodeActionOrCommand::CodeAction(CodeAction {
            title: format!("Create class {} in this package", name),
            kind: Some(CodeActionKind::QUICKFIX),
            diagnostics: Some(vec![d.clone()]),
            edit: Some(WorkspaceEdit {
                document_changes: Some(DocumentChanges::Operations(vec![
                    DocumentChangeOperation::Op(ResourceOp::Create(CreateFile {
                        uri: uri.clone(),
                        options: Some(CreateFileOptions {
                            overwrite: Some(false),
                            ignore_if_exists: Some(true),
                        }),
                        annotation_id: None,
                    })),
                    DocumentChangeOperation::Edit(TextDocumentEdit {
                        text_document: OptionalVersionedTextDocumentIdentifier {
                            uri,
                            version: None,
                        },
                        edits: vec![OneOf::Left(TextEdit::new(Range::default(), text))],
                    }),
                ])),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }

    /// every quick fix of one rule in the file, merged (overlapping fixes keep the first)
    fn fix_all_action(&self, f: FileId, uri: &Uri, code: &str) -> Option<CodeActionOrCommand> {
        let diags = self.rules.apply(&self.text(f), self.ws.diagnostics(f));
        let mut edits: Vec<(Span, String)> = vec![];
        let mut count = 0;
        for d in diags.iter().filter(|d| d.code == code) {
            let Some(fx) = &d.fix else { continue };
            if fx.edits.iter().any(|(s, _)| {
                edits.iter().any(|(e, _)| {
                    s.start < e.end && e.start < s.end || (s.start == s.end && s.start == e.start)
                })
            }) {
                continue;
            }
            edits.extend(fx.edits.iter().cloned());
            count += 1;
        }
        if count < 2 {
            return None;
        }
        let t = self.text(f);
        let l = Lines::new(&t);
        let edits: Vec<TextEdit> = edits
            .into_iter()
            .map(|(s, x)| TextEdit::new(l.range(s), x))
            .collect();
        Some(CodeActionOrCommand::CodeAction(CodeAction {
            title: format!("Fix all {} in this file ({})", code, count),
            kind: Some(CodeActionKind::new("quickfix.all")),
            edit: Some(WorkspaceEdit {
                changes: Some([(uri.clone(), edits)].into_iter().collect()),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }
}
