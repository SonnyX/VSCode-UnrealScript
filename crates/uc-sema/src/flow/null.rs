//! None tracking: for every object-valued access path (`P`, `Pawn.Weapon`) what is known on
//! each path through the function: definitely None, definitely not None, or dereferenced
//! already (so a later None check comes too late).
//!
//! The state is a small set of disjuncts (one per group of paths, up to [`MAX_DISJUNCTS`]), so
//! facts that are correlated through a bool local (`bHasPoint = Spot.MyPoint != None;` ...
//! `if (bHasPoint)`) or through two checks of the same object stay apart instead of being
//! merged into "maybe".
//!
//! Facts come from assignments (`= None`, `= new ...`, `= Self`, copies), from `local`
//! declarations (objects start as None, bools as false), and from conditions on the edges
//! (`P != None`; `P.bFoo` is true only when P is not None). Calls with side effects forget
//! everything about paths that are not locals, since the callee may change them; a local
//! passed as an `out` argument is forgotten too.

use super::cfg::{Cfg, Instr};
use super::{is_assign_op, path_root, solve, Forward, Oracle};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use uc_syntax::ast::*;

/// paths kept apart before they are merged into one state
pub const MAX_DISJUNCTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    /// a `local` declaration (never assigned yet)
    Decl,
    /// assigned None
    Assign,
    /// a `== None` check that went on
    Check,
    /// the result of a call to a function that can return None
    Return,
    /// a replicated reference in its RepNotify (the actor may not have arrived yet)
    Replicated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fact {
    /// None; where it became None
    Null(Origin, Span),
    NonNull,
    /// dereferenced since its value was last set or checked
    Used(Span),
}

