//! Lint rules on top of the flow analyses ([`crate::flow`]): None on a path, checks that come
//! too late or can't fail, and values assigned but never read.

use super::{callee_name, Linter};
use crate::flow::cfg::Cfg;
use crate::flow::null::{Finding, Nullness, Origin};
use crate::flow::{live, Oracle};
use crate::resolve::Sym;
use crate::workspace::Ty;
use std::collections::HashSet;
use uc_syntax::ast::*;

/// natives that change no variable (math, strings, type tests, getters)
const PURE: &[&str] = &[
    "vsize", "vsize2d", "vsizesq", "vsizesq2d", "normal", "abs", "fabs", "fmin", "fmax", "fclamp", "min", "max", "clamp",
    "rand", "frand", "randrange", "len", "left", "right", "mid", "instr", "caps", "locs", "repl", "isa", "classischildof",
    "vect", "rot", "sqrt", "sin", "cos", "tan", "atan", "acos", "asin", "atan2", "exp", "loge", "square", "lerp", "flerp",
    "finterpto", "vinterpto", "rinterpto", "rsize", "rlerp", "normalize", "vrand", "vrandcone", "rotrand", "getangularfromdotdist",
    "getangulardistance", "getdotdistance", "pointdistancetoline", "pointdistancetoplane", "getaxes", "getunaxes",
    "mirrorvectorbynormal", "projectonto", "isinstate", "getstatename", "istimeractive", "gettimerrate", "gettimercount",
    "getremainingtimefortimer", "fpctimescale", "timeseconds", "getworldinfo", "getalocalplayercontroller", "string",
    "int", "float", "byte", "bool", "name", "vector", "rotator", "split", "splitstring", "array_find", "find", "getenum",
    "pathname", "tostring", "fround", "ffloor", "fceil", "round", "percent_floatfloat", "isvalid", "isalive", "islocalplayercontroller",
    "isplayerowned", "ishumancontrolled", "islocallycontrolled", "isspectating", "isdead", "isinpain", "getteamnum",
    "getmaxspeed", "eyeposition", "geteyeheight", "getcollisionradius", "getcollisionheight", "getboundingcylinder",
    "getpawnviewlocation", "getviewrotation", "getbaseaimrotation", "getweaponstartlocation", "getaimstartlocation",
    "getdestinationposition", "getheadshotscale", "fasttrace", "isoverlapping", "getpackagename", "getitemname",
    "getfuncname", "sametime", "getlocalstring", "chr", "asc", "fixedturn", "getpath", "getrighthandobject", "getlefthandobject",
];

struct FlowCx<'l, 'w> {
    l: &'l Linter<'w>,
    out_params: HashSet<String>,
    /// analysing ReplicatedEvent
    repl_event: bool,
    nonnull: Vec<String>,
}

