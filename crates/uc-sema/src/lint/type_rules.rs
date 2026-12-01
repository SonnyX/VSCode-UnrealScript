//! What an object reference can be: its static type, refined for locals by what is actually
//! stored in them (`Spawn(class'X')`, `new class'X'`, a cast `X(...)`, `foreach
//! AllActors(class'X', A)`) when every store agrees.
//!
//! - `impossible-cast`: `X(E)` where E can only be a class unrelated to X: always None
//! - `redundant-cast`: `X(E)` where E's declared type already is X or a subclass
//! - `impossible-isa`: `E.IsA('X')` that can never be true (unrelated classes)

use super::{each_expr, each_stmt, each_stmt_expr, Linter};
use crate::resolve::Sym;
use crate::workspace::Ty;
use std::collections::HashMap;
use uc_syntax::ast::*;

impl<'w> Linter<'w> {
    fn class_related(&self, a: &str, b: &str) -> bool {
        self.ws.is_subclass(a, b) || self.ws.is_subclass(b, a)
    }

    fn is_interface(&self, c: &str) -> bool {
        self.ws.class(c).map(|x| x.interface).unwrap_or(true)
    }

    /// class an expression is known to create or cast to
    fn made_class(&self, e: &Expr) -> Option<String> {
        match e {
            Expr::Call { callee, args, .. } => {
                if let Some(Sym::Class(f)) = self.sym(callee) {
                    return self.ws.class_of(*f).map(|c| c.lname.clone());
                }
                if matches!(&**callee, Expr::Ident(i) if i.is("spawn")) {
                    if let Some(Some(Expr::Lit(Lit::Class { class, .. }, _))) = args.first() {
                        return Some(class.lower());
                    }
                }
                None
            }
            Expr::New { class, .. } => match &**class {
                Expr::Lit(Lit::Class { class, .. }, _) => Some(class.lower()),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn type_rules(&mut self, fd: &FuncDecl) {
        let Some(b) = &fd.body else { return };
        // locals: the one class every store gives them (None: unknown or mixed)
        let mut known: HashMap<String, Option<String>> = HashMap::new();
        let locals: Vec<String> = fd.locals().iter().flat_map(|v| v.names.iter().map(|n| n.name.lower())).collect();
        let set = |known: &mut HashMap<String, Option<String>>, l: String, c: Option<String>| {
            let e = known.entry(l).or_insert_with(|| c.clone());
            if *e != c {
                *e = None;
            }
        };
        each_stmt_expr(&b.stmts, &mut |e| match e {
            Expr::Binary { op, lhs, rhs, .. } if op == "=" => {
                if let Expr::Ident(i) = &**lhs {
                    if locals.contains(&i.lower()) {
                        let c = if matches!(&**rhs, Expr::Lit(Lit::None, _)) { return } else { self.made_class(rhs) };
                        set(&mut known, i.lower(), c);
                    }
                }
            }
            Expr::Call { callee, args, .. } => {
                // passed where an out parameter may change it (casts and known in-parameters don't)
                if matches!(self.sym(callee), Some(Sym::Class(_))) {
                    return;
                }
                let params = self.sym(callee).and_then(|s| self.fsym(s)).map(|(f, _)| f.params.iter().map(|p| p.specs.iter().any(|x| x == "out")).collect::<Vec<_>>());
                for (k, a) in args.iter().enumerate() {
                    let Some(a) = a else { continue };
                    let out = params.as_ref().map(|p| p.get(k).copied().unwrap_or(false)).unwrap_or(true);
                    if !out {
                        continue;
                    }
                    if let Expr::Ident(i) = a {
                        if locals.contains(&i.lower()) {
                            set(&mut known, i.lower(), None);
                        }
                    }
                }
            }
            _ => {}
        });
        for s in &b.stmts {
            each_stmt(s, &mut |st| {
                if let Stmt::ForEach { iter: Expr::Call { args, .. }, .. } = st {
                    let class = match args.first() {
                        Some(Some(Expr::Lit(Lit::Class { class, .. }, _))) => Some(class.lower()),
                        _ => None,
                    };
                    for a in args.iter().skip(1).flatten() {
                        if let Expr::Ident(i) = a {
                            if locals.contains(&i.lower()) {
                                // the iterator variable: overrides the "passed as argument" reset
                                known.insert(i.lower(), class.clone());
                            }
                        }
                    }
                }
            });
        }
        let mut hits: Vec<(Span, &'static str, String)> = vec![];
        each_stmt_expr(&b.stmts, &mut |e| {
            let Expr::Call { callee, args, span } = e else { return };
            // casts
            if let (Some(Sym::Class(f)), 1) = (self.sym(callee), args.len()) {
                let Some(target) = self.ws.class_of(*f).map(|c| c.lname.clone()) else { return };
                let Some(Some(arg)) = args.first() else { return };
                let Some(Ty::Object(stat)) = self.ty(arg) else { return };
                if self.is_interface(&target) || self.is_interface(&stat) {
                    return;
                }
                let refined = match arg {
                    Expr::Ident(i) => known.get(&i.lower()).cloned().flatten(),
                    _ => None,
                };
                let shown = self.src(arg.span()).trim().to_string();
                if !self.class_related(&stat, &target) {
                    hits.push((*span, "impossible-cast", format!("{} is a {} and can never be a {}: this cast is always None", shown, stat, target)));
                } else if let Some(r) = refined.filter(|r| !self.is_interface(r) && !self.class_related(r, &target)) {
                    hits.push((*span, "impossible-cast", format!("{} only ever holds a {} here, which can never be a {}: this cast is always None", shown, r, target)));
                } else if self.ws.is_subclass(&stat, &target) {
                    hits.push((*span, "redundant-cast", format!("{} already is a {}", shown, target)));
                }
                return;
            }
            // IsA
            if let Expr::Member { obj, name, .. } = &**callee {
                if !name.is("isa") {
                    return;
                }
                let Some(Some(Expr::Lit(Lit::Name, sp))) = args.first() else { return };
                let target = self.src(*sp).trim().trim_matches('\'').to_ascii_lowercase();
                if self.ws.class(&target).is_none() || self.is_interface(&target) {
                    return;
                }
                let Some(Ty::Object(stat)) = self.ty(obj) else { return };
                if self.is_interface(&stat) {
                    return;
                }
                let refined = match &**obj {
                    Expr::Ident(i) => known.get(&i.lower()).cloned().flatten(),
                    _ => None,
                };
                let what = refined.filter(|r| !self.is_interface(r)).unwrap_or(stat);
                if !self.class_related(&what, &target) {
                    hits.push((*span, "impossible-isa", format!("{} is a {}, which is never a {}: IsA is always false", self.src(obj.span()).trim(), what, target)));
                }
            }
        });
        let _ = each_expr;
        for (s, c, m) in hits {
            self.push(s, c, m);
        }
    }
}
