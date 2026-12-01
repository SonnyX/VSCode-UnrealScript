//! Flow analysis: control-flow graphs ([`cfg`]), a generic forward data-flow solver, and the
//! analyses built on them ([`null`]: None tracking per path; [`live`]: dead stores).
//!
//! Everything here works on the syntax tree plus an [`Oracle`] that answers the semantic
//! questions (is this an object, is this a local), so it does not depend on the lint driver
//! and a compiler can reuse it.

pub mod cfg;
pub mod live;
pub mod null;

use cfg::{BlockId, Cfg, Instr, ENTRY};
use uc_syntax::ast::*;

/// Semantic questions the analyses ask about expressions of the function being analysed.
pub trait Oracle {
    /// the expression's static type is an object or class reference (can be None)
    fn is_object(&self, e: &Expr) -> bool;
    /// the identifier is a local variable or parameter of the function
    fn is_local(&self, e: &Expr) -> bool;
    /// the identifier is an `out` parameter (its value is the caller's)
    fn is_out_param(&self, _e: &Expr) -> bool {
        false
    }
    /// the call cannot change any variable (math, string and type-test natives)
    fn is_pure_call(&self, callee: &Expr) -> bool;
    /// source text of a span (literals)
    fn text(&self, s: Span) -> String;
    /// the called function can return None
    fn may_return_none(&self, _callee: &Expr) -> bool {
        false
    }
    /// `VarName == 'X'` inside ReplicatedEvent where X is a replicated object reference: X
    fn notified_object(&self, _cond: &Expr) -> Option<String> {
        None
    }
    /// an enum value or a const
    fn is_constant(&self, _e: &Expr) -> bool {
        false
    }
    /// parameter `i` of the called function is `out`
    fn out_arg(&self, _callee: &Expr, _i: usize) -> bool {
        true
    }
    /// object parameters every caller passes a value that is never None
    fn nonnull_params(&self) -> Vec<String> {
        vec![]
    }
}

/// A forward data-flow problem over a [`Cfg`].
pub trait Forward<'a> {
    type S: Clone + PartialEq;
    fn entry(&self) -> Self::S;
    /// least upper bound of two states
    fn join(&self, a: &Self::S, b: &Self::S) -> Self::S;
    fn instr(&self, s: &mut Self::S, i: &Instr<'a>);
    /// refine the state on an edge that assumes `e` has truth value `truth`; false when the
    /// edge cannot be taken in this state
    fn assume(&self, s: &mut Self::S, e: &'a Expr, truth: bool) -> bool;
}

/// Entry state of every block (None: not reachable on any feasible path).
pub fn solve<'a, F: Forward<'a>>(cfg: &Cfg<'a>, f: &F) -> Vec<Option<F::S>> {
    let n = cfg.blocks.len();
    let mut at: Vec<Option<F::S>> = vec![None; n];
    at[ENTRY] = Some(f.entry());
    let mut work: std::collections::VecDeque<BlockId> = [ENTRY].into();
    let mut queued = vec![false; n];
    queued[ENTRY] = true;
    // bound the work: the lattices are finite, but keep a hard stop for pathological bodies
    let mut budget = 64 * n + 1000;
    while let Some(b) = work.pop_front() {
        queued[b] = false;
        if budget == 0 {
            break;
        }
        budget -= 1;
        let Some(mut s) = at[b].clone() else { continue };
        for i in &cfg.blocks[b].instrs {
            f.instr(&mut s, i);
        }
        for e in &cfg.blocks[b].succ {
            let mut t = s.clone();
            if let Some((c, truth)) = e.assume {
                if !f.assume(&mut t, c, truth) {
                    continue;
                }
            }
            let new = match &at[e.to] {
                None => t,
                Some(old) => f.join(old, &t),
            };
            if at[e.to].as_ref() != Some(&new) {
                at[e.to] = Some(new);
                if !queued[e.to] {
                    queued[e.to] = true;
                    work.push_back(e.to);
                }
            }
        }
    }
    at
}

/// Access path of an expression: `a`, `a.b.c` (lower case, `self.` dropped); None for
/// anything else (calls, indexes, casts)
pub fn path(e: &Expr) -> Option<String> {
    match e {
        Expr::Ident(i) => Some(i.lower()),
        Expr::Member { obj, name, .. } => match &**obj {
            Expr::Self_(_) => Some(name.lower()),
            o => {
                let p = path(o)?;
                if matches!(name.lower().as_str(), "default" | "static" | "class" | "outer") {
                    return None;
                }
                Some(format!("{}.{}", p, name.lower()))
            }
        },
        _ => None,
    }
}

/// the root identifier of an access path expression
pub fn path_root(e: &Expr) -> Option<&Expr> {
    match e {
        Expr::Ident(_) => Some(e),
        Expr::Member { obj, .. } => match &**obj {
            Expr::Self_(_) => Some(e),
            o => path_root(o),
        },
        _ => None,
    }
}

pub fn is_assign_op(op: &str) -> bool {
    matches!(op, "=" | "+=" | "-=" | "*=" | "/=" | "$=" | "@=")
}
