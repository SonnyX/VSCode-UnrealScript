//! Replication audit: replicated variables nothing reads or nothing changes, and simulated
//! startup code that reads replicated values before they have arrived on a client.

use super::Linter;
use crate::resolve::Sym;
use uc_syntax::ast::*;

impl<'w> Linter<'w> {
    pub(super) fn replication_audit(&mut self, file: &File) {
        let ws = self.ws;
        if ws.is_engine_file(self.fid) {
            return;
        }
        let Some(c) = ws.class_of(self.fid) else { return };
        if c.modifiers.iter().any(|m| m == "native" || m == "nativereplication") {
            return;
        }
        let mut hits = vec![];
        for name in &c.replicated {
            let Some(i) = c.var(name) else { continue };
            let v = &c.vars[i];
            let decl = self.src(v.span).trim_start().to_ascii_lowercase();
            // editable (set per map instance) and config (the server's ini may differ from the
            // client's) values are worth replicating even when code never changes them
            let editable = decl.starts_with("var(") || decl.starts_with("var (") || v.specs.iter().any(|s| s == "config" || s == "globalconfig");
            let notify = v.specs.iter().any(|s| s == "repnotify");
            if ws.read_file_count(&v.lname) == 0 && !notify {
                hits.push((v.name_span, "repl-unread", format!("{} is replicated, but no code reads it (it is only assigned)", v.name)));
            } else if ws.write_file_count(&v.lname) == 0
                && !editable
                // vehicle seat variables the engine writes by name (<TurretVarPrefix>FlashCount ...)
                && !["weaponrotation", "flashlocation", "flashcount", "firingmode"].iter().any(|x| v.lname.ends_with(x))
            {
                hits.push((
                    v.name_span,
                    "repl-constant",
                    format!("{} is replicated, but no code changes it: clients already have its default value", v.name),
                ));
            }
        }
        for (sp, code, msg) in hits {
            self.push(sp, code, msg);
        }
        // simulated PostBeginPlay / PreBeginPlay run on a client before the first replicated
        // values are applied (PostNetBeginPlay runs after)
        for it in &file.items {
            let Item::Function(fd) = it else { continue };
            let n = fd.name.lower();
            if !(n == "postbeginplay" || n == "prebeginplay") || !fd.has("simulated") {
                continue;
            }
            let Some(b) = &fd.body else { continue };
            const GUARDS: [&str; 7] = ["role", "netmode", "isserver", "isclient", "authority", "worldinfo.game", "remoterole"];
            let guarded = |e: &Expr| {
                let t = self.norm(e.span());
                GUARDS.iter().any(|g| t.contains(g))
            };
            let mut first: Option<(Span, String)> = None;
            let mut written: std::collections::HashSet<String> = Default::default();
            for st in &b.stmts {
                if first.is_some() {
                    break;
                }
                match st {
                    // a server/client test: what it guards is not the problem; an early return on
                    // one makes the rest one-sided
                    Stmt::If { cond, then, .. } if guarded(cond) => {
                        let mut ret = false;
                        super::each_stmt(then, &mut |x| ret |= matches!(x, Stmt::Return { .. }));
                        if ret {
                            break;
                        }
                        continue;
                    }
                    _ => {}
                }
                let mut exprs: Vec<&Expr> = vec![];
                super::each_stmt(st, &mut |x| match x {
                    Stmt::Expr(e) | Stmt::If { cond: e, .. } | Stmt::While { cond: e, .. } | Stmt::Return { value: Some(e), .. } | Stmt::Switch { expr: e, .. } => exprs.push(e),
                    Stmt::For { init, cond, step, .. } => exprs.extend([init, cond, step].into_iter().flatten()),
                    _ => {}
                });
                for e in exprs {
                    // the assigned variable is written, not read
                    let lhs_span = match e {
                        Expr::Binary { op, lhs, .. } if op == "=" => match &**lhs {
                            Expr::Ident(i) => {
                                written.insert(i.lower());
                                Some(i.span)
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                    super::each_expr(e, &mut |x| {
                        if first.is_some() {
                            return;
                        }
                        if let Expr::Ident(i) = x {
                            if Some(i.span) == lhs_span || written.contains(&i.lower()) {
                                return;
                            }
                            if let Some(Sym::Var(f, vi)) = self.sym(x) {
                                let Some(vc) = ws.class_of(*f) else { return };
                                let v = &vc.vars[*vi as usize];
                                if self.repl_vars.contains(&v.lname) && !ws.is_engine_file(*f) {
                                    first = Some((i.span, i.name.clone()));
                                }
                            }
                        }
                    });
                }
            }
            if let Some((sp, name)) = first {
                self.push(
                    sp,
                    "early-replicated-read",
                    format!("{} reads replicated {}; on clients it still holds its default here", fd.name.name, name),
                );
            }
        }
    }
}
