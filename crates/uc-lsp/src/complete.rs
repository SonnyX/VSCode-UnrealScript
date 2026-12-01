//! Context-aware completion: what to offer depends on where the cursor is, not only on the
//! names in scope.
//!
//! - inside a name or string literal: the function, state, label, class, RepNotify variable or
//!   exec command the call (or comparison, or `case`) expects, then the literal values the
//!   workspace already passes there (`SetScalarParameterValue('...')`, `GetObject("...")`)
//! - after `==` / `=` / `case` / in a call argument: the values of an enum, `True`/`False`, or
//!   the functions that fit a delegate
//! - in `defaultproperties`: the class's properties, then the values for one
//! - in `replication`: the class's own variables
//! - after `function` / `event` / `state` at class level: the parent's functions and states to
//!   override, with their signature; after `extends` / `ignores` in a state header; `var(`
//!   categories

use crate::conv::Lines;
use lsp_types::*;
use std::collections::HashSet;
use uc_sema::{FileId, Probe, Sym, Ty, Workspace};

/// what the context adds to the normal completion
pub enum Extra {
    /// the only sensible items here
    Replace(Vec<CompletionItem>),
    /// shown first, followed by the normal items
    Prepend(Vec<CompletionItem>),
}

const PLACEHOLDER: &str = "zzUcCompletionProbe";

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn item(label: &str, kind: CompletionItemKind, detail: Option<String>, sort: &str) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail,
        sort_text: Some(format!("{}{}", sort, label.to_ascii_lowercase())),
        ..Default::default()
    }
}

struct Cx<'a> {
    ws: &'a Workspace,
    f: FileId,
    t: &'a str,
    b: &'a [u8],
    line_start: usize,
    /// the statement around the cursor (within the line), which probes replace
    seg_start: usize,
    seg_end: usize,
}