impl Oracle for FlowCx<'_, '_> {
    fn is_object(&self, e: &Expr) -> bool {
        let t = match e {
            // a `local` declaration name: its occurrence carries the type
            Expr::Ident(i) => self.l.occ.get(&i.span.start).and_then(|o| o.ty.clone()),
            _ => self.l.ty(e),
        };
        matches!(t, Some(Ty::Object(_)) | Some(Ty::Class(_)))
    }
    fn is_local(&self, e: &Expr) -> bool {
        matches!(e, Expr::Ident(_)) && matches!(self.l.sym(e), Some(Sym::Local { .. }))
    }
    fn is_out_param(&self, e: &Expr) -> bool {
        matches!(e, Expr::Ident(i) if self.out_params.contains(&i.lower())) && self.is_local(e)
    }
    fn is_pure_call(&self, callee: &Expr) -> bool {
        let Some(n) = callee_name(callee) else { return false };
        let l = n.lower();
        if PURE.contains(&l.as_str()) {
            return true;
        }
        // a cast `Pawn(X)` changes nothing
        if matches!(self.l.sym(callee), Some(Sym::Class(_))) {
            return true;
        }
        // native getters and tests
        if let Some(s) = self.l.sym(callee) {
            if let Some((f, owner)) = self.l.fsym(s) {
                if f.has("native") {
                    // a native declared `const` is a C++ const method: it changes nothing on its
                    // object and fires no events (its out parameters are handled as assignments)
                    if f.has("const") {
                        return true;
                    }
                    // Object's static natives are math, string and lookup helpers (UnCorSc.cpp);
                    // only the config/JSON ones write to objects
                    if f.has("static") && owner == "object" && !matches!(l.as_str(), "staticsaveconfig" | "resetconfig" | "staticclearconfig" | "importjson" | "setutracing") {
                        return true;
                    }
                }
                return f.has("native") && (l.starts_with("get") || l.starts_with("is") || l.starts_with("has"))
                    && !f.params.iter().any(|p| p.specs.iter().any(|x| x == "out"));
            }
        }
        false
    }
    fn may_return_none(&self, callee: &Expr) -> bool {
        match self.l.sym(callee) {
            Some(Sym::Func(f, i)) => {
                let (f, i) = (*f, *i as usize);
                // only our own code: stock engine getters are documented to return None
                !self.l.ws.is_engine_file(f) && self.l.ws.summary(f, i).map(|s| s.may_return_none.is_some()).unwrap_or(false)
            }
            _ => false,
        }
    }
    fn notified_object(&self, cond: &Expr) -> Option<String> {
        if !self.repl_event {
            return None;
        }
        let Expr::Binary { op, lhs, rhs, .. } = cond else { return None };
        if op != "==" {
            return None;
        }
        let (Expr::Ident(v), Expr::Lit(Lit::Name, sp)) = (&**lhs, &**rhs) else { return None };
        if !v.is("varname") {
            return None;
        }
        let name = self.l.src(*sp).trim_matches('\'').to_ascii_lowercase();
        // an object reference replicated by this class or its parents
        for f in self.l.ws.chain(&self.l.class) {
            let c = self.l.ws.class_of(f)?;
            if let Some(i) = c.var(&name) {
                let obj = match &c.vars[i].ty {
                    TypeRef::Named { name: t, .. } => {
                        let t = t.lower();
                        !crate::workspace::BUILTIN_TYPES.contains(&t.as_str()) && self.l.ws.class(&t).is_some()
                    }
                    _ => false,
                };
                return (obj && !c.vars[i].dim && self.l.repl_vars.contains(&name)).then_some(name);
            }
        }
        None
    }
    fn text(&self, s: Span) -> String {
        self.l.src(s).to_string()
    }
    fn nonnull_params(&self) -> Vec<String> {
        self.nonnull.clone()
    }
    fn is_constant(&self, e: &Expr) -> bool {
        matches!(self.l.sym(e), Some(Sym::EnumValue(..)) | Some(Sym::Const(..)))
    }
    fn out_arg(&self, callee: &Expr, i: usize) -> bool {
        match self.l.sym(callee).and_then(|s| self.l.fsym(s)) {
            Some((f, _)) => f.params.get(i).map(|p| p.specs.iter().any(|x| x == "out")).unwrap_or(false),
            // unknown function: assume it may assign
            None => true,
        }
    }
}