/// what one group of paths knows
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct Conj {
    /// path -> (fact, root is a local or parameter)
    facts: BTreeMap<Key, (Fact, bool)>,
    /// bool locals with a known value
    bools: BTreeMap<Key, bool>,
    /// number and enum paths compared with a constant: path -> (value, root is local)
    vals: BTreeMap<Key, (Val, bool)>,
    /// outcome of other tests these paths took (`IsInstantHit()`, `Modes[M] != X`), by text;
    /// forgotten when a name in the test is assigned
    atoms: BTreeMap<String, bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Val {
    Eq(String),
    /// differs from each of these (sorted)
    Ne(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct State {
    ds: Vec<Conj>,
}

#[derive(Clone, Debug)]
pub enum Finding {
    /// `path` is None here on every path
    Deref { at: Span, path: String, origin: Origin, from: Span },
    /// `path` is None here on some path, set by a check or assignment that the code went on from
    MaybeDeref { at: Span, path: String, origin: Origin, from: Span },
    /// None check of a value already dereferenced on every path
    CheckAfterUse { check: Span, path: String, used: Span },
    /// None check whose outcome is already known
    Redundant { check: Span, path: String, is_none: bool, from: Option<Span> },
}

/// what one disjunct saw at a site (aggregated over all disjuncts after the replay)
#[derive(Clone, Debug)]
enum Event {
    Deref { at: Span, path: String, fact: Option<Fact> },
    Check { check: Span, path: String, fact: Option<Fact> },
}

/// an interned access path
type Key = u32;

/// access paths of one body, interned (states copy and compare small integers, not strings)
#[derive(Default)]
struct Paths {
    ids: HashMap<String, Key>,
    names: Vec<String>,
    parent: Vec<Option<Key>>,
    /// last segment (`weapon` for `pawn.weapon`)
    last: Vec<String>,
    local: Vec<bool>,
    /// expression (by address; the tree outlives the analysis) -> its path
    by_expr: HashMap<usize, Option<Key>>,
    /// expression -> object typed
    obj: HashMap<usize, bool>,
}

pub struct Nullness<'o> {
    o: &'o dyn Oracle,
    out: Option<RefCell<Vec<Event>>>,
    paths: RefCell<Paths>,
    /// extra groups of paths made by the instruction being evaluated (a call that may
    /// return None splits the paths in two)
    splits: RefCell<Vec<Conj>>,
}

fn join_fact(a: Fact, b: Fact) -> Option<Fact> {
    use Fact::*;
    match (a, b) {
        (x, y) if x == y => Some(x),
        (Null(o1, s1), Null(o2, s2)) => Some(if (o1, s1.start) <= (o2, s2.start) { Null(o1, s1) } else { Null(o2, s2) }),
        (Used(s1), Used(s2)) => Some(Used(if s1.start <= s2.start { s1 } else { s2 })),
        _ => None,
    }
}

fn join_conj(a: &Conj, b: &Conj) -> Conj {
    let mut out = Conj::default();
    for (k, (fa, la)) in &a.facts {
        if let Some((fb, _)) = b.facts.get(k) {
            if let Some(f) = join_fact(*fa, *fb) {
                out.facts.insert(k.clone(), (f, *la));
            }
        }
    }
    for (k, va) in &a.bools {
        if b.bools.get(k) == Some(va) {
            out.bools.insert(k.clone(), *va);
        }
    }
    for (k, va) in &a.atoms {
        if b.atoms.get(k) == Some(va) {
            out.atoms.insert(k.clone(), *va);
        }
    }
    for (k, (va, l)) in &a.vals {
        let Some((vb, _)) = b.vals.get(k) else { continue };
        let j = match (va, vb) {
            (x, y) if x == y => Some(x.clone()),
            (Val::Ne(x), Val::Ne(y)) => {
                let c: Vec<String> = x.iter().filter(|v| y.contains(v)).cloned().collect();
                (!c.is_empty()).then_some(Val::Ne(c))
            }
            (Val::Eq(e), Val::Ne(n)) | (Val::Ne(n), Val::Eq(e)) => {
                let c: Vec<String> = n.iter().filter(|v| *v != e).cloned().collect();
                (!c.is_empty()).then_some(Val::Ne(c))
            }
            _ => None,
        };
        if let Some(j) = j {
            out.vals.insert(k.clone(), (j, *l));
        }
    }
    out
}

impl<'o> Nullness<'o> {
    pub fn new(o: &'o dyn Oracle) -> Self {
        Nullness { o, out: None, paths: Default::default(), splits: Default::default() }
    }

    /// interned path of an expression (memoised per expression)
    fn pid(&self, e: &Expr) -> Option<Key> {
        let key = e as *const Expr as usize;
        if let Some(k) = self.paths.borrow().by_expr.get(&key) {
            return *k;
        }
        let k = self.pid_uncached(e);
        self.paths.borrow_mut().by_expr.insert(key, k);
        k
    }
    /// a member variable of the class
    fn member_key(&self, name: &str) -> Key {
        self.key_of(name, false)
    }
    /// a local declared in the body
    fn local_key(&self, name: &str) -> Key {
        self.key_of(name, true)
    }
    fn key_of(&self, name: &str, local: bool) -> Key {
        let n = name.to_ascii_lowercase();
        if let Some(k) = self.paths.borrow().ids.get(&n) {
            return *k;
        }
        let mut p = self.paths.borrow_mut();
        let k = p.names.len() as Key;
        p.ids.insert(n.clone(), k);
        p.names.push(n.clone());
        p.parent.push(None);
        p.last.push(n);
        p.local.push(local);
        k
    }
    fn pid_uncached(&self, e: &Expr) -> Option<Key> {
        let (name, parent, last) = match e {
            Expr::Ident(i) => (i.lower(), None, i.lower()),
            Expr::Member { obj, name, .. } => match &**obj {
                Expr::Self_(_) => (name.lower(), None, name.lower()),
                o => {
                    if matches!(name.lower().as_str(), "default" | "static" | "class" | "outer") {
                        return None;
                    }
                    let p = self.pid(o)?;
                    let pn = self.paths.borrow().names[p as usize].clone();
                    (format!("{}.{}", pn, name.lower()), Some(p), name.lower())
                }
            },
            _ => return None,
        };
        if let Some(k) = self.paths.borrow().ids.get(&name) {
            return Some(*k);
        }
        // a local's own value survives calls; fields of the object it points at do not
        let local = parent.is_none() && path_root(e).map(|r| self.o.is_local(r)).unwrap_or(false);
        let mut p = self.paths.borrow_mut();
        let k = p.names.len() as Key;
        p.ids.insert(name.clone(), k);
        p.names.push(name);
        p.parent.push(parent);
        p.last.push(last);
        p.local.push(local);
        Some(k)
    }
    fn name(&self, k: Key) -> String {
        self.paths.borrow().names[k as usize].clone()
    }
    /// `k` is `a` or a field path under it
    fn under(&self, mut k: Key, a: Key) -> bool {
        let p = self.paths.borrow();
        loop {
            if k == a {
                return true;
            }
            match p.parent[k as usize] {
                Some(x) => k = x,
                None => return false,
            }
        }
    }
    /// `k` goes through a field called `f` (`x.f` or `x.f.y`)
    fn through_field(&self, mut k: Key, f: &str) -> bool {
        let p = self.paths.borrow();
        loop {
            let Some(par) = p.parent[k as usize] else { return false };
            if p.last[k as usize] == f {
                return true;
            }
            k = par;
        }
    }
    fn obj(&self, e: &Expr) -> bool {
        let key = e as *const Expr as usize;
        if let Some(b) = self.paths.borrow().obj.get(&key) {
            return *b;
        }
        let b = self.o.is_object(e);
        self.paths.borrow_mut().obj.insert(key, b);
        b
    }

    /// run on a body; the findings, each once
    pub fn run<'a>(o: &'o dyn Oracle, cfg: &Cfg<'a>) -> Vec<Finding> {
        let mut n = Nullness::new(o);
        let at = solve(cfg, &n);
        n.out = Some(RefCell::new(vec![]));
        for (b, s) in at.iter().enumerate() {
            let Some(mut s) = s.clone() else { continue };
            for i in &cfg.blocks[b].instrs {
                n.instr(&mut s, i);
            }
        }
        aggregate(n.out.unwrap().into_inner())
    }

    fn event(&self, e: Event) {
        if let Some(o) = &self.out {
            o.borrow_mut().push(e);
        }
    }

    fn is_local_path(&self, e: &Expr) -> bool {
        self.pid(e).map(|k| self.paths.borrow().local[k as usize]).unwrap_or(false)
    }

    fn norm(&self, e: &Expr) -> String {
        self.o.text(e.span()).chars().filter(|c| !c.is_whitespace() && *c != '(' && *c != ')').collect::<String>().to_ascii_lowercase()
    }

    fn kill(&self, s: &mut Conj, key: Key) {
        if !s.atoms.is_empty() {
            let n = self.paths.borrow().last[key as usize].clone();
            s.atoms.retain(|t, _| !t.contains(n.as_str()));
        }
        if !s.facts.is_empty() {
            s.facts.retain(|k, _| !self.under(*k, key));
        }
        if !s.vals.is_empty() {
            s.vals.retain(|k, _| !self.under(*k, key));
        }
        s.bools.remove(&key);
    }

    /// a constant operand: a number literal or a non-local name (enum value, const)
    fn constant(&self, e: &Expr) -> Option<String> {
        match e {
            Expr::Lit(Lit::Int, sp) => Some(self.o.text(*sp).trim().to_string()),
            Expr::Ident(i) if !self.o.is_local(e) && self.o.is_constant(e) => Some(i.lower()),
            _ => None,
        }
    }

    /// `x == C` / `C != x`: (x, C, true for ==)
    fn val_test<'e>(&self, e: &'e Expr) -> Option<(&'e Expr, String, bool)> {
        if let Expr::Binary { op, lhs, rhs, .. } = e {
            let eq = match op.as_str() {
                "==" => true,
                "!=" => false,
                _ => return None,
            };
            if self.pid(lhs).is_some() && !self.obj(lhs) {
                if let Some(c) = self.constant(rhs) {
                    return Some((lhs, c, eq));
                }
            }
            if self.pid(rhs).is_some() && !self.obj(rhs) {
                if let Some(c) = self.constant(lhs) {
                    return Some((rhs, c, eq));
                }
            }
        }
        None
    }

    /// apply `x == c` (eq) or `x != c`; false when it contradicts what is known
    fn refine_val(&self, s: &mut Conj, x: &Expr, c: String, eq: bool) -> bool {
        let k = self.pid(x).unwrap();
        let cur = s.vals.get(&k).map(|v| v.0.clone());
        let new = match (cur, eq) {
            (Some(Val::Eq(v)), true) => {
                if v != c {
                    return false;
                }
                Val::Eq(v)
            }
            (Some(Val::Eq(v)), false) => {
                if v == c {
                    return false;
                }
                Val::Eq(v)
            }
            (Some(Val::Ne(n)), true) => {
                if n.contains(&c) {
                    return false;
                }
                Val::Eq(c)
            }
            (Some(Val::Ne(mut n)), false) => {
                if !n.contains(&c) && n.len() < 8 {
                    n.push(c);
                    n.sort();
                }
                Val::Ne(n)
            }
            (None, true) => Val::Eq(c),
            (None, false) => Val::Ne(vec![c]),
        };
        let local = self.is_local_path(x);
        s.vals.insert(k, (new, local));
        true
    }

    /// a call that may change any non-local variable
    /// (tests remembered in `atoms` are kept: a call rarely flips a weapon's fire mode or a
    /// game setting between two tests of it)
    fn clobber(&self, s: &mut Conj) {
        s.facts.retain(|_, v| v.1);
        s.vals.retain(|_, v| v.1);
    }

    fn set(&self, s: &mut Conj, e: &Expr, f: Option<Fact>) {
        let Some(k) = self.pid(e) else { return };
        self.kill(s, k);
        if let Some(f) = f {
            let local = self.is_local_path(e);
            s.facts.insert(k, (f, local));
        }
    }

    fn get(&self, s: &Conj, e: &Expr) -> Option<Fact> {
        s.facts.get(&self.pid(e)?).map(|v| v.0)
    }

    /// `e` is dereferenced (member access or call through it)
    fn deref(&self, s: &mut Conj, e: &Expr, at: Span) {
        if !self.obj(e) {
            return;
        }
        let Some(k) = self.pid(e) else { return };
        let f = self.get(s, e);
        if self.out.is_some() {
            self.event(Event::Deref { at, path: self.name(k), fact: f });
        }
        match f {
            // reported once; the engine goes on with None
            Some(Fact::Null(..)) => self.kill(s, k),
            Some(Fact::NonNull) | Some(Fact::Used(_)) => {}
            None => {
                let local = self.is_local_path(e);
                s.facts.insert(k, (Fact::Used(at), local));
            }
        }
    }

    /// the fact an assigned value gives the target
    fn value_fact(&self, s: &Conj, rhs: &Expr) -> Option<Fact> {
        match rhs {
            Expr::Lit(Lit::None, sp) => Some(Fact::Null(Origin::Assign, *sp)),
            Expr::Self_(_) | Expr::New { .. } | Expr::Lit(Lit::Class { .. }, _) | Expr::Lit(Lit::Object { .. }, _) => {
                Some(Fact::NonNull)
            }
            Expr::Ident(_) | Expr::Member { .. } => match self.get(s, rhs) {
                Some(f @ (Fact::Null(..) | Fact::NonNull)) => Some(f),
                _ => None,
            },
            _ => None,
        }
    }

    /// the value a bool expression has in this state, when known
    fn bool_value(&self, s: &Conj, e: &Expr) -> Option<bool> {
        match e {
            Expr::Lit(Lit::Bool, sp) => Some(self.o.text(*sp).trim().eq_ignore_ascii_case("true")),
            Expr::Ident(_) if self.o.is_local(e) => s.bools.get(&self.pid(e)?).copied(),
            Expr::Unary { op, expr, .. } if op == "!" => self.bool_value(s, expr).map(|b| !b),
            _ => {
                let (x, is_none) = self.none_test(e)?;
                match self.get(s, x)? {
                    Fact::Null(..) => Some(is_none),
                    Fact::NonNull => Some(!is_none),
                    _ => None,
                }
            }
        }
    }

    /// `x == None` / `None != x`: (x, true when the comparison means "is None")
    fn none_test<'e>(&self, e: &'e Expr) -> Option<(&'e Expr, bool)> {
        if let Expr::Binary { op, lhs, rhs, .. } = e {
            let eq = match op.as_str() {
                "==" => true,
                "!=" => false,
                _ => return None,
            };
            let is_none = |x: &Expr| matches!(x, Expr::Lit(Lit::None, _));
            if is_none(rhs) && self.pid(lhs).is_some() {
                return Some((lhs, eq));
            }
            if is_none(lhs) && self.pid(rhs).is_some() {
                return Some((rhs, eq));
            }
        }
        None
    }

    fn eval(&self, s: &mut Conj, e: &Expr) {
        match e {
            Expr::Member { obj, .. } => {
                self.eval(s, obj);
                self.deref(s, obj, e.span());
            }
            Expr::Call { callee, args, .. } => {
                if let Expr::Member { obj, .. } = &**callee {
                    self.eval(s, obj);
                    self.deref(s, obj, callee.span());
                }
                for a in args.iter().flatten() {
                    self.eval(s, a);
                }
                if !self.o.is_pure_call(callee) {
                    self.clobber(s);
                    for (i, a) in args.iter().enumerate() {
                        if let Some(a) = a {
                            if self.pid(a).is_some() && self.o.out_arg(callee, i) {
                                self.set(s, a, None);
                            }
                        }
                    }
                }
            }
            Expr::Binary { op, lhs, rhs, .. } if is_assign_op(op) => {
                let bv = if op == "=" { self.bool_value(s, rhs) } else { None };
                self.eval(s, rhs);
                if let Expr::Member { obj, name, .. } = &**lhs {
                    self.eval(s, obj);
                    self.deref(s, obj, lhs.span());
                    // another path may point at the same object: forget fields of that name
                    let f = name.lower();
                    if !s.facts.is_empty() {
                        s.facts.retain(|k, _| !self.through_field(*k, &f));
                    }
                }
                if let Expr::Index { obj, index, .. } = &**lhs {
                    self.eval(s, obj);
                    self.eval(s, index);
                }
                let f = if op == "=" && self.obj(lhs) { self.value_fact(s, rhs) } else { None };
                self.set(s, lhs, f);
                // `X = Find();` where Find can return None: one group of paths gets None
                if op == "=" && f.is_none() && self.obj(lhs) {
                    if let Expr::Call { callee, .. } = &**rhs {
                        if self.o.may_return_none(callee) {
                            if let Some(k) = self.pid(lhs) {
                                let mut alt = s.clone();
                                alt.facts.insert(k, (Fact::Null(Origin::Return, rhs.span()), self.is_local_path(lhs)));
                                self.splits.borrow_mut().push(alt);
                            }
                        }
                    }
                }
                if op == "=" && self.pid(lhs).is_some() {
                    if let Some(c) = self.constant(rhs) {
                        let local = self.is_local_path(lhs);
                        s.vals.insert(self.pid(lhs).unwrap(), (Val::Eq(c), local));
                    }
                }
                if let (Some(b), Expr::Ident(_)) = (bv, &**lhs) {
                    if self.o.is_local(lhs) {
                        s.bools.insert(self.pid(lhs).unwrap(), b);
                    }
                }
            }
            // short-circuit: the right side only runs when the left decides nothing
            Expr::Binary { op, lhs, rhs, .. } if op == "&&" || op == "||" => {
                self.eval(s, lhs);
                let mut r = s.clone();
                if self.refine(&mut r, lhs, op == "&&") {
                    self.eval(&mut r, rhs);
                    *s = join_conj(s, &r);
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                if let Some((x, _)) = self.none_test(e) {
                    self.eval(s, x);
                    if self.obj(x) {
                        let k = self.pid(x).unwrap();
                        if self.out.is_some() {
                            self.event(Event::Check { check: e.span(), path: self.name(k), fact: self.get(s, x) });
                        }
                    }
                    return;
                }
                self.eval(s, lhs);
                self.eval(s, rhs);
            }
            Expr::Unary { op, expr, .. } => {
                self.eval(s, expr);
                if op == "++" || op == "--" {
                    self.set(s, expr, None);
                }
            }
            Expr::Ternary { cond, a, b, .. } => {
                self.eval(s, cond);
                let mut sa = s.clone();
                let mut sb = s.clone();
                let fa = self.refine(&mut sa, cond, true);
                let fb = self.refine(&mut sb, cond, false);
                if fa {
                    self.eval(&mut sa, a);
                }
                if fb {
                    self.eval(&mut sb, b);
                }
                *s = match (fa, fb) {
                    (true, true) => join_conj(&sa, &sb),
                    (true, false) => sa,
                    (false, true) => sb,
                    _ => s.clone(),
                };
            }
            Expr::Index { obj, index, .. } => {
                self.eval(s, obj);
                self.eval(s, index);
            }
            Expr::New { outer, class, template, .. } => {
                for o in outer.iter().flatten() {
                    self.eval(s, o);
                }
                self.eval(s, class);
                if let Some(t) = template {
                    self.eval(s, t);
                }
            }
            Expr::MetaCast { expr, .. } => self.eval(s, expr),
            _ => {}
        }
    }

    /// facts a true/false condition gives; false when this group of paths cannot take it
    fn refine(&self, s: &mut Conj, e: &Expr, truth: bool) -> bool {
        match e {
            Expr::Binary { op, lhs, rhs, .. } if op == "&&" && truth || op == "||" && !truth => {
                return self.refine(s, lhs, truth) && self.refine(s, rhs, truth);
            }
            Expr::Unary { op, expr, postfix: false, .. } if op == "!" => return self.refine(s, expr, !truth),
            _ => {}
        }
        if let Some(v) = self.bool_value(s, e) {
            if v != truth {
                return false;
            }
        }
        if let Expr::Ident(_) = e {
            if self.o.is_local(e) {
                s.bools.insert(self.pid(e).unwrap(), truth);
            }
            return true;
        }
        if let Some((x, c, eq)) = self.val_test(e) {
            return self.refine_val(s, x, c, eq == truth);
        }
        if let Some((x, is_none)) = self.none_test(e) {
            if !self.obj(x) {
                return true;
            }
            let none = is_none == truth;
            let f = if none { Fact::Null(Origin::Check, e.span()) } else { Fact::NonNull };
            let k = self.pid(x).unwrap();
            // a known value decides the test: the other edge is never taken by these paths
            match s.facts.get(&k).map(|v| v.0) {
                Some(Fact::NonNull) if none => return false,
                Some(Fact::Null(..)) if !none => return false,
                _ => {}
            }
            let local = self.is_local_path(x);
            if none {
                // facts about fields of a None object are meaningless
                self.kill(s, k);
            }
            s.facts.insert(k, (f, local));
            if !none {
                self.non_null_prefixes(s, x);
            }
            return true;
        }
        // any other test: remember its outcome on these paths; the opposite outcome of the
        // same test later is a path these paths can't take
        if matches!(e, Expr::Call { .. } | Expr::Binary { .. } | Expr::Member { .. } | Expr::Index { .. }) {
            let t = self.norm(e);
            match s.atoms.get(&t) {
                Some(v) if *v != truth => return false,
                Some(_) => {}
                None => {
                    if s.atoms.len() < 16 {
                        s.atoms.insert(t, truth);
                    }
                }
            }
        }
        // a None test buried in a call argument or a ternary (`ShouldRefill(P != None, ...)`):
        // the outcome depends on it in a way this analysis can't follow; forget the object
        let mut buried = vec![];
        crate::lint::each_expr(e, &mut |x| {
            if let Some((p, _)) = self.none_test(x) {
                if let Some(k) = self.pid(p) {
                    buried.push(k);
                }
            }
        });
        for k in buried {
            s.facts.remove(&k);
        }
        if truth {
            // `x.bFoo`, `x.y != None`, `x.IsA('Foo')` are false when x is None
            let base = match e {
                Expr::Member { obj, .. } => Some(&**obj),
                Expr::Call { callee, .. } => match &**callee {
                    Expr::Member { obj, .. } => Some(&**obj),
                    _ => None,
                },
                Expr::Binary { op, lhs, .. } if op == "!=" => match &**lhs {
                    Expr::Member { obj, .. } => Some(&**obj),
                    _ => None,
                },
                _ => None,
            };
            if let Some(b) = base {
                if self.pid(b).is_some() && self.obj(b) {
                    if let Some(Fact::Null(..)) = self.get(s, b) {
                        return false;
                    }
                    self.non_null(s, b);
                }
            }
        }
        true
    }

    fn non_null(&self, s: &mut Conj, x: &Expr) {
        if let Some(k) = self.pid(x) {
            let local = self.is_local_path(x);
            s.facts.insert(k, (Fact::NonNull, local));
        }
        self.non_null_prefixes(s, x);
    }

    /// `a.b.c` not None means `a` and `a.b` are not None either
    fn non_null_prefixes(&self, s: &mut Conj, x: &Expr) {
        if let Expr::Member { obj, .. } = x {
            if self.pid(obj).is_some() && self.obj(obj) {
                self.non_null(s, obj);
            }
        }
    }

    fn instr_conj(&self, s: &mut Conj, i: &Instr) {
        match i {
            Instr::Eval(e) => self.eval(s, e),
            Instr::Local(v) => {
                let is_bool = matches!(&v.ty, TypeRef::Named { name, .. } if name.is("bool"));
                for n in &v.names {
                    let id = Expr::Ident(n.name.clone());
                    let k = self.local_key(&n.name.name);
                    self.kill(s, k);
                    if n.dim.is_some() {
                        continue;
                    }
                    if self.o.is_object(&id) {
                        s.facts.insert(k, (Fact::Null(Origin::Decl, n.name.span), true));
                    } else if is_bool {
                        s.bools.insert(k, false);
                    }
                }
            }
            Instr::Iter(e) => {
                // the iterator assigns its out arguments every round
                self.eval(s, e);
                if let Expr::Call { args, .. } = e {
                    for a in args.iter().flatten() {
                        if self.pid(a).is_some() {
                            self.set(s, a, None);
                        }
                    }
                }
            }
            Instr::Ret(v, _) => {
                if let Some(v) = v {
                    self.eval(s, v);
                }
            }
        }
    }
}

