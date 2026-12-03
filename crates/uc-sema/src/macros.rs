//! Preprocessor macros: where a `` `name`` is defined (the file itself, its `` `include``s, the
//! package's Globals.uci and Core's), and which `` `if``/`` `else`` regions are not compiled.
//!
//! Conditions are evaluated for a plain `make` build: only macros defined in the visible files
//! and [`Workspace::defines`] (setting `unrealscript.defines`, e.g. `debug`) count as defined.

use crate::index::FileId;
use crate::workspace::Workspace;
use std::collections::HashSet;
use uc_syntax::ast::Span;

#[derive(Clone, Debug)]
pub struct MacroDef {
    pub name: String,
    /// `(A, B)` parameter list as written
    pub params: Option<String>,
    pub body: String,
    pub file: FileId,
    pub name_span: Span,
    /// the whole `` `define`` directive
    pub span: Span,
}

/// macros the preprocessor provides itself
pub const BUILTIN_MACROS: &[&str] = &[
    "define",
    "undefine",
    "include",
    "if",
    "else",
    "endif",
    "isdefined",
    "notdefined",
    "linenumber",
    "linenum",
    "filename",
    "classname",
    "packagename",
    "debug",
    "final_release",
    "final_release_debugconsole",
    "__line__",
    "__file__",
    "warn",
    "assert",
    "log",
    "logd",
];

