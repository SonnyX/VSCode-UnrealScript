//! Name resolution and expression typing over a parsed file.
//!
//! One walker visits every identifier occurrence of a file (or of a range of it) and reports
//! what it refers to. Go-to-definition, hover, references, semantic highlighting and the
//! unresolved-name diagnostics are all built on this single pass, so they always agree.

use crate::index::FileId;
use crate::workspace::{Ty, Workspace};
use uc_syntax::ast::*;
use uc_syntax::lexer::{lex, Tk};

/// What an identifier refers to. Indices point into the owning file's `ClassSym`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Sym {
    Class(FileId),
    Var(FileId, u32),
    Func(FileId, u32),
    Const(FileId, u32),
    State(FileId, u32),
    Struct(FileId, u32),
    Enum(FileId, u32),
    /// struct field: (file, struct index, field index)
    Field(FileId, u32, u32),
    /// enum value: (file, enum index, value index)
    EnumValue(FileId, u32, u32),
    /// local variable or parameter, identified by its declaration's name span
    Local {
        file: FileId,
        decl: Span,
        param: bool,
    },
    /// built-in such as `Length` on dynamic arrays or `vect(...)`
    Builtin(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// the declaration itself
    Decl,
    /// a use in code
    Ref,
    /// a type name
    Type,
    /// a use we can't always resolve statically (subobject keys, dynamic names); never reported
    Soft,
}

#[derive(Clone, Debug)]
pub struct Occ {
    pub span: Span,
    pub sym: Option<Sym>,
    pub role: Role,
    /// static type of the occurrence when known (variables, fields, calls)
    pub ty: Option<Ty>,
}

/// What sits at a completion point (see [`Workspace::probe`]).
#[derive(Clone, Debug)]
pub enum Probe {
    /// `recv.<here>`; `recv` is None when the receiver's type is unknown
    Member { recv: Option<Ty>, is_super: bool },
    /// a bare identifier: what is in scope
    Scope {
        locals: Vec<(String, Ty)>,
        state: Option<String>,
        class: String,
        in_code: bool,
    },
}

#[derive(Clone)]
struct Local {
    name: String,
    lname: String,
    ty: TypeRef,
    span: Span,
    param: bool,
}

#[derive(Clone, Default)]
struct Scope {
    state: Option<String>,
    locals: Vec<Local>,
    /// labels for `goto` (name, span)
    labels: Vec<(String, Span)>,
}

pub struct Walker<'w, 'f> {
    pub ws: &'w Workspace,
    pub fid: FileId,
    class: String,
    src: &'w str,
    range: Span,
    out: &'f mut dyn FnMut(Occ),
    last_sym: Option<Sym>,
    probe: Option<u32>,
    probed: Option<Probe>,
    probe_recv: Option<Ty>,
    /// texts being walked instead of the file: macro bodies and macro arguments (innermost last)
    macro_src: Vec<String>,
    /// > 0 while typing a macro body: its spans are not in the file, so nothing is emitted
    quiet: u32,
    /// offset of the macro argument being walked in the file (added to emitted spans)
    shift: u32,
    /// expanded macro bodies by lower-case use text (None: unknown or built-in)
    macro_cache: std::collections::HashMap<String, Option<String>>,
}

const ARRAY_FUNCS: &[(&str, &'static str)] = &[
    ("length", "Length"),
    ("add", "Add"),
    ("additem", "AddItem"),
    ("remove", "Remove"),
    ("removeitem", "RemoveItem"),
    ("insert", "Insert"),
    ("insertitem", "InsertItem"),
    ("find", "Find"),
    ("sort", "Sort"),
    ("randomize", "Randomize"),
];

pub fn array_builtins() -> &'static [(&'static str, &'static str)] {
    ARRAY_FUNCS
}

impl Workspace {
    /// Visit identifier occurrences of `fid` that intersect `range` (or the whole file).
    pub fn occurrences(&self, fid: FileId, range: Option<Span>, out: &mut dyn FnMut(Occ)) {
        let file = self.parsed(fid);
        let fd = self.file(fid);
        self.walk(fid, &file, &fd.text, range, None, out);
    }

    fn walk(
        &self,
        fid: FileId,
        file: &File,
        src: &str,
        range: Option<Span>,
        probe: Option<u32>,
        out: &mut dyn FnMut(Occ),
    ) -> Option<Probe> {
        let class = self
            .file(fid)
            .class
            .as_ref()
            .map(|c| c.lname.clone())
            .unwrap_or_default();
        let mut w = Walker {
            ws: self,
            fid,
            class,
            src,
            range: range.unwrap_or(Span::new(0, u32::MAX)),
            out,
            last_sym: None,
            probe,
            probed: None,
            probe_recv: None,
            macro_src: vec![],
            quiet: 0,
            shift: 0,
            macro_cache: Default::default(),
        };
        w.file(file);
        w.defines();
        w.probed
    }

    /// Completion support: `text` is the edited document with an identifier at `off`
    /// (the caller inserts a placeholder after a trailing `.`); reports the receiver type or scope.
    pub fn probe(&self, fid: FileId, text: &str, off: u32) -> Option<Probe> {
        let file = uc_syntax::parser::parse(text);
        self.walk(
            fid,
            &file,
            text,
            Some(Span::new(off, off)),
            Some(off),
            &mut |_| {},
        )
    }

    /// Occurrence at `off` in an edited copy of a file's text (signature help on incomplete code).
    pub fn occurrence_in_text(&self, fid: FileId, text: &str, off: u32) -> Option<Occ> {
        let file = uc_syntax::parser::parse(text);
        let mut best: Option<Occ> = None;
        self.walk(
            fid,
            &file,
            text,
            Some(Span::new(off, off)),
            None,
            &mut |o| {
                if o.span.contains(off)
                    && best
                        .as_ref()
                        .map(|b| o.span.end - o.span.start <= b.span.end - b.span.start)
                        .unwrap_or(true)
                {
                    best = Some(o);
                }
            },
        );
        best
    }

    /// The occurrence under a byte offset.
    pub fn occurrence_at(&self, fid: FileId, off: u32) -> Option<Occ> {
        let mut best: Option<Occ> = None;
        self.occurrences(fid, Some(Span::new(off, off)), &mut |o| {
            if o.span.contains(off) {
                let better = match &best {
                    None => true,
                    Some(b) => (o.span.end - o.span.start) <= (b.span.end - b.span.start),
                };
                if better {
                    best = Some(o);
                }
            }
        });
        best
    }