fn normalize(mut ds: Vec<Conj>) -> Vec<Conj> {
    let mut i = 0;
    while i < ds.len() {
        if ds[..i].contains(&ds[i]) {
            ds.remove(i);
        } else {
            i += 1;
        }
    }
    if ds.len() > MAX_DISJUNCTS {
        let mut j = ds[0].clone();
        for d in &ds[1..] {
            j = join_conj(&j, d);
        }
        ds = vec![j];
    }
    ds
}

impl<'a, 'o> Forward<'a> for Nullness<'o> {
    type S = State;
    fn entry(&self) -> State {
        let mut c = Conj::default();
        for p in self.o.nonnull_params() {
            let k = self.local_key(&p);
            c.facts.insert(k, (Fact::NonNull, true));
        }
        State { ds: vec![c] }
    }
    fn join(&self, a: &State, b: &State) -> State {
        let mut ds = a.ds.clone();
        ds.extend(b.ds.iter().cloned());
        State { ds: normalize(ds) }
    }
    fn instr(&self, s: &mut State, i: &Instr<'a>) {
        for d in &mut s.ds {
            self.instr_conj(d, i);
        }
        let extra = std::mem::take(&mut *self.splits.borrow_mut());
        if !extra.is_empty() {
            s.ds.extend(extra);
            s.ds = normalize(std::mem::take(&mut s.ds));
        }
    }
    fn assume(&self, s: &mut State, e: &'a Expr, truth: bool) -> bool {
        s.ds.retain_mut(|d| self.refine(d, e, truth));
        // `VarName == 'Target'` in ReplicatedEvent: Target may still be None on this client
        if truth {
            if let Some(v) = self.o.notified_object(e) {
                let k = self.member_key(&v);
                let alts: Vec<Conj> = s
                    .ds
                    .iter()
                    .filter(|d| !d.facts.contains_key(&k))
                    .map(|d| {
                        let mut a = d.clone();
                        a.facts.insert(k, (Fact::Null(Origin::Replicated, e.span()), false));
                        a
                    })
                    .collect();
                s.ds.extend(alts);
                s.ds = normalize(std::mem::take(&mut s.ds));
            }
        }
        !s.ds.is_empty()
    }
}

