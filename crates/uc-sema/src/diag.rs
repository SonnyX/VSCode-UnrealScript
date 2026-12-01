//! Semantic checks. Conservative: the shipping tree compiles, so every report here is either a
//! real problem in new code or a resolver gap (tracked with `uc-sema-check`).

use crate::index::FileId;
use crate::resolve::{Role, Sym};
use crate::workspace::Workspace;
use uc_syntax::ast::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

#[derive(Clone, Debug)]
pub struct Diag {
    pub span: Span,
    pub severity: Severity,
    pub msg: String,
    /// the code is harmless but unnecessary (rendered faded)
    pub unnecessary: bool,
    pub code: &'static str,
    /// a quick fix: title and text replacements in this file
    pub fix: Option<Fix>,
    /// `note: ...` / `help: ...` lines shown under the message (rustc style)
    pub notes: Vec<String>,
    /// secondary locations with a label ("overridden here", "first set here")
    pub related: Vec<(FileId, Span, String)>,
}

impl Diag {
    /// message with its notes, as one text
    pub fn full_message(&self) -> String {
        let mut m = self.msg.clone();
        for n in &self.notes {
            m.push('\n');
            m.push_str(n);
        }
        m
    }
}

#[derive(Clone, Debug)]
pub struct Fix {
    pub title: String,
    pub edits: Vec<(Span, String)>,
}

impl Diag {
    fn new(span: Span, severity: Severity, code: &'static str, msg: impl Into<String>) -> Self {
        let notes = match crate::explain::explain(code) {
            Some(e) => vec![format!("note: {}", e.why), format!("help: {}", e.help)],
            None => vec![],
        };
        Diag {
            fix: None,
            notes,
            related: vec![],
            span,
            severity,
            msg: msg.into(),
            unnecessary: false,
            code,
        }
    }
}

impl Workspace {
    /// Syntax errors only: instant, used while typing.
    pub fn syntax_diagnostics(&self, fid: FileId) -> Vec<Diag> {
        if self.is_excluded(fid) {
            return vec![];
        }
        self.file(fid)
            .errors
            .iter()
            .map(|e| {
                let span = if e.span.end > e.span.start {
                    e.span
                } else {
                    Span::new(e.span.start, e.span.start + 1)
                };
                Diag::new(
                    span,
                    if e.warning {
                        Severity::Warning
                    } else {
                        Severity::Error
                    },
                    "syntax",
                    e.msg.clone(),
                )
            })
            .collect()
    }