fn is_id(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// every `` `directive`` in the text outside strings and comments: (start of the backtick,
/// lower-case name, end of the name). The body of a `` `define`` is skipped (its `` `if``s
/// belong to the macro).
fn directives(text: &str) -> Vec<(usize, String, usize)> {
    let b = text.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'/' if i + 1 < b.len() && b[i + 1] == b'/' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < b.len() && b[i + 1] == b'*' => {
                let mut depth = 0;
                while i < b.len() {
                    if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if b[i] == b'*' && i + 1 < b.len() && b[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'`' => {
                let s = i;
                let mut j = s + 1;
                let braced = j < b.len() && b[j] == b'{';
                if braced {
                    j += 1;
                }
                let ns = j;
                while j < b.len() && is_id(b[j]) {
                    j += 1;
                }
                if j > ns {
                    let name = text[ns..j].to_ascii_lowercase();
                    if braced && j < b.len() && b[j] == b'}' {
                        j += 1;
                    }
                    let define = name == "define";
                    out.push((s, name, j));
                    if define {
                        j = line_end(text, j);
                    }
                }
                i = j.max(s + 1);
            }
            _ => i += 1,
        }
    }
    out
}

/// end of a directive's line, following `\` continuations
fn line_end(text: &str, from: usize) -> usize {
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() && b[i] != b'\n' {
        if b[i] == b'\\'
            && i + 1 < b.len()
            && (b[i + 1] == b'\n' || (b[i + 1] == b'\r' && i + 2 < b.len() && b[i + 2] == b'\n'))
        {
            i += if b[i + 1] == b'\r' { 3 } else { 2 };
            continue;
        }
        i += 1;
    }
    i
}

fn balanced(text: &str, open: usize) -> usize {
    let b = text.as_bytes();
    let mut depth = 0;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            b'\n' if depth == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    i
}

/// `` `define`` directives of one file
pub fn scan_defines(text: &str, file: FileId) -> Vec<MacroDef> {
    let b = text.as_bytes();
    let mut out = vec![];
    for (s, name, e) in directives(text) {
        if name != "define" {
            continue;
        }
        let mut i = e;
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
        let ns = i;
        while i < b.len() && is_id(b[i]) {
            i += 1;
        }
        if i == ns {
            continue;
        }
        let mname = text[ns..i].to_string();
        let name_end = i;
        let mut params = None;
        if i < b.len() && b[i] == b'(' {
            let pe = balanced(text, i);
            params = Some(text[i..pe].to_string());
            i = pe;
        }
        let end = line_end(text, i);
        let body = text[i..end]
            .trim()
            .replace("\\\r\n", "\n")
            .replace("\\\n", "\n");
        out.push(MacroDef {
            name: mname,
            params,
            body,
            file,
            name_span: Span::new(ns as u32, name_end as u32),
            span: Span::new(s as u32, end as u32),
        });
    }
    out
}

/// `` `include(X)`` targets of one file, as written
pub fn scan_includes(text: &str) -> Vec<(String, Span)> {
    let mut out = vec![];
    for (_, name, e) in directives(text) {
        if name != "include" || !text[e..].starts_with('(') {
            continue;
        }
        let pe = balanced(text, e);
        let inner = text[e + 1..pe.saturating_sub(1).max(e + 1)].trim();
        out.push((
            inner.to_string(),
            Span::new((e + 1) as u32, pe.saturating_sub(1).max(e + 1) as u32),
        ));
    }
    out
}

/// a macro reference under the cursor: span of `` `name`` / `` `{name}`` and the lower-case name
pub fn macro_ref_at(text: &str, off: u32) -> Option<(Span, String)> {
    let off = off as usize;
    // scan the current line only
    let ls = text[..off.min(text.len())]
        .rfind('\n')
        .map(|p| p + 1)
        .unwrap_or(0);
    let le = text[ls..].find('\n').map(|p| ls + p).unwrap_or(text.len());
    for (s, name, e) in directives(&text[ls..le]) {
        let (s, e) = (ls + s, ls + e);
        if s <= off && off <= e {
            return Some((Span::new(s as u32, e as u32), name));
        }
    }
    None
}

impl Workspace {
    fn package_dir(&self, fid: FileId) -> Option<std::path::PathBuf> {
        let p = &self.file(fid).path;
        let parent = p.parent()?;
        if parent
            .file_name()?
            .to_string_lossy()
            .eq_ignore_ascii_case("classes")
        {
            Some(parent.parent()?.to_path_buf())
        } else {
            Some(parent.to_path_buf())
        }
    }

    fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
        a.to_string_lossy()
            .replace('\\', "/")
            .eq_ignore_ascii_case(&b.to_string_lossy().replace('\\', "/"))
    }

    /// the .uci file an `` `include(name)`` in `fid` refers to
    pub fn resolve_include(&self, fid: FileId, name: &str) -> Option<FileId> {
        let base = name.trim_matches('"').replace('\\', "/");
        let file = base.rsplit('/').next()?.to_ascii_lowercase();
        let cands = self.uci_files(&file);
        let pkg = self.package_dir(fid);
        let own_dir = self.file(fid).path.parent().map(|p| p.to_path_buf());
        // same folder, then same package, then anywhere
        cands
            .iter()
            .find(|c| {
                own_dir
                    .as_ref()
                    .zip(self.file(**c).path.parent())
                    .map(|(a, b)| Self::same_dir(a, b))
                    .unwrap_or(false)
            })
            .or_else(|| {
                cands
                    .iter()
                    .find(|c| pkg.is_some() && self.package_dir(**c) == pkg)
            })
            .or_else(|| cands.first())
            .copied()
    }

    /// files whose `` `define``s are visible in `fid`: itself, its includes (transitively), the
    /// package's Globals.uci and Core's Globals.uci
    pub fn macro_scope(&self, fid: FileId) -> Vec<FileId> {
        let mut out = vec![fid];
        let mut i = 0;
        while i < out.len() && out.len() < 32 {
            let f = out[i];
            for (inc, _) in scan_includes(&self.file(f).text) {
                if let Some(t) = self.resolve_include(f, &inc) {
                    if !out.contains(&t) {
                        out.push(t);
                    }
                }
            }
            i += 1;
        }
        let pkg = self.package_dir(fid);
        for g in self.uci_files("globals.uci") {
            let gp = self.package_dir(*g);
            let core = gp
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().eq_ignore_ascii_case("core"))
                .unwrap_or(false);
            if (core || (gp.is_some() && gp == pkg)) && !out.contains(g) {
                out.push(*g);
            }
        }
        out
    }

    /// the definition of `` `name`` as seen from `fid` (falls back to any .uci in the workspace)
    pub fn find_macro(&self, fid: FileId, lname: &str) -> Option<MacroDef> {
        for f in self.macro_scope(fid) {
            if let Some(d) = scan_defines(&self.file(f).text, f)
                .into_iter()
                .find(|d| d.name.eq_ignore_ascii_case(lname))
            {
                return Some(d);
            }
        }
        for f in self.all_uci() {
            if let Some(d) = scan_defines(&self.file(f).text, f)
                .into_iter()
                .find(|d| d.name.eq_ignore_ascii_case(lname))
            {
                return Some(d);
            }
        }
        None
    }

    /// every `` `define`` in the workspace's .uci files, sorted by name then path
    pub fn all_macros(&self) -> Vec<MacroDef> {
        let mut out: Vec<MacroDef> = self
            .all_uci()
            .flat_map(|f| scan_defines(&self.file(f).text, f))
            .collect();
        out.sort_by_cached_key(|d| {
            (
                d.name.to_ascii_lowercase(),
                self.file(d.file).path.to_string_lossy().to_ascii_lowercase(),
                d.span.start,
            )
        });
        out
    }

    /// every use of the macro `d` (`` `Name``, `` `{Name}``, `` `Name(..)``), in code and in other
    /// macros' bodies, where that use sees this definition: (file, span of `` `Name``)
    pub fn macro_uses(&self, d: &MacroDef) -> Vec<(FileId, Span)> {
        let lname = d.name.to_ascii_lowercase();
        let mut out = vec![];
        for i in 0..self.files.len() as u32 {
            let f = FileId(i);
            let text = &self.file(f).text;
            if !text.to_ascii_lowercase().contains(&lname) {
                continue;
            }
            let mut hits: Vec<(usize, usize)> = directives(text)
                .into_iter()
                .filter(|(_, n, _)| *n == lname)
                .map(|(s, _, e)| (s, e))
                .collect();
            // uses inside `define bodies (which directives() skips)
            for od in scan_defines(text, f) {
                let (body, off) = define_body_text(text, &od);
                for (s, n, e) in directives(&body) {
                    if n == lname {
                        hits.push((off as usize + s, off as usize + e));
                    }
                }
            }
            if hits.is_empty() {
                continue;
            }
            let seen = self.find_macro(f, &lname);
            if !seen.is_some_and(|x| x.file == d.file && x.name_span == d.name_span) {
                continue;
            }
            hits.sort();
            hits.dedup();
            out.extend(hits.into_iter().map(|(s, e)| (f, Span::new(s as u32, e as u32))));
        }
        out
    }

    /// every macro visible in `fid` (for completion)
    pub fn visible_macros(&self, fid: FileId) -> Vec<MacroDef> {
        let mut seen = HashSet::new();
        let mut out = vec![];
        for f in self.macro_scope(fid) {
            for d in scan_defines(&self.file(f).text, f) {
                if seen.insert(d.name.to_ascii_lowercase()) {
                    out.push(d);
                }
            }
        }
        out
    }

    /// `` `name`` uses in `fid` that no visible or workspace file defines
    pub fn unknown_macros(&self, fid: FileId) -> Vec<(Span, String)> {
        let text = self.file(fid).text.clone();
        let mut defined: HashSet<String> = self.defines.iter().cloned().collect();
        for f in self.macro_scope(fid) {
            for d in scan_defines(&self.file(f).text, f) {
                defined.insert(d.name.to_ascii_lowercase());
            }
        }
        let mut out = vec![];
        let mut missing: HashSet<String> = HashSet::new();
        for (s, name, e) in directives(&text) {
            if BUILTIN_MACROS.contains(&name.as_str()) || defined.contains(&name) {
                continue;
            }
            // inside a `define body (macro parameters) or an `if condition
            let ls = text[..s].rfind('\n').map(|p| p + 1).unwrap_or(0);
            let line = text[ls..s].to_ascii_lowercase();
            if line.contains("`define") || line.contains("`if") || line.contains("`{if") {
                continue;
            }
            if missing.contains(&name) || self.find_macro(fid, &name).is_none() {
                missing.insert(name.clone());
                out.push((Span::new(s as u32, e as u32), name));
            }
        }
        out
    }

    /// regions between `` `if``/`` `else``/`` `endif`` that a plain build does not compile, with
    /// the condition that is false
    pub fn inactive_ranges(&self, fid: FileId) -> Vec<(Span, String)> {
        let text = self.file(fid).text.clone();
        if !text.contains("`if") && !text.contains("`{if") {
            return vec![];
        }
        let mut defined: HashSet<String> = self.defines.iter().cloned().collect();
        let mut bodies: std::collections::HashMap<String, String> = Default::default();
        for f in self.macro_scope(fid) {
            for d in scan_defines(&self.file(f).text, f) {
                defined.insert(d.name.to_ascii_lowercase());
                bodies.insert(d.name.to_ascii_lowercase(), d.body.clone());
            }
        }
        let eval = |cond: &str| -> Option<bool> {
            let c = cond.trim();
            let lc = c.to_ascii_lowercase();
            let arg = |p: &str| -> Option<String> {
                let r = lc.strip_prefix(p)?.trim_start();
                let r = r.strip_prefix('(')?;
                let r = r.strip_suffix(')')?;
                Some(
                    r.trim()
                        .trim_matches('`')
                        .trim_matches(|x| x == '{' || x == '}')
                        .to_string(),
                )
            };
            if let Some(n) = arg("`isdefined") {
                return Some(defined.contains(&n));
            }
            if let Some(n) = arg("`notdefined") {
                return Some(!defined.contains(&n));
            }
            let n = lc
                .trim_start_matches('`')
                .trim_matches(|x| x == '{' || x == '}');
            if !n.is_empty() && n.bytes().all(is_id) && lc.starts_with('`') {
                return Some(match bodies.get(n) {
                    Some(b) => !b.trim().is_empty() && b.trim() != "0",
                    None => defined.contains(n),
                });
            }
            None
        };
        struct Frame {
            parent_active: bool,
            cond: Option<bool>,
            cond_text: String,
            open: Option<usize>,
        }
        let mut stack: Vec<Frame> = vec![];
        let mut out = vec![];
        let active = |st: &Vec<Frame>| {
            st.last()
                .map(|f| f.parent_active && f.open.is_none())
                .unwrap_or(true)
        };
        for (s, name, e) in directives(&text) {
            match name.as_str() {
                "if" => {
                    let pe = if text[e..].starts_with('(') {
                        balanced(&text, e)
                    } else {
                        e
                    };
                    let cond_text = text
                        [(e + 1).min(pe)..pe.saturating_sub(1).max((e + 1).min(pe))]
                        .to_string();
                    let cond = eval(&cond_text);
                    let parent_active = active(&stack);
                    let open = (parent_active && cond == Some(false)).then_some(pe);
                    stack.push(Frame {
                        parent_active,
                        cond,
                        cond_text,
                        open,
                    });
                }
                "else" => {
                    if let Some(f) = stack.last_mut() {
                        if let Some(st) = f.open.take() {
                            out.push((
                                Span::new(st as u32, s as u32),
                                format!("`if({}) is false", f.cond_text.trim()),
                            ));
                        } else if f.parent_active && f.cond == Some(true) {
                            f.open = Some(e);
                            f.cond_text = format!("!{}", f.cond_text.trim());
                        }
                    }
                }
                "endif" => {
                    if let Some(f) = stack.pop() {
                        if let Some(st) = f.open {
                            let why = match f.cond_text.strip_prefix('!') {
                                Some(c) => {
                                    format!("`if({}) is true, so the `else part is skipped", c)
                                }
                                None => format!("`if({}) is false", f.cond_text.trim()),
                            };
                            out.push((Span::new(st as u32, s as u32), why));
                        }
                    }
                }
                _ => {}
            }
        }
        // drop empty / whitespace-only regions
        out.retain(|(sp, _)| text[sp.start as usize..sp.end as usize].trim().len() > 0);
        out
    }
}

