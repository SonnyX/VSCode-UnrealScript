//! Read-only features: hover, completion, symbols, semantic tokens, folding, type hierarchy.

use crate::conv::{path_to_uri, Lines};
use lsp_types::*;
use uc_sema::{FileId, Probe, Sym, Ty, Workspace};
use uc_syntax::ast::{self, Span};

pub fn clean_doc(raw: &str) -> String {
    let mut lines = vec![];
    for l in raw.lines() {
        let mut t = l.trim();
        for p in ["/**", "/*", "///", "//"] {
            if let Some(r) = t.strip_prefix(p) {
                t = r;
                break;
            }
        }
        t = t.strip_suffix("*/").unwrap_or(t);
        let t = t.trim_start_matches('*').trim();
        if t.chars()
            .all(|c| c == '*' || c == '=' || c == '-' || c == '/' || c == '\\')
            && !t.is_empty()
        {
            continue;
        }
        lines.push(t.to_string());
    }
    while lines.first().map(|l| l.is_empty()).unwrap_or(false) {
        lines.remove(0);
    }
    while lines.last().map(|l| l.is_empty()).unwrap_or(false) {
        lines.pop();
    }
    lines.join("\n")
}

fn text_of(ws: &Workspace, f: FileId, s: Span) -> String {
    ws.file(f)
        .text
        .get(s.start as usize..s.end as usize)
        .unwrap_or("")
        .to_string()
}

fn doc_of(ws: &Workspace, f: FileId, d: Option<Span>) -> String {
    d.map(|d| clean_doc(&text_of(ws, f, d))).unwrap_or_default()
}

/// declaration header without the body, whitespace collapsed
fn squash(s: &str) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

pub fn class_label(ws: &Workspace, f: FileId) -> String {
    ws.class_of(f)
        .map(|c| format!("{}.{}", ws.file(f).package, c.name))
        .unwrap_or_default()
}

pub fn sym_signature(ws: &Workspace, s: &Sym, ty: Option<&Ty>) -> String {
    match s {
        Sym::Class(f) => {
            let c = ws.class_of(*f).unwrap();
            squash(&text_of(ws, *f, c.span))
        }
        Sym::Var(f, i) => {
            let v = &ws.class_of(*f).unwrap().vars[*i as usize];
            let decl = squash(&text_of(ws, *f, v.span));
            // `var int A, B;` -> show the whole declaration
            decl.trim_end_matches(';').to_string()
        }
        Sym::Func(f, i) => {
            let fs = &ws.class_of(*f).unwrap().funcs[*i as usize];
            squash(&text_of(ws, *f, fs.header))
        }
        Sym::Const(f, i) => {
            let k = &ws.class_of(*f).unwrap().consts[*i as usize];
            format!("const {} = {}", k.name, k.value)
        }
        Sym::State(f, i) => {
            let s = &ws.class_of(*f).unwrap().states[*i as usize];
            let mut h = String::new();
            for sp in &s.specs {
                h.push_str(sp);
                h.push(' ');
            }
            h.push_str("state ");
            h.push_str(&s.name);
            if let Some(p) = &s.parent {
                h.push_str(" extends ");
                h.push_str(p);
            }
            h
        }
        Sym::Struct(f, i) => {
            let s = ws.struct_sym(*f, *i);
            let mut h = format!("struct {}", s.name);
            if let Some(p) = &s.parent {
                h.push_str(&format!(" extends {}", p));
            }
            h.push_str(" {\n");
            for fl in s.fields.iter().take(40) {
                let ty = ws.ty_name(&ws.resolve_type(&ws.class_of(*f).unwrap().lname, &fl.ty));
                h.push_str(&format!(
                    "    var {} {}{};\n",
                    ty,
                    fl.name,
                    if fl.dim { "[]" } else { "" }
                ));
            }
            if s.fields.len() > 40 {
                h.push_str(&format!("    // ... {} more\n", s.fields.len() - 40));
            }
            h.push('}');
            h
        }
        Sym::Enum(f, i) => {
            let e = ws.enum_sym(*f, *i);
            let vals: Vec<&str> = e.values.iter().map(|v| v.0.as_str()).collect();
            if vals.len() <= 12 {
                format!("enum {} {{ {} }}", e.name, vals.join(", "))
            } else {
                format!(
                    "enum {} {{ {}, ... ({} values) }}",
                    e.name,
                    vals[..12].join(", "),
                    vals.len()
                )
            }
        }
        Sym::Field(f, s, i) => {
            let st = ws.struct_sym(*f, *s);
            let fl = &st.fields[*i as usize];
            let ty = ws.ty_name(&ws.resolve_type(&ws.class_of(*f).unwrap().lname, &fl.ty));
            format!("var {} {}.{}", ty, st.name, fl.name)
        }
        Sym::EnumValue(f, e, v) => {
            let en = ws.enum_sym(*f, *e);
            match en.values.get(*v as usize) {
                Some((n, _)) => format!("{}.{} = {}", en.name, n, v),
                None => format!("{}_MAX = {}", en.name, v),
            }
        }
        Sym::Local { file, decl, param } => {
            let name = text_of(ws, *file, *decl);
            let t = ty.map(|t| ws.ty_name(t)).unwrap_or_else(|| "?".into());
            if *param {
                format!("(parameter) {} {}", t, name)
            } else {
                format!("local {} {}", t, name)
            }
        }
        Sym::Builtin(n) => format!("(built-in) {}", n),
    }
}