    /// Where a symbol is declared: (file, name span).
    pub fn sym_location(&self, s: &Sym) -> Option<(FileId, Span)> {
        Some(match s {
            Sym::Class(f) => (*f, self.class_of(*f)?.name_span),
            Sym::Var(f, i) => (*f, self.class_of(*f)?.vars.get(*i as usize)?.name_span),
            Sym::Func(f, i) => (*f, self.class_of(*f)?.funcs.get(*i as usize)?.name_span),
            Sym::Const(f, i) => (*f, self.class_of(*f)?.consts.get(*i as usize)?.name_span),
            Sym::State(f, i) => (*f, self.class_of(*f)?.states.get(*i as usize)?.name_span),
            Sym::Struct(f, i) => (*f, self.class_of(*f)?.structs.get(*i as usize)?.name_span),
            Sym::Enum(f, i) => (*f, self.class_of(*f)?.enums.get(*i as usize)?.name_span),
            Sym::Field(f, s, i) => (
                *f,
                self.class_of(*f)?
                    .structs
                    .get(*s as usize)?
                    .fields
                    .get(*i as usize)?
                    .name_span,
            ),
            Sym::EnumValue(f, e, v) => (
                *f,
                self.class_of(*f)?
                    .enums
                    .get(*e as usize)?
                    .values
                    .get(*v as usize)?
                    .1,
            ),
            Sym::Local { file, decl, .. } => (*file, *decl),
            Sym::Builtin(_) => return None,
        })
    }

    /// Where go to definition lands: [`Self::sym_location`], or the enum for the `<PREFIX>_MAX`
    /// value the compiler adds (it has no declaration of its own)
    pub fn definition_location(&self, s: &Sym) -> Option<(FileId, Span)> {
        self.sym_location(s).or_else(|| match s {
            Sym::EnumValue(f, e, _) => Some((*f, self.class_of(*f)?.enums.get(*e as usize)?.name_span)),
            _ => None,
        })
    }

    pub fn sym_name(&self, s: &Sym) -> String {
        match self.sym_location(s) {
            Some((f, sp)) => self
                .file(f)
                .text
                .get(sp.start as usize..sp.end as usize)
                .unwrap_or("")
                .to_string(),
            None => match s {
                Sym::Builtin(n) => n.to_string(),
                _ => String::new(),
            },
        }
    }
}

