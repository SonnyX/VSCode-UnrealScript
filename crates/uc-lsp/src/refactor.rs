//! Extract local and extract function. A child module of `server`.

use super::*;
use uc_sema::lint::{each_expr, each_stmt};
use uc_syntax::ast::{Expr, FuncDecl, Stmt};

/// a name not used anywhere in `text` (case-insensitive word match)
fn fresh_name(base: &str, text: &str) -> String {
    let lt = text.to_ascii_lowercase();
    let used = |n: &str| {
        let n = n.to_ascii_lowercase();
        lt.match_indices(&n).any(|(i, _)| {
            let b = lt.as_bytes();
            let before = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
            let e = i + n.len();
            let after = e >= b.len() || !(b[e].is_ascii_alphanumeric() || b[e] == b'_');
            before && after
        })
    };
    if !used(base) {
        return base.to_string();
    }
    (2..)
        .map(|k| format!("{}{}", base, k))
        .find(|n| !used(n))
        .unwrap()
}

/// a local's name from the expression: `GetTeamNum()` -> TeamNum, `A.Health` -> Health
fn name_for(e: &Expr) -> String {
    let base = match e {
        Expr::Call { callee, .. } => match &**callee {
            Expr::Ident(i) => i.name.clone(),
            Expr::Member { name, .. } => name.name.clone(),
            _ => "Value".into(),
        },
        Expr::Member { name, .. } => name.name.clone(),
        _ => "Value".into(),
    };
    let b = base
        .strip_prefix("Get")
        .filter(|r| {
            r.chars()
                .next()
                .map(|c| c.is_ascii_uppercase())
                .unwrap_or(false)
        })
        .unwrap_or(&base);
    // bFlag keeps its lower-case b
    if b.len() > 1 && b.starts_with('b') && b[1..].starts_with(|c: char| c.is_ascii_uppercase()) {
        return b.to_string();
    }
    let mut c = b.chars();
    match c.next() {
        Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
        None => "Value".into(),
    }
}

impl<'c> Server<'c> {
    pub(super) fn refactor_actions(
        &self,
        f: FileId,
        p: &CodeActionParams,
        out: &mut Vec<CodeActionOrCommand>,
    ) {
        let t = self.text(f);
        let l = Lines::new(&t);
        let raw = l.span(p.range);
        if let Some(a) = self.pull_up(f, &t, raw.start) {
            out.push(a);
        }
        if raw.start >= raw.end {
            return;
        }
        // trim the selection to its code
        let sel_text = &t[raw.start as usize..raw.end as usize];
        let lead = sel_text.len() - sel_text.trim_start().len();
        let trail = sel_text.len() - sel_text.trim_end().len();
        let sel = Span::new(raw.start + lead as u32, raw.end - trail as u32);
        if sel.start >= sel.end {
            return;
        }
        let file = self.ws.parsed(f);
        let Some((fd, _)) = uc_sema::diag::all_funcs(&file).into_iter().find(|(fd, _)| {
            fd.body
                .as_ref()
                .map(|b| b.span.start < sel.start && sel.end < b.span.end)
                .unwrap_or(false)
        }) else {
            return;
        };
        let nl = if t.contains("\r\n") { "\r\n" } else { "\n" };
        if let Some(a) = self.extract_local(f, &t, &l, fd, sel, nl, &p.text_document.uri) {
            out.push(a);
        }
        if let Some(a) = self.extract_function(f, &t, &l, fd, sel, nl, &p.text_document.uri) {
            out.push(a);
        }
    }

    fn line_start(t: &str, off: u32) -> u32 {
        t[..off as usize]
            .rfind('\n')
            .map(|i| i as u32 + 1)
            .unwrap_or(0)
    }
    fn indent_of(t: &str, off: u32) -> String {
        let s = Self::line_start(t, off) as usize;
        t[s..]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect()
    }

    /// where a new `local` line goes: after the last local declaration, else after the `{`
    fn locals_insert(t: &str, fd: &FuncDecl, nl: &str) -> (u32, String) {
        let b = fd.body.as_ref().unwrap();
        let last_local = b
            .stmts
            .iter()
            .filter_map(|s| {
                if let Stmt::Local(v) = s {
                    Some(v.span.end)
                } else {
                    None
                }
            })
            .last();
        let at = match last_local {
            Some(e) => e,
            None => b.span.start + 1,
        };
        // to the end of that line
        let eol = t[at as usize..]
            .find('\n')
            .map(|i| at + i as u32 + 1)
            .unwrap_or(t.len() as u32);
        let ind = match last_local {
            Some(e) => Self::indent_of(t, e),
            None => format!("{}\t", Self::indent_of(t, b.span.start)),
        };
        let _ = nl;
        (eol, ind)
    }

