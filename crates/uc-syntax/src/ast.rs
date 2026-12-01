//! Syntax tree for UnrealScript (UE3 / UDK dialect).

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(start: u32, end: u32) -> Self {
        Span { start, end }
    }
    pub fn contains(&self, off: u32) -> bool {
        off >= self.start && off <= self.end
    }
    pub fn to(&self, other: Span) -> Span {
        Span { start: self.start.min(other.start), end: self.end.max(other.end) }
    }
}

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

impl Ident {
    pub fn lower(&self) -> String {
        self.name.to_ascii_lowercase()
    }
    pub fn is(&self, s: &str) -> bool {
        self.name.eq_ignore_ascii_case(s)
    }
}

#[derive(Clone, Debug)]
pub struct ParseError {
    pub span: Span,
    pub msg: String,
    /// accepted by the UDK compiler but suspicious
    pub warning: bool,
}

#[derive(Clone, Debug, Default)]
pub struct File {
    pub class: Option<ClassDecl>,
    pub items: Vec<Item>,
    pub errors: Vec<ParseError>,
}

#[derive(Clone, Debug)]
pub struct Modifier {
    pub name: Ident,
    /// raw argument text inside the parentheses, if any
    pub args: Vec<Ident>,
    pub args_span: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct ClassDecl {
    pub interface: bool,
    pub name: Ident,
    pub parent: Option<Ident>,
    pub parent_package: Option<Ident>,
    pub within: Option<Ident>,
    pub modifiers: Vec<Modifier>,
    pub span: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Var(VarDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Const(ConstDecl),
    Function(FuncDecl),
    State(StateDecl),
    Replication(ReplBlock),
    Defaults(DefaultsBlock),
    CppText(Span),
}

impl Item {
    pub fn span(&self) -> Span {
        match self {
            Item::Var(v) => v.span,
            Item::Struct(s) => s.span,
            Item::Enum(e) => e.span,
            Item::Const(c) => c.span,
            Item::Function(f) => f.span,
            Item::State(s) => s.span,
            Item::Replication(r) => r.span,
            Item::Defaults(d) => d.span,
            Item::CppText(s) => *s,
        }
    }
}

#[derive(Clone, Debug)]
pub enum TypeRef {
    Named { name: Ident, package: Option<Ident> },
    Array { inner: Box<TypeRef>, span: Span },
    Class { meta: Option<Ident>, span: Span },
    /// `delegate<Func>` or `delegate<Class.Func>`
    Delegate { class: Option<Ident>, func: Ident, span: Span },
    Map { span: Span },
    InlineEnum(Box<EnumDecl>),
    InlineStruct(Box<StructDecl>),
}

impl TypeRef {
    pub fn span(&self) -> Span {
        match self {
            TypeRef::Named { name, package } => package.as_ref().map(|p| p.span.to(name.span)).unwrap_or(name.span),
            TypeRef::Array { span, .. } | TypeRef::Class { span, .. } | TypeRef::Delegate { span, .. } | TypeRef::Map { span } => *span,
            TypeRef::InlineEnum(e) => e.span,
            TypeRef::InlineStruct(s) => s.span,
        }
    }
}

#[derive(Clone, Debug)]
pub struct VarName {
    pub name: Ident,
    pub dim: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct VarDecl {
    pub specs: Vec<Ident>,
    pub category: Option<Span>,
    pub ty: TypeRef,
    pub names: Vec<VarName>,
    pub span: Span,
    pub doc: Option<Span>,
    /// true for `local` declarations
    pub local: bool,
}

impl VarDecl {
    pub fn has(&self, spec: &str) -> bool {
        self.specs.iter().any(|s| s.is(spec))
    }
}

#[derive(Clone, Debug)]
pub struct StructDecl {
    pub specs: Vec<Ident>,
    pub name: Ident,
    pub parent: Option<Ident>,
    pub members: Vec<Item>,
    pub defaults: Option<DefaultsBlock>,
    pub span: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct EnumDecl {
    pub name: Ident,
    pub values: Vec<Ident>,
    pub span: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct ConstDecl {
    pub name: Ident,
    pub value: Span,
    pub span: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FuncKind {
    Function,
    Event,
    Delegate,
    Operator,
    PreOperator,
    PostOperator,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub specs: Vec<Ident>,
    pub ty: TypeRef,
    pub name: Ident,
    pub dim: Option<Span>,
    pub default: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct FuncDecl {
    pub specs: Vec<Ident>,
    pub kind: FuncKind,
    pub ret: Option<TypeRef>,
    pub name: Ident,
    pub params: Vec<Param>,
    pub body: Option<Block>,
    /// whole declaration including doc comment-less specifiers
    pub span: Span,
    /// from the first specifier to the closing parenthesis of the parameter list
    pub header: Span,
    pub doc: Option<Span>,
    pub state: Option<String>,
}

impl FuncDecl {
    pub fn has(&self, spec: &str) -> bool {
        self.specs.iter().any(|s| s.is(spec))
    }
    pub fn locals(&self) -> Vec<&VarDecl> {
        let mut out = vec![];
        if let Some(b) = &self.body {
            for s in &b.stmts {
                if let Stmt::Local(v) = s {
                    out.push(v);
                }
            }
        }
        out
    }
}

#[derive(Clone, Debug)]
pub struct StateDecl {
    pub specs: Vec<Ident>,
    pub name: Ident,
    pub parent: Option<Ident>,
    pub ignores: Vec<Ident>,
    pub functions: Vec<FuncDecl>,
    pub code: Vec<Stmt>,
    pub labels: Vec<Ident>,
    pub span: Span,
    pub body: Span,
    pub doc: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct ReplEntry {
    pub cond: Expr,
    pub names: Vec<Ident>,
}

#[derive(Clone, Debug)]
pub struct ReplBlock {
    pub entries: Vec<ReplEntry>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum DefaultEntry {
    /// `Key[(idx)|[idx]] = value` or `Key.Add(value)` style operations
    Prop { key: Ident, index: Option<Span>, op: Option<Ident>, value: Span, span: Span },
    SubObject { class: Option<Ident>, name: Option<Ident>, entries: Vec<DefaultEntry>, span: Span },
}

#[derive(Clone, Debug)]
pub struct DefaultsBlock {
    pub entries: Vec<DefaultEntry>,
    pub span: Span,
    pub body: Span,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Local(VarDecl),
    Const(ConstDecl),
    Expr(Expr),
    Block(Block),
    If { cond: Expr, then: Box<Stmt>, els: Option<Box<Stmt>>, span: Span },
    While { cond: Expr, body: Box<Stmt>, span: Span },
    DoUntil { body: Box<Stmt>, cond: Option<Expr>, span: Span },
    For { init: Option<Expr>, cond: Option<Expr>, step: Option<Expr>, body: Box<Stmt>, span: Span },
    ForEach { iter: Expr, body: Box<Stmt>, span: Span },
    Switch { expr: Expr, body: Vec<Stmt>, span: Span },
    Case { value: Option<Expr>, span: Span },
    Return { value: Option<Expr>, span: Span },
    Break(Span),
    Continue(Span),
    Goto { label: Expr, span: Span },
    Label(Ident),
    Stop(Span),
    Assert { cond: Expr, span: Span },
    Empty(Span),
    /// unparsable statement (recovered)
    Error(Span),
}

#[derive(Clone, Debug)]
pub enum Lit {
    Int,
    Float,
    Str,
    Name,
    Bool,
    None,
    Class { class: Ident, package: Option<Ident> },
    /// `Class'Pkg.Obj'` other than class
    Object { class: Ident, path: Span },
}

#[derive(Clone, Debug)]
pub enum Expr {
    Ident(Ident),
    Lit(Lit, Span),
    Self_(Span),
    Super { class: Option<Ident>, span: Span },
    Global(Span),
    Default(Span),
    Static(Span),
    Const(Span),
    Call { callee: Box<Expr>, args: Vec<Option<Expr>>, span: Span },
    Member { obj: Box<Expr>, name: Ident, span: Span },
    Index { obj: Box<Expr>, index: Box<Expr>, span: Span },
    Unary { op: String, expr: Box<Expr>, postfix: bool, span: Span },
    Binary { op: String, lhs: Box<Expr>, rhs: Box<Expr>, span: Span },
    Ternary { cond: Box<Expr>, a: Box<Expr>, b: Box<Expr>, span: Span },
    New { outer: Vec<Option<Expr>>, class: Box<Expr>, template: Option<Box<Expr>>, span: Span },
    /// `class<Foo>(expr)` meta-class cast
    MetaCast { class: Ident, expr: Box<Expr>, span: Span },
    Macro(Span),
    Error(Span),
}

impl Expr {
    pub fn span(&self) -> Span {
        match self {
            Expr::Ident(i) => i.span,
            Expr::Lit(_, s)
            | Expr::Self_(s)
            | Expr::Global(s)
            | Expr::Default(s)
            | Expr::Static(s)
            | Expr::Const(s)
            | Expr::Macro(s)
            | Expr::Error(s) => *s,
            Expr::Super { span, .. }
            | Expr::Call { span, .. }
            | Expr::Member { span, .. }
            | Expr::Index { span, .. }
            | Expr::Unary { span, .. }
            | Expr::Binary { span, .. }
            | Expr::Ternary { span, .. }
            | Expr::New { span, .. }
            | Expr::MetaCast { span, .. } => *span,
        }
    }
}

impl Stmt {
    pub fn span(&self) -> Span {
        match self {
            Stmt::Local(v) => v.span,
            Stmt::Const(c) => c.span,
            Stmt::Expr(e) => e.span(),
            Stmt::Block(b) => b.span,
            Stmt::Label(i) => i.span,
            Stmt::If { span, .. }
            | Stmt::While { span, .. }
            | Stmt::DoUntil { span, .. }
            | Stmt::For { span, .. }
            | Stmt::ForEach { span, .. }
            | Stmt::Switch { span, .. }
            | Stmt::Case { span, .. }
            | Stmt::Return { span, .. }
            | Stmt::Goto { span, .. }
            | Stmt::Assert { span, .. } => *span,
            Stmt::Break(s) | Stmt::Continue(s) | Stmt::Stop(s) | Stmt::Empty(s) | Stmt::Error(s) => *s,
        }
    }
}

impl TypeRef {
    /// every type-name identifier inside this type reference (for lookups and highlighting)
    pub fn idents(&self) -> Vec<&Ident> {
        match self {
            TypeRef::Named { name, package } => package.iter().chain(std::iter::once(name)).collect(),
            TypeRef::Array { inner, .. } => inner.idents(),
            TypeRef::Class { meta, .. } => meta.iter().collect(),
            TypeRef::Delegate { class, func, .. } => class.iter().chain(std::iter::once(func)).collect(),
            _ => vec![],
        }
    }
}