impl<'w, 'f> Walker<'w, 'f> {
    fn emit(&mut self, span: Span, sym: Option<Sym>, role: Role, ty: Option<Ty>) {
        if self.quiet > 0 {
            return;
        }
        if self.shift > 0 || !self.macro_src.is_empty() {
            // inside a macro argument: report only what resolves, since an argument need not be
            // an expression (`` `Declare(int, Foo)``)
            if sym.is_none() {
                return;
            }
        }
        let span = Span::new(span.start + self.shift, span.end + self.shift);
        if span.end >= self.range.start && span.start <= self.range.end
        {
            (self.out)(Occ {
                span,
                sym,
                role,
                ty,
            });
        }
    }
    fn touches(&self, s: Span) -> bool {
        s.end >= self.range.start && s.start <= self.range.end
    }
    fn class_sym(&self) -> Option<&'w crate::index::ClassSym> {
        self.ws.class_of(self.fid)
    }

    fn file(&mut self, f: &File) {
        if let Some(cd) = &f.class {
            if self.touches(cd.span) {
                self.emit(cd.name.span, Some(Sym::Class(self.fid)), Role::Decl, None);
                if let Some(p) = &cd.parent {
                    let s = self.ws.class_file(&p.lower()).map(Sym::Class);
                    self.emit(p.span, s, Role::Type, None);
                }
                if let Some(w) = &cd.within {
                    let s = self.ws.class_file(&w.lower()).map(Sym::Class);
                    self.emit(w.span, s, Role::Type, None);
                }
                for m in &cd.modifiers {
                    if m.name.is("dependson") || m.name.is("implements") {
                        for a in &m.args {
                            let s = self.ws.class_file(&a.lower()).map(Sym::Class);
                            self.emit(a.span, s, Role::Type, None);
                        }
                    }
                }
            }
        }
        let mut sidx = 0u32;
        for it in &f.items {
            if let Item::State(_) = it {
                sidx += 1;
            }
            if !self.touches(it.span()) {
                continue;
            }
            self.item(it, sidx.wrapping_sub(1));
        }
    }

    fn item(&mut self, it: &Item, state_idx: u32) {
        match it {
            Item::Var(v) => self.var_decl(v, None),
            Item::Struct(s) => self.struct_decl(s),
            Item::Enum(e) => self.enum_decl(e),
            Item::Const(k) => {
                let s = self
                    .class_sym()
                    .and_then(|c| c.konst(&k.name.lower()))
                    .map(|i| Sym::Const(self.fid, i as u32));
                self.emit(k.name.span, s, Role::Decl, None);
            }
            Item::Function(fd) => self.func(fd, None),
            Item::State(sd) => {
                let _ = state_idx;
                let si = self.class_sym().and_then(|c| c.state(&sd.name.lower()));
                self.emit(
                    sd.name.span,
                    si.map(|i| Sym::State(self.fid, i as u32)),
                    Role::Decl,
                    None,
                );
                if let Some(p) = &sd.parent {
                    let s = self
                        .ws
                        .find_state(&self.class, &p.lower())
                        .map(|(f, i)| Sym::State(f, i as u32));
                    self.emit(p.span, s, Role::Ref, None);
                }
                let st = sd.name.lower();
                for ig in &sd.ignores {
                    let s = self
                        .ws
                        .find_func(&self.class, None, &ig.lower())
                        .map(|(f, i)| Sym::Func(f, i as u32));
                    self.emit(ig.span, s, Role::Ref, None);
                }
                for fd in &sd.functions {
                    if self.touches(fd.span) {
                        self.func(fd, Some(&st));
                    }
                }
                let mut sc = Scope {
                    state: Some(st.clone()),
                    locals: vec![],
                    labels: vec![],
                };
                collect_labels(&sd.code, &mut sc.labels);
                for s in &sd.code {
                    if self.touches(s.span()) {
                        self.stmt(s, &mut sc);
                    }
                }
            }
            Item::Replication(r) => {
                let mut sc = Scope::default();
                for e in &r.entries {
                    self.expr(&e.cond, &mut sc);
                    for n in &e.names {
                        let l = n.lower();
                        let s = self
                            .ws
                            .find_var(&self.class, &l)
                            .map(|(f, i)| Sym::Var(f, i as u32))
                            .or_else(|| {
                                self.ws
                                    .find_func(&self.class, None, &l)
                                    .map(|(f, i)| Sym::Func(f, i as u32))
                            });
                        self.emit(n.span, s, Role::Ref, None);
                    }
                }
            }
            Item::Defaults(d) => {
                let cls = self.class.clone();
                self.defaults(&d.entries, Some(cls));
            }
            Item::CppText(_) => {}
        }
    }

    fn type_ref(&mut self, t: &TypeRef) {
        match t {
            TypeRef::Named { name, package } => {
                let ty = self.ws.resolve_type(&self.class, t);
                let s = match &ty {
                    Ty::Object(c) => self.ws.class_file(c).map(Sym::Class),
                    Ty::Struct(f, i) => Some(Sym::Struct(*f, *i)),
                    Ty::Enum(f, i) => Some(Sym::Enum(*f, *i)),
                    Ty::Unknown => self.class_ref(&name.lower()),
                    _ => Some(Sym::Builtin("type")),
                };
                if let Some(p) = package {
                    let ps = self.ws.class_file(&p.lower()).map(Sym::Class);
                    self.emit(
                        p.span,
                        ps.or(Some(Sym::Builtin("package"))),
                        Role::Type,
                        None,
                    );
                }
                self.emit(name.span, s, Role::Type, None);
            }
            TypeRef::Array { inner, .. } => self.type_ref(inner),
            TypeRef::Class { meta, .. } => {
                if let Some(m) = meta {
                    let s = self.class_ref(&m.lower());
                    self.emit(m.span, s, Role::Type, None);
                }
            }
            TypeRef::Delegate { class, func, .. } => {
                let owner = match class {
                    Some(c) => {
                        let s = self.class_ref(&c.lower());
                        self.emit(c.span, s, Role::Type, None);
                        c.lower()
                    }
                    None => self.class.clone(),
                };
                let s = self
                    .ws
                    .find_func(&owner, None, &func.lower())
                    .map(|(f, i)| Sym::Func(f, i as u32));
                self.emit(func.span, s, Role::Type, None);
            }
            TypeRef::InlineEnum(e) => self.enum_decl(e),
            TypeRef::InlineStruct(s) => self.struct_decl(s),
            TypeRef::Map { .. } => {}
        }
    }

    fn var_decl(&mut self, v: &VarDecl, strukt: Option<(FileId, u32)>) {
        self.type_ref(&v.ty);
        let ty = self.ws.resolve_type(&self.class, &v.ty);
        for n in &v.names {
            let l = n.name.lower();
            let s = match strukt {
                Some((f, si)) => self
                    .ws
                    .struct_sym(f, si)
                    .fields
                    .iter()
                    .position(|x| x.lname == l)
                    .map(|i| Sym::Field(f, si, i as u32)),
                None => self
                    .class_sym()
                    .and_then(|c| c.var(&l))
                    .map(|i| Sym::Var(self.fid, i as u32)),
            };
            self.emit(n.name.span, s, Role::Decl, Some(ty.clone()));
        }
    }

    fn struct_decl(&mut self, s: &StructDecl) {
        let l = s.name.lower();
        let si = self
            .class_sym()
            .and_then(|c| c.structs.iter().position(|x| x.lname == l))
            .map(|i| (self.fid, i as u32));
        self.emit(
            s.name.span,
            si.map(|(f, i)| Sym::Struct(f, i)),
            Role::Decl,
            None,
        );
        if let Some(p) = &s.parent {
            let ps = self
                .ws
                .find_struct(&self.class, &p.lower())
                .map(|(f, i)| Sym::Struct(f, i));
            self.emit(p.span, ps, Role::Type, None);
        }
        for m in &s.members {
            if !self.touches(m.span()) {
                continue;
            }
            match m {
                Item::Var(v) => self.var_decl(v, si),
                Item::Struct(x) => self.struct_decl(x),
                Item::Enum(e) => self.enum_decl(e),
                Item::Const(k) => {
                    let s = self
                        .class_sym()
                        .and_then(|c| c.konst(&k.name.lower()))
                        .map(|i| Sym::Const(self.fid, i as u32));
                    self.emit(k.name.span, s, Role::Decl, None);
                }
                _ => {}
            }
        }
        if let Some(d) = &s.defaults {
            // struct defaults set the struct's own fields
            for e in &d.entries {
                if let DefaultEntry::Prop {
                    key, span, value, ..
                } = e
                {
                    let f = si
                        .and_then(|(f, i)| self.ws.find_field(f, i, &key.lower()))
                        .map(|(f, s, k)| Sym::Field(f, s, k as u32));
                    self.emit(key.span, f, Role::Ref, None);
                    let _ = span;
                    self.default_value(*value);
                }
            }
        }
    }

    fn enum_decl(&mut self, e: &EnumDecl) {
        let l = e.name.lower();
        let ei = self
            .class_sym()
            .and_then(|c| c.enums.iter().position(|x| x.lname == l))
            .map(|i| i as u32);
        self.emit(
            e.name.span,
            ei.map(|i| Sym::Enum(self.fid, i)),
            Role::Decl,
            None,
        );
        for (k, v) in e.values.iter().enumerate() {
            self.emit(
                v.span,
                ei.map(|i| Sym::EnumValue(self.fid, i, k as u32)),
                Role::Decl,
                None,
            );
        }
    }

    fn func(&mut self, fd: &FuncDecl, state: Option<&str>) {
        let l = fd.name.lower();
        let fi = self
            .class_sym()
            .and_then(|c| c.func(state, &l))
            .map(|i| Sym::Func(self.fid, i as u32));
        let mut sc = Scope {
            state: state.map(|s| s.to_string()),
            locals: vec![],
            labels: vec![],
        };
        if let Some(r) = &fd.ret {
            self.type_ref(r);
        }
        let ret_ty = fd
            .ret
            .as_ref()
            .map(|r| self.ws.resolve_type(&self.class, r));
        self.emit(fd.name.span, fi, Role::Decl, ret_ty);
        for p in &fd.params {
            self.type_ref(&p.ty);
            let t = self.ws.resolve_type(&self.class, &p.ty);
            self.emit(
                p.name.span,
                Some(Sym::Local {
                    file: self.fid,
                    decl: p.name.span,
                    param: true,
                }),
                Role::Decl,
                Some(t),
            );
            sc.locals.push(Local {
                name: p.name.name.clone(),
                lname: p.name.lower(),
                ty: p.ty.clone(),
                span: p.name.span,
                param: true,
            });
            if let Some(d) = &p.default {
                self.expr(d, &mut sc);
            }
        }
        if let Some(b) = &fd.body {
            // locals are visible in the whole body regardless of position
            for s in &b.stmts {
                if let Stmt::Local(v) = s {
                    for n in &v.names {
                        sc.locals.push(Local {
                            name: n.name.name.clone(),
                            lname: n.name.lower(),
                            ty: v.ty.clone(),
                            span: n.name.span,
                            param: false,
                        });
                    }
                }
            }
            collect_labels(&b.stmts, &mut sc.labels);
            for s in &b.stmts {
                if self.touches(s.span()) {
                    self.stmt(s, &mut sc);
                }
            }
        }
    }

    fn stmt(&mut self, s: &Stmt, sc: &mut Scope) {
        if !self.touches(s.span()) {
            return;
        }
        match s {
            Stmt::Local(v) => {
                self.type_ref(&v.ty);
                let t = self.ws.resolve_type(&self.class, &v.ty);
                for n in &v.names {
                    self.emit(
                        n.name.span,
                        Some(Sym::Local {
                            file: self.fid,
                            decl: n.name.span,
                            param: false,
                        }),
                        Role::Decl,
                        Some(t.clone()),
                    );
                }
            }
            Stmt::Const(k) => {
                self.emit(
                    k.name.span,
                    Some(Sym::Local {
                        file: self.fid,
                        decl: k.name.span,
                        param: false,
                    }),
                    Role::Decl,
                    None,
                );
                sc.locals.push(Local {
                    name: k.name.name.clone(),
                    lname: k.name.lower(),
                    ty: TypeRef::Named {
                        name: Ident {
                            name: "int".into(),
                            span: k.name.span,
                        },
                        package: None,
                    },
                    span: k.name.span,
                    param: false,
                });
            }
            Stmt::Expr(e) => {
                self.expr(e, sc);
            }
            Stmt::Block(b) => {
                for x in &b.stmts {
                    self.stmt(x, sc);
                }
            }
            Stmt::If {
                cond, then, els, ..
            } => {
                self.expr(cond, sc);
                self.stmt(then, sc);
                if let Some(e) = els {
                    self.stmt(e, sc);
                }
            }
            Stmt::While { cond, body, .. } => {
                self.expr(cond, sc);
                self.stmt(body, sc);
            }
            Stmt::DoUntil { body, cond, .. } => {
                self.stmt(body, sc);
                if let Some(c) = cond {
                    self.expr(c, sc);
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
                    self.expr(e, sc);
                }
                self.stmt(body, sc);
            }
            Stmt::ForEach { iter, body, .. } => {
                self.expr(iter, sc);
                self.stmt(body, sc);
            }
            Stmt::Switch { expr, body, .. } => {
                self.expr(expr, sc);
                for x in body {
                    self.stmt(x, sc);
                }
            }
            Stmt::Case { value: Some(v), .. } | Stmt::Return { value: Some(v), .. } => {
                self.expr(v, sc);
            }
            Stmt::Goto {
                label: Expr::Ident(id),
                ..
            } => {
                let l = id.lower();
                let s = sc
                    .labels
                    .iter()
                    .find(|(n, _)| *n == l)
                    .map(|(_, sp)| Sym::Local {
                        file: self.fid,
                        decl: *sp,
                        param: false,
                    });
                self.emit(id.span, s, Role::Ref, None);
            }
            Stmt::Label(id) => {
                self.emit(
                    id.span,
                    Some(Sym::Local {
                        file: self.fid,
                        decl: id.span,
                        param: false,
                    }),
                    Role::Decl,
                    None,
                );
            }
            Stmt::Goto { label: v, .. } | Stmt::Assert { cond: v, .. } => {
                self.expr(v, sc);
            }
            _ => {}
        }
    }

    /// class sym, or a marker for C++-only classes
    fn class_ref(&self, l: &str) -> Option<Sym> {
        self.ws
            .class_file(l)
            .map(Sym::Class)
            .or_else(|| Workspace::is_intrinsic_class(l).then_some(Sym::Builtin("intrinsic class")))
    }

    /// `within` classes, nearest first (a class inherits its parent's `within`)
    fn outers(&self) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        let mut cur = self.class.clone();
        for _ in 0..8 {
            let w = self
                .ws
                .chain(&cur)
                .into_iter()
                .find_map(|f| self.ws.class_of(f).and_then(|c| c.within.clone()));
            match w {
                Some(w) if !out.contains(&w) => {
                    out.push(w.clone());
                    cur = w;
                }
                _ => break,
            }
        }
        out
    }

    // ------------------------------------------------------------------ name lookup
    fn local(&self, sc: &Scope, l: &str) -> Option<Local> {
        sc.locals.iter().find(|x| x.lname == l).cloned()
    }

    /// bare identifier in code
    fn lookup_name(&self, sc: &Scope, l: &str, call: bool) -> Option<(Sym, Option<Ty>)> {
        if let Some(x) = self.local(sc, l) {
            let t = self.ws.resolve_type(&self.class, &x.ty);
            return Some((
                Sym::Local {
                    file: self.fid,
                    decl: x.span,
                    param: x.param,
                },
                Some(t),
            ));
        }
        let func = |w: &Self| {
            w.ws.find_func(&w.class, sc.state.as_deref(), l)
                .map(|(f, i)| {
                    let fs = &w.ws.class_of(f).unwrap().funcs[i];
                    let owner = w.ws.class_of(f).unwrap().lname.clone();
                    let t = fs.ret.as_ref().map(|r| w.ws.resolve_type(&owner, r));
                    (Sym::Func(f, i as u32), t)
                })
        };
        let outer_func = |w: &Self| {
            for o in w.outers() {
                if let Some((f, i)) = w.ws.find_func(&o, None, l) {
                    let owner = w.ws.class_of(f).unwrap().lname.clone();
                    let t = w.ws.class_of(f).unwrap().funcs[i]
                        .ret
                        .as_ref()
                        .map(|r| w.ws.resolve_type(&owner, r));
                    return Some((Sym::Func(f, i as u32), t));
                }
            }
            None
        };
        if call {
            if let Some(r) = func(self).or_else(|| outer_func(self)) {
                return Some(r);
            }
            if let Some(s) = self.class_ref(l) {
                return Some((s, Some(Ty::Object(l.to_string()))));
            }
            if let Some(t) = self.cast_type(l) {
                return Some(t);
            }
        }
        if l == "outer" {
            if let Some(o) = self.outers().into_iter().next() {
                let s = self
                    .ws
                    .find_var("object", "outer")
                    .map(|(f, i)| Sym::Var(f, i as u32))
                    .unwrap_or(Sym::Builtin("Outer"));
                return Some((s, Some(Ty::Object(o))));
            }
        }
        if let Some((f, i)) = self.ws.find_var(&self.class, l) {
            let owner = self.ws.class_of(f).unwrap().lname.clone();
            // Object.Class is the object's own class: `Class.static.Foo()` calls this class's Foo
            if l == "class" && owner == "object" {
                return Some((
                    Sym::Var(f, i as u32),
                    Some(Ty::Class(Some(self.class.clone()))),
                ));
            }
            let t = self
                .ws
                .resolve_type(&owner, &self.ws.class_of(f).unwrap().vars[i].ty);
            return Some((Sym::Var(f, i as u32), Some(t)));
        }
        // `within` classes see their outer class's members
        for outer in self.outers() {
            if let Some((f, i)) = self.ws.find_var(&outer, l) {
                let owner = self.ws.class_of(f).unwrap().lname.clone();
                let t = self
                    .ws
                    .resolve_type(&owner, &self.ws.class_of(f).unwrap().vars[i].ty);
                return Some((Sym::Var(f, i as u32), Some(t)));
            }
        }
        if let Some((f, i)) = self.ws.find_const(&self.class, l) {
            return Some((Sym::Const(f, i as u32), None));
        }
        if let Some((f, e, v)) = self.ws.find_enum_value(&self.class, l) {
            return Some((Sym::EnumValue(f, e, v), Some(Ty::Enum(f, e))));
        }
        if !call {
            if let Some((s, _)) = func(self).or_else(|| outer_func(self)) {
                return Some((s, None));
            }
        }
        if let Some((f, i)) = self.ws.any_const(l) {
            return Some((Sym::Const(f, i), None));
        }
        if let Some(f) = self.ws.class_file(l) {
            return Some((Sym::Class(f), Some(Ty::Class(Some(l.to_string())))));
        }
        // enum / struct names used as values (`EnumCount(EFoo)`, `ArrayCount(...)`)
        if let Some((f, i)) = self.ws.find_enum(&self.class, l) {
            return Some((Sym::Enum(f, i), Some(Ty::Enum(f, i))));
        }
        if let Some((f, i)) = self.ws.find_struct(&self.class, l) {
            return Some((Sym::Struct(f, i), None));
        }
        None
    }

    /// `int(x)`, `vector(r)`, `vect(1,2,3)`, `ArrayCount(x)` ...
    fn cast_type(&self, l: &str) -> Option<(Sym, Option<Ty>)> {
        let t = match l {
            "byte" => Ty::Byte,
            "int" => Ty::Int,
            "bool" => Ty::Bool,
            "float" => Ty::Float,
            "string" => Ty::Str,
            "name" => Ty::Name,
            "vect" | "vector" => self
                .ws
                .find_struct("object", "vector")
                .map(|(f, i)| Ty::Struct(f, i))
                .unwrap_or(Ty::Unknown),
            "rot" | "rotator" => self
                .ws
                .find_struct("object", "rotator")
                .map(|(f, i)| Ty::Struct(f, i))
                .unwrap_or(Ty::Unknown),
            "vect2d" => self
                .ws
                .find_struct("object", "vector2d")
                .map(|(f, i)| Ty::Struct(f, i))
                .unwrap_or(Ty::Unknown),
            "arraycount" | "enumcount" | "sizeof" => Ty::Int,
            "nameof" => Ty::Name,
            _ => {
                if let Some((f, i)) = self.ws.find_struct(&self.class, l) {
                    return Some((Sym::Struct(f, i), Some(Ty::Struct(f, i))));
                }
                return None;
            }
        };
        let n: &'static str = match l {
            "byte" | "int" | "bool" | "float" | "string" | "name" | "vector" | "rotator" => "cast",
            "vect" => "vect",
            "rot" => "rot",
            "vect2d" => "vect2d",
            "arraycount" => "ArrayCount",
            "enumcount" => "EnumCount",
            "sizeof" => "SizeOf",
            _ => "NameOf",
        };
        Some((Sym::Builtin(n), Some(t)))
    }

    /// member of a value of type `t`
    fn lookup_member(&self, t: &Ty, l: &str, state: Option<&str>) -> Option<(Sym, Option<Ty>)> {
        self.lookup_member_inner(t, l, state).or_else(|| {
            // consts from include files, and `obj.EEnumType.Value` style enum qualifiers
            if !matches!(t, Ty::Object(_) | Ty::Class(_)) {
                return None;
            }
            if let Some((f, i)) = self.ws.any_const(l) {
                return Some((Sym::Const(f, i), None));
            }
            let (f, i) = self.ws.find_enum(&self.class, l)?;
            Some((Sym::Enum(f, i), Some(Ty::Enum(f, i))))
        })
    }

    fn lookup_member_inner(
        &self,
        t: &Ty,
        l: &str,
        state: Option<&str>,
    ) -> Option<(Sym, Option<Ty>)> {
        match t {
            Ty::Object(c) => {
                if l == "outer" {
                    let w = self
                        .ws
                        .chain(c)
                        .into_iter()
                        .find_map(|f| self.ws.class_of(f).and_then(|x| x.within.clone()));
                    if let Some(w) = w {
                        let s = self
                            .ws
                            .find_var("object", "outer")
                            .map(|(f, i)| Sym::Var(f, i as u32))
                            .unwrap_or(Sym::Builtin("Outer"));
                        return Some((s, Some(Ty::Object(w))));
                    }
                }
                if let Some((f, i)) = self.ws.find_var(c, l) {
                    let owner = self.ws.class_of(f).unwrap().lname.clone();
                    let t = self
                        .ws
                        .resolve_type(&owner, &self.ws.class_of(f).unwrap().vars[i].ty);
                    return Some((Sym::Var(f, i as u32), Some(t)));
                }
                if let Some((f, i)) = self
                    .ws
                    .find_func(c, state, l)
                    .or_else(|| self.ws.find_func(c, None, l))
                {
                    let fs = &self.ws.class_of(f).unwrap().funcs[i];
                    let owner = self.ws.class_of(f).unwrap().lname.clone();
                    let t = fs.ret.as_ref().map(|r| self.ws.resolve_type(&owner, r));
                    return Some((Sym::Func(f, i as u32), t));
                }
                if let Some((f, i)) = self.ws.find_const(c, l) {
                    return Some((Sym::Const(f, i as u32), None));
                }
                // interfaces: members of implemented interfaces are reachable too
                for f in self.ws.chain(c) {
                    for itf in self
                        .ws
                        .class_of(f)
                        .map(|x| x.implements.clone())
                        .unwrap_or_default()
                    {
                        if let Some(r) = self.lookup_member(&Ty::Object(itf), l, None) {
                            return Some(r);
                        }
                    }
                }
                // whatever implements an interface is an Object: `Iface.Name`, `Iface.Class`
                if c != "object" && self.ws.class(c).map(|x| x.interface).unwrap_or(false) {
                    return self.lookup_member(&Ty::Object("object".into()), l, state);
                }
                None
            }
            Ty::Class(m) => {
                // properties of the class object itself (Core.Class), then static members of Meta
                if let Some(r) = self.lookup_member(&Ty::Object("class".into()), l, None) {
                    return Some(r);
                }
                m.as_ref()
                    .and_then(|m| self.lookup_member(&Ty::Object(m.clone()), l, None))
            }
            Ty::Struct(f, i) => {
                let (ff, si, k) = self.ws.find_field(*f, *i, l)?;
                let owner = self.ws.class_of(ff).unwrap().lname.clone();
                let t = self
                    .ws
                    .resolve_type(&owner, &self.ws.struct_sym(ff, si).fields[k].ty);
                Some((Sym::Field(ff, si, k as u32), Some(t)))
            }
            Ty::Array(inner) => {
                let (_, n) = ARRAY_FUNCS.iter().find(|(k, _)| *k == l)?;
                let t = match l {
                    "length" | "find" | "add" => Some(Ty::Int),
                    _ => None,
                };
                let _ = inner;
                Some((Sym::Builtin(n), t))
            }
            _ if false => None,
            Ty::Enum(_, _) if l == "enumcount" => Some((Sym::Builtin("EnumCount"), Some(Ty::Int))),
            // `EFoo.Value` qualified enum values
            Ty::Enum(f, e) => {
                let v = self
                    .ws
                    .enum_sym(*f, *e)
                    .values
                    .iter()
                    .position(|(n, _)| n.eq_ignore_ascii_case(l))?;
                Some((Sym::EnumValue(*f, *e, v as u32), Some(Ty::Enum(*f, *e))))
            }
            _ => None,
        }
    }

    // ------------------------------------------------------------------ expressions
    /// visit an expression, emitting occurrences; returns its static type
    fn expr(&mut self, e: &Expr, sc: &mut Scope) -> Option<Ty> {
        self.expr_call(e, sc, false)
    }

    fn expr_call(&mut self, e: &Expr, sc: &mut Scope, call: bool) -> Option<Ty> {
        // outside the range we still need types of receivers, but not their occurrences
        match e {
            Expr::Ident(id) => {
                let l = id.lower();
                if self.probe == Some(id.span.start) {
                    let locals = sc
                        .locals
                        .iter()
                        .map(|x| (x.name.clone(), self.ws.resolve_type(&self.class, &x.ty)))
                        .collect();
                    self.probed = Some(Probe::Scope {
                        locals,
                        state: sc.state.clone(),
                        class: self.class.clone(),
                        in_code: true,
                    });
                }
                let r = self.lookup_name(sc, &l, call);
                let (s, t) = match r {
                    Some((s, t)) => (Some(s), t),
                    None => (None, None),
                };
                self.last_sym = s.clone();
                self.emit(id.span, s, Role::Ref, t.clone());
                t
            }
            Expr::Lit(l, sp) => match l {
                Lit::Int => Some(Ty::Int),
                Lit::Float => Some(Ty::Float),
                Lit::Str => Some(Ty::Str),
                Lit::Name => Some(Ty::Name),
                Lit::Bool => Some(Ty::Bool),
                Lit::None => Some(Ty::None),
                Lit::Class { class, package } => {
                    if let Some(p) = package {
                        self.emit(p.span, Some(Sym::Builtin("package")), Role::Soft, None);
                    }
                    let cl = class.lower();
                    let s = self.ws.class_file(&cl).map(Sym::Class);
                    // classes from packages outside the workspace (cooked content) are fine
                    self.emit(class.span, s, Role::Soft, None);
                    let _ = sp;
                    Some(Ty::Class(Some(cl)))
                }
                Lit::Object { class, .. } => {
                    let cl = class.lower();
                    let s = self.class_ref(&cl);
                    self.emit(class.span, s, Role::Type, None);
                    Some(Ty::Object(cl))
                }
            },
            Expr::Self_(_)
            | Expr::Global(_)
            | Expr::Default(_)
            | Expr::Static(_)
            | Expr::Const(_) => Some(Ty::Object(self.class.clone())),
            Expr::Super { class, .. } => {
                if let Some(c) = class {
                    let l = c.lower();
                    let s = self.ws.class_file(&l).map(Sym::Class).or_else(|| {
                        self.ws
                            .find_state(&self.class, &l)
                            .map(|(f, i)| Sym::State(f, i as u32))
                    });
                    self.emit(c.span, s, Role::Ref, None);
                }
                Some(Ty::Object(self.class.clone()))
            }
            Expr::Call { callee, args, .. } => {
                self.last_sym = None;
                let ct = self.expr_call(callee, sc, true);
                let callee_sym = self.last_sym.take();
                let mut arg_tys = vec![];
                for a in args.iter() {
                    arg_tys.push(a.as_ref().and_then(|a| self.expr(a, sc)));
                }
                // `coerce` return: Spawn(class'Foo') is a Foo
                if let Some(Sym::Func(f, i)) = callee_sym {
                    let fs = &self.ws.class_of(f).unwrap().funcs[i as usize];
                    if fs.has("coerce") {
                        if let Some(Some(Ty::Class(Some(c)))) = arg_tys.first() {
                            return Some(Ty::Object(c.clone()));
                        }
                    }
                }
                ct
            }
            Expr::Member { obj, name, .. } => {
                let l = name.lower();
                let probing = self.probe == Some(name.span.start);
                let (s, t, known) = self.member(obj, &l, sc, call);
                if probing {
                    let is_super = matches!(**obj, Expr::Super { .. } | Expr::Global(_));
                    let recv = if is_super {
                        Some(Ty::Object(self.class.clone()))
                    } else {
                        self.probe_recv.take()
                    };
                    self.probed = Some(Probe::Member { recv, is_super });
                }
                let role = if l == "default" || l == "static" || !known {
                    Role::Soft
                } else {
                    Role::Ref
                };
                self.last_sym = s.clone();
                self.emit(name.span, s, role, t.clone());
                t
            }
            Expr::Index { obj, index, .. } => {
                let t = self.expr(obj, sc);
                self.expr(index, sc);
                match t {
                    Some(Ty::Array(inner)) => Some(*inner),
                    other => other,
                }
            }
            Expr::Unary { op, expr, .. } => {
                let t = self.expr(expr, sc);
                if op == "!" {
                    Some(Ty::Bool)
                } else {
                    t
                }
            }
            Expr::Binary { op, lhs, rhs, .. } => {
                let a = self.expr(lhs, sc);
                let b = self.expr(rhs, sc);
                match op.as_str() {
                    "$" | "@" | "$=" | "@=" => Some(Ty::Str),
                    "==" | "!=" | "<" | ">" | "<=" | ">=" | "~=" | "&&" | "||" | "^^" => {
                        Some(Ty::Bool)
                    }
                    "dot" => Some(Ty::Float),
                    _ => match (&a, &b) {
                        (Some(Ty::Float | Ty::Int | Ty::Byte), Some(Ty::Struct(..))) => b,
                        (Some(Ty::Int | Ty::Byte), Some(Ty::Float)) => b,
                        _ => a,
                    },
                }
            }
            Expr::Ternary { cond, a, b, .. } => {
                self.expr(cond, sc);
                let t = self.expr(a, sc);
                self.expr(b, sc);
                t
            }
            Expr::New {
                outer,
                class,
                template,
                ..
            } => {
                for o in outer.iter().flatten() {
                    self.expr(o, sc);
                }
                let ct = self.expr(class, sc);
                if let Some(t) = template {
                    self.expr(t, sc);
                }
                match ct {
                    Some(Ty::Class(Some(c))) => Some(Ty::Object(c)),
                    _ => None,
                }
            }
            Expr::MetaCast { class, expr, .. } => {
                let l = class.lower();
                let s = self.class_ref(&l);
                self.emit(class.span, s, Role::Type, None);
                self.expr(expr, sc);
                Some(Ty::Class(Some(l)))
            }
            Expr::Macro(sp) => self.macro_type(*sp, sc),
            Expr::Error(_) => None,
        }
    }

    /// Names inside the `` `define``s of this file: each body is parsed and walked where it is
    /// written, in the scope of the file's class (none for a .uci). Only resolved names are
    /// reported: a body need not be an expression, and its parameters are placeholders.
    fn defines(&mut self) {
        if !self.src.contains("define") {
            return;
        }
        for d in crate::macros::scan_defines(self.src, self.fid) {
            if !self.touches(d.span) {
                continue;
            }
            let (body, off) = crate::macros::define_body_text(self.src, &d);
            if body.trim().is_empty() {
                continue;
            }
            let mut p = uc_syntax::parser::Parser::new(&body);
            let Ok(e) = p.parse_expr() else { continue };
            let probe = self.probe.take();
            self.shift = off;
            self.macro_src.push(body);
            let mut sc = Scope::default();
            self.expr(&e, &mut sc);
            self.macro_src.pop();
            self.shift = 0;
            self.probe = probe;
        }
    }

    /// Type of a macro used as an expression (`` `Eng.Core.Bind()``): its body, with arguments
    /// substituted, parsed and typed in the current scope. Occurrences inside the body are not
    /// reported.
    fn macro_type(&mut self, sp: Span, sc: &mut Scope) -> Option<Ty> {
        if self.macro_src.len() >= 8 {
            return None;
        }
        let src = self
            .macro_src
            .last()
            .map(|s| s.as_str())
            .unwrap_or(self.src);
        let text = src.get(sp.start as usize..sp.end as usize)?.to_string();
        // the arguments are code in the file: walk each in place so its names have occurrences
        // (references, go to definition, hover)
        if let Some((_, args)) = crate::macros::split_use_at(&text) {
            for (a, b) in args {
                let arg = text[a..b].to_string();
                if arg.is_empty() {
                    continue;
                }
                let mut p = uc_syntax::parser::Parser::new(&arg);
                let Ok(e) = p.parse_expr() else { continue };
                let off = sp.start + a as u32;
                let (probe, last, shift) = (self.probe, self.last_sym.take(), self.shift);
                self.probe = probe
                    .filter(|&x| x >= off && x <= off + arg.len() as u32)
                    .map(|x| x - off);
                self.shift = shift + off;
                self.macro_src.push(arg);
                self.expr(&e, sc);
                self.macro_src.pop();
                self.shift = shift;
                self.probe = probe;
                self.last_sym = last;
            }
        }
        let key = text.to_ascii_lowercase();
        let body = match self.macro_cache.get(&key) {
            Some(b) => b.clone(),
            None => {
                let b = crate::macros::split_use(&text).and_then(|(name, args)| {
                    let lname = name.to_ascii_lowercase();
                    if crate::macros::BUILTIN_MACROS.contains(&lname.as_str()) {
                        return None;
                    }
                    let d = self.ws.find_macro(self.fid, &lname)?;
                    Some(d.expand(&args))
                });
                self.macro_cache.insert(key, b.clone());
                b
            }
        }?;
        if body.trim().is_empty() {
            return None;
        }
        let mut p = uc_syntax::parser::Parser::new(&body);
        let e = p.parse_expr().ok()?;
        let (probe, last) = (self.probe.take(), self.last_sym.take());
        self.macro_src.push(body);
        self.quiet += 1;
        let t = self.expr(&e, sc);
        self.quiet -= 1;
        self.macro_src.pop();
        self.probe = probe;
        self.last_sym = last;
        t
    }

    /// `obj.name`
    /// returns (symbol, type, whether the receiver's type was known)
    fn member(
        &mut self,
        obj: &Expr,
        l: &str,
        sc: &mut Scope,
        call: bool,
    ) -> (Option<Sym>, Option<Ty>, bool) {
        let _ = call;
        match obj {
            Expr::Super { class, .. } => {
                let explicit = class.as_ref().map(|c| c.name.clone());
                // emit the Super(X) class occurrence
                self.expr(obj, sc);
                let r =
                    self.ws
                        .super_func(&self.class, sc.state.as_deref(), explicit.as_deref(), l);
                return match r {
                    Some((f, i)) => {
                        let owner = self.ws.class_of(f).unwrap().lname.clone();
                        let t = self.ws.class_of(f).unwrap().funcs[i]
                            .ret
                            .as_ref()
                            .map(|r| self.ws.resolve_type(&owner, r));
                        (Some(Sym::Func(f, i as u32)), t, true)
                    }
                    None => (None, None, true),
                };
            }
            Expr::Global(_) => {
                let r = self
                    .ws
                    .find_func(&self.class, None, l)
                    .map(|(f, i)| Sym::Func(f, i as u32));
                let t = self
                    .lookup_member(&Ty::Object(self.class.clone()), l, None)
                    .and_then(|x| x.1);
                return (r, t, true);
            }
            _ => {}
        }
        let ot = self.expr(obj, sc);
        if self.probe.is_some() {
            self.probe_recv = ot.clone();
        }
        if l == "default" || l == "static" || l == "const" {
            return (
                Some(Sym::Builtin("default")),
                match ot {
                    Some(Ty::Class(Some(c))) => Some(Ty::Object(c)),
                    Some(Ty::Class(None)) => Some(Ty::Object("object".into())),
                    o => o,
                },
                true,
            );
        }
        let Some(t) = ot else {
            return (None, None, false);
        };
        if t == Ty::Unknown {
            return (None, None, false);
        }
        // `self.Foo` / `default.Foo` inside a state still dispatches by the current state
        let state = if matches!(obj, Expr::Self_(_)) {
            sc.state.clone()
        } else {
            None
        };
        let known = !matches!(&t, Ty::Object(c) if self.ws.class(c).is_none());
        match self.lookup_member(&t, l, state.as_deref()) {
            // `X.Class` is class<type of X>, so `X.Class.default.Y` finds X's defaults
            Some((s, _)) if l == "class" && matches!(&t, Ty::Object(_)) => {
                let Ty::Object(c) = &t else { unreachable!() };
                (Some(s), Some(Ty::Class(Some(c.clone()))), known)
            }
            Some((s, t)) => (Some(s), t, known),
            None => (None, None, known),
        }
    }

    // ------------------------------------------------------------------ defaults
    fn defaults(&mut self, entries: &[DefaultEntry], class: Option<String>) {
        for e in entries {
            match e {
                DefaultEntry::Prop {
                    key, value, span, ..
                } => {
                    if !self.touches(*span) {
                        continue;
                    }
                    let kl = key.lower();
                    let s = class.as_ref().and_then(|c| {
                        self.ws
                            .find_var(c, &kl)
                            .map(|(f, i)| Sym::Var(f, i as u32))
                            // delegate properties are declared as `delegate Foo();`
                            .or_else(|| {
                                self.ws
                                    .find_func(c, None, &kl)
                                    .map(|(f, i)| Sym::Func(f, i as u32))
                            })
                    });
                    let role = if class.is_some() {
                        Role::Ref
                    } else {
                        Role::Soft
                    };
                    let ty = match &s {
                        Some(Sym::Var(f, i)) => {
                            let owner = self.ws.class_of(*f).unwrap().lname.clone();
                            Some(self.ws.resolve_type(
                                &owner,
                                &self.ws.class_of(*f).unwrap().vars[*i as usize].ty,
                            ))
                        }
                        _ => None,
                    };
                    self.emit(key.span, s, role, ty);
                    self.default_value(*value);
                }
                DefaultEntry::SubObject {
                    class: c,
                    name,
                    entries,
                    span,
                } => {
                    if !self.touches(*span) {
                        continue;
                    }
                    let cls = match c {
                        Some(c) => {
                            let l = c.lower();
                            let s = self.ws.class_file(&l).map(Sym::Class);
                            self.emit(c.span, s, Role::Soft, None);
                            Some(l)
                        }
                        None => name
                            .as_ref()
                            .and_then(|n| self.inherited_subobject_class(&n.lower())),
                    };
                    self.defaults(entries, cls);
                }
            }
        }
    }

    /// class of a subobject template declared in an ancestor's defaults (`Begin Object Name=X` override)
    fn inherited_subobject_class(&self, name: &str) -> Option<String> {
        for f in self.ws.chain(&self.class) {
            let file = self.ws.parsed(f);
            for it in &file.items {
                if let Item::Defaults(d) = it {
                    if let Some(c) = find_subobject(&d.entries, name) {
                        return Some(c);
                    }
                }
            }
        }
        None
    }

    /// object references inside a default value: `class'Foo'`, `SoundCue'Pkg.X'`, enum values
    fn default_value(&mut self, v: Span) {
        if !self.touches(v) {
            return;
        }
        let Some(text) = self.src.get(v.start as usize..v.end as usize) else {
            return;
        };
        let lx = lex(text);
        let toks = &lx.tokens;
        for (k, t) in toks.iter().enumerate() {
            if t.kind != Tk::Ident {
                continue;
            }
            let s = Span::new(v.start + t.start, v.start + t.end);
            let word = text[t.start as usize..t.end as usize].to_ascii_lowercase();
            let next = toks.get(k + 1);
            if let Some(n) = next.filter(|n| n.kind == Tk::Name && n.start == t.end) {
                let cls = self.ws.class_file(&word).map(Sym::Class);
                self.emit(s, cls, Role::Soft, None);
                if word == "class" {
                    let inner = &text[n.start as usize + 1..(n.end as usize).saturating_sub(1)];
                    let cn = inner.rsplit('.').next().unwrap_or(inner);
                    let off = v.start + n.end - 1 - cn.len() as u32;
                    let s2 = self.ws.class_file(&cn.to_ascii_lowercase()).map(Sym::Class);
                    self.emit(Span::new(off, off + cn.len() as u32), s2, Role::Soft, None);
                }
                continue;
            }
            // only enum values / consts are meaningful bare identifiers in values
            let prev_eq = k > 0
                && toks[k - 1].kind == Tk::Op
                && &text[toks[k - 1].start as usize..toks[k - 1].end as usize] == "=";
            let followed_by_eq = next
                .map(|n| n.kind == Tk::Op && &text[n.start as usize..n.end as usize] == "=")
                .unwrap_or(false);
            if followed_by_eq {
                continue; // struct field name inside (A=1,B=2)
            }
            if let Some((f, e, i)) = self.ws.find_enum_value(&self.class, &word) {
                self.emit(s, Some(Sym::EnumValue(f, e, i)), Role::Soft, None);
            } else if let Some((f, i)) = self.ws.find_const(&self.class, &word) {
                self.emit(s, Some(Sym::Const(f, i as u32)), Role::Soft, None);
            } else if let Some((f, i)) = self.ws.find_func(&self.class, None, &word) {
                // delegate assignment `OnFoo=HandleFoo`
                self.emit(s, Some(Sym::Func(f, i as u32)), Role::Soft, None);
            } else {
                let _ = prev_eq;
            }
        }
    }
}

