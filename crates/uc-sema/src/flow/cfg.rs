//! Control-flow graph of one function body or state body.
//!
//! Statements are lowered into basic blocks of [`Instr`]s. Conditions of `if`, loops and
//! `assert` become edges that carry the assumption made on that edge (`cond` is true / false);
//! `&&`, `||` and `!` are lowered into separate blocks, so an analysis sees each operand on
//! its own path (short-circuit evaluation, path sensitivity for free).

use uc_syntax::ast::*;

pub type BlockId = usize;

#[derive(Clone, Copy, Debug)]
pub enum Instr<'a> {
    /// evaluate an expression (an expression statement, a condition, a switch value)
    Eval(&'a Expr),
    /// `local` declaration: the variables start zeroed (None for objects)
    Local(&'a VarDecl),
    /// `foreach` header: the iterator call runs and assigns its out arguments
    Iter(&'a Expr),
    /// `return [value]`
    Ret(Option<&'a Expr>, Span),
}

#[derive(Clone, Copy, Debug)]
pub struct Edge<'a> {
    pub to: BlockId,
    /// the edge is only taken when this condition has this truth value
    pub assume: Option<(&'a Expr, bool)>,
}

#[derive(Clone, Debug, Default)]
pub struct Block<'a> {
    pub instrs: Vec<Instr<'a>>,
    pub succ: Vec<Edge<'a>>,
}

#[derive(Clone, Debug)]
pub struct Cfg<'a> {
    pub blocks: Vec<Block<'a>>,
}

pub const ENTRY: BlockId = 0;
pub const EXIT: BlockId = 1;

struct Builder<'a> {
    blocks: Vec<Block<'a>>,
    cur: BlockId,
    /// (continue target, break target) of the enclosing loops and switches (continue is None
    /// for a switch)
    targets: Vec<(Option<BlockId>, BlockId)>,
    labels: Vec<(String, BlockId)>,
    gotos: Vec<(BlockId, String)>,
}