impl<'w> Linter<'w> {
    /// parameters of `fd` that every call site in the workspace fills with a value that is
    /// never None: Self, `new`, the iterator variable of an enclosing foreach, or (super
    /// calls) the overriding function's own parameter
    fn caller_nonnull_params(&self, fd: &FuncDecl) -> Vec<String> {
        let fname = fd.name.lower();
        if matches!(fd.kind, FuncKind::Event | FuncKind::Delegate) || fd.has("exec") || fd.has("server") || fd.has("client") {
            return vec![];
        }
        let n = fd.params.len();
        let mut ok = vec![true; n];
        let mut sites = 0;
        for f in self.ws.files_mentioning(&fname) {
            let file = self.ws.parsed(f);
            for (g, _) in crate::diag::all_funcs(&file) {
                let Some(b) = &g.body else { continue };
                let mut iters: Vec<(Span, String)> = vec![];
                for st in &b.stmts {
                    super::each_stmt(st, &mut |x| {
                        if let Stmt::ForEach { iter: Expr::Call { args, .. }, body, .. } = x {
                            for a in args.iter().skip(1).flatten() {
                                if let Expr::Ident(i) = a {
                                    iters.push((body.span(), i.lower()));
                                }
                            }
                        }
                    });
                }
                let same = g.name.lower() == fname;
                let gparams: Vec<String> = g.params.iter().map(|p| p.name.lower()).collect();
                super::each_stmt_expr(&b.stmts, &mut |e| {
                    let Expr::Call { callee, args, span } = e else { return };
                    let name = match &**callee {
                        Expr::Ident(i) => i,
                        Expr::Member { name, .. } => name,
                        _ => return,
                    };
                    if name.lower() != fname {
                        return;
                    }
                    sites += 1;
                    for k in 0..n {
                        let good = match args.get(k) {
                            Some(Some(Expr::Self_(_))) | Some(Some(Expr::New { .. })) => true,
                            Some(Some(Expr::Ident(i))) => {
                                let l = i.lower();
                                iters.iter().any(|(sp, v)| *v == l && sp.start <= span.start && span.end <= sp.end)
                                    || same && gparams.get(k) == Some(&l)
                            }
                            _ => false,
                        };
                        ok[k] &= good;
                    }
                });
            }
        }
        if sites == 0 {
            return vec![];
        }
        fd.params.iter().zip(ok).filter(|(_, g)| *g).map(|(p, _)| p.name.lower()).collect()
    }

    fn line_of(&self, s: Span) -> usize {
        self.text[..s.start as usize].matches('\n').count() + 1
    }

