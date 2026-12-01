//! Refactoring code actions.
//!
//! * Fold base class into this class: `C extends B extends A` becomes `C extends A` with B's
//!   declarations, functions, states, replication and defaults copied into C. Functions C
//!   overrides are dropped unless C reaches them through `Super`, in which case they are kept
//!   under the name `B_Func` and those `Super` calls are redirected. B itself is left in place.
//! * Remove redundant override: delete a function that only forwards to `Super` unchanged.

use std::collections::HashSet;
use uc_sema::{FileId, Workspace};
use uc_syntax::ast::*;

pub struct Edit {
    pub file: FileId,
    pub span: Span,
    pub text: String,
}

fn slice(t: &str, s: Span) -> &str {
    t.get(s.start as usize..s.end as usize).unwrap_or("")
}

/// start of the item's leading doc comment (so it moves with the item)
fn with_doc(start: u32, doc: Option<Span>) -> u32 {
    doc.map(|d| d.start.min(start)).unwrap_or(start)
}

pub fn visit_stmts(v: &[Stmt], f: &mut dyn FnMut(&Expr)) {
    for s in v {
        visit_stmt(s, f);
    }
}

fn visit_stmt(s: &Stmt, f: &mut dyn FnMut(&Expr)) {
    match s {
        Stmt::Expr(e) => visit_expr(e, f),
        Stmt::Block(b) => visit_stmts(&b.stmts, f),
        Stmt::If {
            cond, then, els, ..
        } => {
            visit_expr(cond, f);
            visit_stmt(then, f);
            if let Some(e) = els {
                visit_stmt(e, f);
            }
        }
        Stmt::While { cond, body, .. } => {
            visit_expr(cond, f);
            visit_stmt(body, f);
        }
        Stmt::DoUntil { body, cond, .. } => {
            visit_stmt(body, f);
            if let Some(c) = cond {
                visit_expr(c, f);
            }
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
            ..
        } => {
            for e in [init, cond, step].into_iter().flatten() {
                visit_expr(e, f);
            }
            visit_stmt(body, f);
        }
        Stmt::ForEach { iter, body, .. } => {
            visit_expr(iter, f);
            visit_stmt(body, f);
        }
        Stmt::Switch { expr, body, .. } => {
            visit_expr(expr, f);
            visit_stmts(body, f);
        }
        Stmt::Case { value: Some(e), .. }
        | Stmt::Return { value: Some(e), .. }
        | Stmt::Goto { label: e, .. }
        | Stmt::Assert { cond: e, .. } => visit_expr(e, f),
        _ => {}
    }
}

pub fn visit_expr(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    match e {
        Expr::Call { callee, args, .. } => {
            visit_expr(callee, f);
            for a in args.iter().flatten() {
                visit_expr(a, f);
            }
        }
        Expr::Member { obj, .. } => visit_expr(obj, f),
        Expr::Index { obj, index, .. } => {
            visit_expr(obj, f);
            visit_expr(index, f);
        }
        Expr::Unary { expr, .. } => visit_expr(expr, f),
        Expr::Binary { lhs, rhs, .. } => {
            visit_expr(lhs, f);
            visit_expr(rhs, f);
        }
        Expr::Ternary { cond, a, b, .. } => {
            visit_expr(cond, f);
            visit_expr(a, f);
            visit_expr(b, f);
        }
        Expr::New {
            outer,
            class,
            template,
            ..
        } => {
            for o in outer.iter().flatten() {
                visit_expr(o, f);
            }
            visit_expr(class, f);
            if let Some(t) = template {
                visit_expr(t, f);
            }
        }
        Expr::MetaCast { expr, .. } => visit_expr(expr, f),
        _ => {}
    }
}