fn owner_line(ws: &Workspace, s: &Sym) -> Option<String> {
    let (f, _) = ws.sym_location(s)?;
    match s {
        Sym::Class(_) | Sym::Local { .. } | Sym::Builtin(_) => None,
        Sym::Func(f, i) => {
            let fs = &ws.class_of(*f)?.funcs[*i as usize];
            Some(match &fs.state {
                Some(st) => {
                    let sn = ws
                        .class_of(*f)?
                        .states
                        .iter()
                        .find(|x| &x.lname == st)
                        .map(|x| x.name.clone())
                        .unwrap_or_default();
                    format!("in `{}`, state `{}`", class_label(ws, *f), sn)
                }
                None => format!("in `{}`", class_label(ws, *f)),
            })
        }
        _ => Some(format!("in `{}`", class_label(ws, f))),
    }
}

pub fn hover(ws: &Workspace, s: &Sym, ty: Option<&Ty>) -> String {
    let mut md = format!("```unrealscript\n{}\n```\n", sym_signature(ws, s, ty));
    if let Some(o) = owner_line(ws, s) {
        md.push_str(&o);
        md.push('\n');
    }
    let doc = match s {
        Sym::Class(f) => doc_of(ws, *f, ws.class_of(*f).unwrap().doc),
        Sym::Var(f, i) => doc_of(ws, *f, ws.class_of(*f).unwrap().vars[*i as usize].doc),
        Sym::Func(f, i) => doc_of(ws, *f, ws.class_of(*f).unwrap().funcs[*i as usize].doc),
        Sym::Const(f, i) => doc_of(ws, *f, ws.class_of(*f).unwrap().consts[*i as usize].doc),
        Sym::State(f, i) => doc_of(ws, *f, ws.class_of(*f).unwrap().states[*i as usize].doc),
        Sym::Struct(f, i) => doc_of(ws, *f, ws.struct_sym(*f, *i).doc),
        Sym::Enum(f, i) => doc_of(ws, *f, ws.enum_sym(*f, *i).doc),
        Sym::Field(f, s, i) => doc_of(ws, *f, ws.struct_sym(*f, *s).fields[*i as usize].doc),
        _ => String::new(),
    };
    if !doc.is_empty() {
        md.push_str("\n---\n");
        md.push_str(&doc);
        md.push('\n');
    }
    match s {
        Sym::Class(f) => {
            let c = ws.class_of(*f).unwrap();
            let chain: Vec<String> = ws
                .chain(&c.lname)
                .iter()
                .filter_map(|x| ws.class_of(*x).map(|c| c.name.clone()))
                .collect();
            md.push_str(&format!("\n---\n{}\n\n", chain.join(" → ")));
            let kids = ws.children(&c.lname).len();
            let all = ws.descendants(&c.lname).len();
            md.push_str(&format!(
                "{} direct subclasses, {} in total · package `{}`\n",
                kids,
                all,
                ws.file(*f).package
            ));
        }
        Sym::Func(f, i) => {
            let mut extra = vec![];
            if let Some((of, oi)) = ws.overridden(*f, *i as usize) {
                let o = &ws.class_of(of).unwrap();
                extra.push(format!("Overrides `{}.{}`", o.name, o.funcs[oi].name));
            }
            let n = ws.overriders(*f, *i as usize).len();
            if n > 0 {
                extra.push(format!(
                    "overridden in {} subclass{}",
                    n,
                    if n == 1 { "" } else { "es" }
                ));
            }
            if !extra.is_empty() {
                md.push_str("\n---\n");
                md.push_str(&extra.join(" · "));
                md.push('\n');
            }
        }
        _ => {}
    }
    md
}