impl Cx<'_> {
    /// the `{` and `}` of the current line, so replacing the line keeps blocks balanced
    fn braces(&self) -> String {
        self.t[self.seg_start..self.seg_end].chars().filter(|c| *c == '{' || *c == '}').collect()
    }

    /// class and state at the cursor line
    fn scope(&self) -> (String, Option<String>) {
        let class = self.ws.class_of(self.f).map(|c| c.lname.clone()).unwrap_or_default();
        let text2 = format!("{}{};{}{}", &self.t[..self.seg_start], PLACEHOLDER, self.braces(), &self.t[self.seg_end..]);
        match self.ws.probe(self.f, &text2, self.seg_start as u32) {
            Some(Probe::Scope { class, state, .. }) => (class, state),
            _ => (class, None),
        }
    }

    /// static type of `expr` written on the cursor line
    fn type_of(&self, expr: &str) -> Option<Ty> {
        let expr = expr.trim();
        if expr.is_empty() {
            return None;
        }
        let text2 = format!("{}{}.{};{}{}", &self.t[..self.seg_start], expr, PLACEHOLDER, self.braces(), &self.t[self.seg_end..]);
        let at = self.seg_start + expr.len() + 1;
        match self.ws.probe(self.f, &text2, at as u32) {
            Some(Probe::Member { recv: Some(t), .. }) => Some(t),
            _ => None,
        }
    }

    /// start of the expression that ends at `end` (identifiers, `.`, calls, indexes)
    fn expr_start(&self, end: usize) -> usize {
        let b = self.b;
        let mut i = end;
        while i > self.line_start && (b[i - 1] == b' ' || b[i - 1] == b'\t') {
            i -= 1;
        }
        loop {
            if i > 0 && (b[i - 1] == b')' || b[i - 1] == b']') {
                let (close, open) = if b[i - 1] == b')' { (b')', b'(') } else { (b']', b'[') };
                let mut d = 0;
                let mut j = i;
                while j > self.line_start {
                    j -= 1;
                    if b[j] == close {
                        d += 1;
                    } else if b[j] == open {
                        d -= 1;
                        if d == 0 {
                            break;
                        }
                    }
                }
                i = j;
            }
            while i > 0 && is_word(b[i - 1]) {
                i -= 1;
            }
            if i > 0 && b[i - 1] == b'.' {
                i -= 1;
                continue;
            }
            if i > 0 && b[i - 1] == b'\'' {
                // class'Foo'.static.X: keep the class literal
                if let Some(q) = self.t[..i - 1].rfind('\'') {
                    let mut k = q;
                    while k > 0 && is_word(b[k - 1]) {
                        k -= 1;
                    }
                    i = k;
                }
            }
            break;
        }
        i
    }

    /// the unclosed `(` before `pos` on this statement: (open paren, argument index)
    fn call_at(&self, pos: usize) -> Option<(usize, usize)> {
        let b = self.b;
        let (mut depth, mut commas, mut i) = (0i32, 0usize, pos);
        let mut quote: Option<u8> = None;
        while i > 0 {
            i -= 1;
            let c = b[i];
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
                continue;
            }
            match c {
                b'\'' | b'"' => quote = Some(c),
                b')' | b']' => depth += 1,
                b'(' | b'[' => {
                    if depth == 0 {
                        return if c == b'(' { Some((i, commas)) } else { None };
                    }
                    depth -= 1;
                }
                b',' if depth == 0 => commas += 1,
                b';' | b'{' | b'}' => return None,
                _ => {}
            }
        }
        None
    }

    /// callee before an open paren: (name start, name, receiver expression)
    fn callee(&self, open: usize) -> Option<(usize, String, Option<String>)> {
        let b = self.b;
        let mut e = open;
        while e > 0 && (b[e - 1] == b' ' || b[e - 1] == b'\t') {
            e -= 1;
        }
        let mut s = e;
        while s > 0 && is_word(b[s - 1]) {
            s -= 1;
        }
        if s == e {
            return None;
        }
        let recv = if s > 0 && b[s - 1] == b'.' {
            let rs = self.expr_start(s - 1);
            Some(self.t[rs..s - 1].to_string())
        } else {
            None
        };
        Some((s, self.t[s..e].to_string(), recv))
    }

    /// the function a call at `open` resolves to
    fn called(&self, open: usize, name_start: usize) -> Option<(FileId, usize)> {
        let text2 = format!("{}();{}{}", &self.t[..open], self.braces(), &self.t[self.seg_end..]);
        let o = self.ws.occurrence_in_text(self.f, &text2, name_start as u32)?;
        match o.sym {
            Some(Sym::Func(ff, fi)) => Some((ff, fi as usize)),
            _ => None,
        }
    }

    /// source text of argument `idx` of the call at `open` (None when not written yet)
    fn arg_text(&self, open: usize, idx: usize) -> Option<String> {
        let b = self.b;
        let (mut d, mut k, mut i, mut start) = (0i32, 0usize, open + 1, open + 1);
        let mut quote: Option<u8> = None;
        while i < b.len() {
            let c = b[i];
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match c {
                b'\'' | b'"' => quote = Some(c),
                b'(' | b'[' => d += 1,
                b')' | b']' if d > 0 => d -= 1,
                b')' | b',' | b';' if d == 0 => {
                    if k == idx {
                        let s = self.t[start..i].trim();
                        return (!s.is_empty()).then(|| s.to_string());
                    }
                    if c != b',' {
                        return None;
                    }
                    k += 1;
                    start = i + 1;
                }
                b'\n' if d == 0 && k > idx => return None,
                _ => {}
            }
            i += 1;
        }
        None
    }

    fn class_of_ty(t: &Ty) -> Option<String> {
        match t {
            Ty::Object(c) => Some(c.clone()),
            _ => None,
        }
    }
}

fn func_items(ws: &Workspace, class: &str, timers: bool, out: &mut Vec<CompletionItem>, seen: &mut HashSet<String>) {
    for (depth, cf) in ws.chain(class).into_iter().enumerate() {
        let Some(c) = ws.class_of(cf) else { continue };
        for fs in &c.funcs {
            if matches!(fs.kind, uc_syntax::ast::FuncKind::Operator | uc_syntax::ast::FuncKind::PreOperator | uc_syntax::ast::FuncKind::PostOperator | uc_syntax::ast::FuncKind::Delegate) {
                continue;
            }
            if !seen.insert(fs.lname.clone()) {
                continue;
            }
            // a timer calls its function without arguments
            let fits = !timers || fs.params.iter().all(|p| p.specs.iter().any(|s| s.eq_ignore_ascii_case("optional")));
            let sort = if fits { if depth == 0 { "0" } else { "1" } } else { "3" };
            let text = &ws.file(cf).text;
            let header = text[fs.header.start as usize..fs.header.end as usize].split_whitespace().collect::<Vec<_>>().join(" ");
            let mut it = item(&fs.name, CompletionItemKind::FUNCTION, Some(format!("{} ({})", header, c.name)), sort);
            if let Some(st) = &fs.state {
                it.detail = Some(format!("{} (state {} of {})", header, st, c.name));
            }
            out.push(it);
        }
    }
}