impl<'a> Builder<'a> {
    fn new_block(&mut self) -> BlockId {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }
    fn edge(&mut self, from: BlockId, to: BlockId, assume: Option<(&'a Expr, bool)>) {
        self.blocks[from].succ.push(Edge { to, assume });
    }
    fn push(&mut self, i: Instr<'a>) {
        let c = self.cur;
        self.blocks[c].instrs.push(i);
    }
    /// continue in a fresh block that nothing jumps to (after return, break, ...)
    fn dead(&mut self) {
        self.cur = self.new_block();
    }

    /// lower a condition: jump to `t` when it holds, to `f` when not
    fn cond(&mut self, e: &'a Expr, t: BlockId, f: BlockId) {
        match e {
            Expr::Binary { op, lhs, rhs, .. } if op == "&&" => {
                let mid = self.new_block();
                self.cond(lhs, mid, f);
                self.cur = mid;
                self.cond(rhs, t, f);
            }
            Expr::Binary { op, lhs, rhs, .. } if op == "||" => {
                let mid = self.new_block();
                self.cond(lhs, t, mid);
                self.cur = mid;
                self.cond(rhs, t, f);
            }
            Expr::Unary { op, expr, postfix: false, .. } if op == "!" => self.cond(expr, f, t),
            _ => {
                self.push(Instr::Eval(e));
                let c = self.cur;
                self.edge(c, t, Some((e, true)));
                self.edge(c, f, Some((e, false)));
            }
        }
    }

    fn stmts(&mut self, ss: &'a [Stmt]) {
        for s in ss {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &'a Stmt) {
        match s {
            Stmt::Local(v) => self.push(Instr::Local(v)),
            Stmt::Const(_) | Stmt::Empty(_) | Stmt::Error(_) | Stmt::Case { .. } => {}
            Stmt::Expr(e) => self.push(Instr::Eval(e)),
            Stmt::Block(b) => self.stmts(&b.stmts),
            Stmt::If { cond, then, els, .. } => {
                let (t, f, join) = (self.new_block(), self.new_block(), self.new_block());
                self.cond(cond, t, f);
                self.cur = t;
                self.stmt(then);
                let c = self.cur;
                self.edge(c, join, None);
                self.cur = f;
                if let Some(e) = els {
                    self.stmt(e);
                }
                let c = self.cur;
                self.edge(c, join, None);
                self.cur = join;
            }
            Stmt::While { cond, body, .. } => {
                let (head, b, exit) = (self.new_block(), self.new_block(), self.new_block());
                let c = self.cur;
                self.edge(c, head, None);
                self.cur = head;
                self.cond(cond, b, exit);
                self.cur = b;
                self.targets.push((Some(head), exit));
                self.stmt(body);
                self.targets.pop();
                let c = self.cur;
                self.edge(c, head, None);
                self.cur = exit;
            }
            Stmt::DoUntil { body, cond, .. } => {
                let (b, test, exit) = (self.new_block(), self.new_block(), self.new_block());
                let c = self.cur;
                self.edge(c, b, None);
                self.cur = b;
                self.targets.push((Some(test), exit));
                self.stmt(body);
                self.targets.pop();
                let c = self.cur;
                self.edge(c, test, None);
                self.cur = test;
                match cond {
                    // `do ... until (cond)`: leave when cond holds
                    Some(e) => self.cond(e, exit, b),
                    None => self.edge(test, b, None),
                }
                self.cur = exit;
            }
            Stmt::For { init, cond, step, body, .. } => {
                if let Some(i) = init {
                    self.push(Instr::Eval(i));
                }
                let (head, b, st, exit) = (self.new_block(), self.new_block(), self.new_block(), self.new_block());
                let c = self.cur;
                self.edge(c, head, None);
                self.cur = head;
                match cond {
                    Some(e) => self.cond(e, b, exit),
                    None => self.edge(head, b, None),
                }
                self.cur = b;
                self.targets.push((Some(st), exit));
                self.stmt(body);
                self.targets.pop();
                let c = self.cur;
                self.edge(c, st, None);
                self.cur = st;
                if let Some(e) = step {
                    self.push(Instr::Eval(e));
                }
                self.edge(st, head, None);
                self.cur = exit;
            }
            Stmt::ForEach { iter, body, .. } => {
                let (head, b, exit) = (self.new_block(), self.new_block(), self.new_block());
                let c = self.cur;
                self.edge(c, head, None);
                self.cur = head;
                self.push(Instr::Iter(iter));
                self.edge(head, b, None);
                self.edge(head, exit, None);
                self.cur = b;
                self.targets.push((Some(head), exit));
                self.stmt(body);
                self.targets.pop();
                let c = self.cur;
                self.edge(c, head, None);
                self.cur = exit;
            }
            Stmt::Switch { expr, body, .. } => {
                self.push(Instr::Eval(expr));
                let head = self.cur;
                let exit = self.new_block();
                self.targets.push((None, exit));
                let mut has_default = false;
                // the code before the first case is unreachable; start in a dead block
                self.dead();
                for s in body {
                    if let Stmt::Case { value, .. } = s {
                        let b = self.new_block();
                        let c = self.cur;
                        self.edge(c, b, None); // fall-through
                        self.edge(head, b, None);
                        has_default |= value.is_none();
                        self.cur = b;
                    } else {
                        self.stmt(s);
                    }
                }
                self.targets.pop();
                let c = self.cur;
                self.edge(c, exit, None);
                if !has_default {
                    self.edge(head, exit, None);
                }
                self.cur = exit;
            }
            Stmt::Return { value, span } => {
                self.push(Instr::Ret(value.as_ref(), *span));
                let c = self.cur;
                self.edge(c, EXIT, None);
                self.dead();
            }
            Stmt::Break(_) => {
                if let Some(&(_, brk)) = self.targets.last() {
                    let c = self.cur;
                    self.edge(c, brk, None);
                }
                self.dead();
            }
            Stmt::Continue(_) => {
                if let Some(cont) = self.targets.iter().rev().find_map(|t| t.0) {
                    let c = self.cur;
                    self.edge(c, cont, None);
                }
                self.dead();
            }
            Stmt::Stop(_) => {
                let c = self.cur;
                self.edge(c, EXIT, None);
                self.dead();
            }
            Stmt::Goto { label, .. } => {
                self.push(Instr::Eval(label));
                let c = self.cur;
                let name = match label {
                    Expr::Lit(Lit::Name, _) | Expr::Ident(_) => label_name(label),
                    _ => None,
                };
                match name {
                    Some(n) => self.gotos.push((c, n)),
                    None => self.edge(c, EXIT, None),
                }
                self.dead();
            }
            Stmt::Label(i) => {
                let b = self.new_block();
                let c = self.cur;
                self.edge(c, b, None);
                self.labels.push((i.lower(), b));
                self.cur = b;
            }
            Stmt::Assert { cond, .. } => {
                let (t, f) = (self.new_block(), self.new_block());
                self.cond(cond, t, f);
                // a failed assert stops the function
                self.edge(f, EXIT, None);
                self.cur = t;
            }
        }
    }
}

/// `goto 'Begin'` / `goto Begin`: the label's lower-case name (the source text is not
/// available here, so a name literal is resolved by the caller through `label_names`)
fn label_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Ident(i) => Some(i.lower()),
        _ => None,
    }
}

