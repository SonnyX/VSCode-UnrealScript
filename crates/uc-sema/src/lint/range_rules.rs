//! Value ranges and call contracts:
//!
//! - `index-range`: a static array indexed with a constant, or by a loop counter whose range
//!   reaches past the end (`for (i = 0; i <= 4; i++) A[i]` with `A[4]`), and `i <= X.Length`
//!   loops that index `X[i]`
//! - `divide-by-zero`: `/ 0` and `% 0`
//! - `zero-divisor`: dividing by an array's `Length` or by a counter that starts at 0 and only
//!   counts up, with no test of it anywhere in the function
//! - `none-arg`: `None` passed for a parameter the called function uses as an object before
//!   testing it

use super::{each_expr, each_stmt, each_stmt_expr, Linter};
use crate::resolve::Sym;
use std::collections::HashSet;
use uc_syntax::ast::*;

impl<'w> Linter<'w> {
    /// integer value of a literal, a negated literal or a const
    fn int_value(&self, e: &Expr) -> Option<i64> {
        match e {
            Expr::Lit(Lit::Int, sp) => {
                let t = self.src(*sp).trim();
                if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                    i64::from_str_radix(h, 16).ok()
                } else {
                    t.parse().ok()
                }
            }
            Expr::Unary { op, expr, .. } if op == "-" => self.int_value(expr).map(|v| -v),
            Expr::Ident(_) => match self.sym(e) {
                Some(Sym::Const(f, i)) => {
                    let c = self.ws.class_of(*f)?;
                    c.consts.get(*i as usize)?.value.trim().parse().ok()
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// size of a static array member of this class (`var int A[4];`)
    fn static_size(&self, e: &Expr) -> Option<(String, i64)> {
        let name = match e {
            Expr::Ident(i) => i,
            Expr::Member { obj, name, .. } if matches!(&**obj, Expr::Self_(_)) => name,
            _ => return None,
        };
        if !matches!(self.sym(e), Some(Sym::Var(..))) {
            return None;
        }
        let (vf, vi) = self.ws.find_var(&self.class, &name.lower())?;
        let c = self.ws.class_of(vf)?;
        let v = c.vars.get(vi)?;
        if !v.dim {
            return None;
        }
        let text = &self.ws.file(vf).text[v.span.start as usize..v.span.end as usize];
        let low = text.to_ascii_lowercase();
        // the `[n]` right after this name (a declaration can list several)
        let at = low.match_indices(&v.lname).find(|(i, _)| low[i + v.lname.len()..].trim_start().starts_with('['))?.0;
        let rest = &text[at + v.lname.len()..];
        let open = rest.find('[')?;
        let close = rest.find(']')?;
        let dim = rest[open + 1..close].trim();
        let n = dim.parse::<i64>().ok().or_else(|| {
            let (cf, ci) = self.ws.find_const(&c.lname, &dim.to_ascii_lowercase())?;
            self.ws.class_of(cf)?.consts.get(ci)?.value.trim().parse().ok()
        })?;
        Some((v.name.clone(), n))
    }

    pub(super) fn range_rules(&mut self, fd: &FuncDecl) {
        let Some(b) = &fd.body else { return };
        let mut hits: Vec<(Span, &'static str, String)> = vec![];
        // ------------------------------------------------------------ constant indexes
        each_stmt_expr(&b.stmts, &mut |e| {
            if let Expr::Index { obj, index, .. } = e {
                if let (Some((name, n)), Some(k)) = (self.static_size(obj), self.int_value(index)) {
                    if k < 0 || k >= n {
                        // execArrayElement logs the error and clamps the index
                        let to = if k < 0 { 0 } else { n - 1 };
                        hits.push((index.span(), "index-range", format!("index {} is outside {}[{}] (0 to {}); the engine clamps it, so this uses {}[{}]", k, name, n, n - 1, name, to)));
                    }
                } else if let Some(k) = self.int_value(index) {
                    // execDynArrayElement: a negative index fails for reads and writes alike
                    if k < 0 && matches!(self.ty(obj), Some(crate::Ty::Array(_))) {
                        hits.push((index.span(), "index-out-of-range", format!("index {} is negative: reads give zero and writes are dropped (Accessed array out of bounds)", k)));
                    }
                }
            }
        });
        // ------------------------------------------------------------ loop counters
        for s in &b.stmts {
            each_stmt(s, &mut |st| {
                let Stmt::For { init: Some(init), cond: Some(cond), step: Some(step), body, .. } = st else { return };
                let Expr::Binary { op: iop, lhs: il, rhs: ir, .. } = init else { return };
                let Expr::Ident(var) = &**il else { return };
                if iop != "=" {
                    return;
                }
                let v = var.lower();
                let up = match step {
                    Expr::Unary { op, expr, .. } => op == "++" && matches!(&**expr, Expr::Ident(i) if i.lower() == v),
                    Expr::Binary { op, lhs, rhs, .. } => op == "+=" && matches!(&**lhs, Expr::Ident(i) if i.lower() == v) && self.int_value(rhs) == Some(1),
                    _ => false,
                };
                let Expr::Binary { op: cop, lhs: cl, rhs: cr, .. } = cond else { return };
                if !up || !matches!(&**cl, Expr::Ident(i) if i.lower() == v) || !matches!(cop.as_str(), "<" | "<=") {
                    return;
                }
                let Some(start) = self.int_value(ir) else { return };
                let incl = cop == "<=";
                // the counter must not be changed in the body
                let mut written = false;
                each_stmt(body, &mut |x| {
                    if let Stmt::Expr(e) = x {
                        each_expr(e, &mut |y| match y {
                            Expr::Binary { op, lhs, .. } if crate::flow::is_assign_op(op) && matches!(&**lhs, Expr::Ident(i) if i.lower() == v) => written = true,
                            Expr::Unary { op, expr, .. } if matches!(op.as_str(), "++" | "--") && matches!(&**expr, Expr::Ident(i) if i.lower() == v) => written = true,
                            _ => {}
                        });
                    }
                });
                if written {
                    return;
                }
                // bound: a number, `X.Length` or `ArrayCount(X)`
                let bound_num = self.int_value(cr);
                let bound_arr: Option<String> = match &**cr {
                    Expr::Member { obj, name, .. } if name.is("length") => crate::flow::path(obj),
                    Expr::Call { callee, args, .. } if matches!(&**callee, Expr::Ident(i) if i.is("arraycount")) => {
                        args.first().and_then(|a| a.as_ref()).and_then(crate::flow::path)
                    }
                    _ => None,
                };
                let mut seen: HashSet<String> = HashSet::new();
                // statements reached without an `if` that tests the counter
                fn unguarded<'a>(st: &'a Stmt, v: &str, out: &mut Vec<&'a Expr>) {
                    let mentions = |e: &Expr| {
                        let mut m = false;
                        each_expr(e, &mut |x| m |= matches!(x, Expr::Ident(i) if i.lower() == v));
                        m
                    };
                    match st {
                        Stmt::Block(b) => {
                            for s in &b.stmts {
                                // `if (i == X.Length) break;` guards everything after it
                                if let Stmt::If { cond, .. } = s {
                                    if mentions(cond) {
                                        return;
                                    }
                                }
                                unguarded(s, v, out);
                            }
                        }
                        Stmt::Expr(e) | Stmt::Return { value: Some(e), .. } => out.push(e),
                        Stmt::If { cond, then, els, .. } => {
                            if mentions(cond) {
                                return;
                            }
                            out.push(cond);
                            unguarded(then, v, out);
                            if let Some(e) = els {
                                unguarded(e, v, out);
                            }
                        }
                        Stmt::While { cond, body, .. } => {
                            if !mentions(cond) {
                                out.push(cond);
                                unguarded(body, v, out);
                            }
                        }
                        Stmt::For { body, .. } | Stmt::ForEach { body, .. } | Stmt::DoUntil { body, .. } => unguarded(body, v, out),
                        Stmt::Switch { expr, .. } if mentions(expr) => {}
                        Stmt::Switch { body, .. } => body.iter().for_each(|s| unguarded(s, v, out)),
                        _ => {}
                    }
                }
                let mut exprs = vec![];
                unguarded(body, &v, &mut exprs);
                for e in exprs {
                    each_expr(e, &mut |y| {
                        let Expr::Index { obj, index, .. } = y else { return };
                        if !matches!(&**index, Expr::Ident(i) if i.lower() == v) {
                            return;
                        }
                        let Some(arr) = crate::flow::path(obj) else { return };
                        if !seen.insert(arr.clone()) {
                            return;
                        }
                        if incl && bound_arr.as_deref() == Some(arr.as_str()) {
                            hits.push((cond.span(), "index-range", format!("`{}` runs one past the end: the last pass reads {}[{}]", self.src(cond.span()).trim(), self.src(obj.span()).trim(), self.src(cr.span()).trim())));
                        } else if let (Some(n), Some((name, size))) = (bound_num, self.static_size(obj)) {
                            let last = if incl { n } else { n - 1 };
                            if start >= 0 && last >= size {
                                hits.push((cond.span(), "index-range", format!("{} goes up to {} but {} has {} elements", var.name, last, name, size)));
                            }
                        }
                    });
                }
            });
        }
        // ------------------------------------------------------------ division
        let mut conds = String::new();
        for s in &b.stmts {
            each_stmt(s, &mut |st| {
                if let Stmt::If { cond, .. } | Stmt::While { cond, .. } | Stmt::For { cond: Some(cond), .. } | Stmt::DoUntil { cond: Some(cond), .. } | Stmt::Switch { expr: cond, .. } | Stmt::Assert { cond, .. } = st {
                    conds.push_str(&self.norm(cond.span()));
                    conds.push(' ');
                }
            });
        }
        each_stmt_expr(&b.stmts, &mut |e| match e {
            Expr::Ternary { cond, .. } => {
                conds.push_str(&self.norm(cond.span()));
                conds.push(' ');
            }
            Expr::Call { callee, args, .. } if matches!(&**callee, Expr::Ident(i) if matches!(i.lower().as_str(), "max" | "fmax" | "clamp" | "fclamp")) => {
                for a in args.iter().flatten() {
                    conds.push_str(&self.norm(a.span()));
                    conds.push(' ');
                }
            }
            _ => {}
        });
        let locals: HashSet<String> = fd.locals().iter().flat_map(|v| v.names.iter().map(|n| n.name.lower())).collect();
        let mut done: HashSet<String> = HashSet::new();
        each_stmt_expr(&b.stmts, &mut |e| {
            let Expr::Binary { op, rhs, span, .. } = e else { return };
            if !matches!(op.as_str(), "/" | "%" | "/=" | "%=") {
                return;
            }
            let r = &**rhs;
            if matches!(r, Expr::Lit(Lit::Int | Lit::Float, sp) if self.src(*sp).trim().trim_end_matches(['f', 'F']).parse::<f64>().map(|v| v == 0.0).unwrap_or(false)) {
                hits.push((*span, "divide-by-zero", "division by zero".into()));
                return;
            }
            if let Expr::Member { name, .. } = r {
                if name.is("length") {
                    let n = self.norm(r.span());
                    if !conds.contains(&n) && done.insert(n.clone()) {
                        hits.push((r.span(), "zero-divisor", format!("{} can be 0 (an empty array) and nothing here tests it", self.src(r.span()).trim())));
                    }
                }
                return;
            }
            if let Expr::Ident(i) = r {
                let l = i.lower();
                if !locals.contains(&l) || conds.contains(&l) || !done.insert(l.clone()) {
                    return;
                }
                // every write is `= 0` or a count up, and one count is inside a loop
                let (mut zero, mut other, mut counted) = (false, false, false);
                for s in &b.stmts {
                    let walk = |st: &Stmt, in_loop: bool, zero: &mut bool, other: &mut bool, counted: &mut bool| {
                        if let Stmt::Expr(x) = st {
                            each_expr(x, &mut |y| match y {
                                Expr::Binary { op, lhs, rhs, .. } if crate::flow::is_assign_op(op) && matches!(&**lhs, Expr::Ident(j) if j.lower() == l) => {
                                    if op == "=" && matches!(&**rhs, Expr::Lit(Lit::Int, sp) if self.src(*sp).trim() == "0") {
                                        *zero = true;
                                    } else if op == "+=" {
                                        *counted |= in_loop;
                                    } else {
                                        *other = true;
                                    }
                                }
                                Expr::Unary { op, expr, .. } if matches!(&**expr, Expr::Ident(j) if j.lower() == l) => {
                                    if op == "++" {
                                        *counted |= in_loop;
                                    } else {
                                        *other = true;
                                    }
                                }
                                Expr::Call { args, .. } if args.iter().flatten().any(|a| matches!(a, Expr::Ident(j) if j.lower() == l)) => *other = true,
                                _ => {}
                            });
                        }
                    };
                    fn rec(st: &Stmt, in_loop: bool, f: &mut dyn FnMut(&Stmt, bool)) {
                        f(st, in_loop);
                        match st {
                            Stmt::Block(b) => b.stmts.iter().for_each(|s| rec(s, in_loop, f)),
                            Stmt::If { then, els, .. } => {
                                rec(then, in_loop, f);
                                if let Some(e) = els {
                                    rec(e, in_loop, f);
                                }
                            }
                            Stmt::For { body, .. } | Stmt::ForEach { body, .. } | Stmt::While { body, .. } | Stmt::DoUntil { body, .. } => rec(body, true, f),
                            Stmt::Switch { body, .. } => body.iter().for_each(|s| rec(s, in_loop, f)),
                            _ => {}
                        }
                    }
                    rec(s, false, &mut |st, il| walk(st, il, &mut zero, &mut other, &mut counted));
                }
                if zero && counted && !other {
                    hits.push((r.span(), "zero-divisor", format!("{} starts at 0 and only counts up inside a loop; when the loop finds nothing this divides by 0", i.name)));
                }
            }
        });
        // ------------------------------------------------------------ None passed to a dereferencing parameter
        each_stmt_expr(&b.stmts, &mut |e| {
            let Expr::Call { callee, args, .. } = e else { return };
            let Some(Sym::Func(f, i)) = self.sym(callee) else { return };
            let (f, i) = (*f, *i as usize);
            if self.ws.is_engine_file(f) {
                return;
            }
            let Some(sum) = self.ws.summary(f, i) else { return };
            for (k, a) in args.iter().enumerate() {
                if let Some(Expr::Lit(Lit::None, sp)) = a {
                    if sum.derefs.get(k).copied().unwrap_or(false) {
                        let fs = &self.ws.class_of(f).unwrap().funcs[i];
                        let pname = fs.params.get(k).map(|p| p.name.clone()).unwrap_or_default();
                        hits.push((*sp, "none-arg", format!("{} uses {} as an object before testing it, so passing None fails with Accessed None", fs.name, pname)));
                    }
                }
            }
        });
        for (s, code, msg) in hits {
            self.push(s, code, msg);
        }
    }
}