/// one finding per site from what every group of paths saw there
fn aggregate(events: Vec<Event>) -> Vec<Finding> {
    let mut derefs: HashMap<(u32, String), (Span, Vec<Option<Fact>>)> = HashMap::new();
    let mut checks: HashMap<(u32, String), (Span, Vec<Option<Fact>>)> = HashMap::new();
    for e in events {
        match e {
            Event::Deref { at, path, fact } => derefs.entry((at.start, path)).or_insert((at, vec![])).1.push(fact),
            Event::Check { check, path, fact } => checks.entry((check.start, path)).or_insert((check, vec![])).1.push(fact),
        }
    }
    let mut out = vec![];
    for ((_, path), (at, facts)) in derefs {
        let nulls: Vec<(Origin, Span)> = facts
            .iter()
            .filter_map(|f| match f {
                Some(Fact::Null(o, s)) => Some((*o, *s)),
                _ => None,
            })
            .collect();
        if nulls.is_empty() {
            continue;
        }
        if nulls.len() == facts.len() {
            let (origin, from) = *nulls.iter().max_by_key(|x| x.0).unwrap();
            out.push(Finding::Deref { at, path, origin, from });
        } else if let Some(&(origin, from)) = nulls.iter().filter(|x| x.0 != Origin::Decl).max_by_key(|x| x.0) {
            // a local's starting None on some paths is the "assigned on some branch" idiom
            out.push(Finding::MaybeDeref { at, path, origin, from });
        }
    }
    for ((_, path), (check, facts)) in checks {
        let first = facts[0];
        let all = |p: &dyn Fn(&Option<Fact>) -> bool| facts.iter().all(p);
        if all(&|f| matches!(f, Some(Fact::Used(_)))) {
            if let Some(Fact::Used(u)) = first {
                out.push(Finding::CheckAfterUse { check, path, used: u });
            }
        } else if all(&|f| matches!(f, Some(Fact::NonNull))) {
            out.push(Finding::Redundant { check, path, is_none: false, from: None });
        } else if all(&|f| matches!(f, Some(Fact::Null(..)))) {
            let from = match first {
                Some(Fact::Null(_, s)) => Some(s),
                _ => None,
            };
            out.push(Finding::Redundant { check, path, is_none: true, from });
        }
    }
    let key = |f: &Finding| match f {
        Finding::Deref { at, .. } | Finding::MaybeDeref { at, .. } => at.start,
        Finding::CheckAfterUse { check, .. } | Finding::Redundant { check, .. } => check.start,
    };
    out.sort_by_key(key);
    out
}
