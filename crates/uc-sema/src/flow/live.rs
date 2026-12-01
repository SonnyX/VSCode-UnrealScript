//! Liveness of locals and parameters (backward), for dead stores: a value assigned to a local
//! that no path reads before it is overwritten or the function ends.

use super::cfg::{Cfg, Instr, EXIT};
use super::{is_assign_op, Oracle};
use std::collections::BTreeSet;
use uc_syntax::ast::*;

/// one assignment whose value is never read
#[derive(Clone, Debug)]
pub struct DeadStore {
    pub name: String,
    /// the whole assignment
    pub at: Span,
    pub rhs: Span,
}

type Set = BTreeSet<String>;

struct Live<'o> {
    o: &'o dyn Oracle,
}

/// (reads, writes) of one instruction in evaluation order: reads happen before the write of
/// the same instruction
struct Effects<'a> {
    reads: Vec<String>,
    /// (name, assignment, rhs)
    writes: Vec<(String, &'a Expr, &'a Expr)>,
}

impl<'o> Live<'o> {
    fn local_name(&self, e: &Expr) -> Option<String> {
        match e {
            Expr::Ident(i) if self.o.is_local(e) => Some(i.lower()),
            _ => None,
        }
    }
    fn reads(&self, e: &Expr, out: &mut Vec<String>) {
        crate::lint::each_expr(e, &mut |x| {
            if let Some(n) = self.local_name(x) {
                out.push(n);
            }
        });
    }
    fn effects<'a>(&self, i: &Instr<'a>) -> Effects<'a> {
        let mut ef = Effects { reads: vec![], writes: vec![] };
        match i {
            Instr::Eval(e) => match e {
                Expr::Binary { op, lhs, rhs, .. } if is_assign_op(op) => {
                    self.reads(rhs, &mut ef.reads);
                    match self.local_name(lhs) {
                        Some(n) if op == "=" => ef.writes.push((n, e, rhs)),
                        // compound assignment reads the old value
                        _ => self.reads(lhs, &mut ef.reads),
                    }
                }
                _ => self.reads(e, &mut ef.reads),
            },
            Instr::Iter(e) => self.reads(e, &mut ef.reads),
            Instr::Ret(Some(e), _) => self.reads(e, &mut ef.reads),
            Instr::Ret(None, _) | Instr::Local(_) => {}
        }
        ef
    }
}

pub fn dead_stores(o: &dyn Oracle, cfg: &Cfg) -> Vec<DeadStore> {
    let l = Live { o };
    let n = cfg.blocks.len();
    let effects: Vec<Vec<Effects>> = cfg.blocks.iter().map(|b| b.instrs.iter().map(|i| l.effects(i)).collect()).collect();
    // live at block entry
    let mut live_in: Vec<Set> = vec![Set::new(); n];
    let step = |b: usize, live_in: &Vec<Set>| -> Set {
        let mut live: Set = Set::new();
        for e in &cfg.blocks[b].succ {
            if e.to != EXIT {
                live.extend(live_in[e.to].iter().cloned());
            }
        }
        for ef in effects[b].iter().rev() {
            for (w, _, _) in &ef.writes {
                live.remove(w);
            }
            live.extend(ef.reads.iter().cloned());
        }
        live
    };
    let mut changed = true;
    let mut rounds = 0;
    while changed && rounds < 200 {
        changed = false;
        rounds += 1;
        for b in (0..n).rev() {
            let s = step(b, &live_in);
            if s != live_in[b] {
                live_in[b] = s;
                changed = true;
            }
        }
    }
    let reach = cfg.reachable();
    let mut out = vec![];
    for b in 0..n {
        if !reach[b] {
            continue;
        }
        let mut live: Set = Set::new();
        for e in &cfg.blocks[b].succ {
            if e.to != EXIT {
                live.extend(live_in[e.to].iter().cloned());
            }
        }
        for ef in effects[b].iter().rev() {
            for (w, assign, rhs) in &ef.writes {
                if !live.contains(w) {
                    out.push(DeadStore { name: w.clone(), at: assign.span(), rhs: rhs.span() });
                }
                live.remove(w);
            }
            live.extend(ef.reads.iter().cloned());
        }
    }
    out.sort_by_key(|d| d.at.start);
    out
}