    /// Full diagnostics for one file.
    pub fn diagnostics(&self, fid: FileId) -> Vec<Diag> {
        if self.is_excluded(fid) {
            return vec![]; // X- folders are not compiled
        }
        let mut out = self.syntax_diagnostics(fid);
        let text = self.file(fid).text.clone();
        let file = self.parsed(fid);
        let mut default_keys = std::collections::HashSet::new();
        for it in &file.items {
            if let Item::Defaults(d) = it {
                collect_default_keys(&d.entries, &mut default_keys);
            }
        }
        let class = self
            .class_of(fid)
            .map(|c| c.lname.clone())
            .unwrap_or_default();
        let keep = self.wants_lint(fid);
        let mut occ = std::collections::HashMap::new();
        self.occurrences(fid, None, &mut |o| {
            if keep {
                occ.insert(o.span.start, o.clone());
            }
            if o.sym.is_some() || !matches!(o.role, Role::Ref | Role::Type) {
                return;
            }
            // already reported as a syntax error or warning (stray word)
            if file.errors.iter().any(|e| e.span.start <= o.span.start && o.span.end <= e.span.end.max(e.span.start + 1)) {
                return;
            }
            let name = &text[o.span.start as usize..o.span.end as usize];
            // `__Foo__Delegate=...` is how exported defaults store delegate values
            if name.starts_with("__") && name.to_ascii_lowercase().ends_with("__delegate") {
                return;
            }
            if default_keys.contains(&o.span.start) {
                let mut msg = format!(
                    "no property '{}' in this class or its parents; UCC silently ignores this line",
                    name
                );
                if let Some(s) = self.similar_var(&class, &name.to_ascii_lowercase()) {
                    msg.push_str(&format!(" (did you mean '{}'?)", s));
                }
                out.push(Diag::new(o.span, Severity::Warning, "unknown-default", msg));
                return;
            }
            out.push(self.unresolved_diag(&class, &text, o.span, o.role, name));
        });
        let Some(c) = self.class_of(fid) else {
            return out;
        };
        if c.lname.is_empty() {
            return out;
        }
        if let Some(p) = &c.parent {
            if self
                .class(p)
                .map(|pc| self.is_subclass(&pc.lname, &c.lname))
                .unwrap_or(false)
            {
                out.push(Diag::new(
                    c.name_span,
                    Severity::Error,
                    "cycle",
                    "class inherits from itself",
                ));
            }
        }
        // a copy in a package the build does not compile (a stale Src\Editor) is not a clash
        if self.class_file(&c.lname) != Some(fid) && self.rank_of(&self.file(fid).package) != usize::MAX {
            if let Some(other) = self.class_file(&c.lname) {
                out.push(Diag::new(
                    c.name_span,
                    Severity::Info,
                    "duplicate-class",
                    format!(
                        "this copy of {} is not compiled; the one in package {} is: {}",
                        c.name,
                        self.file(other).package,
                        self.file(other).path.display()
                    ),
                ));
            }
        }
        for (i, f) in c.funcs.iter().enumerate() {
            let Some((of, oi)) = self.overridden(fid, i) else {
                continue;
            };
            let base = &self.class_of(of).unwrap().funcs[oi];
            let owner = &self.class_of(of).unwrap().name;
            // UCC lets a subclass redefine a private function freely: it is a new function
            if base.has("private") {
                continue;
            }
            // UCC (FUNC_FuncOverrideMatch): these specifiers must be the same on an override;
            // `exec` and `event` are inherited, `simulated` is not, a final parent is
            // override-final. The C++ mask also has const, public, protected and final, but
            // the compiled stock tree overrides const natives without `const`
            // (Actor.GetTargetLocation) and adds `public` (GFxUDKFrontEnd_InfoDialog), so
            // UDK's compiler holds only these three
            if base.kind == f.kind || (base.kind != FuncKind::Delegate && f.kind != FuncKind::Delegate) {
                let mut diff = vec![];
                for sp in ["static", "latent", "iterator"] {
                    if base.has(sp) != f.has(sp) {
                        diff.push(if base.has(sp) { format!("{} lacks `{}`", "this override", sp) } else { format!("adds `{}`", sp) });
                    }
                }
                if !diff.is_empty() {
                    out.push(Diag::new(
                        f.name_span,
                        Severity::Error,
                        "override-specifiers",
                        format!("specifiers differ from {}.{} (UCC rejects this): {}", owner, base.name, diff.join(", ")),
                    ));
                }
            }
            if base.has("final") {
                out.push(Diag::new(
                    f.name_span,
                    Severity::Error,
                    "override-final",
                    format!("overrides final function {}.{}", owner, base.name),
                ));
            }
            if base.params.len() != f.params.len() && base.kind == f.kind {
                out.push(Diag::new(
                    f.name_span,
                    Severity::Error,
                    "override-params",
                    format!(
                        "{}.{} takes {} parameters, this override takes {}",
                        owner,
                        base.name,
                        base.params.len(),
                        f.params.len()
                    ),
                ));
            }
        }
        // overrides that only forward to Super
        for (fd, state) in all_funcs(&file) {
            if let Some(why) = self.redundant_override(fid, fd, state.as_deref()) {
                let mut d = Diag::new(fd.name.span, Severity::Hint, "redundant-override", why);
                d.unnecessary = true;
                out.push(d);
            }
        }
        out.extend(self.lint_with(fid, occ));
        self.macro_diagnostics(fid, &mut out);
        out
    }

