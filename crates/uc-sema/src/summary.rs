//! Function summaries: what a function does that callers care about, computed once per
//! function and cached for the workspace (cleared whenever a file changes).
//!
//! - cost: how many nested iterations over the world's actors (or players) it runs, directly
//!   and through the functions it calls on itself (`Foo()`, `self.Foo()`, `Super.Foo()`),
//!   so a per-frame function that reaches `AllActors` three calls down is still O(n) per frame
//! - may_return_none: an object-returning function with a path that returns None
//!
//! Calls on other objects (`P.Foo()`) are not followed here: their target class needs the
//! caller's resolved types, which the linter has for the file being checked only.

use crate::index::FileId;
use crate::workspace::Workspace;
use std::collections::HashMap;
use std::sync::Arc;
use uc_syntax::ast::*;

/// iterators that walk every actor (or navigation point) of the level; the controller and pawn
/// lists are bounded by the player count and spatial queries use the collision hash, so they
/// are not counted
pub const WORLD_ITERATORS: &[&str] = &["allactors", "dynamicactors", "allnavigationpoints", "visibleactors"];

/// a call made by the function on itself
#[derive(Clone, Debug)]
pub struct SelfCall {
    pub lname: String,
    pub span: Span,
    /// number of world iterations around the call
    pub depth: u8,
    pub is_super: bool,
    /// under a time gate, latch or phase switch: not reached every frame
    pub gated: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    /// deepest nesting of world iterations in the body itself
    pub own_cost: u8,
    /// the iteration that gives `own_cost`
    pub own_at: Option<Span>,
    /// name of that iterator
    pub own_iter: String,
    /// like `own_cost`, counting only iterations outside time gates, latches and phase switches
    pub hot_cost: u8,
    pub hot_iter: String,
    pub calls: Vec<SelfCall>,
    /// a `return None;` (or the end of an object function without a return)
    pub may_return_none: Option<Span>,
    /// per parameter: the body uses it as an object (`P.X`) before anything tests or reassigns
    /// it, at the top level of the body, so passing None always fails
    pub derefs: Vec<bool>,
}

/// effective cost: world iterations nested, counting callees; with the chain of calls that
/// leads to the deepest one
#[derive(Clone, Debug, Default)]
pub struct Cost {
    pub n: u8,
    /// function names from this one down to the iterating one, then the iterator
    pub chain: Vec<String>,
}

#[derive(Default)]
pub(crate) struct SummaryCache {
    gen: u64,
    sums: HashMap<(FileId, u32), Arc<Summary>>,
    costs: HashMap<(FileId, u32), Cost>,
}

fn callee_name(callee: &Expr) -> Option<(&Ident, bool, bool)> {
    // (name, called on self, through super)
    match callee {
        Expr::Ident(i) => Some((i, true, false)),
        Expr::Member { obj, name, .. } => match &**obj {
            Expr::Self_(_) => Some((name, true, false)),
            Expr::Super { .. } => Some((name, true, true)),
            _ => Some((name, false, false)),
        },
        _ => None,
    }
}

/// `for (C = WorldInfo.ControllerList; C != None; C = C.NextController)` and the pawn list
fn is_list_walk(step: Option<&Expr>) -> bool {
    let Some(Expr::Binary { op, rhs, .. }) = step else { return false };
    op == "=" && matches!(&**rhs, Expr::Member { name, .. } if name.is("nextcontroller") || name.is("nextpawn"))
}

struct Walker<'s> {
    s: &'s mut Summary,
    depth: u8,
    /// nesting of gates (time checks, latches, phase switches) around the current statement
    gate: u32,
}

fn mentions_name(e: &Expr, pred: &dyn Fn(&str) -> bool) -> bool {
    let mut hit = false;
    crate::lint::each_expr(e, &mut |x| match x {
        Expr::Ident(i) | Expr::Member { name: i, .. } if pred(&i.lower()) => hit = true,
        _ => {}
    });
    hit
}

fn time_name(n: &str) -> bool {
    n.contains("timeseconds") || n.contains("time") && (n.starts_with("last") || n.starts_with("next")) || n.ends_with("timer") || n.ends_with("countdown")
}

/// names assigned anywhere in `s`
fn assigned(s: &Stmt) -> Vec<String> {
    let mut v = vec![];
    crate::lint::each_stmt_expr(std::slice::from_ref(s), &mut |e| {
        if let Expr::Binary { op, lhs, .. } = e {
            if crate::lint::is_assign_op(op) {
                if let Expr::Ident(i) = &**lhs {
                    v.push(i.lower());
                }
            }
        }
    });
    v
}

fn bool_flag(cond: &Expr) -> Option<String> {
    match cond {
        Expr::Ident(i) => Some(i.lower()),
        Expr::Unary { op, expr, .. } if op == "!" => match &**expr {
            Expr::Ident(i) => Some(i.lower()),
            _ => None,
        },
        _ => None,
    }
}