/// the body of a `` `define`` as it sits in `text`, with `\` line continuations blanked so
/// offsets match the file: (body text, offset of its start in `text`)
pub fn define_body_text(text: &str, d: &MacroDef) -> (String, u32) {
    let mut start = d.name_span.end as usize + d.params.as_ref().map(|p| p.len()).unwrap_or(0);
    let end = (d.span.end as usize).min(text.len());
    start = start.min(end);
    let body: String = text[start..end]
        .chars()
        .map(|c| if c == '\\' { ' ' } else { c })
        .collect();
    (body, start as u32)
}

/// split a macro use as written (`` `Name``, `` `{Name}``, `` `Name(a, b)``) into its name and
/// argument texts
pub fn split_use(text: &str) -> Option<(String, Vec<String>)> {
    let (name, args) = split_use_at(text)?;
    Some((
        name,
        args.into_iter()
            .map(|(s, e)| text[s..e].to_string())
            .collect(),
    ))
}

/// like [`split_use`], with each argument as a trimmed byte range of `text`
pub fn split_use_at(text: &str) -> Option<(String, Vec<(usize, usize)>)> {
    let t = text.strip_prefix('`')?;
    let mut at = 1;
    let t = match t.strip_prefix('{') {
        Some(r) => {
            at += 1;
            r
        }
        None => t,
    };
    let n = t.bytes().take_while(|&c| is_id(c)).count();
    if n == 0 {
        return None;
    }
    let name = t[..n].to_string();
    at += n;
    if text[at..].starts_with('}') {
        at += 1;
    }
    let mut args = vec![];
    let rest = &text[at..];
    if rest.starts_with('(') && rest.ends_with(')') && rest.len() >= 2 {
        let inner = &rest[1..rest.len() - 1];
        args = split_args_at(inner)
            .into_iter()
            .map(|(s, e)| (at + 1 + s, at + 1 + e))
            .collect();
    }
    Some((name, args))
}

