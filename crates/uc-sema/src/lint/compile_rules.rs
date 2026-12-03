//! Checks UCC itself makes, so a mistake shows while typing instead of at the next full
//! build: an object stored where its class does not fit without a cast (in `=`, as an
//! argument, as a return value), and a value returned from a function that returns nothing.
//!
//! The stock tree compiles, so every hit on a compiled package would be a false positive:
//! the rules stay silent whenever a type is not fully known.

use super::{each_stmt, Linter};
use crate::resolve::Sym;
use crate::workspace::Ty;
use uc_syntax::ast::*;

impl<'w> Linter<'w> {
    fn interface_or_unknown(&self, c: &str) -> bool {
        self.ws.class(c).map(|x| x.interface).unwrap_or(true)
    }

    /// static type of a value, with `coerce` return types (`Spawn(class'X')` is an X)
    fn value_ty(&self, e: &Expr) -> Option<Ty> {
        if let Expr::Call { callee, args, .. } = e {
            if let Some(s) = self.sym(callee) {
                if let Some((f, owner)) = self.fsym(s) {
                    if f.has("coerce") {
                        // the class argument decides the result: a `coerce` parameter, or
                        // (`coerce` on the function) its first class<> parameter
                        let is_class = |p: &crate::index::ParamSym| matches!(&p.ty, TypeRef::Class { .. }) || matches!(&p.ty, TypeRef::Named { name, .. } if name.is("class"));
                        let pick = f.params.iter().position(|p| is_class(p) && p.specs.iter().any(|x| x == "coerce")).or_else(|| f.params.iter().position(is_class));
                        for (k, _) in f.params.iter().enumerate() {
                            if Some(k) != pick {
                                continue;
                            }
                            return match args.get(k) {
                                Some(Some(a)) => match self.ty(a) {
                                    Some(Ty::Class(Some(c))) => Some(Ty::Object(c)),
                                    _ => None,
                                },
                                _ => None,
                            };
                        }
                        let _ = owner;
                        return None;
                    }
                }
            }
        }
        match e {
            // operators are overloaded (vector * float is a vector): only plain values here
            Expr::Ident(_) | Expr::Member { .. } | Expr::Call { .. } | Expr::Lit(..) | Expr::Index { .. } | Expr::Self_(_) | Expr::New { .. } => self.ty(e),
            // typed through the declared operator overloads
            Expr::Binary { op, .. } if !matches!(op.as_str(), "=" | "+=" | "-=" | "*=" | "/=" | "$=" | "@=") => self.ty(e),
            _ => None,
        }
    }

    /// `None` when `src` fits `dst`; otherwise why not
    fn misfit(&self, dst: &Ty, src: &Ty) -> Option<String> {
        match (dst, src) {
            (Ty::Object(t), Ty::Object(r)) => {
                if t == r || t == "object" || self.interface_or_unknown(t) || self.interface_or_unknown(r) || self.ws.is_subclass(r, t) {
                    return None;
                }
                let how = if self.ws.is_subclass(t, r) { "a parent class: it needs a cast" } else { "an unrelated class" };
                Some(format!("a {} is not a {} ({})", self.disp(r), self.disp(t), how))
            }
            (Ty::Class(Some(t)), Ty::Class(Some(r))) => {
                if t == r || t == "object" || self.interface_or_unknown(t) || self.interface_or_unknown(r) || self.ws.is_subclass(r, t) {
                    return None;
                }
                Some(format!("class<{}> is not a class<{}>", self.disp(r), self.disp(t)))
            }
            (Ty::Struct(a, i), Ty::Struct(b2, j)) if (a, i) != (b2, j) => {
                let (x, y) = (self.ws.struct_sym(*a, *i), self.ws.struct_sym(*b2, *j));
                // structs related by `extends` convert either way (a Vector stores into a
                // Plane); names can also collide across packages
                let parents = |name: &str, first_parent: Option<String>| {
                    let mut v = vec![name.to_string()];
                    let mut next = first_parent;
                    while let Some(p) = next.take() {
                        let pl = p.to_ascii_lowercase();
                        v.push(pl.clone());
                        if v.len() < 8 {
                            next = self.ws.find_struct(&self.class, &pl).and_then(|(f, k)| self.ws.struct_sym(f, k).parent.clone());
                        }
                    }
                    v
                };
                let (px, py) = (parents(&x.lname, x.parent.clone()), parents(&y.lname, y.parent.clone()));
                (!px.contains(&y.lname) && !py.contains(&x.lname)).then(|| format!("a {} struct is not a {}", y.name, x.name))
            }
            (d, r) => {
                let num = |t: &Ty| matches!(t, Ty::Byte | Ty::Int | Ty::Float | Ty::Bool | Ty::Enum(..));
                let refy = |t: &Ty| matches!(t, Ty::Object(_) | Ty::Class(_));
                let st = |t: &Ty| matches!(t, Ty::Struct(..));
                let bad = (num(d) && (refy(r) || st(r))) || ((refy(d) || st(d)) && (num(r) || st(r) && refy(d) || refy(r) && st(d)))
                    || (matches!(d, Ty::Name) && (refy(r) || st(r)))
                    || ((refy(d) || st(d)) && matches!(r, Ty::Name | Ty::Str));
                bad.then(|| format!("a {} can't be stored as a {}", self.ws.ty_name(r), self.ws.ty_name(d)))
            }
        }
    }