// ---------------------------------------------------------------- symbols

fn mk_sym(
    ws: &Workspace,
    l: &Lines,
    name: &str,
    detail: Option<String>,
    kind: SymbolKind,
    span: Span,
    sel: Span,
    children: Vec<DocumentSymbol>,
) -> DocumentSymbol {
    let _ = ws;
    let range = l.range(span);
    let mut selection = l.range(sel);
    if selection.start < range.start || selection.end > range.end {
        selection = range;
    }
    #[allow(deprecated)]
    DocumentSymbol {
        name: if name.is_empty() {
            "(unnamed)".into()
        } else {
            name.to_string()
        },
        detail,
        kind,
        tags: None,
        deprecated: None,
        range,
        selection_range: selection,
        children: if children.is_empty() {
            None
        } else {
            Some(children)
        },
    }
}

pub fn document_symbols(ws: &Workspace, f: FileId) -> Vec<DocumentSymbol> {
    let Some(c) = ws.class_of(f) else {
        return vec![];
    };
    let text = ws.file(f).text.clone();
    let l = Lines::new(&text);
    let mut kids = vec![];
    for k in &c.consts {
        kids.push(mk_sym(
            ws,
            &l,
            &k.name,
            Some(k.value.clone()),
            SymbolKind::CONSTANT,
            k.span,
            k.name_span,
            vec![],
        ));
    }
    for e in &c.enums {
        let vals = e
            .values
            .iter()
            .map(|(n, s)| mk_sym(ws, &l, n, None, SymbolKind::ENUM_MEMBER, *s, *s, vec![]))
            .collect();
        kids.push(mk_sym(
            ws,
            &l,
            &e.name,
            None,
            SymbolKind::ENUM,
            e.span,
            e.name_span,
            vals,
        ));
    }
    for s in &c.structs {
        let fields = s
            .fields
            .iter()
            .map(|v| {
                mk_sym(
                    ws,
                    &l,
                    &v.name,
                    Some(ws.ty_name(&ws.resolve_type(&c.lname, &v.ty))),
                    SymbolKind::FIELD,
                    v.span.to(v.name_span),
                    v.name_span,
                    vec![],
                )
            })
            .collect();
        kids.push(mk_sym(
            ws,
            &l,
            &s.name,
            None,
            SymbolKind::STRUCT,
            s.span,
            s.name_span,
            fields,
        ));
    }
    for v in &c.vars {
        kids.push(mk_sym(
            ws,
            &l,
            &v.name,
            Some(ws.ty_name(&ws.resolve_type(&c.lname, &v.ty))),
            SymbolKind::FIELD,
            v.span.to(v.name_span),
            v.name_span,
            vec![],
        ));
    }
    for fs in c.funcs.iter().filter(|x| x.state.is_none()) {
        kids.push(mk_sym(
            ws,
            &l,
            &fs.name,
            None,
            SymbolKind::METHOD,
            fs.span,
            fs.name_span,
            vec![],
        ));
    }
    for st in &c.states {
        let fns = c
            .funcs
            .iter()
            .filter(|x| x.state.as_deref() == Some(st.lname.as_str()))
            .map(|fs| {
                mk_sym(
                    ws,
                    &l,
                    &fs.name,
                    None,
                    SymbolKind::METHOD,
                    fs.span,
                    fs.name_span,
                    vec![],
                )
            })
            .collect();
        kids.push(mk_sym(
            ws,
            &l,
            &st.name,
            Some("state".into()),
            SymbolKind::NAMESPACE,
            st.span,
            st.name_span,
            fns,
        ));
    }
    kids.sort_by_key(|k| (k.range.start.line, k.range.start.character));
    if c.lname.is_empty() {
        return kids;
    }
    let whole = Span::new(0, text.len() as u32);
    vec![mk_sym(
        ws,
        &l,
        &c.name,
        c.parent.clone().map(|p| format!("extends {}", p)),
        if c.interface {
            SymbolKind::INTERFACE
        } else {
            SymbolKind::CLASS
        },
        whole,
        c.name_span,
        kids,
    )]
}