    /// flow rules on one body (a function, or a state's code when `fd` is None)
    pub(super) fn flow(&mut self, stmts: &[Stmt], fd: Option<&FuncDecl>) {
        let text = self.text.clone();
        let body = stmts.first().map(|f| f.span().to(stmts.last().unwrap().span()));
        let Some(body) = body else { return };
        // the None rules need a None literal or an object local; liveness needs an assignment
        let btext = self.src(body).to_ascii_lowercase();
        let has_none = btext.contains("none");
        let has_obj_local = fd.map(|f| f.locals().iter().any(|v| !matches!(&v.ty, TypeRef::Named { name, .. } if matches!(name.lower().as_str(), "int" | "float" | "bool" | "byte" | "string" | "name" | "vector" | "rotator")))).unwrap_or(false);
        let run_null = has_none || has_obj_local || fd.map(|f| f.name.is("replicatedevent")).unwrap_or(false);
        let run_live = fd.map(|f| !f.locals().is_empty() || !f.params.is_empty()).unwrap_or(false) && btext.contains('=');
        if !run_null && !run_live {
            return;
        }
        let name_text = |s: Span| text.get(s.start as usize..s.end as usize).unwrap_or("").to_string();
        let cfg = Cfg::build(stmts, &name_text);
        let out_params: HashSet<String> = fd
            .map(|f| f.params.iter().filter(|p| p.specs.iter().any(|s| s.is("out"))).map(|p| p.name.lower()).collect())
            .unwrap_or_default();
        let (nulls, dead, seeded) = {
            let repl_event = fd.map(|f| f.name.is("replicatedevent")).unwrap_or(false);
            let mut cx = FlowCx { l: self, out_params, repl_event, nonnull: vec![] };
            let mut n = if run_null { Nullness::run(&cx, &cfg) } else { vec![] };
            // a parameter found None-able by its own check: when every caller passes a value
            // that can't be None (a foreach iterator, Self, new), the None case never happens
            if let Some(fd) = fd {
                let pnames: Vec<String> = fd.params.iter().map(|p| p.name.lower()).collect();
                let on_param = n.iter().any(|f| match f {
                    Finding::MaybeDeref { path, origin: Origin::Check, .. } | Finding::Deref { path, origin: Origin::Check, .. } => {
                        pnames.contains(&path.split('.').next().unwrap_or("").to_string())
                    }
                    _ => false,
                });
                if on_param {
                    cx.nonnull = self.caller_nonnull_params(fd);
                    if !cx.nonnull.is_empty() {
                        n = Nullness::run(&cx, &cfg);
                    }
                }
            }
            let d = if run_live { live::dead_stores(&cx, &cfg) } else { vec![] };
            let d: Vec<_> = d.into_iter().filter(|x| !cx.out_params.contains(&x.name)).collect();
            (n, d, cx.nonnull)
        };
        for f in nulls {
            match f {
                Finding::Deref { at, path, origin, from } => {
                    // a local that is never assigned anywhere is reported by unassigned-local
                    if origin == Origin::Decl && self.out.iter().any(|d| d.code == "unassigned-local" && self.src(d.span).eq_ignore_ascii_case(&path)) {
                        continue;
                    }
                    self.push(at, "none-deref", format!("`{}` is always None here, so this access fails (Accessed None)", path));
                    match origin {
                        Origin::Decl => self.note(format!("`{}` is a local that no path assigns before this line; locals start as None", path)),
                        Origin::Assign => self.related(self.fid, from, "set to None here"),
                        Origin::Check => self.related(self.fid, from, "this check found it None and the code went on"),
                        Origin::Return => self.related(self.fid, from, "assigned from a call that can return None"),
                        Origin::Replicated => self.related(self.fid, from, "notified here"),
                    }
                }
                Finding::MaybeDeref { at, path, origin, from } => {
                    let line = self.line_of(from);
                    if origin == Origin::Replicated {
                        // a reference set per map instance (editable) and never changed by code
                        // arrives with the level, not later
                        let editable_const = self.ws.find_var(&self.class, &path.to_ascii_lowercase()).and_then(|(vf, vi)| {
                            let c = self.ws.class_of(vf)?;
                            let v = &c.vars[vi];
                            let d = self.ws.file(vf).text[v.span.start as usize..v.span.end as usize].trim_start().to_ascii_lowercase();
                            Some((d.starts_with("var(") || d.starts_with("var (")) && self.ws.write_file_count(&v.lname) == 0)
                        });
                        if editable_const == Some(true) {
                            continue;
                        }
                        self.push(at, "repnotify-none", format!("`{}` can be None in its RepNotify: the actor it points to may not have reached this client yet", path));
                        self.related(self.fid, from, "notified here");
                        continue;
                    }
                    if origin == Origin::Return {
                        let callee = self.src(from).split('(').next().unwrap_or("").trim().to_string();
                        self.push(at, "unchecked-return", format!("`{}` can be None here: {} returns None on some paths (line {}) and nothing checks the result", path, callee, line));
                        self.related(self.fid, from, "assigned here");
                        continue;
                    }
                    let why = match origin {
                        Origin::Check => format!("the None case of the check on line {} reaches this line", line),
                        _ => format!("the None assigned on line {} reaches this line on some path", line),
                    };
                    self.push(at, "none-path", format!("`{}` can be None here: {}", path, why));
                    self.related(self.fid, from, if origin == Origin::Check { "checked here" } else { "set to None here" });
                }
                Finding::CheckAfterUse { check, path, used } => {
                    let line = self.line_of(used);
                    self.push(check, "check-after-use", format!("`{}` is checked for None after line {} already used it", path, line));
                    self.related(self.fid, used, "used here without a check");
                }
                // a defensive check of a parameter the callers happen to fill is fine
                Finding::Redundant { path, .. } if seeded.iter().any(|p| path.split('.').next() == Some(p.as_str())) => {}
                Finding::Redundant { check, path, is_none, from } => {
                    // `X == None || (X != None && ...)` spells the case out on purpose
                    let line = self.norm(self.line_span(check));
                    let p = path.to_ascii_lowercase();
                    if line.contains(&format!("{}==none||({}!=none", p, p)) || line.contains(&format!("{}!=none&&({}==none", p, p)) || line.contains(&format!("{}==none||{}!=none", p, p)) {
                        continue;
                    }
                    let msg = if is_none {
                        format!("`{}` is always None here, so this check has a fixed outcome", path)
                    } else {
                        format!("`{}` is never None here, so this check has a fixed outcome", path)
                    };
                    self.push(check, "redundant-none-check", msg);
                    if let Some(f) = from {
                        self.related(self.fid, f, "became None here");
                    }
                }
            }
        }
        // macro arguments (`log(X), `showvar(X)) are not parsed: a name on a macro line counts as read
        let macro_lines: Vec<String> = btext.lines().filter(|l| l.contains('`')).map(|l| l.to_string()).collect();
        let on_macro_line = |n: &str| {
            macro_lines.iter().any(|l| {
                l.match_indices(n).any(|(i, _)| {
                    let b = l.as_bytes();
                    let before = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
                    let j = i + n.len();
                    let after = j >= b.len() || !(b[j].is_ascii_alphanumeric() || b[j] == b'_');
                    before && after
                })
            })
        };
        for d in dead {
            if on_macro_line(&d.name) {
                continue;
            }
            // resets to a literal (`i = 0;`, `P = None;`) document intent; skip them
            let rhs = self.src(d.rhs).trim().to_ascii_lowercase();
            if rhs == "none" || rhs == "0" || rhs == "false" || rhs == "true" || rhs == "\"\"" || rhs == "''" || rhs.parse::<f64>().is_ok() {
                continue;
            }
            self.push(d.at, "dead-store", format!("the value assigned to `{}` is never read", d.name));
        }
    }
}