    fn extract_local(
        &self,
        f: FileId,
        t: &str,
        l: &Lines,
        fd: &FuncDecl,
        sel: Span,
        nl: &str,
        uri: &Uri,
    ) -> Option<CodeActionOrCommand> {
        let b = fd.body.as_ref()?;
        // the expression exactly selected, and the innermost statement around it
        let mut found: Option<&Expr> = None;
        let mut stmt: Option<&Stmt> = None;
        for s in &b.stmts {
            each_stmt(s, &mut |st| {
                let sp = st.span();
                if sp.start <= sel.start && sel.end <= sp.end && !matches!(st, Stmt::Block(_)) {
                    stmt = Some(st);
                }
            });
        }
        let st = stmt?;
        // inside a loop header the value would be computed once instead of every pass
        match st {
            Stmt::While { cond, .. }
                if cond.span().start <= sel.start && sel.end <= cond.span().end =>
            {
                return None
            }
            Stmt::For { .. }
            | Stmt::DoUntil { .. }
            | Stmt::ForEach { .. }
            | Stmt::Local(_)
            | Stmt::Case { .. } => return None,
            _ => {}
        }
        uc_sema::lint::each_stmt_expr(std::slice::from_ref(st), &mut |e| {
            each_expr(e, &mut |x| {
                if x.span() == sel {
                    found = Some(x);
                }
            });
        });
        let e = found?;
        // the left side of an assignment is not a value
        let mut is_target = false;
        uc_sema::lint::each_stmt_expr(std::slice::from_ref(st), &mut |x| {
            if let Expr::Binary { op, lhs, .. } = x {
                if op.ends_with('=')
                    && !matches!(op.as_str(), "==" | "!=" | "<=" | ">=")
                    && lhs.span() == sel
                {
                    is_target = true;
                }
            }
        });
        if is_target || matches!(e, Expr::Lit(..)) {
            return None;
        }
        let ty = self.ws.expr_type(f, e)?;
        let tn = match &ty {
            uc_sema::workspace::Ty::Unknown | uc_sema::workspace::Ty::None => return None,
            ty => self.ws.ty_name(ty),
        };
        // clashes count outside the selected expression itself
        let ftext = format!(
            "{} {}",
            &t[fd.span.start as usize..sel.start as usize],
            &t[sel.end as usize..fd.span.end as usize]
        );
        let name = fresh_name(&name_for(e), &ftext);
        let (lat, lind) = Self::locals_insert(t, fd, nl);
        let ss = Self::line_start(t, st.span().start);
        let sind = Self::indent_of(t, st.span().start);
        let expr_text = &t[sel.start as usize..sel.end as usize];
        let pos = |o: u32| l.pos(o);
        let mut edits = vec![
            TextEdit::new(
                Range::new(pos(lat), pos(lat)),
                format!("{}local {} {};{}", lind, tn, name, nl),
            ),
            TextEdit::new(
                Range::new(pos(ss), pos(ss)),
                format!("{}{} = {};{}", sind, name, expr_text, nl),
            ),
            TextEdit::new(l.range(sel), name.clone()),
        ];
        // same line for both inserts would need ordering: the local goes first
        if lat == ss {
            let a = edits.remove(1);
            edits[0].new_text.push_str(&a.new_text);
        }
        Some(CodeActionOrCommand::CodeAction(CodeAction {
            title: format!("Extract local {} ({})", name, tn),
            kind: Some(CodeActionKind::REFACTOR_EXTRACT),
            edit: Some(WorkspaceEdit {
                changes: Some([(uri.clone(), edits)].into_iter().collect()),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }

    fn extract_function(
        &self,
        f: FileId,
        t: &str,
        l: &Lines,
        fd: &FuncDecl,
        sel: Span,
        nl: &str,
        uri: &Uri,
    ) -> Option<CodeActionOrCommand> {
        let b = fd.body.as_ref()?;
        // whole consecutive statements of one statement list
        // a statement's span may stop before its `;`
        let ends_at = |s: &Stmt| {
            let e = s.span().end as usize;
            e <= sel.end as usize
                && t[e..sel.end as usize]
                    .chars()
                    .all(|c| c == ';' || c.is_whitespace())
        };
        fn find<'a>(
            stmts: &'a [Stmt],
            sel: Span,
            ends_at: &dyn Fn(&Stmt) -> bool,
        ) -> Option<&'a [Stmt]> {
            let i = stmts.iter().position(|s| s.span().start == sel.start);
            if let Some(i) = i {
                if let Some(j) = stmts[i..].iter().position(|s| ends_at(s)) {
                    return Some(&stmts[i..=i + j]);
                }
            }
            for s in stmts {
                if s.span().start <= sel.start && sel.end <= s.span().end {
                    let mut inner: Option<&'a [Stmt]> = None;
                    match s {
                        Stmt::Block(bl) => inner = find(&bl.stmts, sel, ends_at),
                        Stmt::If { then, els, .. } => {
                            inner =
                                find(std::slice::from_ref(&**then), sel, ends_at).or_else(|| {
                                    els.as_ref().and_then(|e| {
                                        find(std::slice::from_ref(&**e), sel, ends_at)
                                    })
                                })
                        }
                        Stmt::While { body, .. }
                        | Stmt::DoUntil { body, .. }
                        | Stmt::For { body, .. }
                        | Stmt::ForEach { body, .. } => {
                            inner = find(std::slice::from_ref(&**body), sel, ends_at)
                        }
                        Stmt::Switch { body, .. } => inner = find(body, sel, ends_at),
                        _ => {}
                    }
                    if inner.is_some() {
                        return inner;
                    }
                }
            }
            None
        }
        let stmts = find(&b.stmts, sel, &ends_at)?;
        // statements that leave the function or the loop cannot move
        let mut blocked = false;
        for s in stmts {
            each_stmt(s, &mut |x| {
                if matches!(
                    x,
                    Stmt::Return { .. }
                        | Stmt::Local(_)
                        | Stmt::Case { .. }
                        | Stmt::Label(_)
                        | Stmt::Goto { .. }
                ) {
                    blocked = true;
                }
            });
            // break/continue directly in the selection (not inside a loop of its own)
            if matches!(s, Stmt::Break(_) | Stmt::Continue(_)) {
                blocked = true;
            }
        }
        if blocked {
            return None;
        }
        // locals and parameters the statements use become parameters; written ones are `out`
        let mut used: Vec<(Span, String)> = vec![]; // (declaration span, name)
        let mut written: HashSet<u32> = HashSet::new();
        self.ws.occurrences(f, Some(sel), &mut |o| {
            if let Some(Sym::Local { decl, .. }) = o.sym {
                if sel.start <= o.span.start
                    && o.span.end <= sel.end
                    && !used.iter().any(|(d, _)| *d == decl)
                {
                    used.push((
                        decl,
                        t[o.span.start as usize..o.span.end as usize].to_string(),
                    ));
                }
            }
        });
        for s in stmts {
            uc_sema::lint::each_stmt_expr(std::slice::from_ref(s), &mut |x| {
                if let Expr::Binary { op, lhs, .. } = x {
                    if op.ends_with('=') && !matches!(op.as_str(), "==" | "!=" | "<=" | ">=") {
                        let mut root = &**lhs;
                        while let Expr::Member { obj, .. } | Expr::Index { obj, .. } = root {
                            root = obj;
                        }
                        if let Expr::Ident(i) = root {
                            written.insert(i.span.start);
                        }
                    }
                }
            });
        }
        // which declarations are written
        let mut written_decls: HashSet<Span> = HashSet::new();
        self.ws.occurrences(f, Some(sel), &mut |o| {
            if let Some(Sym::Local { decl, .. }) = o.sym {
                if written.contains(&o.span.start) {
                    written_decls.insert(decl);
                }
            }
        });
        // the type text of each declaration
        let ty_of = |decl: Span| -> Option<String> {
            for p in &fd.params {
                if p.name.span == decl {
                    return Some(
                        t[p.ty.span().start as usize..p.ty.span().end as usize].to_string(),
                    );
                }
            }
            for s in &b.stmts {
                if let Stmt::Local(v) = s {
                    if v.names.iter().any(|n| n.name.span == decl) {
                        let dim = v
                            .names
                            .iter()
                            .find(|n| n.name.span == decl)
                            .and_then(|n| n.dim);
                        if dim.is_some() {
                            return None; // static arrays cannot be passed
                        }
                        return Some(
                            t[v.ty.span().start as usize..v.ty.span().end as usize].to_string(),
                        );
                    }
                }
            }
            None
        };
        let mut params = vec![];
        let mut args = vec![];
        for (decl, name) in &used {
            let ty = ty_of(*decl)?;
            let out = written_decls.contains(decl);
            params.push(format!("{}{} {}", if out { "out " } else { "" }, ty, name));
            args.push(name.clone());
        }
        let class_text = &t[..];
        let fname = fresh_name("NewFunction", class_text);
        let ind = Self::indent_of(t, fd.span.start);
        let first_ind = Self::indent_of(t, stmts[0].span().start);
        let block_start = Self::line_start(t, stmts[0].span().start);
        let block_end = {
            let e = stmts.last().unwrap().span().end as usize;
            t[e..].find('\n').map(|i| e + i + 1).unwrap_or(t.len())
        };
        let body: String = t[block_start as usize..block_end]
            .split_inclusive('\n')
            .map(|line| {
                let line = line.strip_prefix(first_ind.as_str()).unwrap_or(line);
                if line.trim().is_empty() {
                    line.trim_start_matches([' ', '\t']).to_string()
                } else {
                    format!("{}\t{}", ind, line)
                }
            })
            .collect();
        let simulated = if fd.specs.iter().any(|s| s.is("simulated")) {
            "simulated "
        } else {
            ""
        };
        let mut func = format!(
            "{nl}{ind}{simulated}function {fname}({}){nl}{ind}{{{nl}{body}",
            params.join(", ")
        );
        if !func.ends_with('\n') {
            func.push_str(nl);
        }
        func.push_str(&format!("{ind}}}{nl}"));
        let fend = {
            let e = fd.span.end as usize;
            t[e..].find('\n').map(|i| e + i + 1).unwrap_or(t.len()) as u32
        };
        let call = format!("{}({});", fname, args.join(", "));
        let edits = vec![
            TextEdit::new(l.range(Span::new(stmts[0].span().start, sel.end)), call),
            TextEdit::new(Range::new(l.pos(fend), l.pos(fend)), func),
        ];
        Some(CodeActionOrCommand::CodeAction(CodeAction {
            title: format!("Extract function {}", fname),
            kind: Some(CodeActionKind::REFACTOR_EXTRACT),
            edit: Some(WorkspaceEdit {
                changes: Some([(uri.clone(), edits)].into_iter().collect()),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }

    /// "Move X up to Parent": a class-level function on the cursor's header moves to the parent
    /// class when its body uses nothing declared in this class
    fn pull_up(&self, f: FileId, t: &str, at: u32) -> Option<CodeActionOrCommand> {
        use uc_syntax::ast::Item;
        let c = self.ws.class_of(f)?;
        let file = self.ws.parsed(f);
        let fd = file.items.iter().find_map(|it| match it {
            Item::Function(fd) if fd.header.start <= at && at <= fd.header.end => Some(fd),
            _ => None,
        })?;
        let parent = c.parent.clone()?;
        let pf = self.ws.class_file(&parent)?;
        if self.ws.is_engine_file(pf) {
            return None;
        }
        let pc = self.ws.class_of(pf)?;
        if pc
            .funcs
            .iter()
            .any(|g| g.lname == fd.name.lower() && g.state.is_none())
        {
            return None; // the parent has its own version: this is an override
        }
        // everything the function uses must exist in the parent already
        let mut own = false;
        self.ws.occurrences(f, Some(fd.span), &mut |o| {
            if fd.name.span == o.span {
                return;
            }
            match o.sym {
                Some(
                    Sym::Var(sf, _)
                    | Sym::Func(sf, _)
                    | Sym::Const(sf, _)
                    | Sym::Struct(sf, _)
                    | Sym::Enum(sf, _)
                    | Sym::State(sf, _),
                ) if sf == f => own = true,
                Some(Sym::EnumValue(sf, _, _) | Sym::Field(sf, _, _)) if sf == f => own = true,
                _ => {}
            }
        });
        if own {
            return None;
        }
        // whole lines of the function, with its doc comment
        let start = Self::line_start(
            t,
            fd.doc
                .map(|d| d.start.min(fd.span.start))
                .unwrap_or(fd.span.start),
        );
        let end = {
            let e = fd.span.end as usize;
            t[e..].find('\n').map(|i| e + i + 1).unwrap_or(t.len()) as u32
        };
        let mut text = t[start as usize..end as usize].to_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        // in the parent: before defaultproperties, else at the end
        let pt = self.text(pf);
        let pl = Lines::new(&pt);
        let pfile = self.ws.parsed(pf);
        let at = pfile
            .items
            .iter()
            .find_map(|it| {
                if let Item::Defaults(d) = it {
                    Some(Self::line_start(&pt, d.span.start))
                } else {
                    None
                }
            })
            .unwrap_or(pt.len() as u32);
        let pnl = if pt.contains("\r\n") { "\r\n" } else { "\n" };
        let text = text.replace("\r\n", "\n").replace('\n', pnl);
        let lead = if at as usize == pt.len() && !pt.ends_with('\n') {
            pnl.to_string()
        } else {
            String::new()
        };
        let l = Lines::new(t);
        let uri = path_to_uri(&self.ws.file(f).path);
        let puri = path_to_uri(&self.ws.file(pf).path);
        let mut changes = HashMap::new();
        changes.insert(
            uri,
            vec![TextEdit::new(l.range(Span::new(start, end)), String::new())],
        );
        changes.insert(
            puri,
            vec![TextEdit::new(
                Range::new(pl.pos(at), pl.pos(at)),
                format!("{}{}{}", lead, text, pnl),
            )],
        );
        Some(CodeActionOrCommand::CodeAction(CodeAction {
            title: format!("Move {} up to {}", fd.name.name, pc.name),
            kind: Some(CodeActionKind::REFACTOR),
            edit: Some(WorkspaceEdit {
                changes: Some(changes),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }
}