#[allow(deprecated)]
pub fn workspace_symbols(ws: &Workspace, query: &str) -> Vec<SymbolInformation> {
    let q = query.to_ascii_lowercase();
    let mut out = vec![];
    let push = |out: &mut Vec<SymbolInformation>,
                name: &str,
                kind: SymbolKind,
                f: FileId,
                sp: Span,
                container: Option<String>| {
        let text = &ws.file(f).text;
        let l = Lines::new(text);
        out.push(SymbolInformation {
            name: name.to_string(),
            kind,
            tags: None,
            deprecated: None,
            location: Location::new(path_to_uri(&ws.file(f).path), l.range(sp)),
            container_name: container,
        });
    };
    if q.is_empty() {
        return out;
    }
    // classes first, then members
    let mut classes: Vec<(&String, &FileId)> =
        ws.class_names().filter(|(n, _)| n.contains(&q)).collect();
    classes.sort_by_key(|(n, _)| (!n.starts_with(&q), n.len()));
    for (_, f) in classes.into_iter().take(100) {
        let c = ws.class_of(*f).unwrap();
        push(
            &mut out,
            &c.name,
            SymbolKind::CLASS,
            *f,
            c.name_span,
            Some(ws.file(*f).package.clone()),
        );
    }
    if q.len() >= 3 {
        'outer: for i in 0..ws.files.len() as u32 {
            let f = FileId(i);
            let Some(c) = ws.class_of(f) else { continue };
            for fs in &c.funcs {
                if fs.lname.starts_with(&q) {
                    push(
                        &mut out,
                        &fs.name,
                        SymbolKind::METHOD,
                        f,
                        fs.name_span,
                        Some(c.name.clone()),
                    );
                }
            }
            for s in &c.structs {
                if s.lname.contains(&q) {
                    push(
                        &mut out,
                        &s.name,
                        SymbolKind::STRUCT,
                        f,
                        s.name_span,
                        Some(c.name.clone()),
                    );
                }
            }
            for e in &c.enums {
                if e.lname.contains(&q) {
                    push(
                        &mut out,
                        &e.name,
                        SymbolKind::ENUM,
                        f,
                        e.name_span,
                        Some(c.name.clone()),
                    );
                }
            }
            if out.len() > 400 {
                break 'outer;
            }
        }
    }
    out
}

// ---------------------------------------------------------------- semantic tokens

pub const TOKEN_TYPES: &[&str] = &[
    "namespace",
    "class",
    "interface",
    "struct",
    "enum",
    "enumMember",
    "function",
    "method",
    "property",
    "variable",
    "parameter",
    "type",
    "macro",
    "label",
];
pub const TOKEN_MODS: &[&str] = &[
    "declaration",
    "static",
    "readonly",
    "deprecated",
    "defaultLibrary",
    "abstract",
];

fn ti(n: &str) -> u32 {
    TOKEN_TYPES.iter().position(|x| *x == n).unwrap() as u32
}

fn is_engine(ws: &Workspace, f: FileId) -> bool {
    ws.is_engine_file(f)
}