impl<'w> Linter<'w> {
    /// complexity rules from the function summaries: world iterations reached every frame
    /// through calls, and nested world iterations anywhere
    pub(super) fn complexity(&mut self, fd: &FuncDecl, hot: bool) {
        let Some(c) = self.ws.class_of(self.fid) else { return };
        let Some(i) = c.funcs.iter().position(|f| f.name_span == fd.name.span) else { return };
        let Some(sum) = self.ws.summary(self.fid, i) else { return };
        // start-up events run once per actor
        if sum.own_cost >= 2 && !super::structure_rules::is_init(&fd.name.name) {
            if let Some(at) = sum.own_at {
                self.push(
                    at,
                    "nested-iteration",
                    format!("{} inside another walk over the world's actors: O(n\u{b2}) work per call", sum.own_iter),
                );
            }
        }
        if !hot {
            return;
        }
        let cost = self.ws.cost(self.fid, i);
        // a direct AllActors in a per-frame function is hot-allactors; this is the reach through calls
        if cost.n == 0 || cost.chain.len() <= 2 && cost.n < 2 {
            return;
        }
        // states often repeat one per-frame function; report each callee path once per class
        let tail = cost.chain[1..].join(" \u{2192} ");
        if self.out.iter().any(|d| d.code == "hot-complexity" && d.notes.first().map(|n| n.ends_with(&tail)).unwrap_or(false)) {
            return;
        }
        let order = if cost.n >= 2 { "O(n\u{b2})" } else { "O(n)" };
        let iter = cost.chain.last().cloned().unwrap_or_default();
        let path = cost.chain.join(" \u{2192} ");
        self.push(
            fd.name.span,
            "hot-complexity",
            format!("{} runs every frame and reaches {} through {}: {} work per frame for each instance", fd.name.name, iter, path, order),
        );
        self.note(format!("call path: {}", path));
    }
}