/// every `Super[ (X) ].Name` in a function list: (member span, explicit class/state, name, state)
fn super_calls(file: &File) -> Vec<(Span, Option<String>, String, Option<String>)> {
    let mut out = vec![];
    let scan = |stmts: &[Stmt], state: Option<String>, out: &mut Vec<_>| {
        visit_stmts(stmts, &mut |e| {
            if let Expr::Member { obj, name, span } = e {
                if let Expr::Super { class, .. } = &**obj {
                    out.push((
                        *span,
                        class.as_ref().map(|c| c.name.clone()),
                        name.name.clone(),
                        state.clone(),
                    ));
                }
            }
        });
    };
    for it in &file.items {
        match it {
            Item::Function(fd) => {
                if let Some(b) = &fd.body {
                    scan(&b.stmts, None, &mut out);
                }
            }
            Item::State(sd) => {
                let st = Some(sd.name.lower());
                for fd in &sd.functions {
                    if let Some(b) = &fd.body {
                        scan(&b.stmts, st.clone(), &mut out);
                    }
                }
                scan(&sd.code, st.clone(), &mut out);
            }
            _ => {}
        }
    }
    out
}

pub struct FoldPlan {
    pub edits: Vec<Edit>,
    pub summary: String,
}

/// Check whether folding is possible without computing it (for listing the action).
pub fn can_fold(ws: &Workspace, cf: FileId) -> Result<(FileId, String, String), String> {
    let c = ws.class_of(cf).ok_or("not a class")?;
    let pl = c.parent.clone().ok_or("class has no parent")?;
    let bf = ws
        .class_file(&pl)
        .ok_or("parent class not found in the workspace")?;
    let b = ws.class_of(bf).unwrap();
    if b.parent.is_none() {
        return Err(format!("{} has no parent to re-parent onto", b.name));
    }
    if b.interface || c.interface {
        return Err("interfaces can't be folded".into());
    }
    if b.modifiers
        .iter()
        .any(|m| m == "native" || m == "nativereplication")
    {
        return Err(format!("{} is a native (C++) class", b.name));
    }
    if ws
        .parsed(bf)
        .items
        .iter()
        .any(|i| matches!(i, Item::CppText(_)))
    {
        return Err(format!("{} has cpptext", b.name));
    }
    Ok((bf, b.name.clone(), c.name.clone()))
}

