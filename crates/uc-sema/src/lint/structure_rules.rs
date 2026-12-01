//! State machine, lifecycle, memory and simplification rules: timers a state leaves running,
//! PushState without PopState, arrays that only grow, variables only written, repeated or
//! identical conditions, expressions compared with themselves, member chains recomputed in
//! per-frame code, and big structs copied into parameters.

use super::{callee_name, each_stmt, each_stmt_expr, Linter};
use std::collections::HashMap;
use uc_syntax::ast::*;

/// functions that run once while an actor starts up (arrays filled there stay bounded)
pub(super) fn is_init(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "postbeginplay" | "prebeginplay" | "postnetbeginplay" | "beginplay" | "initgame" | "postlogin" | "postinitanimtree" | "replicatedevent"
    ) || n.starts_with("init")
        || n.starts_with("setup")
        || n.starts_with("build")
        || n.starts_with("load")
        || n.starts_with("populate")
        || n.starts_with("cache")
        || n.starts_with("register")
}

impl<'w> Linter<'w> {
    pub(super) fn structure_rules(&mut self, file: &File) {
        let ws = self.ws;
        if ws.is_engine_file(self.fid) {
            return;
        }
        // ---------------------------------------------------------------- state timers
        let mut hits: Vec<(Span, &'static str, String)> = vec![];
        for it in &file.items {
            let Item::State(sd) = it else { continue };
            let Some(begin) = sd.functions.iter().find(|f| f.name.is("beginstate")) else { continue };
            let Some(b) = &begin.body else { continue };
            let state_text: String = sd.functions.iter().map(|f| self.norm(f.span)).collect();
            let mut timers = vec![];
            each_stmt_expr(&b.stmts, &mut |e| {
                if let Expr::Call { callee, args, .. } = e {
                    if !callee_name(callee).map(|n| n.is("settimer")).unwrap_or(false) || args.len() > 3 {
                        return;
                    }
                    let looping = args.get(1).and_then(|a| a.as_ref()).map(|a| self.src(a.span()).trim().eq_ignore_ascii_case("true")).unwrap_or(false);
                    let Some(Some(Expr::Lit(Lit::Name, sp))) = args.get(2) else { return };
                    if looping {
                        timers.push((e.span(), self.src(*sp).trim_matches('\'').to_ascii_lowercase()));
                    }
                }
            });
            for (at, name) in timers {
                let clear = format!("cleartimer('{}'", name);
                if state_text.contains(&clear) {
                    continue;
                }
                // cleared on purpose somewhere else in the class family
                let mut fam = ws.chain(&self.class);
                fam.extend(ws.descendants(&self.class));
                let elsewhere = fam.iter().any(|f| {
                    let t: String = ws.file(*f).text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
                    t.contains(&clear) || t.contains("clearalltimers(")
                });
                if elsewhere {
                    continue;
                }
                // the timer function stopping itself
                let own = file.items.iter().any(|it| match it {
                    Item::Function(f) => f.name.lower() == name && self.norm(f.span).contains(&clear),
                    _ => false,
                });
                if own {
                    continue;
                }
                hits.push((
                    at,
                    "state-timer",
                    format!("looping timer {} started in {}.BeginState keeps running after the state ends (no ClearTimer in the state)", name, sd.name.name),
                ));
            }
        }
        // ---------------------------------------------------------------- PushState / PopState
        if ws.file(self.fid).idents.binary_search_by(|x| (**x).cmp("pushstate")).is_ok() {
            let mut fam = ws.chain(&self.class);
            fam.extend(ws.descendants(&self.class));
            let pops = fam.iter().any(|f| ws.file(*f).idents.binary_search_by(|x| (**x).cmp("popstate")).is_ok());
            if !pops {
                // position in the original text: find the first PushState token
                let t = self.text.to_ascii_lowercase();
                if let Some(o) = t.find("pushstate") {
                    hits.push((Span::new(o as u32, o as u32 + 9), "push-without-pop", "PushState is used but nothing in the class or its subclasses calls PopState: the state stack only grows".into()));
                }
            }
        }
        // ---------------------------------------------------------------- arrays that only grow
        let Some(c) = ws.class_of(self.fid) else { return };
        let arrays: Vec<(String, String, Span)> = c
            .vars
            .iter()
            .filter(|v| matches!(v.ty, TypeRef::Array { .. }) && !v.specs.iter().any(|s| matches!(s.as_str(), "config" | "globalconfig" | "native" | "localized")))
            .map(|v| (v.lname.clone(), v.name.clone(), v.name_span))
            .collect();
        // members added to outside start-up code, in one pass over the functions
        let mut added: HashMap<String, Span> = HashMap::new();
        if !arrays.is_empty() {
            let names: std::collections::HashSet<&str> = arrays.iter().map(|a| a.0.as_str()).collect();
            // helpers only start-up code calls (and no other file names) count as start-up too
            let funcs: Vec<&FuncDecl> = crate::diag::all_funcs(file).into_iter().map(|(f, _)| f).collect();
            let mut callers: HashMap<String, Vec<String>> = HashMap::new();
            for fd in &funcs {
                let Some(b) = &fd.body else { continue };
                let me = fd.name.lower();
                each_stmt_expr(&b.stmts, &mut |e| {
                    if let Expr::Call { callee, .. } = e {
                        if let Expr::Ident(i) = &**callee {
                            callers.entry(i.lower()).or_default().push(me.clone());
                        }
                    }
                });
            }
            let mut init: std::collections::HashSet<String> = funcs.iter().filter(|f| is_init(&f.name.name)).map(|f| f.name.lower()).collect();
            loop {
                let mut grew = false;
                for fd in &funcs {
                    let n = fd.name.lower();
                    if init.contains(&n) || ws.ident_file_count(&n) > 1 {
                        continue;
                    }
                    if let Some(cs) = callers.get(&n) {
                        if cs.iter().all(|c| init.contains(c) && *c != n) {
                            init.insert(n);
                            grew = true;
                        }
                    }
                }
                if !grew {
                    break;
                }
            }
            for fd in &funcs {
                if init.contains(&fd.name.lower()) {
                    continue;
                }
                let Some(b) = &fd.body else { continue };
                // adds under `if (A.Length == 0)` / `if (X == None)` fill once
                let mut once: Vec<Span> = vec![];
                for st in &b.stmts {
                    each_stmt(st, &mut |x| {
                        if let Stmt::If { cond, then, .. } = x {
                            let t = self.norm(cond.span());
                            if t.contains(".length==0") || t.contains("==none") || t.contains(".length<=0") {
                                once.push(then.span());
                            }
                        }
                    });
                }
                let is_once = |sp: Span| once.iter().any(|o| o.start <= sp.start && sp.end <= o.end);
                each_stmt_expr(&b.stmts, &mut |e| {
                    if is_once(e.span()) {
                        return;
                    }
                    if let Expr::Call { callee, .. } = e {
                        if let Expr::Member { obj, name: m, .. } = &**callee {
                            if let Expr::Ident(i) = &**obj {
                                let il = i.lower();
                                if names.contains(il.as_str()) && (m.is("additem") || m.is("add") || m.is("insertitem")) {
                                    added.entry(il).or_insert(e.span());
                                }
                            }
                        }
                    }
                });
            }
        }
        for (l, name, decl) in &arrays {
            let Some(at) = added.get(l).copied() else { continue };
            let shrunk = ws.shrink_file_count(l) > 0;
            if !shrunk {
                hits.push((*decl, "array-only-grows", format!("{} only grows: code adds to it after start-up but nothing removes elements", name)));
                let _ = at;
            }
        }
        // ---------------------------------------------------------------- write-only members
        for v in &c.vars {
            let decl = self.src(v.span).trim_start().to_ascii_lowercase();
            let editable = decl.starts_with("var(") || decl.starts_with("var (");
            if editable
                || self.repl_vars.contains(&v.lname)
                || v.specs.iter().any(|s| matches!(s.as_str(), "config" | "globalconfig" | "native" | "localized" | "export" | "editinline" | "duplicatetransient"))
            {
                continue;
            }
            if ws.write_file_count(&v.lname) > 0 && ws.read_file_count(&v.lname) == 0 {
                hits.push((v.name_span, "write-only-var", format!("{} is assigned but no code reads it", v.name)));
            }
        }
        for (s, code, msg) in hits {
            self.push(s, code, msg);
        }
    }

    /// simplification rules on one function body
    pub(super) fn body_rules(&mut self, fd: &FuncDecl, hot: bool) {
        let Some(b) = &fd.body else { return };
        let mut hits: Vec<(Span, &'static str, String, Option<Span>)> = vec![];
        let has_rand = |t: &str| t.contains("rand(") || t.contains("frand") || t.contains("randrange");
        // else-if chains repeating a condition; if/else with the same body
        for s in &b.stmts {
            each_stmt(s, &mut |st| {
                let Stmt::If { cond, then, els, .. } = st else { return };
                let mut seen: Vec<(String, Span)> = vec![(self.norm(cond.span()), cond.span())];
                let mut cur = els.as_deref();
                while let Some(Stmt::If { cond: c2, els: e2, .. }) = cur {
                    let n = self.norm(c2.span());
                    if !has_rand(&n) {
                        if let Some((_, first)) = seen.iter().find(|x| x.0 == n) {
                            if hits.iter().any(|h| h.0 == c2.span()) {
                                break;
                            }
                            hits.push((c2.span(), "duplicate-condition", "same condition as an earlier branch of this if/else chain: this branch never runs".into(), Some(*first)));
                        }
                    }
                    seen.push((n, c2.span()));
                    cur = e2.as_deref();
                }
                if let Some(e) = els {
                    if !matches!(&**e, Stmt::If { .. }) {
                        let (a, bb) = (self.norm(then.span()), self.norm(e.span()));
                        let strip = |s: &str| s.trim_start_matches('{').trim_end_matches('}').to_string();
                        if !a.is_empty() && strip(&a) == strip(&bb) && strip(&a).len() > 1 {
                            hits.push((cond.span(), "identical-branches", "both branches of this if/else do the same thing".into(), None));
                        }
                    }
                }
            });
        }
        // x == x, a && a, x - x
        let mut seen_ops = std::collections::HashSet::new();
        each_stmt_expr(&b.stmts, &mut |e| {
            if let Expr::Binary { op, lhs, rhs, span } = e {
                if matches!(op.as_str(), "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||" | "/" | "^^" | "~=") {
                    let (a, bb) = (self.norm(lhs.span()), self.norm(rhs.span()));
                    // string literals keep their spaces ("" vs " "); literal arithmetic is deliberate
                    let same = if a.contains('"') { self.src(lhs.span()).trim() == self.src(rhs.span()).trim() } else { a == bb };
                    let literal = matches!(&**lhs, Expr::Lit(..));
                    if same && !literal && !a.contains('(') && !a.is_empty() && seen_ops.insert(span.start) {
                        hits.push((*span, "same-operands", format!("both sides of `{}` are the same expression", op), None));
                    }
                }
            }
        });
        // long member chains recomputed in per-frame code
        if hot {
            let mut counts: HashMap<String, (usize, Span)> = HashMap::new();
            each_stmt_expr(&b.stmts, &mut |x| {
                let Expr::Member { obj, .. } = x else { return };
                // `Cast(X).Member`: the cast is what gets recomputed
                if let Expr::Call { callee, args, .. } = &**obj {
                    if args.len() == 1 && matches!(&**callee, Expr::Ident(i) if self.ws.class_file(&i.lower()).is_some()) {
                        let ent = counts.entry(self.norm(obj.span())).or_insert((0, obj.span()));
                        ent.0 += 1;
                    }
                    return;
                }
                let mut depth = 1;
                let mut o = &**obj;
                while let Expr::Member { obj, .. } = o {
                    depth += 1;
                    o = obj;
                }
                if depth >= 4 && matches!(o, Expr::Ident(_)) {
                    let ent = counts.entry(self.norm(x.span())).or_insert((0, x.span()));
                    ent.0 += 1;
                }
            });
            // only the outermost chain counts: drop prefixes of longer repeated chains
            let mut v: Vec<(String, usize, Span)> = counts.into_iter().filter(|(_, (n, _))| *n >= 4).map(|(k, (n, s))| (k, n, s)).collect();
            v.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.start.cmp(&b.2.start)));
            if let Some((k, n, s)) = v.first() {
                let shown = self.src(*s).to_string();
                let _ = k;
                hits.push((*s, "repeated-chain", format!("`{}` is evaluated {} times each frame in {}; keep it in a local", shown.trim(), n, fd.name.name), None));
            }
        }
        // big structs copied into parameters
        let class = self.class.clone();
        // an override has to keep its parent's signature; delegates and natives have fixed ones
        let parent = self.ws.class_of(self.fid).and_then(|c| c.parent.clone()).map(|p| p.to_ascii_lowercase());
        let fixed = matches!(fd.kind, FuncKind::Delegate)
            || fd.specs.iter().any(|s| s.is("native"))
            || parent.map(|p| self.ws.find_func(&p, None, &fd.name.lower()).is_some()).unwrap_or(false);
        for p in fd.params.iter().filter(|_| !fixed && hot) {
            if p.specs.iter().any(|s| s.is("out")) {
                continue;
            }
            let TypeRef::Named { name, .. } = &p.ty else { continue };
            let Some((sf, si)) = self.ws.find_struct(&class, &name.lower()) else { continue };
            let st = self.ws.struct_sym(sf, si);
            let big = st.fields.len() >= 8 || st.fields.iter().any(|f| matches!(f.ty, TypeRef::Array { .. }));
            if big && !self.ws.is_engine_file(sf) {
                hits.push((
                    p.name.span,
                    "struct-copy",
                    format!("{} is copied on every call of this per-frame function ({} fields{}); `const out` avoids the copy (callers must then pass a variable)", p.name.name, st.fields.len(), if st.fields.iter().any(|f| matches!(f.ty, TypeRef::Array { .. })) { ", with arrays" } else { "" }),
                    None,
                ));
            }
        }
        for (s, code, msg, rel) in hits {
            self.push(s, code, msg);
            if let Some(r) = rel {
                self.related(self.fid, r, "first tested here");
            }
        }
    }
}