fn state_items(ws: &Workspace, class: &str, out: &mut Vec<CompletionItem>, seen: &mut HashSet<String>) {
    for (depth, cf) in ws.chain(class).into_iter().enumerate() {
        let Some(c) = ws.class_of(cf) else { continue };
        for s in &c.states {
            if seen.insert(s.lname.clone()) {
                out.push(item(&s.name, CompletionItemKind::ENUM_MEMBER, Some(format!("state of {}", c.name)), if depth == 0 { "0" } else { "1" }));
            }
        }
    }
    // states only a subclass declares (GotoState on a base class reference)
    for df in ws.descendants(class).into_iter().take(200) {
        let Some(c) = ws.class_of(df) else { continue };
        for s in &c.states {
            if seen.insert(s.lname.clone()) {
                out.push(item(&s.name, CompletionItemKind::ENUM_MEMBER, Some(format!("state of subclass {}", c.name)), "2"));
            }
        }
    }
}

fn label_items(ws: &Workspace, class: &str, state: &str, out: &mut Vec<CompletionItem>, seen: &mut HashSet<String>) {
    let mut cur = Some(state.to_ascii_lowercase());
    let mut guard = 0;
    while let Some(st) = cur.take() {
        guard += 1;
        if guard > 8 {
            break;
        }
        let Some((sf, si)) = ws.find_state(class, &st) else { break };
        let Some(c) = ws.class_of(sf) else { break };
        let s = &c.states[si];
        let text = &ws.file(sf).text[s.span.start as usize..s.span.end as usize];
        for l in &s.labels {
            if !seen.insert(l.clone()) {
                continue;
            }
            // the label as written
            let low = text.to_ascii_lowercase();
            let tb = low.as_bytes();
            let shown = low
                .match_indices(l.as_str())
                .find(|(i, _)| {
                    let e = i + l.len();
                    (*i == 0 || !is_word(tb[i - 1])) && low[e..].trim_start_matches([' ', '\t']).starts_with(':') && !low[e..].starts_with("::")
                })
                .map(|(i, _)| text[i..i + l.len()].to_string())
                .unwrap_or_else(|| l.clone());
            out.push(item(&shown, CompletionItemKind::REFERENCE, Some(format!("label in state {}", s.name)), "0"));
        }
        cur = s.parent.clone().map(|p| p.to_ascii_lowercase());
    }
}

fn class_items(ws: &Workspace, prefix: &str, out: &mut Vec<CompletionItem>, seen: &mut HashSet<String>) {
    let pl = prefix.to_ascii_lowercase();
    for (n, f) in ws.class_names() {
        if n.starts_with(&pl) && seen.insert(n.clone()) {
            let c = ws.class_of(*f).unwrap();
            out.push(item(&c.name, CompletionItemKind::CLASS, Some(ws.file(*f).package.clone()), if ws.is_engine_file(*f) { "2" } else { "1" }));
        }
        if out.len() > 3000 {
            break;
        }
    }
}

fn repnotify_items(ws: &Workspace, class: &str, out: &mut Vec<CompletionItem>, seen: &mut HashSet<String>) {
    for cf in ws.chain(class) {
        let Some(c) = ws.class_of(cf) else { continue };
        for v in &c.vars {
            if v.specs.iter().any(|s| s.eq_ignore_ascii_case("repnotify")) && seen.insert(v.lname.clone()) {
                out.push(item(&v.name, CompletionItemKind::FIELD, Some(format!("RepNotify variable of {}", c.name)), "0"));
            }
        }
    }
}

fn enum_items(ws: &Workspace, t: &Ty, out: &mut Vec<CompletionItem>) {
    match t {
        Ty::Enum(f, e) => {
            let en = ws.enum_sym(*f, *e);
            for (k, (n, _)) in en.values.iter().enumerate() {
                // declaration order
                let mut it = item(n, CompletionItemKind::ENUM_MEMBER, Some(en.name.clone()), &format!("!0{:04}", k));
                it.preselect = Some(out.is_empty());
                out.push(it);
            }
        }
        Ty::Bool => {
            for v in ["true", "false"] {
                out.push(item(v, CompletionItemKind::KEYWORD, Some("bool".into()), "!0"));
            }
        }
        _ => {}
    }
}

/// functions of `class` whose parameter count matches delegate `d` (looked up in the chain)
fn delegate_items(ws: &Workspace, class: &str, d: &str, out: &mut Vec<CompletionItem>) {
    let want = ws
        .find_func(class, None, &d.to_ascii_lowercase())
        .and_then(|(f, i)| ws.class_of(f).map(|c| c.funcs[i].params.len()));
    let mut seen = HashSet::new();
    for cf in ws.chain(class) {
        let Some(c) = ws.class_of(cf) else { continue };
        for fs in &c.funcs {
            if fs.kind == uc_syntax::ast::FuncKind::Delegate || fs.state.is_some() || !seen.insert(fs.lname.clone()) {
                continue;
            }
            if want.map(|n| n == fs.params.len()).unwrap_or(true) {
                out.push(item(&fs.name, CompletionItemKind::FUNCTION, Some(format!("fits delegate {}", d)), "!0"));
            }
        }
    }
}