pub fn fold_base(ws: &Workspace, cf: FileId) -> Result<FoldPlan, String> {
    let (bf, bname, cname) = can_fold(ws, cf)?;
    let c = ws.class_of(cf).unwrap();
    let b = ws.class_of(bf).unwrap();
    let ct = ws.file(cf).text.clone();
    let bt = ws.file(bf).text.clone();
    let cast = ws.parsed(cf);
    let bast = ws.parsed(bf);
    let ccd = cast.class.as_ref().ok_or("no class declaration")?;
    let bcd = bast.class.as_ref().ok_or("no class declaration in base")?;
    let mut edits: Vec<Edit> = vec![];
    let mut notes: Vec<String> = vec![];
    let mut add = |span: Span, text: String| {
        edits.push(Edit {
            file: cf,
            span,
            text,
        })
    };

    // 1. re-parent
    let cp = ccd.parent.as_ref().ok_or("no extends clause")?;
    let new_parent = bcd.parent.as_ref().ok_or("base has no parent")?;
    let np = match &bcd.parent_package {
        Some(p) => format!("{}.{}", p.name, new_parent.name),
        None => new_parent.name.clone(),
    };
    let pspan = match &ccd.parent_package {
        Some(p) => p.span.to(cp.span),
        None => cp.span,
    };
    add(pspan, np.clone());
    // `within` is inherited: C must declare it once B is gone from its chain
    if ccd.within.is_none() {
        if let Some(w) = &bcd.within {
            add(
                Span::new(pspan.end, pspan.end),
                format!(" within {}", w.name),
            );
        }
    }

    // 2. class modifiers B has and C lacks (except ones that are not inherited)
    let skip = [
        "abstract",
        "native",
        "nativereplication",
        "noexport",
        "nativeonly",
    ];
    let cmods: HashSet<String> = ccd.modifiers.iter().map(|m| m.name.lower()).collect();
    let mut extra_mods = vec![];
    for m in &bcd.modifiers {
        let l = m.name.lower();
        if skip.contains(&l.as_str()) || cmods.contains(&l) {
            continue;
        }
        if (l == "placeable" || l == "notplaceable")
            && (cmods.contains("placeable") || cmods.contains("notplaceable"))
        {
            continue;
        }
        let s = m
            .args_span
            .map(|a| m.name.span.to(a))
            .unwrap_or(m.name.span);
        extra_mods.push(slice(&bt, s).to_string());
    }
    if !extra_mods.is_empty() {
        let semi = ccd.span.end.saturating_sub(1);
        add(
            Span::new(semi, semi),
            format!("\n\t{}", extra_mods.join("\n\t")),
        );
    }

    // 3. which of B's functions C still reaches through Super (they get kept as B_Name)
    let mut via_super: HashSet<usize> = HashSet::new();
    let mut super_rewrites: Vec<(Span, usize)> = vec![];
    let mut explicit_fix: Vec<Span> = vec![];
    for (span, explicit, name, state) in super_calls(&cast) {
        let target = ws.super_func(
            &c.lname,
            state.as_deref(),
            explicit.as_deref(),
            &name.to_ascii_lowercase(),
        );
        if let Some((tf, ti)) = target {
            if tf == bf {
                let tstate = b.funcs[ti].state.clone();
                if tstate.is_some() && tstate != state {
                    notes.push(format!(
                        "Super.{} in {} reaches {}'s state {} version; check it by hand",
                        name,
                        state.as_deref().unwrap_or("global code"),
                        bname,
                        tstate.unwrap()
                    ));
                    continue;
                }
                via_super.insert(ti);
                super_rewrites.push((span, ti));
                continue;
            }
        }
        if explicit
            .as_deref()
            .map(|x| x.eq_ignore_ascii_case(&bname))
            .unwrap_or(false)
        {
            explicit_fix.push(span);
        }
    }
    let renamed = |i: usize| format!("{}_{}", bname, b.funcs[i].name);
    for (span, ti) in &super_rewrites {
        add(*span, renamed(*ti));
    }
    // `Super(B).X` that reaches above B: plain Super now
    for span in explicit_fix {
        let t = slice(&ct, span);
        if let Some(dot) = t.rfind('.') {
            add(
                Span::new(span.start, span.start + dot as u32),
                "Super".into(),
            );
        }
    }

    // helper: text of one of B's functions, optionally renamed
    let func_text = |fd: &FuncDecl, rename: Option<String>| -> String {
        let start = with_doc(fd.span.start, fd.doc);
        let mut t = slice(&bt, Span::new(start, fd.span.end)).to_string();
        if let Some(n) = rename {
            let a = (fd.name.span.start - start) as usize;
            let e = (fd.name.span.end - start) as usize;
            t.replace_range(a..e, &n);
        }
        t
    };
    let bfunc_idx = |fd: &FuncDecl, state: Option<&str>| b.func(state, &fd.name.lower());

    // 4. collect B's items to copy
    let mut top: Vec<String> = vec![];
    let (mut n_copied, mut n_dropped, mut n_renamed) = (0, 0, 0);
    let cstates: Vec<&StateDecl> = cast
        .items
        .iter()
        .filter_map(|i| {
            if let Item::State(s) = i {
                Some(s)
            } else {
                None
            }
        })
        .collect();
    let c_has_auto = cstates.iter().any(|s| s.specs.iter().any(|x| x.is("auto")));
    for it in &bast.items {
        match it {
            Item::Var(v) => {
                if v.names.iter().any(|n| c.var(&n.name.lower()).is_some()) {
                    notes.push(format!(
                        "variable {} exists in both classes; kept {}'s",
                        v.names[0].name.name, cname
                    ));
                    continue;
                }
                top.push(
                    slice(&bt, Span::new(with_doc(v.span.start, v.doc), v.span.end)).to_string(),
                );
            }
            Item::Struct(s) => top.push(format!(
                "{};",
                slice(&bt, Span::new(with_doc(s.span.start, s.doc), s.span.end))
                    .trim_end_matches(';')
            )),
            Item::Enum(e) => top.push(format!(
                "{};",
                slice(&bt, Span::new(with_doc(e.span.start, e.doc), e.span.end))
                    .trim_end_matches(';')
            )),
            Item::Const(k) => top
                .push(slice(&bt, Span::new(with_doc(k.span.start, k.doc), k.span.end)).to_string()),
            Item::Function(fd) => {
                let Some(bi) = bfunc_idx(fd, None) else {
                    continue;
                };
                // Super calls are non-virtual: they get their own renamed copy
                if via_super.contains(&bi) {
                    top.push(func_text(fd, Some(renamed(bi))));
                    n_renamed += 1;
                }
                if c.func(None, &fd.name.lower()).is_some() {
                    if !via_super.contains(&bi) {
                        n_dropped += 1;
                    }
                } else {
                    top.push(func_text(fd, None));
                    n_copied += 1;
                }
            }
            Item::State(bs) => {
                let sl = bs.name.lower();
                match cstates.iter().find(|s| s.name.lower() == sl) {
                    None => {
                        let mut t =
                            slice(&bt, Span::new(with_doc(bs.span.start, bs.doc), bs.span.end))
                                .to_string();
                        if c_has_auto && bs.specs.iter().any(|x| x.is("auto")) {
                            t = t.replacen("auto ", "", 1);
                            notes.push(format!(
                                "state {} was auto in {}; {} already has an auto state",
                                bs.name.name, bname, cname
                            ));
                        }
                        top.push(t);
                        n_copied += bs.functions.len();
                    }
                    Some(cs) => {
                        // merge into C's state
                        let mut inner: Vec<String> = vec![];
                        for fd in &bs.functions {
                            let Some(bi) = bfunc_idx(fd, Some(&sl)) else {
                                continue;
                            };
                            if via_super.contains(&bi) {
                                inner.push(func_text(fd, Some(renamed(bi))));
                                n_renamed += 1;
                            }
                            if cs
                                .functions
                                .iter()
                                .any(|x| x.name.lower() == fd.name.lower())
                            {
                                if !via_super.contains(&bi) {
                                    n_dropped += 1;
                                }
                            } else {
                                inner.push(func_text(fd, None));
                                n_copied += 1;
                            }
                        }
                        if cs.code.is_empty() && !bs.code.is_empty() {
                            let s = bs.code.first().unwrap().span().start;
                            // up to the state's closing brace, so the last statement keeps its ';'
                            let e = bs
                                .body
                                .end
                                .saturating_sub(1)
                                .max(bs.code.last().unwrap().span().end);
                            // labels sit before their statements; include from the first label
                            let ls = bs.labels.first().map(|l| l.span.start.min(s)).unwrap_or(s);
                            inner.push(slice(&bt, Span::new(ls, e)).to_string());
                        }
                        if cs.parent.is_none() {
                            if let Some(p) = &bs.parent {
                                add(
                                    Span::new(cs.name.span.end, cs.name.span.end),
                                    format!(" extends {}", p.name),
                                );
                            }
                        }
                        if bs.specs.iter().any(|x| x.is("auto")) && !c_has_auto {
                            add(Span::new(cs.span.start, cs.span.start), "auto ".into());
                        }
                        if !bs.ignores.is_empty() {
                            let missing: Vec<&str> = bs
                                .ignores
                                .iter()
                                .filter(|i| !cs.ignores.iter().any(|x| x.is(&i.name)))
                                .map(|i| i.name.as_str())
                                .collect();
                            if !missing.is_empty() {
                                if cs.ignores.is_empty() {
                                    inner.insert(0, format!("ignores {};", missing.join(", ")));
                                } else {
                                    notes.push(format!(
                                        "state {}: add ignores {} by hand",
                                        cs.name.name,
                                        missing.join(", ")
                                    ));
                                }
                            }
                        }
                        if !inner.is_empty() {
                            let close = cs.body.end.saturating_sub(1);
                            add(
                                Span::new(close, close),
                                format!(
                                    "\n\t// folded from {}\n\t{}\n",
                                    bname,
                                    inner.join("\n\n\t")
                                ),
                            );
                        }
                    }
                }
            }
            Item::Replication(br) => {
                let body = slice(&bt, br.span);
                let (Some(a), Some(z)) = (body.find('{'), body.rfind('}')) else {
                    continue;
                };
                let inner = body[a + 1..z].trim().to_string();
                match cast.items.iter().find_map(|i| {
                    if let Item::Replication(r) = i {
                        Some(r)
                    } else {
                        None
                    }
                }) {
                    Some(cr) => {
                        let ctext = slice(&ct, cr.span);
                        if let Some(cz) = ctext.rfind('}') {
                            let at = cr.span.start + cz as u32;
                            add(
                                Span::new(at, at),
                                format!("\t// folded from {}\n\t{}\n", bname, inner),
                            );
                        }
                    }
                    None => top.push(format!("replication\n{{\n\t{}\n}}", inner)),
                }
            }
            Item::Defaults(_) | Item::CppText(_) => {}
        }
    }

    // 5. defaults: B's lines go first in C's block (later lines win), subobject overrides merged
    let bdef = bast.items.iter().find_map(|i| {
        if let Item::Defaults(d) = i {
            Some(d)
        } else {
            None
        }
    });
    let cdef = cast.items.iter().find_map(|i| {
        if let Item::Defaults(d) = i {
            Some(d)
        } else {
            None
        }
    });
    if let Some(bd) = bdef {
        let bbody = slice(&bt, bd.body);
        let (Some(a), Some(z)) = (bbody.find('{'), bbody.rfind('}')) else {
            return Err("can't read base defaults".into());
        };
        let inner_start = bd.body.start + a as u32 + 1;
        let inner_end = bd.body.start + z as u32;
        // insertions into B's text: C's subobject overrides appended inside B's matching block
        let mut ins: Vec<(u32, String)> = vec![];
        let mut b_lines: HashSet<String> = HashSet::new();
        for e in &bd.entries {
            if let DefaultEntry::Prop { span, .. } = e {
                b_lines.insert(
                    slice(&bt, *span)
                        .split_whitespace()
                        .collect::<String>()
                        .to_ascii_lowercase(),
                );
            }
        }
        if let Some(cd) = cdef {
            for e in &cd.entries {
                match e {
                    DefaultEntry::SubObject {
                        class: None,
                        name: Some(n),
                        entries,
                        span,
                    } => {
                        let Some((bspan, _)) = bd.entries.iter().find_map(|be| match be {
                            DefaultEntry::SubObject {
                                name: Some(bn),
                                span: bs,
                                ..
                            } if bn.is(&n.name) => Some((*bs, ())),
                            _ => None,
                        }) else {
                            continue;
                        };
                        // inner lines of C's override
                        let (Some(fe), Some(le)) = (entries.first(), entries.last()) else {
                            add(*span, String::new());
                            continue;
                        };
                        let fs = match fe {
                            DefaultEntry::Prop { span, .. }
                            | DefaultEntry::SubObject { span, .. } => span.start,
                        };
                        let ls = match le {
                            DefaultEntry::Prop { span, .. }
                            | DefaultEntry::SubObject { span, .. } => span.end,
                        };
                        let btext = slice(&bt, bspan);
                        if let Some(endpos) = btext.to_ascii_lowercase().rfind("end object") {
                            ins.push((
                                bspan.start + endpos as u32,
                                format!(
                                    "// from {}:\n\t\t{}\n\t",
                                    cname,
                                    slice(&ct, Span::new(fs, ls))
                                ),
                            ));
                            add(
                                *span,
                                format!(
                                    "// Begin Object Name={} merged into the folded block above",
                                    n.name
                                ),
                            );
                        }
                    }
                    DefaultEntry::Prop { span, .. } => {
                        let key = slice(&ct, *span)
                            .split_whitespace()
                            .collect::<String>()
                            .to_ascii_lowercase();
                        // identical array adds would now run twice
                        if key.contains(".add(") && b_lines.contains(&key) {
                            add(*span, String::new());
                        }
                    }
                    _ => {}
                }
            }
        }
        ins.sort_by_key(|x| std::cmp::Reverse(x.0));
        let mut body = slice(&bt, Span::new(inner_start, inner_end)).to_string();
        for (at, t) in ins {
            let rel = (at - inner_start) as usize;
            body.insert_str(rel, &t);
        }
        let body = body.trim_matches(|c| c == '\n' || c == '\r').to_string();
        match cdef {
            Some(cd) => {
                let ctext = slice(&ct, cd.body);
                if let Some(a) = ctext.find('{') {
                    let at = cd.body.start + a as u32 + 1;
                    add(Span::new(at, at), format!("\n\t// ---- folded from {} (later lines below override these) ----\n{}\n\t// ---- end of {} ----\n", bname, body, bname));
                }
            }
            None => top.push(format!("defaultproperties\n{{\n{}\n}}", body)),
        }
    }

    // 6. everything that goes after C's class declaration
    let ext_refs = ws
        .references(&uc_sema::Sym::Class(bf))
        .into_iter()
        .filter(|(f, _, d)| !*d && *f != bf && *f != cf)
        .count();
    let others: Vec<String> = ws
        .children(&b.lname)
        .iter()
        .filter(|x| **x != cf)
        .filter_map(|x| ws.class_of(*x).map(|c| c.name.clone()))
        .collect();
    let mut header = format!("\n\n//=============================================================================\n// Folded from {} ({}), which {} now skips.\n", bname, ws.file(bf).path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), cname);
    header.push_str(&format!("// {} functions copied, {} kept as {}_* because {} calls them through Super, {} dropped (overridden here).\n", n_copied, n_renamed, bname, cname, n_dropped));
    if ext_refs > 0 {
        header.push_str(&format!("// NOTE: {} other places refer to {} (casts, class'{}', IsA); {} objects no longer pass them.\n", ext_refs, bname, bname, cname));
    }
    if !others.is_empty() {
        header.push_str(&format!(
            "// {} stays: still extended by {}.\n",
            bname,
            others
                .iter()
                .take(6)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for n in &notes {
        header.push_str(&format!("// TODO: {}\n", n));
    }
    header.push_str(
        "//=============================================================================\n\n",
    );
    let after = ccd.span.end;
    if !top.is_empty() || !notes.is_empty() {
        add(
            Span::new(after, after),
            format!("{}{}\n", header, top.join("\n\n")),
        );
    }
    let summary = format!(
        "{} now extends {}: {} functions copied, {} renamed {}_*, {} dropped{}",
        cname,
        np,
        n_copied,
        n_renamed,
        bname,
        n_dropped,
        if ext_refs > 0 {
            format!("; {} references to {} elsewhere", ext_refs, bname)
        } else {
            String::new()
        }
    );
    Ok(FoldPlan { edits, summary })
}

/// Delete a redundant override (with its doc comment and the line it sits on).
pub fn remove_function(ws: &Workspace, f: FileId, fd: &FuncDecl) -> Edit {
    let text = &ws.file(f).text;
    let mut s = with_doc(fd.span.start, fd.doc) as usize;
    let mut e = fd.span.end as usize;
    let b = text.as_bytes();
    while s > 0 && (b[s - 1] == b' ' || b[s - 1] == b'\t') {
        s -= 1;
    }
    while e < b.len() && (b[e] == b' ' || b[e] == b'\t' || b[e] == b'\r') {
        e += 1;
    }
    if e < b.len() && b[e] == b'\n' {
        e += 1;
    }
    Edit {
        file: f,
        span: Span::new(s as u32, e as u32),
        text: String::new(),
    }
}
