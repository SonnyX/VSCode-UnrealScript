//! Declaration summaries: what every file declares, without function bodies.
//! Built once per file (in parallel during indexing); the bodies are re-parsed on demand.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use uc_syntax::ast::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub u32);

#[derive(Clone, Debug)]
pub struct VarSym {
    pub name: String,
    pub lname: String,
    pub ty: TypeRef,
    /// static array (`var int X[4]`)
    pub dim: bool,
    pub specs: Vec<String>,
    pub name_span: Span,
    /// whole `var ...;` declaration
    pub span: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct ParamSym {
    pub name: String,
    pub ty: TypeRef,
    pub specs: Vec<String>,
    pub name_span: Span,
}

#[derive(Clone, Debug)]
pub struct FuncSym {
    pub name: String,
    pub lname: String,
    /// lower-case state name for functions declared inside a state
    pub state: Option<String>,
    pub kind: FuncKind,
    pub specs: Vec<String>,
    pub ret: Option<TypeRef>,
    pub params: Vec<ParamSym>,
    pub name_span: Span,
    pub span: Span,
    pub header: Span,
    pub doc: Option<Span>,
    pub has_body: bool,
    /// body holds no statements
    pub empty_body: bool,
}

impl FuncSym {
    pub fn has(&self, spec: &str) -> bool {
        self.specs.iter().any(|s| s == spec)
    }
}

#[derive(Clone, Debug)]
pub struct StateSym {
    pub name: String,
    pub lname: String,
    pub parent: Option<String>,
    pub specs: Vec<String>,
    pub ignores: Vec<String>,
    /// lower-case labels in the state code
    pub labels: Vec<String>,
    pub name_span: Span,
    pub span: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct StructSym {
    pub name: String,
    pub lname: String,
    pub parent: Option<String>,
    pub fields: Vec<VarSym>,
    pub specs: Vec<String>,
    pub name_span: Span,
    pub span: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct EnumSym {
    pub name: String,
    pub lname: String,
    pub values: Vec<(String, Span)>,
    pub name_span: Span,
    pub span: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct ConstSym {
    pub name: String,
    pub lname: String,
    pub value: String,
    pub name_span: Span,
    pub span: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct ClassSym {
    pub name: String,
    pub lname: String,
    pub interface: bool,
    pub parent: Option<String>,
    pub within: Option<String>,
    /// lower-case modifier names (`native`, `abstract`, `config`, ...)
    pub modifiers: Vec<String>,
    /// `implements(...)` arguments, lower-case
    pub implements: Vec<String>,
    pub name_span: Span,
    pub span: Span,
    pub doc: Option<Span>,
    pub vars: Vec<VarSym>,
    pub funcs: Vec<FuncSym>,
    pub states: Vec<StateSym>,
    pub structs: Vec<StructSym>,
    pub enums: Vec<EnumSym>,
    pub consts: Vec<ConstSym>,
    pub has_defaults: bool,
    /// lower-case names listed in the replication block
    pub replicated: Vec<String>,
}

impl ClassSym {
    pub fn func(&self, state: Option<&str>, lname: &str) -> Option<usize> {
        self.funcs
            .iter()
            .position(|f| f.lname == lname && f.state.as_deref() == state)
    }
    pub fn var(&self, lname: &str) -> Option<usize> {
        self.vars.iter().position(|v| v.lname == lname)
    }
    pub fn state(&self, lname: &str) -> Option<usize> {
        self.states.iter().position(|s| s.lname == lname)
    }
    pub fn konst(&self, lname: &str) -> Option<usize> {
        self.consts.iter().position(|c| c.lname == lname)
    }
}

#[derive(Debug)]
pub struct FileData {
    pub path: PathBuf,
    pub package: String,
    pub text: Arc<str>,
    /// bumped on every change, keys the parse cache
    pub version: u64,
    pub class: Option<ClassSym>,
    pub errors: Vec<ParseError>,
    /// lower-case identifiers occurring in the file (sorted, deduplicated) for reference search
    pub idents: Vec<Box<str>>,
    /// identifiers read somewhere in code (not only assigned; declarations, defaults and the
    /// replication block do not count)
    pub reads: Vec<Box<str>>,
    /// identifiers assigned (or passed where an out parameter could change them) in code
    pub writes: Vec<Box<str>>,
    /// arrays that code shrinks or replaces: `X = ...`, `X.Length = n`, `X.Remove(...)`,
    /// `X.RemoveItem(...)`, `X.Empty()`, `= default.X`, or passed as an argument
    pub shrinks: Vec<Box<str>>,
    /// name and string literals used as values: (key, literal with its quotes); the key is
    /// `callee#argindex` for call arguments and `=var` for comparisons, assignments and `case`
    /// labels of a switch on `var` (all lower case)
    pub literals: Vec<(Box<str>, Box<str>)>,
    /// fingerprints of function bodies for copy detection
    pub prints: Vec<FuncPrint>,
}

/// fingerprint of one function body: identifiers and literals are replaced by placeholders, so
/// a copy with renamed variables still matches
#[derive(Clone, Debug)]
pub struct FuncPrint {
    /// lower-case function name and its span (to find the declaration)
    pub lname: Box<str>,
    pub state: Option<Box<str>>,
    pub name_span: Span,
    /// tokens in the body
    pub tokens: u32,
    /// hash of the normalised body / of the exact token text
    pub norm_hash: u64,
    pub raw_hash: u64,
    /// the 64 smallest hashes of 5-token windows (estimates similarity)
    pub sketch: Vec<u32>,
}

const SKETCH: usize = 64;

/// similarity of two sketches (estimated Jaccard index of their 5-token windows), 0..1
pub fn sketch_similarity(a: &[u32], b: &[u32]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    // bottom-k of the union, and how many of those both contain
    let (mut i, mut j, mut k, mut both) = (0, 0, 0, 0);
    while k < SKETCH && (i < a.len() || j < b.len()) {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x == y => {
                both += 1;
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x < y => i += 1,
            (Some(_), Some(_)) => j += 1,
            (Some(_), None) => i += 1,
            (None, Some(_)) => j += 1,
            (None, None) => break,
        }
        k += 1;
    }
    both as f32 / k.max(1) as f32
}

fn func_prints(file: &File, src: &str) -> Vec<FuncPrint> {
    use std::hash::{Hash, Hasher};
    use uc_syntax::lexer::Tk;
    const KEEP: &[&str] = &["if", "else", "for", "foreach", "while", "do", "until", "switch", "case", "default", "return", "break", "continue", "none", "self", "super", "true", "false", "local", "new", "class", "static", "goto"];
    let lx = uc_syntax::lexer::lex(src);
    let mut out = vec![];
    for (fd, state) in crate::diag::all_funcs(file) {
        let Some(b) = &fd.body else { continue };
        let (s, e) = (b.span.start, b.span.end);
        let lo = lx.tokens.partition_point(|t| t.start < s);
        let hi = lx.tokens.partition_point(|t| t.start < e);
        let toks = &lx.tokens[lo..hi];
        if toks.len() < 40 {
            continue;
        }
        let norm: Vec<u32> = toks
            .iter()
            .map(|t| {
                let txt = &src[t.start as usize..t.end as usize];
                let mut h = std::collections::hash_map::DefaultHasher::new();
                match t.kind {
                    Tk::Ident => {
                        let l = txt.to_ascii_lowercase();
                        if KEEP.contains(&l.as_str()) {
                            l.hash(&mut h)
                        } else {
                            "I".hash(&mut h)
                        }
                    }
                    Tk::Int | Tk::Float | Tk::Str | Tk::Name => "L".hash(&mut h),
                    _ => txt.hash(&mut h),
                }
                h.finish() as u32
            })
            .collect();
        let mut nh = std::collections::hash_map::DefaultHasher::new();
        norm.hash(&mut nh);
        let mut rh = std::collections::hash_map::DefaultHasher::new();
        for t in toks {
            src[t.start as usize..t.end as usize].to_ascii_lowercase().hash(&mut rh);
        }
        let mut sk: Vec<u32> = norm
            .windows(5)
            .map(|w| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                w.hash(&mut h);
                h.finish() as u32
            })
            .collect();
        sk.sort_unstable();
        sk.dedup();
        sk.truncate(SKETCH);
        out.push(FuncPrint {
            lname: fd.name.lower().into(),
            state: state.map(|x| x.to_ascii_lowercase().into()),
            name_span: fd.name.span,
            tokens: toks.len() as u32,
            norm_hash: nh.finish(),
            raw_hash: rh.finish(),
            sketch: sk,
        });
    }
    out
}

/// `.../<Package>/Classes/Foo.uc` -> `Package`
pub fn package_of(path: &Path) -> String {
    let comps: Vec<_> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    for i in (1..comps.len()).rev() {
        if comps[i].eq_ignore_ascii_case("classes") {
            return comps[i - 1].clone();
        }
    }
    if comps.len() >= 2 {
        comps[comps.len() - 2].clone()
    } else {
        String::new()
    }
}

fn lower_specs(v: &[Ident]) -> Vec<String> {
    v.iter().map(|i| i.lower()).collect()
}

fn var_syms(v: &VarDecl, out: &mut Vec<VarSym>) {
    for n in &v.names {
        out.push(VarSym {
            name: n.name.name.clone(),
            lname: n.name.lower(),
            ty: v.ty.clone(),
            dim: n.dim.is_some(),
            specs: lower_specs(&v.specs),
            name_span: n.name.span,
            span: v.span,
            doc: v.doc,
        });
    }
}

fn func_sym(f: &FuncDecl, state: Option<&str>) -> FuncSym {
    FuncSym {
        name: f.name.name.clone(),
        lname: f.name.lower(),
        state: state.map(|s| s.to_ascii_lowercase()),
        kind: f.kind,
        specs: lower_specs(&f.specs),
        ret: f.ret.clone(),
        params: f
            .params
            .iter()
            .map(|p| {
                let mut specs = lower_specs(&p.specs);
                // `float X = 1.0` is optional too
                if p.default.is_some() && !specs.iter().any(|s| s == "optional") {
                    specs.push("optional".into());
                }
                ParamSym {
                    name: p.name.name.clone(),
                    ty: p.ty.clone(),
                    specs,
                    name_span: p.name.span,
                }
            })
            .collect(),
        name_span: f.name.span,
        span: f.span,
        header: f.header,
        doc: f.doc,
        has_body: f.body.is_some(),
        empty_body: f
            .body
            .as_ref()
            .map(|b| b.stmts.iter().all(|s| matches!(s, Stmt::Empty(_))))
            .unwrap_or(true),
    }
}

fn struct_sym(s: &StructDecl, c: &mut ClassSym) {
    let mut fields = vec![];
    for m in &s.members {
        match m {
            Item::Var(v) => {
                var_syms(v, &mut fields);
                inline_types(&v.ty, c);
            }
            Item::Struct(inner) => struct_sym(inner, c),
            Item::Enum(e) => c.enums.push(enum_sym(e)),
            Item::Const(k) => c.consts.push(const_sym(k, "")),
            _ => {}
        }
    }
    c.structs.push(StructSym {
        name: s.name.name.clone(),
        lname: s.name.lower(),
        parent: s.parent.as_ref().map(|p| p.lower()),
        fields,
        specs: lower_specs(&s.specs),
        name_span: s.name.span,
        span: s.span,
        doc: s.doc,
    });
}

fn enum_sym(e: &EnumDecl) -> EnumSym {
    EnumSym {
        name: e.name.name.clone(),
        lname: e.name.lower(),
        values: e.values.iter().map(|v| (v.name.clone(), v.span)).collect(),
        name_span: e.name.span,
        span: e.span,
        doc: e.doc,
    }
}

fn const_sym(k: &ConstDecl, src: &str) -> ConstSym {
    ConstSym {
        name: k.name.name.clone(),
        lname: k.name.lower(),
        value: src
            .get(k.value.start as usize..k.value.end as usize)
            .unwrap_or("")
            .trim()
            .to_string(),
        name_span: k.name.span,
        span: k.span,
        doc: k.doc,
    }
}

/// `var enum EFoo { ... } X;` / `var struct SFoo { ... } Y;` declare types as well
fn inline_types(t: &TypeRef, c: &mut ClassSym) {
    match t {
        TypeRef::InlineEnum(e) => c.enums.push(enum_sym(e)),
        TypeRef::InlineStruct(s) => struct_sym(s, c),
        TypeRef::Array { inner, .. } => inline_types(inner, c),
        _ => {}
    }
}

/// Summary of a file's declarations. Include files (`.uci`) have no class declaration; they get
/// a nameless pseudo class whose structs, enums and consts are visible globally.
pub fn class_sym(file: &File, src: &str) -> Option<ClassSym> {
    let (name, interface, parent, within, modifiers, implements, name_span, span, doc) =
        match file.class.as_ref() {
            Some(cd) => (
                cd.name.name.clone(),
                cd.interface,
                cd.parent.as_ref().map(|p| p.lower()),
                cd.within.as_ref().map(|w| w.lower()),
                cd.modifiers.iter().map(|m| m.name.lower()).collect(),
                cd.modifiers
                    .iter()
                    .filter(|m| m.name.is("implements"))
                    .flat_map(|m| m.args.iter().map(|a| a.lower()))
                    .collect(),
                cd.name.span,
                cd.span,
                cd.doc,
            ),
            None if !file.items.is_empty() => (
                String::new(),
                false,
                None,
                None,
                vec![],
                vec![],
                Span::default(),
                Span::default(),
                None,
            ),
            None => return None,
        };
    let mut c = ClassSym {
        lname: name.to_ascii_lowercase(),
        name,
        interface,
        parent,
        within,
        modifiers,
        implements,
        name_span,
        span,
        doc,
        vars: vec![],
        funcs: vec![],
        states: vec![],
        structs: vec![],
        enums: vec![],
        consts: vec![],
        has_defaults: false,
        replicated: vec![],
    };
    for it in &file.items {
        match it {
            Item::Var(v) => {
                var_syms(v, &mut c.vars);
                inline_types(&v.ty, &mut c);
            }
            Item::Struct(s) => struct_sym(s, &mut c),
            Item::Enum(e) => c.enums.push(enum_sym(e)),
            Item::Const(k) => c.consts.push(const_sym(k, src)),
            Item::Function(f) => c.funcs.push(func_sym(f, None)),
            Item::State(s) => {
                for f in &s.functions {
                    c.funcs.push(func_sym(f, Some(&s.name.name)));
                }
                c.states.push(StateSym {
                    name: s.name.name.clone(),
                    lname: s.name.lower(),
                    parent: s.parent.as_ref().map(|p| p.lower()),
                    specs: lower_specs(&s.specs),
                    ignores: s.ignores.iter().map(|i| i.lower()).collect(),
                    // labels can sit inside blocks too (`if (..) { Strafe: ... }`)
                    labels: {
                        let mut v: Vec<String> = s.labels.iter().map(|i| i.lower()).collect();
                        for st in &s.code {
                            crate::lint::each_stmt(st, &mut |x| {
                                if let uc_syntax::ast::Stmt::Label(l) = x {
                                    if !v.contains(&l.lower()) {
                                        v.push(l.lower());
                                    }
                                }
                            });
                        }
                        v
                    },
                    name_span: s.name.span,
                    span: s.span,
                    doc: s.doc,
                });
            }
            Item::Defaults(_) => c.has_defaults = true,
            Item::Replication(r) => {
                for e in &r.entries {
                    c.replicated.extend(e.names.iter().map(|n| n.lower()));
                }
            }
            _ => {}
        }
    }
    // const values for struct-level consts were filled without source; fix them up
    for k in &mut c.consts {
        if k.value.is_empty() {
            if let Some(i) = src.get(k.span.start as usize..k.span.end as usize) {
                if let Some(eq) = i.find('=') {
                    k.value = i[eq + 1..].trim_end_matches(';').trim().to_string();
                }
            }
        }
    }
    Some(c)
}

/// (read, written) identifiers of the code in a file, from its tokens: `X = ...`, `X[i] = ...`,
/// `X.Field = ...`, `X++`, `X += ...` and `Foo(X)` (a possible out argument) write X; any other
/// use in code reads it. Declarations, defaultproperties and the replication block are skipped.
pub fn usage_sets(src: &str) -> (Vec<Box<str>>, Vec<Box<str>>, Vec<Box<str>>) {
    use uc_syntax::lexer::Tk;
    let lx = uc_syntax::lexer::lex(src);
    let t = &lx.tokens;
    let text = |i: usize| &src[t[i].start as usize..t[i].end as usize];
    let is_op = |i: usize, s: &str| i < t.len() && t[i].kind == Tk::Op && text(i) == s;
    let mut reads: Vec<Box<str>> = vec![];
    let mut writes: Vec<Box<str>> = vec![];
    let mut shrinks: Vec<Box<str>> = vec![];
    let mut i = 0;
    let skip_braces = |mut j: usize| -> usize {
        let mut d = 0i32;
        while j < t.len() {
            if is_op(j, "{") {
                d += 1;
            } else if is_op(j, "}") {
                d -= 1;
                if d <= 0 {
                    return j + 1;
                }
            }
            j += 1;
        }
        j
    };
    while i < t.len() {
        if t[i].kind != Tk::Ident {
            i += 1;
            continue;
        }
        let w = text(i).to_ascii_lowercase();
        match w.as_str() {
            "replication" | "defaultproperties" | "structdefaultproperties" | "cpptext" | "structcpptext" if is_op(i + 1, "{") => {
                i = skip_braces(i + 1);
                continue;
            }
            "var" | "local" => {
                while i < t.len() && !is_op(i, ";") {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        // end of the lvalue chain: X[...].Y[...]
        let mut j = i + 1;
        loop {
            if is_op(j, "[") {
                let mut d = 0;
                while j < t.len() {
                    if is_op(j, "[") {
                        d += 1;
                    } else if is_op(j, "]") {
                        d -= 1;
                        if d == 0 {
                            j += 1;
                            break;
                        }
                    }
                    j += 1;
                }
            } else if is_op(j, ".") && j + 1 < t.len() && t[j + 1].kind == Tk::Ident {
                j += 2;
            } else {
                break;
            }
        }
        let assign = j < t.len() && t[j].kind == Tk::Op && matches!(text(j), "=" | "+=" | "-=" | "*=" | "/=" | "$=" | "@=" | "++" | "--");
        let pre = i > 0 && t[i - 1].kind == Tk::Op && matches!(text(i - 1), "++" | "--");
        let arg = i > 0 && (is_op(i - 1, "(") || is_op(i - 1, ",")) && (is_op(j, ",") || is_op(j, ")"));
        let plain = j < t.len() && t[j].kind == Tk::Op && text(j) == "=" && j == i + 1;
        if assign || pre || arg {
            writes.push(w.clone().into_boxed_str());
        }
        let member = |k: usize, names: &[&str]| k < t.len() && t[k].kind == Tk::Ident && names.iter().any(|n| text(k).eq_ignore_ascii_case(n));
        let chain_start = !(i > 0 && is_op(i - 1, "."));
        let from_default = i >= 3 && is_op(i - 1, ".") && member(i - 2, &["default"]) && is_op(i - 3, "=");
        if (chain_start && (plain || arg))
            || from_default
            || chain_start && j == i + 3 && member(i + 2, &["length"]) && assign
            || chain_start && j == i + 3 && member(i + 2, &["remove", "removeitem", "empty"]) && is_op(j, "(")
        {
            shrinks.push(w.clone().into_boxed_str());
        }
        if !plain {
            reads.push(w.into_boxed_str());
        }
        i += 1;
    }
    for v in [&mut reads, &mut writes, &mut shrinks] {
        v.sort_unstable();
        v.dedup();
    }
    (reads, writes, shrinks)
}

pub fn ident_set(src: &str) -> Vec<Box<str>> {
    let lx = uc_syntax::lexer::lex(src);
    let mut v: Vec<Box<str>> = lx
        .tokens
        .iter()
        .filter(|t| t.kind == uc_syntax::lexer::Tk::Ident)
        .map(|t| {
            src[t.start as usize..t.end as usize]
                .to_ascii_lowercase()
                .into_boxed_str()
        })
        .collect();
    // `define bodies are trivia to the lexer, but their names have occurrences too
    if src.contains("define") {
        for d in crate::macros::scan_defines(src, FileId(0)) {
            let body = crate::macros::define_body_text(src, &d).0;
            let blx = uc_syntax::lexer::lex(&body);
            v.extend(
                blx.tokens
                    .iter()
                    .filter(|t| t.kind == uc_syntax::lexer::Tk::Ident)
                    .map(|t| body[t.start as usize..t.end as usize].to_ascii_lowercase().into_boxed_str()),
            );
        }
    }
    // class'Foo' literals and Name tokens can also reference symbols
    for t in lx
        .tokens
        .iter()
        .filter(|t| t.kind == uc_syntax::lexer::Tk::Name)
    {
        let inner = &src
            [t.start as usize + 1..(t.end as usize).saturating_sub(1).max(t.start as usize + 1)];
        for part in inner.split('.') {
            if !part.is_empty() {
                v.push(part.to_ascii_lowercase().into_boxed_str());
            }
        }
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// name and string literals used as call arguments, compared with or assigned to a variable,
/// or as `case` labels (see `FileData::literals`)
pub fn literal_uses(src: &str) -> Vec<(Box<str>, Box<str>)> {
    use uc_syntax::lexer::Tk;
    let lx = uc_syntax::lexer::lex(src);
    let t = &lx.tokens;
    let text = |i: usize| &src[t[i].start as usize..t[i].end as usize];
    let is_op = |i: usize, s: &str| i < t.len() && t[i].kind == Tk::Op && text(i) == s;
    let is_lit = |i: usize| i < t.len() && matches!(t[i].kind, Tk::Name | Tk::Str) && text(i).len() > 2;
    let mut out: Vec<(Box<str>, Box<str>)> = vec![];
    // open switches: (variable, brace depth of the switch body)
    let mut switches: Vec<(String, i32)> = vec![];
    let mut depth = 0i32;
    for i in 0..t.len() {
        if is_op(i, "{") {
            depth += 1;
        } else if is_op(i, "}") {
            depth -= 1;
            switches.retain(|s| s.1 <= depth);
        }
        if t[i].kind == Tk::Ident {
            let w = text(i).to_ascii_lowercase();
            if w == "switch" && is_op(i + 1, "(") {
                // the last identifier inside the parentheses
                let mut j = i + 2;
                let mut last = None;
                let mut d = 0;
                while j < t.len() && j < i + 40 {
                    if is_op(j, "(") {
                        d += 1;
                    } else if is_op(j, ")") {
                        if d == 0 {
                            break;
                        }
                        d -= 1;
                    } else if t[j].kind == Tk::Ident {
                        last = Some(text(j).to_ascii_lowercase());
                    }
                    j += 1;
                }
                if let Some(v) = last {
                    switches.push((v, depth + 1));
                }
                continue;
            }
            if w == "case" && is_lit(i + 1) {
                if let Some((v, _)) = switches.last() {
                    out.push((format!("={}", v).into(), text(i + 1).into()));
                }
                continue;
            }
            // Var == 'X', Var = 'X'
            if (is_op(i + 1, "==") || is_op(i + 1, "!=") || is_op(i + 1, "=") || is_op(i + 1, "~=")) && is_lit(i + 2) {
                out.push((format!("={}", w).into(), text(i + 2).into()));
            }
            if is_op(i + 1, "(") {
                let (mut j, mut d, mut idx) = (i + 2, 0, 0u32);
                while j < t.len() && j < i + 200 {
                    if is_op(j, "(") || is_op(j, "[") {
                        d += 1;
                    } else if is_op(j, ")") || is_op(j, "]") {
                        if d == 0 {
                            break;
                        }
                        d -= 1;
                    } else if d == 0 && is_op(j, ",") {
                        idx += 1;
                    } else if d == 0 && is_lit(j) && (is_op(j - 1, "(") || is_op(j - 1, ",")) && (is_op(j + 1, ",") || is_op(j + 1, ")")) {
                        out.push((format!("{}#{}", w, idx).into(), text(j).into()));
                    } else if is_op(j, ";") || is_op(j, "{") {
                        break;
                    }
                    j += 1;
                }
            }
        } else if is_lit(i) && (is_op(i + 1, "==") || is_op(i + 1, "!=")) && i + 2 < t.len() && t[i + 2].kind == Tk::Ident {
            out.push((format!("={}", text(i + 2).to_ascii_lowercase()).into(), text(i).into()));
        }
    }
    out.sort_unstable();
    out
}

/// Parse and summarise one file. Pure, so indexing can run on several threads.
pub fn summarize(path: PathBuf, text: Arc<str>) -> (FileData, Arc<File>) {
    let file = Arc::new(uc_syntax::parser::parse(&text));
    let class = class_sym(&file, &text);
    let usage = usage_sets(&text);
    let fd = FileData {
        package: package_of(&path),
        path,
        idents: ident_set(&text),
        reads: usage.0,
        writes: usage.1,
        shrinks: usage.2,
        literals: literal_uses(&text),
        prints: func_prints(&file, &text),
        errors: file.errors.clone(),
        class,
        text,
        version: 0,
    };
    (fd, file)
}