fn split_args(s: &str) -> Vec<String> {
    split_args_at(s)
        .into_iter()
        .map(|(a, b)| s[a..b].to_string())
        .collect()
}

/// top-level comma split, respecting brackets and strings; trimmed byte ranges
fn split_args_at(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let (mut out, mut depth, mut start, mut i) = (vec![], 0i32, 0, 0);
    let trim = |a: usize, e: usize| {
        let sub = &s[a..e];
        let lead = sub.len() - sub.trim_start().len();
        (a + lead, a + lead + sub.trim().len())
    };
    while i < b.len() {
        match b[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b',' if depth == 0 => {
                out.push(trim(start, i));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if !s.trim().is_empty() {
        out.push(trim(start, s.len()));
    }
    out
}

impl MacroDef {
    /// the body with `` `Param`` / `` `{Param}`` replaced by the given argument texts
    pub fn expand(&self, args: &[String]) -> String {
        let Some(params) = &self.params else {
            return self.body.clone();
        };
        let names: Vec<String> = split_args(params.trim_start_matches('(').trim_end_matches(')'))
            .into_iter()
            .map(|p| p.to_ascii_lowercase())
            .collect();
        let b = self.body.as_bytes();
        let mut out = String::with_capacity(self.body.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'`' {
                let mut j = i + 1;
                let braced = j < b.len() && b[j] == b'{';
                if braced {
                    j += 1;
                }
                let ns = j;
                while j < b.len() && is_id(b[j]) {
                    j += 1;
                }
                let lname = self.body[ns..j].to_ascii_lowercase();
                if let Some(k) = names.iter().position(|p| *p == lname) {
                    if braced && j < b.len() && b[j] == b'}' {
                        j += 1;
                    }
                    out.push_str(args.get(k).map(|s| s.as_str()).unwrap_or(""));
                    i = j;
                    continue;
                }
            }
            let ch = self.body[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
}