/// literal values the workspace already writes at `key`
fn corpus_items(ws: &Workspace, key: &str, quote: char, out: &mut Vec<CompletionItem>, seen: &mut HashSet<String>) {
    for (rank, (lit, n)) in ws.literal_values(key).into_iter().take(300).enumerate() {
        if !lit.starts_with(quote) {
            continue;
        }
        let v = lit.trim_matches(quote);
        if v.is_empty() || !seen.insert(v.to_ascii_lowercase()) {
            continue;
        }
        out.push(item(v, CompletionItemKind::VALUE, Some(format!("used {} time{} in the workspace", n, if n == 1 { "" } else { "s" })), &format!("5{:04}", rank)));
    }
}

/// completion inside a `'name'` or `"string"` literal that starts at `q` (the quote)
fn in_literal(cx: &Cx, q: usize, off: usize, quote: char) -> Option<Vec<CompletionItem>> {
    let (t, b, ws) = (cx.t, cx.b, cx.ws);
    // class'Foo' is handled as a class reference elsewhere
    let mut k = q;
    while k > 0 && is_word(b[k - 1]) {
        k -= 1;
    }
    if k < q && quote == '\'' {
        return None;
    }
    let prefix = &t[q + 1..off];
    let mut out = vec![];
    let mut seen = HashSet::new();
    let (scope_class, scope_state) = cx.scope();
    // what is right before the literal
    let mut p = q;
    while p > cx.line_start && (b[p - 1] == b' ' || b[p - 1] == b'\t') {
        p -= 1;
    }
    let before = &t[cx.line_start..p];
    let bl = before.to_ascii_lowercase();
    if bl.ends_with("==") || bl.ends_with("!=") || (bl.ends_with('=') && !bl.ends_with("<=") && !bl.ends_with(">=")) {
        let op_len = if bl.ends_with("==") || bl.ends_with("!=") { 2 } else { 1 };
        let lhs_end = p - op_len;
        let ls = cx.expr_start(lhs_end);
        let lhs = t[ls..lhs_end].trim().to_ascii_lowercase();
        let var = lhs.rsplit(['.', ' ']).next().unwrap_or("").trim_end_matches("()").to_string();
        if var == "varname" {
            repnotify_items(ws, &scope_class, &mut out, &mut seen);
        }
        if lhs.ends_with("getstatename()") {
            let class = lhs.strip_suffix("getstatename()").and_then(|r| r.strip_suffix('.')).and_then(|r| cx.type_of(r)).and_then(|t| Cx::class_of_ty(&t)).unwrap_or(scope_class.clone());
            state_items(ws, &class, &mut out, &mut seen);
        }
        corpus_items(ws, &format!("={}", var), quote, &mut out, &mut seen);
        return Some(out);
    }
    if bl.trim_end().ends_with("case") {
        let upto = &t[..q];
        if let Some(sw) = upto.to_ascii_lowercase().rfind("switch") {
            let inner = &upto[sw + 6..];
            if let Some(o) = inner.find('(') {
                let mut d = 0;
                let mut end = None;
                for (i, c) in inner[o..].char_indices() {
                    match c {
                        '(' => d += 1,
                        ')' => {
                            d -= 1;
                            if d == 0 {
                                end = Some(o + i);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(e) = end {
                    let expr = inner[o + 1..e].trim().to_ascii_lowercase();
                    let var = expr.rsplit(['.', ' ', '(']).next().unwrap_or("").to_string();
                    if var == "varname" {
                        repnotify_items(ws, &scope_class, &mut out, &mut seen);
                    }
                    corpus_items(ws, &format!("={}", var), quote, &mut out, &mut seen);
                }
            }
        }
        return Some(out);
    }
    let (open, idx) = cx.call_at(q)?;
    let (name_start, callee, recv) = cx.callee(open)?;
    let cl = callee.to_ascii_lowercase();
    let decl = cx.called(open, name_start);
    let params: Vec<String> = decl
        .and_then(|(ff, fi)| ws.class_of(ff).map(|c| c.funcs[fi].params.iter().map(|p| p.name.to_ascii_lowercase()).collect()))
        .unwrap_or_default();
    let pn = params.get(idx).cloned().unwrap_or_default();
    // the object the call acts on: an `inObj`-style argument, else the receiver, else self
    let target = || -> String {
        if let Some(oi) = params.iter().position(|p| p == "inobj") {
            if let Some(a) = cx.arg_text(open, oi) {
                if a.eq_ignore_ascii_case("self") {
                    return scope_class.clone();
                }
                if let Some(c) = cx.type_of(&a).and_then(|t| Cx::class_of_ty(&t)) {
                    return c;
                }
            }
        }
        if let Some(r) = &recv {
            if let Some(c) = cx.type_of(r).and_then(|t| Cx::class_of_ty(&t)) {
                return c;
            }
        }
        scope_class.clone()
    };
    let timer = pn.contains("func") || (pn.is_empty() && matches!(cl.as_str(), "settimer" | "cleartimer" | "istimeractive" | "gettimercount" | "gettimerrate" | "getremainingtimefortimer" | "pausetimer" | "istimerpaused"));
    if quote == '\'' {
        if timer && (pn.contains("func") || (cl == "settimer" && idx == 2) || (cl != "settimer" && idx == 0)) {
            func_items(ws, &target(), cl.contains("timer"), &mut out, &mut seen);
        } else if pn.contains("label") || (cl == "gotostate" && idx == 1) || (cl == "goto" && idx == 0) {
            let st = if cl == "gotostate" {
                cx.arg_text(open, 0).map(|a| a.trim_matches('\'').to_string())
            } else {
                scope_state.clone()
            };
            if let Some(st) = st.filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none")) {
                label_items(ws, &target(), &st, &mut out, &mut seen);
            }
        } else if pn.contains("state") || (pn.is_empty() && matches!(cl.as_str(), "gotostate" | "pushstate" | "isinstate" | "changestate")) {
            state_items(ws, &target(), &mut out, &mut seen);
        } else if (pn.contains("class") && !pn.contains("var")) || cl == "isa" {
            class_items(ws, prefix, &mut out, &mut seen);
        } else if pn.contains("varname") || pn.contains("property") || pn.contains("propname") {
            let class = target();
            for cf in ws.chain(&class) {
                let Some(c) = ws.class_of(cf) else { continue };
                for v in &c.vars {
                    if seen.insert(v.lname.clone()) {
                        out.push(item(&v.name, CompletionItemKind::FIELD, Some(format!("variable of {}", c.name)), "1"));
                    }
                }
            }
        }
    } else if cl == "consolecommand" || pn.contains("command") {
        // exec functions are what a console command can run
        for i in 0..ws.files.len() as u32 {
            let Some(c) = ws.class_of(FileId(i)) else { continue };
            for fs in &c.funcs {
                if fs.specs.iter().any(|s| s.eq_ignore_ascii_case("exec")) && seen.insert(fs.lname.clone()) {
                    out.push(item(&fs.name, CompletionItemKind::FUNCTION, Some(format!("exec function of {}", c.name)), "1"));
                }
            }
        }
    } else if cl == "dynamicloadobject" && idx == 0 {
        let pl = prefix.to_ascii_lowercase();
        for (n, f) in ws.class_names() {
            let full = format!("{}.{}", ws.file(*f).package, ws.class_of(*f).unwrap().name);
            if (full.to_ascii_lowercase().starts_with(&pl) || n.starts_with(&pl)) && seen.insert(full.to_ascii_lowercase()) {
                out.push(item(&full, CompletionItemKind::CLASS, None, "1"));
            }
            if out.len() > 3000 {
                break;
            }
        }
    }
    corpus_items(ws, &format!("{}#{}", cl, idx), quote, &mut out, &mut seen);
    Some(out)
}

/// position of the opening quote when `off` is inside a literal on its line
fn literal_start(t: &str, line_start: usize, off: usize) -> Option<(usize, char)> {
    let b = t.as_bytes();
    let mut open: Option<(usize, u8)> = None;
    let mut i = line_start;
    while i < off {
        let c = b[i];
        match open {
            Some((_, q)) if c == q => open = None,
            Some((_, b'"')) if c == b'\\' => i += 1,
            Some(_) => {}
            None if c == b'/' && i + 1 < off && b[i + 1] == b'/' => return None,
            None if c == b'\'' || c == b'"' => open = Some((i, c)),
            None => {}
        }
        i += 1;
    }
    open.map(|(p, q)| (p, q as char))
}

/// the enclosing `defaultproperties` / `replication` block, if the cursor is in one
fn block_at(t: &str, off: usize) -> Option<&'static str> {
    let low = t[..off].to_ascii_lowercase();
    for (kw, name) in [("defaultproperties", "defaults"), ("structdefaultproperties", "defaults"), ("replication", "replication")] {
        let mut from = low.len();
        while let Some(p) = low[..from].rfind(kw) {
            from = p;
            let word_before = p > 0 && is_word(low.as_bytes()[p - 1]);
            let after = &low[p + kw.len()..];
            if word_before || after.chars().next().map(|c| c.is_ascii_alphanumeric() || c == '_').unwrap_or(false) {
                continue;
            }
            let rest = after.trim_start();
            if !rest.starts_with('{') {
                continue;
            }
            // inside when the block's braces are still open at the cursor
            let mut d = 0i32;
            for c in rest.bytes() {
                if c == b'{' {
                    d += 1;
                } else if c == b'}' {
                    d -= 1;
                    if d == 0 {
                        break;
                    }
                }
            }
            if d > 0 {
                return Some(name);
            }
            break;
        }
    }
    None
}

/// context items for the cursor at `off` in file `f`; None when the normal completion applies
pub fn context(ws: &Workspace, f: FileId, off: usize) -> Option<(Extra, Option<Range>)> {
    let text = ws.file(f).text.clone();
    let t: &str = &text;
    let b = t.as_bytes();
    let line_start = t[..off].rfind('\n').map(|x| x + 1).unwrap_or(0);
    let line_end = t[off..].find('\n').map(|x| off + x).unwrap_or(t.len());
    // statement bounds on this line: after the last `;` `{` `}` before the cursor (outside
    // literals) up to the next `;`
    let mut seg_start = line_start;
    {
        let mut q: Option<u8> = None;
        for i in line_start..off {
            let c = b[i];
            match q {
                Some(x) if c == x => q = None,
                Some(_) => {}
                None if c == b'\'' || c == b'"' => q = Some(c),
                None if c == b';' || c == b'{' || c == b'}' => seg_start = i + 1,
                None => {}
            }
        }
    }
    let seg_end = t[off..line_end].find(';').map(|x| off + x + 1).unwrap_or(line_end);
    let cx = Cx { ws, f, t, b, line_start, seg_start, seg_end };
    let lines = Lines::new(t);
    // ------------------------------------------------------------------ literals
    if let Some((q, quote)) = literal_start(t, line_start, off) {
        let items = in_literal(&cx, q, off, quote)?;
        // replace the whole literal text up to the closing quote
        let mut end = off;
        while end < line_end && b[end] != quote as u8 {
            end += 1;
        }
        let range = Range { start: lines.pos(q as u32 + 1), end: lines.pos(end as u32) };
        return Some((Extra::Replace(items), Some(range)));
    }
    let mut ws_ = off;
    while ws_ > line_start && is_word(b[ws_ - 1]) {
        ws_ -= 1;
    }
    let mut p = ws_;
    while p > line_start && (b[p - 1] == b' ' || b[p - 1] == b'\t') {
        p -= 1;
    }
    let before = &t[line_start..p];
    let bl = before.to_ascii_lowercase();
    let blt = bl.trim_start();
    let prefix = &t[ws_..off];
    // ------------------------------------------------------------------ blocks
    if let Some(block) = block_at(t, line_start) {
        let class = ws.class_of(f).map(|c| c.lname.clone()).unwrap_or_default();
        let mut out = vec![];
        let mut seen = HashSet::new();
        if block == "replication" {
            if let Some(c) = ws.class_of(f) {
                for v in &c.vars {
                    out.push(item(&v.name, CompletionItemKind::FIELD, Some("variable of this class".into()), "!0"));
                }
            }
            return Some((Extra::Prepend(out), None));
        }
        // defaults: `Name=` at the start of a line, the value after it
        if blt.is_empty() {
            for (depth, cf) in ws.chain(&class).into_iter().enumerate() {
                let Some(c) = ws.class_of(cf) else { continue };
                for v in &c.vars {
                    if !seen.insert(v.lname.clone()) {
                        continue;
                    }
                    let mut it = item(&v.name, CompletionItemKind::PROPERTY, Some(format!("{} ({})", ws.ty_name(&ws.resolve_type(&c.lname, &v.ty)), c.name)), if depth == 0 { "0" } else { "1" });
                    it.insert_text = Some(if v.dim || matches!(v.ty, uc_syntax::ast::TypeRef::Array { .. }) { format!("{}(", v.name) } else { format!("{}=", v.name) });
                    out.push(it);
                }
            }
            for k in ["Begin Object", "End Object"] {
                out.push(item(k, CompletionItemKind::KEYWORD, None, "3"));
            }
            return Some((Extra::Replace(out), None));
        }
        if let Some(eq) = before.rfind('=') {
            let name = before[..eq].trim();
            let name = name.split('(').next().unwrap_or(name).trim();
            if !name.is_empty() && name.bytes().all(is_word) {
                if name.eq_ignore_ascii_case("class") {
                    class_items(ws, prefix, &mut out, &mut seen);
                    return Some((Extra::Replace(out), None));
                }
                if let Some((vf, vi)) = ws.find_var(&class, &name.to_ascii_lowercase()) {
                    let vc = ws.class_of(vf).unwrap();
                    let ty = ws.resolve_type(&vc.lname, &vc.vars[vi].ty);
                    let ty = match ty {
                        Ty::Array(inner) => *inner,
                        x => x,
                    };
                    enum_items(ws, &ty, &mut out);
                    if ty == Ty::Name {
                        corpus_items(ws, &format!("={}", name.to_ascii_lowercase()), '\'', &mut out, &mut seen);
                    }
                }
                return Some((Extra::Prepend(out), None));
            }
        }
        return None;
    }
    // ------------------------------------------------------------------ declarations
    let words: Vec<&str> = blt.split_whitespace().collect();
    let decl_specs = ["simulated", "static", "final", "native", "private", "protected", "public", "reliable", "unreliable", "server", "client", "singular", "exec", "latent", "iterator", "coerce", "noexport", "const", "event", "function", "demorecording"];
    let at_class_level = |cx: &Cx| matches!(cx.ws.probe(cx.f, &format!("{}{};{}{}", &cx.t[..cx.seg_start], PLACEHOLDER, cx.braces(), &cx.t[cx.seg_end..]), cx.seg_start as u32), None | Some(Probe::Scope { in_code: false, .. }));
    if let Some(last) = words.last() {
        if (*last == "function" || *last == "event") && words.iter().all(|w| decl_specs.contains(w)) && at_class_level(&cx) {
            return Some((Extra::Replace(override_items(ws, f, &cx.scope().1)), None));
        }
        if *last == "state" && words.iter().all(|w| matches!(*w, "state" | "simulated" | "auto")) && at_class_level(&cx) {
            let class = ws.class_of(f)?;
            let own: HashSet<&str> = class.states.iter().map(|s| s.lname.as_str()).collect();
            let mut out = vec![];
            let mut seen: HashSet<String> = own.iter().map(|s| s.to_string()).collect();
            if let Some(parent) = &class.parent {
                state_items(ws, &parent.to_ascii_lowercase(), &mut out, &mut seen);
            }
            out.retain(|i| i.sort_text.as_deref().map(|s| !s.starts_with('2')).unwrap_or(true));
            return Some((Extra::Replace(out), None));
        }
        if words.first() == Some(&"state") || words.get(1) == Some(&"state") || words.get(2) == Some(&"state") {
            if *last == "extends" {
                let mut out = vec![];
                let mut seen = HashSet::new();
                state_items(ws, &ws.class_of(f)?.lname, &mut out, &mut seen);
                return Some((Extra::Replace(out), None));
            }
        }
        if *last == "ignores" || (blt.starts_with("ignores") && blt.ends_with(',')) {
            let mut out = vec![];
            let mut seen = HashSet::new();
            func_items(ws, &ws.class_of(f)?.lname, false, &mut out, &mut seen);
            return Some((Extra::Replace(out), None));
        }
    }
    if bl.ends_with("var(") || bl.ends_with("var (") {
        let class = ws.class_of(f)?.lname.clone();
        let mut out = vec![];
        let mut seen = HashSet::new();
        for cf in ws.chain(&class) {
            let Some(c) = ws.class_of(cf) else { continue };
            let text = &ws.file(cf).text;
            for v in &c.vars {
                let d = &text[v.span.start as usize..v.span.end as usize];
                let d = d.trim_start();
                if let Some(rest) = d.strip_prefix("var(").or_else(|| d.strip_prefix("var (")) {
                    let cat = rest.split(')').next().unwrap_or("").trim();
                    if !cat.is_empty() && seen.insert(cat.to_ascii_lowercase()) {
                        out.push(item(cat, CompletionItemKind::FOLDER, Some(format!("category in {}", c.name)), "0"));
                    }
                }
            }
        }
        return Some((Extra::Replace(out), None));
    }
    // ------------------------------------------------------------------ values
    let mut out = vec![];
    if bl.ends_with("==") || bl.ends_with("!=") || (bl.ends_with('=') && !bl.ends_with("<=") && !bl.ends_with(">=")) {
        let op_len = if bl.ends_with("==") || bl.ends_with("!=") { 2 } else { 1 };
        let lhs_end = p - op_len;
        let ls = cx.expr_start(lhs_end);
        let lhs = &t[ls..lhs_end];
        // a delegate is a function symbol, not a typed variable
        let lname = lhs.trim().rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let class = cx.scope().0;
        let is_delegate = ws
            .find_func(&class, None, &lname)
            .and_then(|(f, i)| ws.class_of(f).map(|c| c.funcs[i].kind == uc_syntax::ast::FuncKind::Delegate))
            .unwrap_or(false);
        if is_delegate {
            delegate_items(ws, &class, &lname, &mut out);
        } else {
            match cx.type_of(lhs) {
                Some(Ty::Delegate(d)) => delegate_items(ws, &class, &d, &mut out),
                Some(ty) => enum_items(ws, &ty, &mut out),
                None => {}
            }
        }
    } else if blt == "case" || bl.ends_with(" case") || bl.ends_with("\tcase") {
        let upto = &t[..p];
        if let Some(sw) = upto.to_ascii_lowercase().rfind("switch") {
            let inner = &upto[sw + 6..];
            if let (Some(o), Some(e)) = (inner.find('('), inner.find('{')) {
                let expr = inner[o + 1..e].trim().trim_end_matches(')').trim();
                if let Some(ty) = cx.type_of(&format!("({})", expr)).or_else(|| cx.type_of(expr)) {
                    enum_items(ws, &ty, &mut out);
                }
            }
        }
    } else if bl.ends_with('(') || bl.ends_with(',') {
        if let Some((open, idx)) = cx.call_at(ws_) {
            if let Some((ns, _, _)) = cx.callee(open) {
                if let Some((ff, fi)) = cx.called(open, ns) {
                    let c = ws.class_of(ff)?;
                    if let Some(p) = c.funcs[fi].params.get(idx) {
                        match ws.resolve_type(&c.lname, &p.ty) {
                            Ty::Delegate(d) => delegate_items(ws, &cx.scope().0, &d, &mut out),
                            ty => enum_items(ws, &ty, &mut out),
                        }
                    }
                }
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        Some((Extra::Prepend(out), None))
    }
}

/// parent functions the class can override, inserted with their signature and a Super call
fn override_items(ws: &Workspace, f: FileId, state: &Option<String>) -> Vec<CompletionItem> {
    let Some(c) = ws.class_of(f) else { return vec![] };
    let own: HashSet<String> = c.funcs.iter().filter(|x| &x.state == state).map(|x| x.lname.clone()).collect();
    let mut seen = own.clone();
    let mut out = vec![];
    let chain = ws.chain(&c.lname);
    for (depth, cf) in chain.into_iter().enumerate().skip(1) {
        let Some(pc) = ws.class_of(cf) else { continue };
        for fs in &pc.funcs {
            if fs.state.is_some() || !seen.insert(fs.lname.clone()) {
                continue;
            }
            if fs.specs.iter().any(|s| matches!(s.to_ascii_lowercase().as_str(), "final" | "private" | "static"))
                || !matches!(fs.kind, uc_syntax::ast::FuncKind::Function | uc_syntax::ast::FuncKind::Event)
            {
                continue;
            }
            let text = &ws.file(cf).text;
            let header: String = text[fs.header.start as usize..fs.header.end as usize].split_whitespace().collect::<Vec<_>>().join(" ");
            let hl = header.to_ascii_lowercase();
            // `<ret> Name(params)` after the function/event keyword
            let Some(np) = hl.find(&format!("{}(", fs.lname)).or_else(|| hl.find(&format!("{} (", fs.lname))) else { continue };
            let pre: Vec<&str> = header[..np].split_whitespace().collect();
            let ret = pre.last().filter(|w| !matches!(w.to_ascii_lowercase().as_str(), "function" | "event")).map(|w| format!("{} ", w)).unwrap_or_default();
            let params = header[np + fs.name.len()..].trim().to_string();
            let args: Vec<String> = fs.params.iter().map(|p| p.name.clone()).collect();
            let call = format!("super.{}({})", fs.name, args.join(", "));
            let body = if ret.is_empty() { format!("\t{};$0", call) } else { format!("\treturn {};$0", call) };
            let mut it = item(&fs.name, CompletionItemKind::METHOD, Some(format!("override {} ({})", header, pc.name)), if depth == 1 { "0" } else { "1" });
            it.insert_text = Some(format!("{}{}{}\n{{\n{}\n}}", ret, fs.name, params.replace('$', "\\$"), body.replace("$0", "\u{0}").replace('$', "\\$").replace('\u{0}', "$0")));
            it.insert_text_format = Some(InsertTextFormat::SNIPPET);
            it.filter_text = Some(fs.name.clone());
            out.push(it);
        }
    }
    out
}