impl<'a> Cfg<'a> {
    /// `name_text` gives the text of a name literal (for `goto 'Label'`)
    pub fn build(stmts: &'a [Stmt], name_text: &dyn Fn(Span) -> String) -> Cfg<'a> {
        let mut b = Builder {
            blocks: vec![Block::default(), Block::default()],
            cur: ENTRY,
            targets: vec![],
            labels: vec![],
            gotos: vec![],
        };
        // name literals used as goto targets
        let mut lit_gotos = vec![];
        b.stmts(stmts);
        let c = b.cur;
        b.edge(c, EXIT, None);
        for (from, name) in std::mem::take(&mut b.gotos) {
            lit_gotos.push((from, name));
        }
        for (from, name) in lit_gotos {
            match b.labels.iter().find(|l| l.0 == name) {
                Some(&(_, to)) => b.edge(from, to, None),
                None => b.edge(from, EXIT, None),
            }
        }
        // goto with a name literal: resolve via the source text
        let blocks = b.blocks;
        let mut cfg = Cfg { blocks };
        cfg.fix_literal_gotos(&b.labels, name_text);
        cfg
    }

    /// blocks ending in `goto 'Label'` were sent to EXIT by the builder (it has no source
    /// text); point them at the label instead
    fn fix_literal_gotos(&mut self, labels: &[(String, BlockId)], name_text: &dyn Fn(Span) -> String) {
        for b in &mut self.blocks {
            let Some(Instr::Eval(Expr::Lit(Lit::Name, sp))) = b.instrs.last() else {
                continue;
            };
            if b.succ.len() != 1 || b.succ[0].to != EXIT {
                continue;
            }
            let n = name_text(*sp).trim_matches('\'').to_ascii_lowercase();
            if let Some(&(_, to)) = labels.iter().find(|l| l.0 == n) {
                b.succ[0].to = to;
            }
        }
    }

    /// predecessor lists
    pub fn preds(&self) -> Vec<Vec<BlockId>> {
        let mut p = vec![vec![]; self.blocks.len()];
        for (i, b) in self.blocks.iter().enumerate() {
            for e in &b.succ {
                p[e.to].push(i);
            }
        }
        p
    }

    /// blocks reachable from the entry, ignoring assumptions
    pub fn reachable(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        let mut stack = vec![ENTRY];
        while let Some(b) = stack.pop() {
            if std::mem::replace(&mut seen[b], true) {
                continue;
            }
            for e in &self.blocks[b].succ {
                stack.push(e.to);
            }
        }
        seen
    }
}