    /// UCC's ConversionCost: an enum parameter or variable takes only a value of the same
    /// enum (or an enum literal); a plain byte/int or another enum is an "illegal enum cast"
    fn enum_misfit(&self, dst: &Ty, src: &Ty, src_e: &Expr) -> Option<String> {
        let Ty::Enum(df, di) = dst else { return None };
        if matches!(src_e, Expr::Lit(..)) {
            return None;
        }
        // a bare enum tag is looked up in the expected enum first (GetToken's type hint), so
        // a tag of the wanted enum when a value of that enum is expected, even if another enum
        // has a tag of the same name
        if matches!(self.sym(src_e), Some(Sym::EnumValue(..))) {
            return None;
        }
        let dn = self.ws.enum_sym(*df, *di).name.clone();
        match src {
            Ty::Enum(sf, si) if (sf, si) != (df, di) => {
                let sn = self.ws.enum_sym(*sf, *si).name.clone();
                // two declarations of one enum (a copy in another package) are not told apart
                (!sn.eq_ignore_ascii_case(&dn)).then(|| format!("a {} value is not a {}: convert it with {}(...)", sn, dn, dn))
            }
            Ty::Byte | Ty::Int => Some(format!("a {} is not a {}: convert it with {}(...)", self.ws.ty_name(src), dn, dn)),
            _ => None,
        }
    }

    /// UCC's MatchesType for an `out` parameter: the variable's type must be the parameter's
    /// exactly (no byte for int, no subclass for a class); only structs may be derived
    fn out_misfit(&self, pt: &Ty, at: &Ty) -> Option<String> {
        if pt == at || matches!(pt, Ty::Unknown | Ty::Struct(..)) || matches!(at, Ty::Unknown | Ty::Struct(..) | Ty::None) {
            return None;
        }
        let interfacey = |t: &Ty| match t {
            Ty::Object(c) | Ty::Class(Some(c)) => self.interface_or_unknown(c),
            _ => false,
        };
        if interfacey(pt) || interfacey(at) {
            return None;
        }
        // enums: two copies of one declaration
        if let (Ty::Enum(a, i), Ty::Enum(b, j)) = (pt, at) {
            if self.ws.enum_sym(*a, *i).name.eq_ignore_ascii_case(&self.ws.enum_sym(*b, *j).name) {
                return None;
            }
        }
        // arrays: element types decide the same way
        if let (Ty::Array(x), Ty::Array(y)) = (pt, at) {
            return self.out_misfit(x, y);
        }
        Some(format!("an out parameter takes exactly a {}, this is a {}", self.ws.ty_name(pt), self.ws.ty_name(at)))
    }

    /// the expression does something UCC counts as an effect: a call, `new`, or an operator
    /// with an out parameter (`++`, `+=`, ...)
    fn has_effect(&self, e: &Expr) -> bool {
        let mut hit = false;
        super::each_expr(e, &mut |x| match x {
            Expr::Call { callee, .. } => {
                if !matches!(self.sym(callee), Some(Sym::Class(_))) {
                    hit = true;
                }
            }
            Expr::New { .. } | Expr::Macro(_) | Expr::Error(_) => hit = true,
            Expr::Unary { op, .. } if op == "++" || op == "--" => hit = true,
            Expr::Binary { op, .. } if super::is_assign_op(op) => hit = true,
            _ => {}
        });
        hit
    }

    fn disp(&self, l: &str) -> String {
        self.ws.class(l).map(|c| c.name.clone()).unwrap_or(l.to_string())
    }