    /// unknown `` `macros`` and code in `` `if`` branches a plain build skips (other reports there are dropped)
    fn macro_diagnostics(&self, fid: FileId, out: &mut Vec<Diag>) {
        for (sp, name) in self.unknown_macros(fid) {
            out.push(Diag::new(
                sp,
                Severity::Warning,
                "unknown-macro",
                format!("`{} is not defined in this file, its includes, the package's Globals.uci or Core's", name),
            ));
        }
        let inactive = self.inactive_ranges(fid);
        if inactive.is_empty() {
            return;
        }
        out.retain(|d| {
            !inactive
                .iter()
                .any(|(r, _)| r.start <= d.span.start && d.span.end <= r.end)
        });
        for (sp, why) in inactive {
            // build-configuration flags: the region compiles in some builds (shipping, -final_release), so it is not dead
            let lw = why.to_ascii_lowercase();
            let flag = ["final_release", "shippingpc", "shipping", "debug"]
                .iter()
                .find(|f| lw.contains(&format!("({})", f)) || lw.contains(&format!("`{})", f)));
            let mut d = match flag {
                Some(f) => Diag::new(
                    sp,
                    Severity::Hint,
                    "inactive-code",
                    format!(
                        "depends on build: {}, but builds that define {} compile it (not checked here)",
                        why,
                        lw.find(*f).map_or(*f, |i| &why[i..i + f.len()])
                    ),
                ),
                None => Diag::new(sp, Severity::Hint, "inactive-code", format!("not compiled: {}", why)),
            };
            d.unnecessary = flag.is_none();
            out.push(d);
        }
    }

