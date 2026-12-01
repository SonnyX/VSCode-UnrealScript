//! Taint tracking for client-controlled values: the parameters of `server` functions are chosen
//! by the client, so a modified client can send any value. The analysis follows them through
//! locals and into functions of the same class, and reports where they reach a sink without a
//! check on the way:
//!
//! - an index written to a dynamic array (a large index grows the array), `.Length =`, `Add`,
//!   `Insert` (memory)
//! - a loop bound (CPU)
//! - `Spawn` / `DynamicLoadObject` / `ConsoleCommand` / `GotoState` / `SetTimer` names (what runs)
//!
//! A value counts as checked once it appears in an `if` / `switch` condition, a `?:` condition,
//! or inside `Clamp` / `Min` / `Max` style calls. This is coarse on purpose: any check is taken
//! as a range check, so what remains is code that never looks at the value at all.

use super::{each_expr, each_stmt, each_stmt_expr, Linter};
use crate::workspace::Ty;
use std::collections::{HashMap, HashSet};
use uc_syntax::ast::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Number,
    Text,
    Class,
}

/// one place a tainted value reaches
pub struct Sink {
    pub at: Span,
    pub var: String,
    pub what: String,
}

const CLAMPS: &[&str] = &["clamp", "fclamp", "min", "max", "fmin", "fmax", "vsize", "normal", "abs", "round", "len", "string"];

fn idents(e: &Expr) -> Vec<String> {
    let mut v = vec![];
    each_expr(e, &mut |x| {
        if let Expr::Ident(i) = x {
            v.push(i.lower());
        }
    });
    v
}

/// identifiers that appear outside any clamping call
fn raw_idents(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Ident(i) => out.push(i.lower()),
        Expr::Call { callee, args, .. } => {
            if let Expr::Ident(n) = &**callee {
                if CLAMPS.contains(&n.lower().as_str()) {
                    return;
                }
            }
            if let Expr::Member { obj, .. } = &**callee {
                raw_idents(obj, out);
            }
            for a in args.iter().flatten() {
                raw_idents(a, out);
            }
        }
        Expr::Member { obj, .. } => raw_idents(obj, out),
        Expr::Index { obj, index, .. } => {
            raw_idents(obj, out);
            raw_idents(index, out);
        }
        Expr::Unary { expr, .. } | Expr::MetaCast { expr, .. } => raw_idents(expr, out),
        Expr::Binary { op, lhs, rhs, .. } => {
            // comparisons give a bool, not the value
            if matches!(op.as_str(), "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||" | "~=") {
                return;
            }
            raw_idents(lhs, out);
            raw_idents(rhs, out);
        }
        Expr::Ternary { a, b, .. } => {
            raw_idents(a, out);
            raw_idents(b, out);
        }
        _ => {}
    }
}

/// a member variable (not a local, not a parameter) of the root of `e`
fn root_member<'e>(e: &'e Expr, locals: &HashSet<String>) -> Option<&'e Ident> {
    match e {
        Expr::Ident(i) if !locals.contains(&i.lower()) => Some(i),
        Expr::Member { obj, name, .. } if matches!(&**obj, Expr::Self_(_)) => Some(name),
        _ => None,
    }
}

impl<'w> Linter<'w> {
    fn is_dyn_array(&self, lname: &str) -> bool {
        self.ws
            .find_var(&self.class, lname)
            .and_then(|(f, i)| self.ws.class_of(f).and_then(|c| c.vars.get(i)).map(|v| matches!(v.ty, TypeRef::Array { .. })))
            .unwrap_or(false)
    }

    fn param_kind(&self, p: &Param) -> Option<Kind> {
        if p.specs.iter().any(|s| s.is("out")) {
            return None;
        }
        match self.ws.resolve_type(&self.class, &p.ty) {
            Ty::Int | Ty::Float => Some(Kind::Number),
            Ty::Str | Ty::Name => Some(Kind::Text),
            Ty::Class(_) => Some(Kind::Class),
            _ => None,
        }
    }