    pub(super) fn compile_rules(&mut self, fd: &FuncDecl) {
        let Some(b) = &fd.body else { return };
        let ret = fd.ret.as_ref().map(|t| self.ws.resolve_type(&self.class, t));
        let mut hits: Vec<(Span, &'static str, String)> = vec![];
        for st in &b.stmts {
            each_stmt(st, &mut |s| {
                if let Stmt::Return { value: Some(e), span } = s {
                    match &ret {
                        None => hits.push((*span, "return-value", format!("{} returns nothing, so `return` can't give a value", fd.name.name))),
                        Some(rt) => {
                            if let Some(vt) = self.value_ty(e) {
                                if let Some(why) = self.misfit(rt, &vt) {
                                    hits.push((e.span(), "type-mismatch", format!("{} returns {}: {}", fd.name.name, self.ws.ty_name(rt), why)));
                                }
                            }
                        }
                    }
                }
            });
        }
        // conditions must be bool: UCC has no implicit test of numbers or objects
        for st in &b.stmts {
            each_stmt(st, &mut |s| {
                let cond = match s {
                    Stmt::If { cond, .. } | Stmt::While { cond, .. } => Some(cond),
                    Stmt::DoUntil { cond: Some(c), .. } => Some(c),
                    Stmt::For { cond: Some(c), .. } => Some(c),
                    _ => None,
                };
                let Some(c) = cond else { return };
                let c = match c {
                    Expr::Unary { op, expr, .. } if op == "!" => &**expr,
                    x => x,
                };
                if let Some(t) = self.value_ty(c) {
                    if !matches!(t, Ty::Bool | Ty::Unknown) {
                        hits.push((c.span(), "condition-type", format!("this condition is a {}, not a bool: compare it (`!= None`, `> 0`)", self.ws.ty_name(&t))));
                    }
                }
            });
        }
        for st in &b.stmts {
            each_stmt(st, &mut |s| match s {
                // UCC: "Expression has no effect" for a statement with no call, assignment,
                // `new` or out-parameter operator in it
                Stmt::Expr(e) => {
                    let bare_func = matches!(e, Expr::Ident(_) | Expr::Member { .. }) && matches!(self.sym(e), Some(Sym::Func(..)) | None);
                    if !bare_func && !self.has_effect(e) {
                        hits.push((e.span(), "no-effect", "this statement computes a value and drops it; UCC rejects it (Expression has no effect)".to_string()));
                    }
                }
                // UObject::execSwitch compares strings as text only when the switch
                // expression's property is a StrProperty; for an element of a dynamic array
                // the property is the ArrayProperty, so the FStrings are compared by their
                // data pointers and no case ever matches
                Stmt::Switch { expr: Expr::Index { obj, .. }, .. } => {
                    if let Some(Ty::Array(inner)) = self.ty(obj) {
                        if *inner == Ty::Str {
                            hits.push((s_span(s), "string-switch-element", format!("switch on an element of the string array {}: the engine compares the strings' memory, not their text, so no case ever matches; copy it to a local string first", self.src(obj.span()).trim())));
                        }
                    }
                }
                _ => {}
            });
        }
        super::each_stmt_expr(&b.stmts, &mut |e| match e {
            Expr::Binary { op, lhs, rhs, .. } if op == "=" => {
                // `X.Static` / `X.Default` parse as keywords: the target's type is not the field's
                if let Expr::Member { name, .. } = &**lhs {
                    if matches!(name.lower().as_str(), "static" | "default" | "const" | "class" | "outer") {
                        return;
                    }
                }
                let (Some(lt), Some(rt)) = (self.ty(lhs), self.value_ty(rhs)) else { return };
                if let Some(why) = self.misfit(&lt, &rt).or_else(|| self.enum_misfit(&lt, &rt, rhs)) {
                    hits.push((rhs.span(), "type-mismatch", format!("can't store this in {}: {}", self.src(lhs.span()).trim(), why)));
                }
            }
            Expr::Call { callee, args, .. } => {
                let Some(s) = self.sym(callee) else { return };
                if matches!(s, Sym::Class(_)) {
                    return;
                }
                let Some((f, owner)) = self.fsym(s) else { return };
                let owner = owner.to_string();
                for (k, a) in args.iter().enumerate() {
                    let (Some(a), Some(p)) = (a, f.params.get(k)) else { continue };
                    if p.specs.iter().any(|x| x == "coerce") {
                        continue;
                    }
                    let pt = self.ws.resolve_type(&owner, &p.ty);
                    let Some(at) = self.value_ty(a) else { continue };
                    // iterators (foreach AllActors(class'X', A)) take a variable of the filter class
                    if p.specs.iter().any(|x| x == "out") && f.has("iterator") {
                        continue;
                    }
                    if p.specs.iter().any(|x| x == "out") {
                        if let Some(why) = self.out_misfit(&pt, &at) {
                            hits.push((a.span(), "type-mismatch", format!("argument {} of {}: {}", p.name, f.name, why)));
                        }
                        continue;
                    }
                    // a literal of the wrong kind is already reported by arg-type
                    if let Expr::Lit(l, _) = a {
                        if super::lit_mismatch(l, &pt).is_some() {
                            continue;
                        }
                    }
                    if let Some(why) = self.misfit(&pt, &at).or_else(|| self.enum_misfit(&pt, &at, a)) {
                        hits.push((a.span(), "type-mismatch", format!("argument {} of {} is a {}: {}", p.name, f.name, self.ws.ty_name(&pt), why)));
                    }
                }
            }
            _ => {}
        });
        for (s, c, m) in hits {
            self.push(s, c, m);
        }
    }
}

fn s_span(s: &Stmt) -> Span {
    match s {
        Stmt::Switch { expr, .. } => expr.span(),
        _ => Span::new(0, 0),
    }
}