    /// an unresolved name, explained by where it appears, with the closest real name as a fix
    fn unresolved_diag(&self, class: &str, text: &str, span: Span, role: Role, name: &str) -> Diag {
        let l = name.to_ascii_lowercase();
        let before = text[..span.start as usize].trim_end().to_ascii_lowercase();
        let head_start = before.rfind([';', '{', '}']).map(|p| p + 1).unwrap_or(0);
        let head = before[head_start..].trim_start().to_string();
        let chain = self.chain(class);
        let cls = self
            .class(class)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let funcs = |parents_only: bool| -> Vec<String> {
            let mut v = vec![];
            for (k, f) in chain.iter().enumerate() {
                if parents_only && k == 0 {
                    continue;
                }
                if let Some(c) = self.class_of(*f) {
                    v.extend(c.funcs.iter().map(|x| x.name.clone()));
                }
            }
            v
        };
        let (msg, cands, notes): (String, Vec<String>, Option<(String, String)>) = if role
            == Role::Type
        {
            let mut c: Vec<String> = self
                .class_names()
                .map(|(_, f)| {
                    self.class_of(*f)
                        .map(|x| x.name.clone())
                        .unwrap_or_default()
                })
                .collect();
            for f in &chain {
                if let Some(x) = self.class_of(*f) {
                    c.extend(x.structs.iter().map(|s| s.name.clone()));
                    c.extend(x.enums.iter().map(|s| s.name.clone()));
                }
            }
            (format!("unknown type '{}'", name), c, Some((
                "no class in the workspace, and no struct or enum in this class or its parents, has this name".into(),
                "check the spelling; for a struct or enum of another class, add that class to dependson(...) or qualify it (Class.Type)".into(),
            )))
        } else if before.ends_with("super.")
            || (before.ends_with(").")
                && before
                    .rfind("super(")
                    .map(|p| !before[p..].contains(';'))
                    .unwrap_or(false))
        {
            (format!("no parent class of {} has a function '{}'", cls, name), funcs(true), Some((
                "Super calls go to the parent classes only, and none of them declares this function".into(),
                "check the spelling, or drop the Super call if this function is new in this class".into(),
            )))
        } else if head.starts_with("ignores") {
            (format!("state ignores '{}', but no function with that name exists", name), funcs(false), Some((
                "an ignores entry only works for functions the class or its parents declare; a missing name does nothing".into(),
                "fix the spelling, or remove the entry".into(),
            )))
        } else if before.ends_with("extends")
            && (head.contains("state ") || head.starts_with("state"))
        {
            let mut s = vec![];
            for f in &chain {
                if let Some(c) = self.class_of(*f) {
                    s.extend(c.states.iter().map(|x| x.name.clone()));
                }
            }
            (
                format!("no state '{}' in {} or its parents", name, cls),
                s,
                Some((
                    "a state can only extend a state of the same class or one it inherits".into(),
                    "fix the spelling, or declare the parent state first".into(),
                )),
            )
        } else if let Some(st) = chain.iter().find_map(|f| {
            self.class_of(*f)?
                .funcs
                .iter()
                .find(|x| x.lname == l && x.state.is_some())
                .map(|x| {
                    self.class_of(*f)
                        .and_then(|c| {
                            c.states
                                .iter()
                                .find(|s| Some(&s.lname) == x.state.as_ref())
                                .map(|s| s.name.clone())
                        })
                        .unwrap_or_default()
                })
        }) {
            (format!("'{}' is only declared inside state {}; there is no global version to call here", name, st), vec![], Some((
                format!("a function declared only in a state does not exist outside it, so UCC rejects this reference"),
                format!("declare a global version (an empty one is enough) so every state can call it, or move this code into state {}", st),
            )))
        } else {
            let mut c = funcs(false);
            for f in &chain {
                if let Some(x) = self.class_of(*f) {
                    c.extend(x.vars.iter().map(|v| v.name.clone()));
                    c.extend(x.consts.iter().map(|v| v.name.clone()));
                }
            }
            (format!("unknown identifier '{}'", name), c, None)
        };
        // closest candidate
        let mut best: Option<(usize, String)> = None;
        for c in cands {
            let d = crate::lint::edit_distance(&c.to_ascii_lowercase(), &l);
            // one edit; two only for long type names (a second edit is usually a different word)
            let max = if role == Role::Type && l.len() >= 8 {
                2
            } else {
                1
            };
            if d > 0 && d <= max && best.as_ref().map(|b| d < b.0).unwrap_or(true) {
                best = Some((d, c));
            }
        }
        let mut msg = msg;
        if let Some((_, b)) = &best {
            msg.push_str(&format!(" (did you mean '{}'?)", b));
        }
        let mut d = Diag::new(span, Severity::Warning, "unresolved", msg);
        if let Some((why, help)) = notes {
            d.notes = vec![format!("note: {}", why), format!("help: {}", help)];
        }
        if let Some((_, b)) = best {
            d.fix = Some(Fix {
                title: format!("Change to '{}'", b),
                edits: vec![(span, b)],
            });
        }
        d
    }

    /// closest variable name in the class chain (for typo suggestions)
    pub fn similar_var(&self, class: &str, l: &str) -> Option<String> {
        let mut best: Option<(usize, String)> = None;
        for f in self.chain(class) {
            for v in &self.class_of(f)?.vars {
                let d = crate::lint::edit_distance(&v.lname, l);
                if d <= 2 && d < l.len() / 3 + 1 && best.as_ref().map(|b| d < b.0).unwrap_or(true) {
                    best = Some((d, v.name.clone()));
                }
            }
        }
        best.map(|b| b.1)
    }