/// an `if` whose body runs now and then rather than every frame: a time check, an
/// accumulator compared and reset in the branch, or a flag the branch flips
fn is_gate(cond: &Expr, then: &Stmt) -> bool {
    if mentions_name(cond, &time_name) {
        return true;
    }
    let set = assigned(then);
    if let Some(f) = bool_flag(cond) {
        return set.contains(&f);
    }
    if let Expr::Binary { op, lhs, rhs, .. } = cond {
        if matches!(op.as_str(), ">=" | ">" | "<" | "<=") {
            for side in [lhs, rhs] {
                if let Expr::Ident(i) = &**side {
                    if set.contains(&i.lower()) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

impl Walker<'_> {
    fn stmts(&mut self, ss: &[Stmt]) {
        let mut latched = 0;
        for s in ss {
            self.stmt(s);
            // `if (bDone) return;`: the rest runs until a one-shot job finishes
            if let Stmt::If { cond, then, els: None, .. } = s {
                let ret = matches!(&**then, Stmt::Return { .. }) || matches!(&**then, Stmt::Block(b) if matches!(b.stmts.last(), Some(Stmt::Return { .. })));
                if ret && (mentions_name(cond, &time_name) || bool_flag(cond).is_some_and(|f| ["done", "finished", "complete", "initialized", "inited"].iter().any(|k| f.contains(k)))) {
                    self.gate += 1;
                    latched += 1;
                }
            }
        }
        self.gate -= latched;
    }
    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::ForEach { iter, body, .. } => {
                self.expr(iter);
                let world = match iter {
                    Expr::Call { callee, .. } => callee_name(callee)
                        .map(|(n, _, _)| WORLD_ITERATORS.contains(&n.lower().as_str()))
                        .unwrap_or(false),
                    _ => false,
                };
                if world {
                    self.depth += 1;
                    let name = match iter {
                        Expr::Call { callee, .. } => callee_name(callee).map(|n| n.0.name.clone()).unwrap_or_default(),
                        _ => String::new(),
                    };
                    if self.depth > self.s.own_cost {
                        self.s.own_cost = self.depth;
                        self.s.own_at = Some(iter.span());
                        self.s.own_iter = name.clone();
                    }
                    if self.gate == 0 && self.depth > self.s.hot_cost {
                        self.s.hot_cost = self.depth;
                        self.s.hot_iter = name;
                    }
                }
                self.stmt(body);
                if world {
                    self.depth -= 1;
                }
            }
            Stmt::For { init, cond, step, body, span } => {
                for e in [init, cond, step].into_iter().flatten() {
                    self.expr(e);
                }
                let walk = false && is_list_walk(step.as_ref());
                if walk {
                    self.depth += 1;
                    if self.depth > self.s.own_cost {
                        self.s.own_cost = self.depth;
                        self.s.own_at = Some(*span);
                        self.s.own_iter = "the controller/pawn list".into();
                    }
                }
                self.stmt(body);
                if walk {
                    self.depth -= 1;
                }
            }
            Stmt::Block(b) => self.stmts(&b.stmts),
            Stmt::If { cond, then, els, .. } => {
                self.expr(cond);
                let g = is_gate(cond, then) as u32;
                self.gate += g;
                self.stmt(then);
                self.gate -= g;
                if let Some(e) = els {
                    self.stmt(e);
                }
            }
            Stmt::While { cond, body, .. } => {
                self.expr(cond);
                self.stmt(body);
            }
            Stmt::DoUntil { body, cond, .. } => {
                self.stmt(body);
                if let Some(c) = cond {
                    self.expr(c);
                }
            }
            Stmt::Switch { expr, body, .. } => {
                self.expr(expr);
                // a phase machine: each frame runs one phase's work
                let g = mentions_name(expr, &|n| n.contains("phase") || n.contains("stage") || n.ends_with("step")) as u32;
                self.gate += g;
                self.stmts(body);
                self.gate -= g;
            }
            Stmt::Expr(e) | Stmt::Assert { cond: e, .. } => self.expr(e),
            Stmt::Return { value: Some(e), span } => {
                if matches!(e, Expr::Lit(Lit::None, _)) && self.s.may_return_none.is_none() {
                    self.s.may_return_none = Some(*span);
                }
                self.expr(e);
            }
            _ => {}
        }
    }
    fn expr(&mut self, e: &Expr) {
        let depth = self.depth;
        let gated = self.gate > 0;
        let calls = &mut self.s.calls;
        crate::lint::each_expr(e, &mut |x| {
            if let Expr::Call { callee, .. } = x {
                if let Some((n, on_self, sup)) = callee_name(callee) {
                    if on_self {
                        calls.push(SelfCall { lname: n.lower(), span: callee.span(), depth, is_super: sup, gated });
                    }
                }
            }
        });
    }
}

pub fn summarize(fd: &FuncDecl) -> Summary {
    let mut s = Summary::default();
    if let Some(b) = &fd.body {
        let mut w = Walker { s: &mut s, depth: 0, gate: 0 };
        w.stmts(&b.stmts);
        s.derefs = fd.params.iter().map(|p| derefs_first(&b.stmts, &p.name.lower())).collect();
    }
    s
}

/// the first statement mentioning `p` is an unconditional `p.X` use
fn derefs_first(stmts: &[Stmt], p: &str) -> bool {
    for st in stmts {
        let mut mention = false;
        let mut deref = false;
        let mut other = false;
        let mut scan = |e: &Expr| {
            crate::lint::each_expr(e, &mut |x| match x {
                Expr::Member { obj, name, .. } if matches!(&**obj, Expr::Ident(i) if i.lower() == p) => {
                    let _ = name;
                    deref = true;
                }
                Expr::Ident(i) if i.lower() == p => mention = true,
                Expr::Binary { op, lhs, rhs, .. } if matches!(op.as_str(), "==" | "!=" | "=") => {
                    for side in [lhs, rhs] {
                        if matches!(&**side, Expr::Ident(i) if i.lower() == p) {
                            other = true;
                        }
                    }
                }
                _ => {}
            })
        };
        match st {
            Stmt::Expr(e) | Stmt::Return { value: Some(e), .. } => scan(e),
            Stmt::Local(_) => continue,
            _ => {
                // anything else that mentions it (a test, a loop) ends the search
                let mut any = false;
                crate::lint::each_stmt(st, &mut |s2| {
                    if let Stmt::Expr(e) | Stmt::If { cond: e, .. } | Stmt::While { cond: e, .. } | Stmt::Return { value: Some(e), .. } | Stmt::Switch { expr: e, .. } = s2 {
                        crate::lint::each_expr(e, &mut |x| {
                            if matches!(x, Expr::Ident(i) if i.lower() == p) {
                                any = true;
                            }
                        });
                    }
                });
                if any {
                    return false;
                }
                continue;
            }
        }
        if other {
            return false;
        }
        if deref {
            return true;
        }
        if mention {
            return false;
        }
    }
    false
}

impl Workspace {
    fn summary_cache(&self) -> std::sync::MutexGuard<'_, SummaryCache> {
        let mut c = self.summaries.lock().unwrap();
        if c.gen != self.generation {
            *c = SummaryCache { gen: self.generation, ..Default::default() };
        }
        c
    }

    /// summary of function `i` of the class in file `f`
    pub fn summary(&self, f: FileId, i: usize) -> Option<Arc<Summary>> {
        if let Some(s) = self.summary_cache().sums.get(&(f, i as u32)) {
            return Some(s.clone());
        }
        let fs = self.class_of(f)?.funcs.get(i)?;
        let file = self.parsed(f);
        let decl = crate::diag::all_funcs(&file).into_iter().find(|(d, _)| d.name.span == fs.name_span).map(|x| x.0)?;
        let s = Arc::new(summarize(decl));
        self.summary_cache().sums.insert((f, i as u32), s.clone());
        Some(s)
    }

    /// effective cost of function `i` in file `f`, following calls on self
    pub fn cost(&self, f: FileId, i: usize) -> Cost {
        self.cost_depth(f, i, 0)
    }

    fn cost_depth(&self, f: FileId, i: usize, depth: u32) -> Cost {
        if let Some(c) = self.summary_cache().costs.get(&(f, i as u32)) {
            return c.clone();
        }
        let Some(s) = self.summary(f, i) else { return Cost::default() };
        let fs_name = self.class_of(f).map(|c| c.funcs[i].name.clone()).unwrap_or_default();
        let mut best = Cost { n: s.hot_cost, chain: vec![] };
        if s.hot_cost > 0 {
            best.chain = vec![fs_name.clone(), s.hot_iter.clone()];
        }
        if depth < 6 {
            // mark in progress (recursion gives 0)
            self.summary_cache().costs.insert((f, i as u32), Cost::default());
            let Some(c) = self.class_of(f) else { return best };
            let class = c.lname.clone();
            let state = c.funcs[i].state.clone();
            for call in s.calls.iter().filter(|c| !c.gated) {
                let target = if call.is_super {
                    c.parent.as_ref().and_then(|p| self.find_func(&p.to_ascii_lowercase(), state.as_deref(), &call.lname))
                } else {
                    self.find_func(&class, state.as_deref(), &call.lname)
                };
                let Some((tf, ti)) = target else { continue };
                if (tf, ti) == (f, i) {
                    continue;
                }
                let sub = self.cost_depth(tf, ti, depth + 1);
                let n = (call.depth + sub.n).min(3);
                if n > best.n && sub.n > 0 {
                    let mut chain = vec![fs_name.clone()];
                    chain.extend(sub.chain.iter().cloned());
                    best = Cost { n, chain };
                }
            }
        }
        self.summary_cache().costs.insert((f, i as u32), best.clone());
        best
    }
}