fn collect_labels(stmts: &[Stmt], out: &mut Vec<(String, Span)>) {
    for s in stmts {
        match s {
            Stmt::Label(id) => out.push((id.lower(), id.span)),
            Stmt::Block(b) => collect_labels(&b.stmts, out),
            Stmt::If { then, els, .. } => {
                collect_labels(std::slice::from_ref(then), out);
                if let Some(e) = els {
                    collect_labels(std::slice::from_ref(e), out);
                }
            }
            Stmt::While { body, .. }
            | Stmt::DoUntil { body, .. }
            | Stmt::For { body, .. }
            | Stmt::ForEach { body, .. } => collect_labels(std::slice::from_ref(body), out),
            Stmt::Switch { body, .. } => collect_labels(body, out),
            _ => {}
        }
    }
}

fn find_subobject(entries: &[DefaultEntry], name: &str) -> Option<String> {
    for e in entries {
        if let DefaultEntry::SubObject {
            class,
            name: n,
            entries,
            ..
        } = e
        {
            if n.as_ref().map(|n| n.lower() == name).unwrap_or(false) {
                if let Some(c) = class {
                    return Some(c.lower());
                }
            }
            if let Some(c) = find_subobject(entries, name) {
                return Some(c);
            }
        }
    }
    None
}