    /// `Some(reason)` when the function only calls the same function on Super with the same
    /// arguments and adds no specifier, so deleting it changes nothing.
    pub fn redundant_override(
        &self,
        fid: FileId,
        fd: &FuncDecl,
        state: Option<&str>,
    ) -> Option<String> {
        let body = fd.body.as_ref()?;
        let c = self.class_of(fid)?;
        let st = state.map(|s| s.to_ascii_lowercase());
        let idx = c.func(st.as_deref(), &fd.name.lower())?;
        let (of, oi) = self.overridden(fid, idx)?;
        let base = &self.class_of(of)?.funcs[oi];
        let stmts: Vec<&Stmt> = body
            .stmts
            .iter()
            .filter(|s| !matches!(s, Stmt::Empty(_)))
            .collect();
        if stmts.len() != 1 {
            return None;
        }
        let call = match stmts[0] {
            Stmt::Expr(e) => e,
            Stmt::Return { value: Some(e), .. } => e,
            _ => return None,
        };
        let Expr::Call { callee, args, .. } = call else {
            return None;
        };
        let Expr::Member { obj, name, .. } = &**callee else {
            return None;
        };
        if !matches!(**obj, Expr::Super { class: None, .. }) || !name.is(&fd.name.name) {
            return None;
        }
        if args.len() != fd.params.len() {
            return None;
        }
        for (a, p) in args.iter().zip(&fd.params) {
            match a {
                Some(Expr::Ident(id)) if id.is(&p.name.name) => {}
                _ => return None,
            }
        }
        // the Super target must be the function this one overrides (not a state-parent jump)
        let target = self.super_func(&c.lname, st.as_deref(), None, &fd.name.lower())?;
        if target != (of, oi) {
            return None;
        }
        let ignore = ["function", "event", "final", "static"];
        for s in &fd.specs {
            let s = s.lower();
            if !ignore.contains(&s.as_str()) && !base.has(&s) {
                return None; // e.g. adds `simulated` or `reliable server`
            }
        }
        for (p, bp) in fd.params.iter().zip(&base.params) {
            let ps: Vec<String> = p.specs.iter().map(|s| s.lower()).collect();
            if ps != bp.specs {
                return None;
            }
        }
        Some(format!(
            "only calls {}.{} with the same arguments; it can be removed",
            self.class_of(of)?.name,
            base.name
        ))
    }

    /// every function that is the same virtual slot as `(f, i)`: the root it overrides and all overriders
    pub fn override_family(&self, f: FileId, i: usize) -> Vec<(FileId, usize)> {
        let (mut rf, mut ri) = (f, i);
        for _ in 0..64 {
            match self.overridden(rf, ri) {
                Some((a, b)) => {
                    rf = a;
                    ri = b;
                }
                None => break,
            }
        }
        let mut v = vec![(rf, ri)];
        v.extend(self.overriders(rf, ri));
        v
    }

    /// all occurrences of a symbol in the workspace: (file, span, is declaration)
    pub fn references(&self, s: &Sym) -> Vec<(FileId, Span, bool)> {
        let files = match s {
            Sym::Local { file, .. } => vec![*file],
            Sym::Builtin(_) => return vec![],
            _ => self.files_mentioning(&self.sym_name(s).to_ascii_lowercase()),
        };
        let mut out = vec![];
        for f in files {
            self.occurrences(f, None, &mut |o| {
                if o.sym.as_ref() == Some(s) {
                    out.push((f, o.span, o.role == Role::Decl));
                }
            });
        }
        out
    }
}

pub fn all_funcs(f: &File) -> Vec<(&FuncDecl, Option<String>)> {
    let mut v = vec![];
    for it in &f.items {
        match it {
            Item::Function(fd) => v.push((fd, None)),
            Item::State(s) => {
                for fd in &s.functions {
                    v.push((fd, Some(s.name.name.clone())));
                }
            }
            _ => {}
        }
    }
    v
}

fn collect_default_keys(entries: &[DefaultEntry], out: &mut std::collections::HashSet<u32>) {
    for e in entries {
        match e {
            DefaultEntry::Prop { key, .. } => {
                out.insert(key.span.start);
            }
            DefaultEntry::SubObject { entries, .. } => collect_default_keys(entries, out),
        }
    }
}