pub fn semantic_tokens(ws: &Workspace, f: FileId, range: Option<Span>) -> Vec<SemanticToken> {
    let text = ws.file(f).text.clone();
    let l = Lines::new(&text);
    let mut toks: Vec<(u32, u32, u32, u32)> = vec![]; // start, end, type, mods
    ws.occurrences(f, range, &mut |o| {
        let Some(s) = &o.sym else { return };
        let decl = if o.role == uc_sema::Role::Decl { 1 } else { 0 };
        let (t, mut m) = match s {
            Sym::Class(cf) => {
                let c = ws.class_of(*cf).unwrap();
                let mut m = 0;
                if c.modifiers.iter().any(|x| x == "abstract") {
                    m |= 1 << 5;
                }
                (ti(if c.interface { "interface" } else { "class" }), m)
            }
            Sym::Var(vf, i) => {
                let v = &ws.class_of(*vf).unwrap().vars[*i as usize];
                let mut m = 0;
                if v.specs.iter().any(|s| s == "const") {
                    m |= 1 << 2;
                }
                if v.specs.iter().any(|s| s == "deprecated") {
                    m |= 1 << 3;
                }
                (ti("property"), m)
            }
            Sym::Field(..) => (ti("property"), 0),
            Sym::Func(ff, i) => {
                let fs = &ws.class_of(*ff).unwrap().funcs[*i as usize];
                let mut m = 0;
                if fs.has("static") {
                    m |= 1 << 1;
                }
                (
                    ti(if fs.kind == ast::FuncKind::Delegate {
                        "function"
                    } else {
                        "method"
                    }),
                    m,
                )
            }
            Sym::Const(..) => (ti("variable"), 1 << 2),
            Sym::State(..) => (ti("namespace"), 0),
            Sym::Struct(..) => (ti("struct"), 0),
            Sym::Enum(..) => (ti("enum"), 0),
            Sym::EnumValue(..) => (ti("enumMember"), 1 << 2),
            Sym::Local { param, .. } => (ti(if *param { "parameter" } else { "variable" }), 0),
            Sym::Builtin(n) => match *n {
                "type" | "cast" => (ti("type"), 1 << 4),
                "package" => (ti("namespace"), 0),
                "intrinsic class" => (ti("class"), 1 << 4),
                "default" => return,
                _ => (ti("function"), 1 << 4),
            },
        };
        m |= decl;
        if let Some((df, _)) = ws.sym_location(s) {
            if is_engine(ws, df) && !matches!(s, Sym::Local { .. }) {
                m |= 1 << 4;
            }
        }
        toks.push((o.span.start, o.span.end, t, m));
    });
    // preprocessor macros (`log, `if ...) straight from the lexer
    let lx = uc_syntax::lexer::lex(&text);
    for t in &lx.tokens {
        if t.kind == uc_syntax::lexer::Tk::Macro {
            if range
                .map(|r| t.end >= r.start && t.start <= r.end)
                .unwrap_or(true)
            {
                toks.push((t.start, t.end, ti("macro"), 0));
            }
        }
    }
    toks.sort_by_key(|t| (t.0, std::cmp::Reverse(t.1)));
    toks.dedup_by_key(|t| t.0);
    let mut out = vec![];
    let (mut pl, mut pc) = (0u32, 0u32);
    let mut last_end = 0u32;
    for (s, e, t, m) in toks {
        if s < last_end {
            continue;
        }
        last_end = e;
        let a = l.pos(s);
        let b = l.pos(e);
        if b.line != a.line {
            continue;
        }
        let dl = a.line - pl;
        let dc = if dl == 0 {
            a.character - pc
        } else {
            a.character
        };
        out.push(SemanticToken {
            delta_line: dl,
            delta_start: dc,
            length: b.character - a.character,
            token_type: t,
            token_modifiers_bitset: m,
        });
        pl = a.line;
        pc = a.character;
    }
    out
}

// ---------------------------------------------------------------- folding

pub fn folding(ws: &Workspace, f: FileId) -> Vec<FoldingRange> {
    let text = ws.file(f).text.clone();
    let l = Lines::new(&text);
    let file = ws.parsed(f);
    let mut out = vec![];
    let mut add = |s: Span, kind: Option<FoldingRangeKind>| {
        let a = l.pos(s.start).line;
        let b = l.pos(s.end).line;
        if b > a {
            out.push(FoldingRange {
                start_line: a,
                end_line: b,
                kind,
                ..Default::default()
            });
        }
    };
    fn stmts(v: &[ast::Stmt], add: &mut dyn FnMut(Span, Option<FoldingRangeKind>)) {
        for s in v {
            match s {
                ast::Stmt::Block(b) => {
                    add(b.span, None);
                    stmts(&b.stmts, add);
                }
                ast::Stmt::If { then, els, .. } => {
                    stmts(std::slice::from_ref(then), add);
                    if let Some(e) = els {
                        stmts(std::slice::from_ref(e), add);
                    }
                }
                ast::Stmt::While { body, .. }
                | ast::Stmt::For { body, .. }
                | ast::Stmt::ForEach { body, .. }
                | ast::Stmt::DoUntil { body, .. } => stmts(std::slice::from_ref(body), add),
                ast::Stmt::Switch { span, body, .. } => {
                    add(*span, None);
                    stmts(body, add);
                }
                _ => {}
            }
        }
    }
    for it in &file.items {
        match it {
            ast::Item::Function(fd) => {
                add(fd.span, None);
                if let Some(b) = &fd.body {
                    stmts(&b.stmts, &mut add);
                }
            }
            ast::Item::State(sd) => {
                add(sd.span, None);
                for fd in &sd.functions {
                    add(fd.span, None);
                    if let Some(b) = &fd.body {
                        stmts(&b.stmts, &mut add);
                    }
                }
            }
            other => add(other.span(), None),
        }
    }
    let lx = uc_syntax::lexer::lex(&text);
    for c in &lx.comments {
        add(Span::new(c.start, c.end), Some(FoldingRangeKind::Comment));
    }
    out
}