    /// sinks reached in `fd` from the tainted names; follows calls on self `depth` more levels
    fn taint_sinks(&self, fd: &FuncDecl, mut taint: HashMap<String, Kind>, depth: u32) -> Vec<Sink> {
        let Some(b) = &fd.body else { return vec![] };
        let mut locals: HashSet<String> = fd.params.iter().map(|p| p.name.lower()).collect();
        for v in fd.locals() {
            for n in &v.names {
                locals.insert(n.name.lower());
            }
        }
        // checked values
        let mut checked: HashSet<String> = HashSet::new();
        for s in &b.stmts {
            each_stmt(s, &mut |st| match st {
                Stmt::If { cond, .. } | Stmt::Switch { expr: cond, .. } | Stmt::Assert { cond, .. } => checked.extend(idents(cond)),
                _ => {}
            });
        }
        each_stmt_expr(&b.stmts, &mut |e| match e {
            Expr::Ternary { cond, .. } => checked.extend(idents(cond)),
            Expr::Call { callee, args, .. } => {
                if let Expr::Ident(n) = &**callee {
                    if CLAMPS.contains(&n.lower().as_str()) {
                        for a in args.iter().flatten() {
                            checked.extend(idents(a));
                        }
                    }
                }
            }
            // `X = Min(X, 10)` style is covered above; a `while (X > 0)` is a loop, not a check
            _ => {}
        });
        taint.retain(|k, _| !checked.contains(k));
        if taint.is_empty() {
            return vec![];
        }
        // propagate through locals (two passes cover use-before-def order in loops)
        for _ in 0..2 {
            each_stmt_expr(&b.stmts, &mut |e| {
                if let Expr::Binary { op, lhs, rhs, .. } = e {
                    if op == "=" {
                        if let Expr::Ident(l) = &**lhs {
                            let ln = l.lower();
                            if locals.contains(&ln) && !taint.contains_key(&ln) && !checked.contains(&ln) {
                                let mut ids = vec![];
                                raw_idents(rhs, &mut ids);
                                if let Some(k) = ids.iter().find_map(|i| taint.get(i).copied()) {
                                    taint.insert(ln, k);
                                }
                            }
                        }
                    }
                }
            });
        }
        let tainted = |e: &Expr, want: &[Kind]| -> Option<String> {
            let mut ids = vec![];
            raw_idents(e, &mut ids);
            ids.into_iter().find(|i| taint.get(i).map(|k| want.contains(k)).unwrap_or(false))
        };
        let mut out: Vec<Sink> = vec![];
        // loop bounds
        for s in &b.stmts {
            each_stmt(s, &mut |st| {
                let cond = match st {
                    Stmt::For { cond: Some(c), .. } | Stmt::While { cond: c, .. } => c,
                    _ => return,
                };
                if let Expr::Binary { op, lhs, rhs, .. } = cond {
                    if matches!(op.as_str(), "<" | "<=" | ">" | ">=" | "!=") {
                        for side in [lhs, rhs] {
                            if let Some(v) = tainted(side, &[Kind::Number]) {
                                out.push(Sink { at: cond.span(), var: v, what: "loop bound".into() });
                                return;
                            }
                        }
                    }
                }
            });
        }
        each_stmt_expr(&b.stmts, &mut |e| match e {
            // A[i] = ..., A[i].X = ..., A.Length = n
            Expr::Binary { op, lhs, rhs, .. } if super::super::flow::is_assign_op(op) => {
                let mut l = &**lhs;
                loop {
                    match l {
                        Expr::Member { obj, name, .. } if name.is("length") => {
                            if root_member(obj, &locals).is_some() {
                                if let Some(v) = tainted(rhs, &[Kind::Number]) {
                                    out.push(Sink { at: e.span(), var: v, what: "array length".into() });
                                }
                            }
                            break;
                        }
                        Expr::Member { obj, .. } => l = obj,
                        Expr::Index { obj, index, .. } => {
                            // static arrays drop out-of-range writes; dynamic ones grow to fit
                            if root_member(obj, &locals).map(|m| self.is_dyn_array(&m.lower())).unwrap_or(false) {
                                if let Some(v) = tainted(index, &[Kind::Number]) {
                                    out.push(Sink { at: index.span(), var: v, what: "array index written".into() });
                                }
                            }
                            l = obj;
                        }
                        _ => break,
                    }
                }
            }
            Expr::Call { callee, args, span } => {
                let arg = |i: usize| args.get(i).and_then(|a| a.as_ref());
                let (name, on_self, member_obj) = match &**callee {
                    Expr::Ident(n) => (n.lower(), true, None),
                    Expr::Member { obj, name, .. } => (name.lower(), matches!(&**obj, Expr::Self_(_)), Some(&**obj)),
                    _ => return,
                };
                let mut sink = |i: usize, kinds: &[Kind], what: &str| {
                    if let Some(a) = arg(i) {
                        if let Some(v) = tainted(a, kinds) {
                            out.push(Sink { at: a.span(), var: v, what: what.into() });
                        }
                    }
                };
                match name.as_str() {
                    "spawn" => sink(0, &[Kind::Class, Kind::Text], "class to Spawn"),
                    "dynamicloadobject" | "findobject" => sink(0, &[Kind::Text], "object name to load"),
                    "consolecommand" => sink(0, &[Kind::Text], "console command"),
                    "gotostate" | "pushstate" => sink(0, &[Kind::Text], "state name"),
                    "settimer" => sink(2, &[Kind::Text], "timer function name"),
                    "add" | "insert" if member_obj.map(|o| root_member(o, &locals).is_some()).unwrap_or(false) => {
                        let i = if name == "add" { 0 } else { 1 };
                        sink(i, &[Kind::Number], "number of array elements added")
                    }
                    _ if on_self && depth > 0 => {
                        // a function of this class: its parameters take the taint
                        let Some((tf, ti)) = self.ws.find_func(&self.class, None, &name) else { return };
                        let fs = &self.ws.class_of(tf).map(|c| c.funcs[ti].name_span);
                        let file = self.ws.parsed(tf);
                        let Some(decl) = crate::diag::all_funcs(&file).into_iter().map(|x| x.0).find(|d| Some(d.name.span) == *fs) else { return };
                        if decl.has("native") || decl.name.lower() == fd.name.lower() {
                            return;
                        }
                        let mut sub = HashMap::new();
                        let mut via: HashMap<String, String> = HashMap::new();
                        for (i, p) in decl.params.iter().enumerate() {
                            let Some(a) = arg(i) else { continue };
                            let Some(k) = self.param_kind(p) else { continue };
                            if let Some(v) = tainted(a, &[k]) {
                                sub.insert(p.name.lower(), k);
                                via.insert(p.name.lower(), v);
                            }
                        }
                        if sub.is_empty() {
                            return;
                        }
                        for s in self.taint_sinks(decl, sub, depth - 1) {
                            let var = via.get(&s.var).cloned().unwrap_or(s.var);
                            let what = if s.what.contains(" in ") { s.what } else { format!("{} in {}", s.what, decl.name.name) };
                            out.push(Sink { at: *span, var, what });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        });
        out
    }

    /// `client-taint`: client-sent parameters of server functions reaching a sink unchecked
    pub(super) fn client_taint(&mut self, fd: &FuncDecl) {
        if !fd.has("server") || !(fd.has("reliable") || fd.has("unreliable")) || fd.body.is_none() {
            return;
        }
        // a permission test that returns early gates the whole function to trusted players
        if let Some(b) = &fd.body {
            let gated = b.stmts.iter().any(|st| {
                let Stmt::If { cond, then, .. } = st else { return false };
                let c = self.norm(cond.span());
                let mut ret = false;
                each_stmt(then, &mut |x| ret |= matches!(x, Stmt::Return { .. }));
                ret && ["admin", "canexecute", "permission", "cheat", "authority"].iter().any(|w| c.contains(w))
            });
            if gated {
                return;
            }
        }
        let mut taint = HashMap::new();
        let mut names: HashMap<String, String> = HashMap::new();
        for p in &fd.params {
            if let Some(k) = self.param_kind(p) {
                taint.insert(p.name.lower(), k);
                names.insert(p.name.lower(), p.name.name.clone());
            }
        }
        if taint.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        for s in self.taint_sinks(fd, taint, 3) {
            if !seen.insert((s.var.clone(), s.what.clone())) {
                continue;
            }
            let shown = names.get(&s.var).cloned().unwrap_or(s.var.clone());
            self.push(
                s.at,
                "client-taint",
                format!("{} comes from the client and reaches {} {} without a check", shown, if s.what.starts_with(['a', 'o']) { "an" } else { "a" }, s.what),
            );
            self.note(format!("{} is a parameter of the server function {}: a modified client can send any value", shown, fd.name.name));
        }
    }
}