// ---------------------------------------------------------------- type hierarchy

pub fn type_item(ws: &Workspace, f: FileId) -> Option<TypeHierarchyItem> {
    let c = ws.class_of(f)?;
    let text = ws.file(f).text.clone();
    let l = Lines::new(&text);
    Some(TypeHierarchyItem {
        name: c.name.clone(),
        kind: if c.interface {
            SymbolKind::INTERFACE
        } else {
            SymbolKind::CLASS
        },
        tags: None,
        detail: Some(ws.file(f).package.clone()),
        uri: path_to_uri(&ws.file(f).path),
        range: l.range(c.span),
        selection_range: l.range(c.name_span),
        data: Some(serde_json::json!(c.lname)),
    })
}

// ---------------------------------------------------------------- completion

const KEYWORDS: &[&str] = &[
    "if", "else", "for", "foreach", "while", "do", "until", "switch", "case", "default", "break",
    "continue", "return", "goto", "local", "new", "self", "super", "global", "none", "true",
    "false", "class", "static", "default", "const", "assert", "stop",
];
const DECL_KEYWORDS: &[&str] = &[
    "var",
    "function",
    "event",
    "simulated",
    "static",
    "final",
    "native",
    "private",
    "protected",
    "reliable",
    "unreliable",
    "server",
    "client",
    "exec",
    "state",
    "auto",
    "struct",
    "enum",
    "const",
    "replication",
    "defaultproperties",
    "cpptext",
    "config",
    "globalconfig",
    "localized",
    "transient",
    "repnotify",
    "editconst",
    "delegate",
    "optional",
    "out",
    "coerce",
    "array",
    "int",
    "float",
    "bool",
    "byte",
    "string",
    "name",
    "class",
    "vector",
    "rotator",
    "extends",
    "within",
];

fn item(
    label: &str,
    kind: CompletionItemKind,
    detail: Option<String>,
    sort: &str,
) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail,
        sort_text: Some(format!("{}{}", sort, label.to_ascii_lowercase())),
        ..Default::default()
    }
}

fn func_detail(ws: &Workspace, f: FileId, i: usize) -> String {
    let fs = &ws.class_of(f).unwrap().funcs[i];
    squash(&text_of(ws, f, fs.header))
}

fn class_members(
    ws: &Workspace,
    class: &str,
    state: Option<&str>,
    out: &mut Vec<CompletionItem>,
    seen: &mut std::collections::HashSet<String>,
) {
    for (depth, f) in ws.chain(class).into_iter().enumerate() {
        let Some(c) = ws.class_of(f) else { continue };
        let sort = format!("{}", 1 + depth.min(8));
        for v in &c.vars {
            if seen.insert(v.lname.clone()) {
                let mut it = item(
                    &v.name,
                    CompletionItemKind::FIELD,
                    Some(format!(
                        "{} ({})",
                        ws.ty_name(&ws.resolve_type(&c.lname, &v.ty)),
                        c.name
                    )),
                    &sort,
                );
                if v.specs.iter().any(|s| s == "deprecated") {
                    it.tags = Some(vec![CompletionItemTag::DEPRECATED]);
                }
                out.push(it);
            }
        }
        for (i, fs) in c.funcs.iter().enumerate() {
            let visible = fs.state.is_none() || (state.is_some() && fs.state.as_deref() == state);
            if visible && seen.insert(fs.lname.clone()) {
                out.push(item(
                    &fs.name,
                    CompletionItemKind::METHOD,
                    Some(func_detail(ws, f, i)),
                    &sort,
                ));
            }
        }
        for k in &c.consts {
            if seen.insert(k.lname.clone()) {
                out.push(item(
                    &k.name,
                    CompletionItemKind::CONSTANT,
                    Some(format!("= {}", k.value)),
                    &sort,
                ));
            }
        }
    }
}

pub fn complete_members(ws: &Workspace, t: &Ty, is_super: bool, out: &mut Vec<CompletionItem>) {
    let mut seen = std::collections::HashSet::new();
    match t {
        Ty::Object(c) => {
            if is_super {
                if let Some(p) = ws.class(c).and_then(|x| x.parent.clone()) {
                    class_members(ws, &p, None, out, &mut seen);
                }
            } else {
                class_members(ws, c, None, out, &mut seen);
            }
        }
        Ty::Class(m) => {
            out.push(item("default", CompletionItemKind::KEYWORD, None, "0"));
            out.push(item("static", CompletionItemKind::KEYWORD, None, "0"));
            class_members(ws, "class", None, out, &mut seen);
            let _ = m;
        }
        Ty::Struct(f, i) => {
            let (mut f, mut i) = (*f, *i);
            for depth in 0..8 {
                let s = ws.struct_sym(f, i);
                let owner = ws.class_of(f).unwrap().lname.clone();
                for v in &s.fields {
                    if seen.insert(v.lname.clone()) {
                        out.push(item(
                            &v.name,
                            CompletionItemKind::FIELD,
                            Some(ws.ty_name(&ws.resolve_type(&owner, &v.ty))),
                            &format!("{}", depth),
                        ));
                    }
                }
                match s.parent.clone().and_then(|p| ws.find_struct(&owner, &p)) {
                    Some((nf, ni)) => {
                        f = nf;
                        i = ni;
                    }
                    None => break,
                }
            }
        }
        Ty::Array(_) => {
            for (_, n) in uc_sema::resolve::array_builtins() {
                out.push(item(
                    n,
                    CompletionItemKind::METHOD,
                    Some("dynamic array".into()),
                    "0",
                ));
            }
        }
        Ty::Enum(f, e) => {
            for (n, _) in &ws.enum_sym(*f, *e).values {
                out.push(item(n, CompletionItemKind::ENUM_MEMBER, None, "0"));
            }
        }
        _ => {}
    }
}

pub fn complete_scope(ws: &Workspace, p: &Probe, prefix: &str, out: &mut Vec<CompletionItem>) {
    let mut seen = std::collections::HashSet::new();
    let pl = prefix.to_ascii_lowercase();
    if let Probe::Scope {
        locals,
        state,
        class,
        ..
    } = p
    {
        for (n, t) in locals {
            if seen.insert(n.to_ascii_lowercase()) {
                out.push(item(
                    n,
                    CompletionItemKind::VARIABLE,
                    Some(ws.ty_name(t)),
                    "0",
                ));
            }
        }
        class_members(ws, class, state.as_deref(), out, &mut seen);
    }
    for k in KEYWORDS {
        out.push(item(k, CompletionItemKind::KEYWORD, None, "5"));
    }
    if pl.len() >= 1 {
        classes_and_types(ws, &pl, out);
    }
}

pub fn classes_and_types(ws: &Workspace, pl: &str, out: &mut Vec<CompletionItem>) {
    for (n, f) in ws.class_names() {
        if n.starts_with(pl) {
            let c = ws.class_of(*f).unwrap();
            out.push(item(
                &c.name,
                if c.interface {
                    CompletionItemKind::INTERFACE
                } else {
                    CompletionItemKind::CLASS
                },
                Some(ws.file(*f).package.clone()),
                "6",
            ));
        }
    }
    for i in 0..ws.files.len() as u32 {
        let Some(c) = ws.class_of(FileId(i)) else {
            continue;
        };
        for s in &c.structs {
            if s.lname.starts_with(pl) {
                out.push(item(
                    &s.name,
                    CompletionItemKind::STRUCT,
                    Some(c.name.clone()),
                    "6",
                ));
            }
        }
        for e in &c.enums {
            if e.lname.starts_with(pl) {
                out.push(item(
                    &e.name,
                    CompletionItemKind::ENUM,
                    Some(c.name.clone()),
                    "6",
                ));
            }
            if pl.len() >= 2 {
                for (v, _) in &e.values {
                    if v.to_ascii_lowercase().starts_with(pl) {
                        out.push(item(
                            v,
                            CompletionItemKind::ENUM_MEMBER,
                            Some(e.name.clone()),
                            "4",
                        ));
                    }
                }
            }
        }
    }
}

pub fn complete_decl(ws: &Workspace, prefix: &str, out: &mut Vec<CompletionItem>) {
    for k in DECL_KEYWORDS {
        out.push(item(k, CompletionItemKind::KEYWORD, None, "0"));
    }
    let pl = prefix.to_ascii_lowercase();
    if !pl.is_empty() {
        classes_and_types(ws, &pl, out);
    }
}
