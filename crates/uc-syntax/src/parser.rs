//! Recursive-descent parser for UnrealScript with error recovery.

use crate::ast::*;
use crate::lexer::{lex, Comment, Tk, Token};

pub struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token>,
    comments: Vec<Comment>,
    pos: usize,
    errors: Vec<ParseError>,
}

const VAR_SPECS: &[&str] = &[
    "config", "globalconfig", "localized", "const", "editconst", "transient", "native", "noexport", "private",
    "protected", "public", "repnotify", "input", "export", "editinline", "deprecated", "noclear", "edithide",
    "editfixedsize", "editoronly", "notforconsole", "duplicatetransient", "noimport", "databinding",
    "nontransactional", "archetype", "crosslevelpassive", "crosslevelactive", "editinlineuse", "interp",
    "instanced", "repretry", "serializetext", "init", "edfindable", "editinlinenotify", "skip", "privatewrite",
    "protectedwrite", "editortextbox", "edittextbox", "dllimport", "allowabstract", "edithide", "assetregistrysearchable",
];
const FUNC_SPECS: &[&str] = &[
    "simulated", "reliable", "unreliable", "server", "client", "static", "final", "native", "private", "protected",
    "public", "latent", "iterator", "singular", "exec", "const", "noexport", "noexportheader", "virtual", "k2call",
    "k2pure", "k2override", "demorecording", "coerce", "expands", "intrinsic", "dllimport", "editoronly", "transient",
];
const FUNC_KW: &[&str] = &["function", "event", "delegate", "operator", "preoperator", "postoperator"];
const STRUCT_SPECS: &[&str] = &[
    "native", "immutable", "immutablewhencooked", "transient", "export", "atomic", "atomicwhencooked",
    "strictconfig", "init", "noexport",
];

fn binop_prec(op: &str) -> Option<u8> {
    // UnrealScript precedences (lower binds tighter); assignment handled separately
    Some(match op {
        "**" => 12,
        "*" | "/" | "%" | "dot" | "cross" => 16,
        "+" | "-" => 20,
        "<<" | ">>" | ">>>" => 22,
        "<" | ">" | "<=" | ">=" | "==" | "!=" | "~=" | "clockwisefrom" => 24,
        "&" | "|" | "^" => 28,
        "&&" | "^^" => 30,
        "||" => 32,
        "$" | "@" => 40,
        _ => return None,
    })
}
const TERNARY_PREC: u8 = 41;
const ASSIGN_OPS: &[&str] = &["=", "+=", "-=", "*=", "/=", "$=", "@=", "|=", "&=", "%="];

type R<T> = Result<T, ()>;

impl<'a> Parser<'a> {
    pub fn new(src: &'a str) -> Self {
        let lx = lex(src);
        Parser { src, toks: lx.tokens, comments: lx.comments, pos: 0, errors: vec![] }
    }

    // ------------------------------------------------------------------ token helpers
    fn tok(&self) -> &Token {
        &self.toks[self.pos]
    }
    fn tok_at(&self, k: usize) -> &Token {
        &self.toks[(self.pos + k).min(self.toks.len() - 1)]
    }
    fn text_of(&self, t: &Token) -> &'a str {
        &self.src[t.start as usize..t.end as usize]
    }
    fn text(&self) -> &'a str {
        self.text_of(self.tok())
    }
    fn kind(&self) -> Tk {
        self.tok().kind
    }
    fn at_eof(&self) -> bool {
        self.kind() == Tk::Eof
    }
    fn is_kw(&self, s: &str) -> bool {
        self.kind() == Tk::Ident && self.text().eq_ignore_ascii_case(s)
    }
    fn is_kw_at(&self, k: usize, s: &str) -> bool {
        let t = self.tok_at(k);
        t.kind == Tk::Ident && self.text_of(t).eq_ignore_ascii_case(s)
    }
    fn is_op(&self, s: &str) -> bool {
        self.kind() == Tk::Op && self.text() == s
    }
    fn is_op_at(&self, k: usize, s: &str) -> bool {
        let t = self.tok_at(k);
        t.kind == Tk::Op && self.text_of(t) == s
    }
    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn span_here(&self) -> Span {
        Span::new(self.tok().start, self.tok().end)
    }
    fn prev_end(&self) -> u32 {
        if self.pos == 0 {
            0
        } else {
            self.toks[self.pos - 1].end
        }
    }
    fn err(&mut self, msg: impl Into<String>) {
        let span = self.span_here();
        if self
            .errors
            .last()
            .is_some_and(|e| e.span.start == span.start && !e.warning)
        {
            return; // one error per position (nested blocks missing the same '}')
        }
        self.errors.push(ParseError {
            span,
            msg: msg.into(),
            warning: false,
        });
    }
    /// something the UDK compiler accepts but that is almost certainly a mistake
    fn warn(&mut self, msg: impl Into<String>) {
        let span = self.span_here();
        self.errors.push(ParseError { span, msg: msg.into(), warning: true });
    }
    fn expect_op(&mut self, s: &str) -> R<()> {
        if self.is_op(s) {
            self.bump();
            Ok(())
        } else {
            self.err(format!("expected '{}', found '{}'", s, self.text()));
            Err(())
        }
    }
    fn eat_op(&mut self, s: &str) -> bool {
        if self.is_op(s) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn eat_kw(&mut self, s: &str) -> bool {
        if self.is_kw(s) {
            self.bump();
            true
        } else {
            false
        }
    }
    /// Consume one '>' (splitting '>>' / '>>>' tokens).
    fn eat_gt(&mut self) -> R<()> {
        if self.kind() == Tk::Op {
            let t = self.text();
            if t == ">" {
                self.bump();
                return Ok(());
            }
            if t == ">>" || t == ">>>" || t == ">=" || t == ">>=" {
                self.toks[self.pos].start += 1;
                return Ok(());
            }
        }
        self.err("expected '>'");
        Err(())
    }
    fn ident(&mut self) -> R<Ident> {
        if self.kind() == Tk::Ident {
            let t = self.bump();
            Ok(Ident { name: self.text_of(&t).to_string(), span: Span::new(t.start, t.end) })
        } else {
            self.err(format!("expected identifier, found '{}'", self.text()));
            Err(())
        }
    }
    fn skip_balanced(&mut self, open: &str, close: &str) {
        // at `open`
        let mut depth = 0i32;
        loop {
            if self.at_eof() {
                return;
            }
            if self.is_op(open) {
                depth += 1;
            } else if self.is_op(close) {
                depth -= 1;
                if depth == 0 {
                    self.bump();
                    return;
                }
            }
            self.bump();
        }
    }
    fn skip_macro(&mut self) -> Span {
        let t = self.bump();
        let mut sp = Span::new(t.start, t.end);
        // `macro(args) directly attached
        if self.is_op("(") && !self.newline_between(t.end, self.tok().start) {
            self.skip_balanced("(", ")");
            sp.end = self.prev_end();
        }
        sp
    }
    /// the current token is the first one on its line
    fn at_line_start(&self) -> bool {
        let s = self.tok().start as usize;
        let ls = self.src[..s].rfind('\n').map_or(0, |i| i + 1);
        self.src[ls..s].trim().is_empty()
    }

    /// a declaration starts here at the beginning of a line (function, state, var, defaultproperties, ...):
    /// used to stop error recovery from swallowing the next declaration
    fn at_item_start(&self) -> bool {
        if self.kind() != Tk::Ident || !self.at_line_start() {
            return false;
        }
        let w = self.text().to_ascii_lowercase();
        match w.as_str() {
            "defaultproperties"
            | "structdefaultproperties"
            | "replication"
            | "cpptext"
            | "structcpptext" => return self.is_op_at(1, "{"),
            "var" => return self.is_op_at(1, "(") || self.tok_at(1).kind == Tk::Ident,
            "state" => {
                return self.tok_at(1).kind == Tk::Ident
                    && (self.is_op_at(2, "{")
                        || self.is_kw_at(2, "extends")
                        || self.is_op_at(2, "("))
            }
            "auto" => return self.is_kw_at(1, "state") || self.is_kw_at(2, "state"),
            _ => {}
        }
        let mut k = 0;
        loop {
            let t = self.tok_at(k);
            if t.kind != Tk::Ident {
                return false;
            }
            let w = self.text_of(t).to_ascii_lowercase();
            if FUNC_KW.contains(&w.as_str()) {
                return self.tok_at(k + 1).kind == Tk::Ident;
            }
            if w == "state" && k > 0 {
                return self.tok_at(k + 1).kind == Tk::Ident;
            }
            if !FUNC_SPECS.contains(&w.as_str()) || self.is_op_at(k + 1, "(") || k > 6 {
                return false;
            }
            k += 1;
        }
    }

    /// after an error: a new statement probably starts at this line break (the previous line looks complete)
    fn at_stmt_line_start(&self) -> bool {
        if self.pos == 0 || !self.newline_between(self.prev_end(), self.tok().start) {
            return false;
        }
        if !matches!(self.kind(), Tk::Ident | Tk::Macro) {
            return false;
        }
        let p = &self.toks[self.pos - 1];
        p.kind != Tk::Op || matches!(self.text_of(p), ")" | "]")
    }

    /// recover: skip to after the next ';' at depth 0, or stop before a '}' closing the current level,
    /// a declaration, or a line that starts a new statement
    fn recover_stmt(&mut self) {
        let mut depth = 0i32;
        let first = self.pos;
        while !self.at_eof() {
            if self.pos > first && (self.at_item_start() || self.at_stmt_line_start()) {
                return;
            }
            if self.is_op("{") || self.is_op("(") || self.is_op("[") {
                depth += 1;
            } else if self.is_op("}") || self.is_op(")") || self.is_op("]") {
                if depth == 0 {
                    return;
                }
                depth -= 1;
                if depth == 0 && self.is_op("}") {
                    self.bump();
                    return;
                }
            } else if self.is_op(";") && depth == 0 {
                self.bump();
                return;
            }
            self.bump();
        }
    }
    fn doc_before(&self, off: u32) -> Option<Span> {
        // last comment ending before off with only whitespace in between
        let idx = self.comments.partition_point(|c| c.end <= off);
        if idx == 0 {
            return None;
        }
        let c = &self.comments[idx - 1];
        let between = &self.src[c.end as usize..off as usize];
        if between.trim().is_empty() && between.matches('\n').count() <= 1 {
            // include a run of adjacent // comments
            let mut start = c.start;
            let mut k = idx - 1;
            while k > 0 {
                let p = &self.comments[k - 1];
                let gap = &self.src[p.end as usize..start as usize];
                if gap.trim().is_empty() && gap.matches('\n').count() <= 1 {
                    start = p.start;
                    k -= 1;
                } else {
                    break;
                }
            }
            Some(Span::new(start, c.end))
        } else {
            None
        }
    }

    // ------------------------------------------------------------------ file
    pub fn parse_file(mut self) -> File {
        let mut file = File::default();
        while !self.at_eof() {
            let before = self.pos;
            match self.parse_item(&mut file) {
                Ok(()) => {}
                Err(()) => self.recover_item(),
            }
            if self.pos == before {
                self.bump();
            }
        }
        file.errors = self.errors;
        file
    }

    fn recover_item(&mut self) {
        // skip to the next ';' or balanced '}' at depth 0, or stop before the next declaration
        let mut depth = 0i32;
        let first = self.pos;
        while !self.at_eof() {
            if self.pos > first && self.at_item_start() {
                return;
            }
            if self.is_op("{") {
                depth += 1;
            } else if self.is_op("}") {
                depth -= 1;
                if depth <= 0 {
                    self.bump();
                    return;
                }
            } else if self.is_op(";") && depth == 0 {
                self.bump();
                return;
            }
            self.bump();
        }
    }

    fn parse_item(&mut self, file: &mut File) -> R<()> {
        if self.kind() == Tk::Macro {
            self.skip_macro();
            return Ok(());
        }
        if self.eat_op(";") {
            return Ok(());
        }
        if file.class.is_none() && (self.is_kw("class") || self.is_kw("interface")) {
            file.class = Some(self.parse_class_decl()?);
            return Ok(());
        }
        let item = self.parse_member(None)?;
        if let Some(it) = item {
            file.items.push(it);
        }
        Ok(())
    }

    fn parse_class_decl(&mut self) -> R<ClassDecl> {
        let start = self.tok().start;
        let doc = self.doc_before(start);
        let interface = self.is_kw("interface");
        self.bump();
        let name = self.ident()?;
        let mut parent = None;
        let mut parent_package = None;
        let mut within = None;
        let mut modifiers = vec![];
        while !self.at_eof() && !self.is_op(";") {
            if self.kind() == Tk::Macro {
                self.skip_macro();
                continue;
            }
            if self.eat_kw("extends") {
                let mut p = self.ident()?;
                if self.eat_op(".") {
                    parent_package = Some(p);
                    p = self.ident()?;
                }
                parent = Some(p);
                continue;
            }
            if self.eat_kw("within") {
                let mut w = self.ident()?;
                if self.eat_op(".") {
                    w = self.ident()?;
                }
                within = Some(w);
                continue;
            }
            if self.kind() == Tk::Ident {
                let m = self.ident()?;
                let mut args = vec![];
                let mut args_span = None;
                if self.is_op("(") {
                    let s = self.tok().start;
                    self.bump();
                    let mut depth = 1;
                    while !self.at_eof() {
                        if self.is_op("(") {
                            depth += 1;
                        } else if self.is_op(")") {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        if self.kind() == Tk::Ident {
                            let t = self.bump();
                            args.push(Ident { name: self.text_of(&t).to_string(), span: Span::new(t.start, t.end) });
                        } else {
                            self.bump();
                        }
                    }
                    let e = self.tok().end;
                    self.expect_op(")")?;
                    args_span = Some(Span::new(s, e));
                }
                modifiers.push(Modifier { name: m, args, args_span });
                continue;
            }
            self.err("unexpected token in class declaration");
            return Err(());
        }
        let end = self.tok().end;
        self.expect_op(";")?;
        Ok(ClassDecl { interface, name, parent, parent_package, within, modifiers, span: Span::new(start, end), doc })
    }

    /// Members allowed at class scope (and, with `in_struct`, inside structs).
    fn parse_member(&mut self, state: Option<&str>) -> R<Option<Item>> {
        let start = self.tok().start;
        if self.is_kw("var") {
            return Ok(Some(Item::Var(self.parse_var(false)?)));
        }
        if self.is_kw("struct") && !self.is_op_at(1, "<") {
            let s = self.parse_struct()?;
            self.eat_op(";");
            return Ok(Some(Item::Struct(s)));
        }
        if self.is_kw("enum") {
            let e = self.parse_enum()?;
            self.eat_op(";");
            return Ok(Some(Item::Enum(e)));
        }
        if self.is_kw("const") && self.tok_at(1).kind == Tk::Ident && self.is_op_at(2, "=") {
            let doc = self.doc_before(start);
            self.bump();
            let name = self.ident()?;
            self.expect_op("=")?;
            let vs = self.tok().start;
            while !self.at_eof() && !self.is_op(";") {
                self.bump();
            }
            let ve = self.prev_end();
            let end = self.tok().end;
            self.expect_op(";")?;
            return Ok(Some(Item::Const(ConstDecl { name, value: Span::new(vs, ve), span: Span::new(start, end), doc })));
        }
        if self.is_kw("cpptext") || self.is_kw("structcpptext") {
            self.bump();
            if self.is_op("{") {
                self.skip_balanced("{", "}");
            }
            return Ok(Some(Item::CppText(Span::new(start, self.prev_end()))));
        }
        if self.is_kw("replication") {
            return Ok(Some(Item::Replication(self.parse_replication()?)));
        }
        if self.is_kw("defaultproperties") || self.is_kw("structdefaultproperties") {
            return Ok(Some(Item::Defaults(self.parse_defaults()?)));
        }
        // specifiers then state / function keyword
        let mut k = 0;
        loop {
            let t = self.tok_at(k);
            if t.kind == Tk::Macro {
                k += 1;
                if self.is_op_at(k, "(") {
                    // macro args: give up lookahead simplicity, handled below by skipping
                }
                continue;
            }
            if t.kind != Tk::Ident {
                break;
            }
            let w = self.text_of(t).to_ascii_lowercase();
            if w == "state" {
                if state.is_some() {
                    self.err("nested state");
                    return Err(());
                }
                return Ok(Some(Item::State(self.parse_state()?)));
            }
            if FUNC_KW.contains(&w.as_str()) {
                return Ok(Some(Item::Function(self.parse_function(state)?)));
            }
            if FUNC_SPECS.contains(&w.as_str()) || w == "auto" || w == "editable" {
                k += 1;
                if self.is_op_at(k, "(") {
                    // native(123) / state() ; skip parenthesised argument in lookahead
                    let mut depth = 0;
                    loop {
                        let tt = self.tok_at(k);
                        if tt.kind == Tk::Eof {
                            break;
                        }
                        let tx = self.text_of(tt);
                        if tt.kind == Tk::Op && tx == "(" {
                            depth += 1;
                        } else if tt.kind == Tk::Op && tx == ")" {
                            depth -= 1;
                            if depth == 0 {
                                k += 1;
                                break;
                            }
                        }
                        k += 1;
                    }
                }
                continue;
            }
            break;
        }
        self.err(format!("unexpected '{}'", self.text()));
        Err(())
    }

    // ------------------------------------------------------------------ declarations
    fn parse_var(&mut self, local: bool) -> R<VarDecl> {
        let start = self.tok().start;
        let doc = self.doc_before(start);
        self.bump(); // var / local
        let mut category = None;
        if !local && self.is_op("(") {
            let s = self.tok().start;
            self.skip_balanced("(", ")");
            category = Some(Span::new(s, self.prev_end()));
        }
        let mut specs = vec![];
        loop {
            if self.kind() == Tk::Macro {
                self.skip_macro();
                continue;
            }
            if self.kind() == Tk::Ident {
                let w = self.text().to_ascii_lowercase();
                if VAR_SPECS.contains(&w.as_str()) {
                    // `const` can't be a type; `native` might be followed by (...)
                    let id = self.ident()?;
                    specs.push(id);
                    if self.is_op("(") {
                        self.skip_balanced("(", ")");
                    }
                    if self.is_op("{") {
                        self.skip_balanced("{", "}");
                    }
                    continue;
                }
            }
            break;
        }
        let ty = self.parse_type()?;
        let mut names = vec![];
        loop {
            let name = self.ident()?;
            let mut dim = None;
            if self.is_op("[") {
                let s = self.tok().start;
                self.skip_balanced("[", "]");
                dim = Some(Span::new(s, self.prev_end()));
            }
            // metadata <...>
            if self.is_op("<") {
                self.skip_metadata();
            }
            names.push(VarName { name, dim });
            if self.eat_op(",") {
                continue;
            }
            break;
        }
        // native var declarations may carry a {cpp type} after the name
        if self.is_op("{") {
            self.skip_balanced("{", "}");
        }
        let end = self.tok().end;
        self.expect_op(";")?;
        Ok(VarDecl { specs, category, ty, names, span: Span::new(start, end), doc, local })
    }

    fn skip_metadata(&mut self) {
        // '<' ... '>' ; tolerant to '>>' splits
        self.bump();
        while !self.at_eof() {
            if self.is_op(">") {
                self.bump();
                return;
            }
            if self.is_op(";") {
                return;
            }
            if self.is_op(">>") {
                self.toks[self.pos].start += 1;
                self.bump();
                return;
            }
            self.bump();
        }
    }

    fn parse_type(&mut self) -> R<TypeRef> {
        let s = self.tok().start;
        if self.is_kw("array") && self.is_op_at(1, "<") {
            self.bump();
            self.bump();
            while self.kind() == Tk::Ident && VAR_SPECS.contains(&self.text().to_ascii_lowercase().as_str()) && self.tok_at(1).kind == Tk::Ident {
                self.bump();
            }
            let inner = self.parse_type()?;
            self.eat_gt()?;
            return Ok(TypeRef::Array { inner: Box::new(inner), span: Span::new(s, self.prev_end()) });
        }
        if self.is_kw("class") {
            self.bump();
            let mut meta = None;
            if self.is_op("<") {
                self.bump();
                let mut m = self.ident()?;
                if self.eat_op(".") {
                    m = self.ident()?;
                }
                meta = Some(m);
                self.eat_gt()?;
            }
            return Ok(TypeRef::Class { meta, span: Span::new(s, self.prev_end()) });
        }
        if self.is_kw("delegate") && self.is_op_at(1, "<") {
            self.bump();
            self.bump();
            let mut f = self.ident()?;
            let mut class = None;
            if self.eat_op(".") {
                class = Some(f);
                f = self.ident()?;
            }
            self.eat_gt()?;
            return Ok(TypeRef::Delegate { class, func: f, span: Span::new(s, self.prev_end()) });
        }
        if self.is_kw("map") && self.is_op_at(1, "{") {
            self.bump();
            self.skip_balanced("{", "}");
            return Ok(TypeRef::Map { span: Span::new(s, self.prev_end()) });
        }
        if self.is_kw("enum") {
            return Ok(TypeRef::InlineEnum(Box::new(self.parse_enum()?)));
        }
        if self.is_kw("struct") {
            return Ok(TypeRef::InlineStruct(Box::new(self.parse_struct()?)));
        }
        let name = self.ident()?;
        if self.is_op(".") && self.tok_at(1).kind == Tk::Ident {
            self.bump();
            let inner = self.ident()?;
            return Ok(TypeRef::Named { name: inner, package: Some(name) });
        }
        Ok(TypeRef::Named { name, package: None })
    }

    fn parse_struct(&mut self) -> R<StructDecl> {
        let start = self.tok().start;
        let doc = self.doc_before(start);
        self.bump(); // struct
        let mut specs = vec![];
        if self.is_op("{") && self.tok_at(1).kind == Tk::Ident {
            // struct {cpp name} Name
            self.skip_balanced("{", "}");
        }
        while self.kind() == Tk::Ident && STRUCT_SPECS.contains(&self.text().to_ascii_lowercase().as_str()) {
            // the last identifier before '{' / extends is the name
            if self.tok_at(1).kind == Tk::Op && (self.is_op_at(1, "{") || self.is_kw_at(1, "extends")) {
                break;
            }
            if self.is_kw_at(1, "extends") {
                break;
            }
            specs.push(self.ident()?);
        }
        let name = self.ident()?;
        let mut parent = None;
        if self.eat_kw("extends") {
            let mut p = self.ident()?;
            if self.eat_op(".") {
                p = self.ident()?;
            }
            parent = Some(p);
        }
        self.expect_op("{")?;
        let mut members = vec![];
        let mut defaults = None;
        while !self.at_eof() && !self.is_op("}") {
            let before = self.pos;
            if self.kind() == Tk::Macro {
                self.skip_macro();
                continue;
            }
            if self.eat_op(";") {
                continue;
            }
            if self.is_kw("structdefaultproperties") || self.is_kw("defaultproperties") {
                defaults = Some(self.parse_defaults()?);
                continue;
            }
            if self.is_kw("structcpptext") || self.is_kw("cpptext") {
                self.bump();
                if self.is_op("{") {
                    self.skip_balanced("{", "}");
                }
                continue;
            }
            match self.parse_member(None) {
                Ok(Some(it)) => members.push(it),
                Ok(None) => {}
                Err(()) => self.recover_item(),
            }
            if self.pos == before {
                self.bump();
            }
        }
        let end = self.tok().end;
        self.expect_op("}")?;
        Ok(StructDecl { specs, name, parent, members, defaults, span: Span::new(start, end), doc })
    }

    fn parse_enum(&mut self) -> R<EnumDecl> {
        let start = self.tok().start;
        let doc = self.doc_before(start);
        self.bump();
        let name = self.ident()?;
        self.expect_op("{")?;
        let mut values = vec![];
        while !self.at_eof() && !self.is_op("}") {
            if self.kind() == Tk::Ident {
                values.push(self.ident()?);
                if self.is_op("<") {
                    self.skip_metadata();
                }
            } else if self.kind() == Tk::Macro {
                self.skip_macro();
            } else {
                self.bump();
            }
        }
        let end = self.tok().end;
        self.expect_op("}")?;
        Ok(EnumDecl { name, values, span: Span::new(start, end), doc })
    }

    fn parse_function(&mut self, state: Option<&str>) -> R<FuncDecl> {
        let start = self.tok().start;
        let doc = self.doc_before(start);
        let mut specs = vec![];
        let kind;
        loop {
            if self.kind() == Tk::Macro {
                self.skip_macro();
                continue;
            }
            let w = self.text().to_ascii_lowercase();
            if FUNC_KW.contains(&w.as_str()) {
                kind = match w.as_str() {
                    "function" => FuncKind::Function,
                    "event" => FuncKind::Event,
                    "delegate" => FuncKind::Delegate,
                    "operator" => FuncKind::Operator,
                    "preoperator" => FuncKind::PreOperator,
                    _ => FuncKind::PostOperator,
                };
                self.bump();
                if self.is_op("(") {
                    self.skip_balanced("(", ")");
                }
                // specifiers may also follow the keyword: `function native int Foo()`
                while self.kind() == Tk::Ident
                    && FUNC_SPECS.contains(&self.text().to_ascii_lowercase().as_str())
                    && !self.is_op_at(1, "(")
                    && (self.tok_at(1).kind == Tk::Ident)
                {
                    specs.push(self.ident()?);
                }
                break;
            }
            let id = self.ident()?;
            specs.push(id);
            if self.is_op("(") {
                self.skip_balanced("(", ")");
            }
        }
        // return type and name
        let (ret, name) = if matches!(kind, FuncKind::Operator | FuncKind::PreOperator | FuncKind::PostOperator) {
            let ty = self.parse_type()?;
            if self.is_op("(") {
                // no return type: the "type" was the name
                match ty {
                    TypeRef::Named { name, package: None } => (None, name),
                    _ => {
                        self.err("bad operator declaration");
                        return Err(());
                    }
                }
            } else {
                let t = self.bump();
                let mut end = t.end;
                // some operators span two tokens (e.g. '>' '>' written apart is not supported); accept one
                if self.kind() == Tk::Op && !self.is_op("(") && self.tok().start == end {
                    end = self.bump().end;
                }
                (Some(ty), Ident { name: self.src[t.start as usize..end as usize].to_string(), span: Span::new(t.start, end) })
            }
        } else {
            let ty = self.parse_type()?;
            if self.is_op("(") {
                match ty {
                    TypeRef::Named { name, package: None } => (None, name),
                    _ => {
                        self.err("missing function name");
                        return Err(());
                    }
                }
            } else {
                let n = self.ident()?;
                (Some(ty), n)
            }
        };
        self.expect_op("(")?;
        let mut params = vec![];
        while !self.at_eof() && !self.is_op(")") {
            params.push(self.parse_param()?);
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")?;
        let header_end = self.prev_end();
        // trailing `const` (a C++ const method: changes nothing on its object) is kept as a
        // specifier; a trailing `native` is a leftover with no meaning
        while self.kind() == Tk::Ident && (self.is_kw("const") || self.is_kw("native")) {
            if self.is_kw("const") {
                specs.push(self.ident()?);
            } else {
                self.bump();
            }
        }
        let mut body = None;
        if self.is_op("{") {
            body = Some(self.parse_block()?);
        } else {
            self.expect_op(";")?;
        }
        let end = self.prev_end();
        self.eat_op(";");
        Ok(FuncDecl {
            specs,
            kind,
            ret,
            name,
            params,
            body,
            span: Span::new(start, end),
            header: Span::new(start, header_end),
            doc,
            state: state.map(|s| s.to_string()),
        })
    }

    fn parse_param(&mut self) -> R<Param> {
        let mut specs = vec![];
        while self.kind() == Tk::Ident
            && matches!(
                self.text().to_ascii_lowercase().as_str(),
                "optional" | "out" | "coerce" | "const" | "skip" | "init" | "ref"
            )
        {
            specs.push(self.ident()?);
        }
        let ty = self.parse_type()?;
        let name = self.ident()?;
        let mut dim = None;
        if self.is_op("[") {
            let s = self.tok().start;
            self.skip_balanced("[", "]");
            dim = Some(Span::new(s, self.prev_end()));
        }
        let mut default = None;
        if self.eat_op("=") {
            default = Some(self.parse_expr()?);
        }
        Ok(Param { specs, ty, name, dim, default })
    }

    fn parse_state(&mut self) -> R<StateDecl> {
        let start = self.tok().start;
        let doc = self.doc_before(start);
        let mut specs = vec![];
        while !self.is_kw("state") {
            if self.kind() == Tk::Macro {
                self.skip_macro();
                continue;
            }
            specs.push(self.ident()?);
        }
        self.bump(); // state
        if self.is_op("(") {
            self.skip_balanced("(", ")");
            specs.push(Ident { name: "editable".into(), span: Span::new(start, start) });
        }
        let name = self.ident()?;
        let mut parent = None;
        if self.eat_kw("extends") {
            parent = Some(self.ident()?);
        }
        while self.kind() == Tk::Macro {
            self.skip_macro();
        }
        let mut st = StateDecl {
            specs,
            name: name.clone(),
            parent,
            ignores: vec![],
            functions: vec![],
            code: vec![],
            labels: vec![],
            span: Span::new(start, start),
            body: Span::new(start, start),
            doc,
        };
        if self.eat_op(";") {
            st.span.end = self.prev_end();
            return Ok(st);
        }
        let bs = self.tok().start;
        self.expect_op("{")?;
        let sname = name.name.clone();
        while !self.at_eof() && !self.is_op("}") {
            let before = self.pos;
            if self.is_kw("ignores") {
                self.bump();
                while !self.at_eof() && !self.is_op(";") {
                    if self.kind() == Tk::Ident {
                        st.ignores.push(self.ident()?);
                    } else {
                        self.bump();
                    }
                }
                self.eat_op(";");
                continue;
            }
            if self.looks_like_function() {
                match self.parse_function(Some(&sname)) {
                    Ok(f) => st.functions.push(f),
                    Err(()) => self.recover_item(),
                }
                continue;
            }
            if self.kind() == Tk::Ident && self.is_op_at(1, ":") && !self.is_kw("default") && !self.is_kw("case") {
                let l = self.ident()?;
                self.bump();
                st.labels.push(l.clone());
                st.code.push(Stmt::Label(l));
                continue;
            }
            match self.parse_stmt() {
                Ok(s) => st.code.push(s),
                Err(()) => {
                    let s = self.tok().start;
                    self.recover_stmt();
                    st.code.push(Stmt::Error(Span::new(s, self.prev_end())));
                }
            }
            if self.pos == before {
                self.bump();
            }
        }
        let be = self.tok().end;
        self.expect_op("}")?;
        st.body = Span::new(bs, be);
        st.span = Span::new(start, be);
        self.eat_op(";");
        Ok(st)
    }

    fn looks_like_function(&self) -> bool {
        let mut k = 0;
        loop {
            let t = self.tok_at(k);
            if t.kind == Tk::Macro {
                k += 1;
                continue;
            }
            if t.kind != Tk::Ident {
                return false;
            }
            let w = self.text_of(t).to_ascii_lowercase();
            if FUNC_KW.contains(&w.as_str()) {
                return true;
            }
            if !FUNC_SPECS.contains(&w.as_str()) {
                return false;
            }
            k += 1;
            if self.is_op_at(k, "(") {
                let mut depth = 0;
                loop {
                    let tt = self.tok_at(k);
                    if tt.kind == Tk::Eof {
                        return false;
                    }
                    let tx = self.text_of(tt);
                    if tt.kind == Tk::Op && tx == "(" {
                        depth += 1;
                    } else if tt.kind == Tk::Op && tx == ")" {
                        depth -= 1;
                        if depth == 0 {
                            k += 1;
                            break;
                        }
                    }
                    k += 1;
                }
            }
        }
    }

    fn parse_replication(&mut self) -> R<ReplBlock> {
        let start = self.tok().start;
        self.bump();
        self.expect_op("{")?;
        let mut entries = vec![];
        while !self.at_eof() && !self.is_op("}") {
            let before = self.pos;
            self.eat_kw("reliable");
            self.eat_kw("unreliable");
            if self.eat_kw("if") {
                if self.expect_op("(").is_err() {
                    self.recover_stmt();
                    continue;
                }
                let cond = match self.parse_expr() {
                    Ok(e) => e,
                    Err(()) => {
                        self.recover_stmt();
                        continue;
                    }
                };
                let _ = self.expect_op(")");
                let mut names = vec![];
                while !self.at_eof() && !self.is_op(";") && !self.is_op("}") {
                    if self.kind() == Tk::Ident {
                        names.push(self.ident()?);
                    } else {
                        self.bump();
                    }
                }
                self.eat_op(";");
                entries.push(ReplEntry { cond, names });
            } else if self.kind() == Tk::Macro {
                self.skip_macro();
            } else {
                self.err("expected 'if' in replication block");
                self.recover_stmt();
            }
            if self.pos == before {
                self.bump();
            }
        }
        let end = self.tok().end;
        self.expect_op("}")?;
        Ok(ReplBlock { entries, span: Span::new(start, end) })
    }

    fn newline_between(&self, a: u32, b: u32) -> bool {
        self.src[a as usize..b as usize].contains('\n')
    }

    fn parse_defaults(&mut self) -> R<DefaultsBlock> {
        let start = self.tok().start;
        self.bump();
        let bs = self.tok().start;
        self.expect_op("{")?;
        let entries = self.parse_default_entries(true)?;
        let end = self.tok().end;
        if !self.at_eof() {
            // the UDK compiler accepts a defaultproperties block cut off by end of file
            self.expect_op("}")?;
        }
        Ok(DefaultsBlock { entries, span: Span::new(start, end), body: Span::new(bs, end) })
    }

    /// `...)}` with the brace glued to a closing paren: a stray brace the compiler ignores (line based)
    fn stray_brace(&self) -> bool {
        let t = self.tok();
        t.start > 0 && t.start == self.prev_end() && matches!(&self.src[t.start as usize - 1..t.start as usize], ")" | "}")
    }

    fn parse_default_entries(&mut self, top: bool) -> R<Vec<DefaultEntry>> {
        let mut out = vec![];
        loop {
            if self.at_eof() {
                break;
            }
            if self.is_op("}") {
                break;
            }
            if self.eat_op(";") {
                continue;
            }
            if self.kind() == Tk::Macro {
                self.skip_macro();
                if self.is_op("=") || self.is_op("[") || self.is_op("(") {
                    // `Macro = value: skip the rest of the line
                    while !self.at_eof() && !self.newline_between(self.prev_end(), self.tok().start) {
                        self.bump();
                    }
                }
                continue;
            }
            if self.is_kw("end") && self.is_kw_at(1, "object") {
                if top {
                    self.warn("'End Object' without 'Begin Object'");
                    self.bump();
                    self.bump();
                    continue;
                }
                break;
            }
            if self.is_kw("begin") && self.is_kw_at(1, "object") {
                let s = self.tok().start;
                self.bump();
                self.bump();
                let mut class = None;
                let mut name = None;
                // attributes until end of line
                let line_end_tok = |p: &Parser| p.newline_between(p.prev_end(), p.tok().start);
                while !self.at_eof() && !line_end_tok(self) {
                    if self.kind() == Tk::Ident && self.is_op_at(1, "=") {
                        let key = self.ident()?;
                        self.bump();
                        let mut v = self.ident()?;
                        while self.is_op(".") && self.tok().start == v.span.end {
                            self.bump();
                            v = self.ident()?;
                        }
                        if key.is("class") {
                            class = Some(v);
                        } else if key.is("name") {
                            name = Some(v);
                        }
                    } else {
                        self.bump();
                    }
                }
                let inner = self.parse_default_entries(false)?;
                if self.is_kw("end") {
                    self.bump();
                    self.eat_kw("object");
                } else {
                    self.warn("missing 'End Object'");
                }
                out.push(DefaultEntry::SubObject { class, name, entries: inner, span: Span::new(s, self.prev_end()) });
                continue;
            }
            if self.kind() != Tk::Ident {
                self.warn(format!("unexpected '{}' in defaultproperties (ignored by the compiler)", self.text()));
                self.bump();
                continue;
            }
            let s = self.tok().start;
            let key = self.ident()?;
            let mut index = None;
            let mut op = None;
            if self.is_op("(") || self.is_op("[") {
                let is = self.tok().start;
                if self.is_op("(") {
                    self.skip_balanced("(", ")");
                } else {
                    self.skip_balanced("[", "]");
                }
                index = Some(Span::new(is, self.prev_end()));
            }
            if self.is_op(".") && self.tok_at(1).kind == Tk::Ident {
                self.bump();
                op = Some(self.ident()?);
            }
            if !self.eat_op("=") && op.is_none() && index.is_none() && self.newline_between(key.span.end, self.tok().start) {
                // a bare word on its own line: UCC skips it, almost always a typo or a pasted fragment
                let span = key.span;
                self.errors.push(ParseError { span, msg: format!("'{}' has no '=' value (UCC skips this line)", key.name), warning: true });
                out.push(DefaultEntry::Prop { key, index, op, value: Span::new(span.end, span.end), span });
                continue;
            }
            // value: up to end of line / ';' at depth 0
            let vs = self.tok().start;
            let mut depth = 0i32;
            let mut braced = false;
            let mut ve = vs;
            while !self.at_eof() {
                // values are line based; unbalanced brackets do not carry over to the next line
                if depth <= 0 && self.newline_between(self.prev_end(), self.tok().start) {
                    break;
                }
                // a '}' closes the block unless this value opened a brace of its own (`{(...)))}` lines exist)
                if (depth <= 0 && self.is_op(";")) || (depth == 0 && !braced && self.is_op("}") && !self.stray_brace()) {
                    break;
                }
                if self.is_op("(") || self.is_op("{") || self.is_op("[") {
                    braced |= self.is_op("{");
                    depth += 1;
                } else if self.is_op(")") || self.is_op("}") || self.is_op("]") {
                    depth -= 1;
                }
                ve = self.tok().end;
                self.bump();
            }
            out.push(DefaultEntry::Prop { key, index, op, value: Span::new(vs, ve.max(vs)), span: Span::new(s, ve.max(s)) });
        }
        Ok(out)
    }

    // ------------------------------------------------------------------ statements
    fn parse_block(&mut self) -> R<Block> {
        let start = self.tok().start;
        self.expect_op("{")?;
        let mut stmts = vec![];
        while !self.at_eof() && !self.is_op("}") {
            let before = self.pos;
            if self.at_item_start() {
                // the block's '}' is missing: keep what was parsed and let the declaration parse on its own
                self.err(format!("expected '}}', found '{}'", self.text()));
                return Ok(Block {
                    stmts,
                    span: Span::new(start, self.prev_end()),
                });
            }
            match self.parse_stmt() {
                Ok(s) => stmts.push(s),
                Err(()) => {
                    let s = self.tok().start;
                    self.recover_stmt();
                    stmts.push(Stmt::Error(Span::new(s, self.prev_end())));
                }
            }
            if self.pos == before {
                self.bump();
            }
        }
        let end = self.tok().end;
        self.expect_op("}")?;
        Ok(Block {
            stmts,
            span: Span::new(start, end),
        })
    }

    /// ';' after a statement; a missing one at a line break or before '}' is reported but the statement is kept
    fn semi(&mut self) -> R<()> {
        if self.is_op(";") {
            self.bump();
            return Ok(());
        }
        let r = self.expect_op(";");
        if self.is_op("}") || self.newline_between(self.prev_end(), self.tok().start) {
            return Ok(());
        }
        r
    }

    /// `( expr )` of if/while/switch/...; a missing ')' before '{' or a line break is reported and the
    /// statement still parses
    fn parse_paren_expr(&mut self) -> R<Expr> {
        self.expect_op("(")?;
        let e = self.parse_expr()?;
        let r = self.expect_op(")");
        if r.is_err()
            && (self.is_op("{") || self.newline_between(self.prev_end(), self.tok().start))
        {
            return Ok(e);
        }
        r.map(|_| e)
    }

    /// body of if/else/loops; the compiler tolerates a missing one before '}'
    fn parse_body(&mut self) -> R<Stmt> {
        if self.is_op("}") {
            self.warn("empty statement body");
            let p = self.prev_end();
            return Ok(Stmt::Empty(Span::new(p, p)));
        }
        self.parse_stmt()
    }

    fn parse_stmt(&mut self) -> R<Stmt> {
        let start = self.tok().start;
        if self.is_op("{") {
            return Ok(Stmt::Block(self.parse_block()?));
        }
        if self.is_op(";") {
            self.bump();
            return Ok(Stmt::Empty(Span::new(start, self.prev_end())));
        }
        if self.kind() == Tk::Macro {
            let sp = self.skip_macro();
            // a macro may be used as an expression statement with member access, rare; accept ';'
            if self.is_op(".") {
                let e = self.parse_postfix(Expr::Macro(sp))?;
                let e = self.parse_expr_from(e)?;
                self.semi()?;
                return Ok(Stmt::Expr(e));
            }
            self.eat_op(";");
            return Ok(Stmt::Expr(Expr::Macro(sp)));
        }
        if self.kind() == Tk::Ident {
            let w = self.text().to_ascii_lowercase();
            match w.as_str() {
                "local" => return Ok(Stmt::Local(self.parse_var(true)?)),
                "const" if self.tok_at(1).kind == Tk::Ident && self.is_op_at(2, "=") => {
                    let doc = self.doc_before(start);
                    self.bump();
                    let name = self.ident()?;
                    self.expect_op("=")?;
                    let vs = self.tok().start;
                    while !self.at_eof() && !self.is_op(";") {
                        self.bump();
                    }
                    let ve = self.prev_end();
                    self.expect_op(";")?;
                    return Ok(Stmt::Const(ConstDecl { name, value: Span::new(vs, ve), span: Span::new(start, self.prev_end()), doc }));
                }
                "if" => {
                    self.bump();
                    let cond = self.parse_paren_expr()?;
                    let then = Box::new(self.parse_body()?);
                    let els = if self.eat_kw("else") { Some(Box::new(self.parse_body()?)) } else { None };
                    return Ok(Stmt::If { cond, then, els, span: Span::new(start, self.prev_end()) });
                }
                "while" => {
                    self.bump();
                    let cond = self.parse_paren_expr()?;
                    let body = Box::new(self.parse_body()?);
                    return Ok(Stmt::While { cond, body, span: Span::new(start, self.prev_end()) });
                }
                "do" => {
                    self.bump();
                    let body = Box::new(self.parse_body()?);
                    let mut cond = None;
                    if self.eat_kw("until") {
                        cond = Some(self.parse_paren_expr()?);
                    }
                    self.eat_op(";");
                    return Ok(Stmt::DoUntil { body, cond, span: Span::new(start, self.prev_end()) });
                }
                "for" => {
                    self.bump();
                    self.expect_op("(")?;
                    let init = if self.is_op(";") { None } else { Some(self.parse_expr()?) };
                    self.expect_op(";")?;
                    let cond = if self.is_op(";") { None } else { Some(self.parse_expr()?) };
                    self.expect_op(";")?;
                    let step = if self.is_op(")") { None } else { Some(self.parse_expr()?) };
                    self.expect_op(")")?;
                    let body = Box::new(self.parse_body()?);
                    return Ok(Stmt::For { init, cond, step, body, span: Span::new(start, self.prev_end()) });
                }
                "foreach" => {
                    self.bump();
                    let iter = self.parse_expr()?;
                    let body = Box::new(self.parse_body()?);
                    return Ok(Stmt::ForEach { iter, body, span: Span::new(start, self.prev_end()) });
                }
                "switch" => {
                    self.bump();
                    let expr = self.parse_paren_expr()?;
                    let b = self.parse_block()?;
                    return Ok(Stmt::Switch { expr, body: b.stmts, span: Span::new(start, self.prev_end()) });
                }
                "case" => {
                    self.bump();
                    let v = self.parse_expr()?;
                    self.expect_op(":")?;
                    return Ok(Stmt::Case { value: Some(v), span: Span::new(start, self.prev_end()) });
                }
                "default" if self.is_op_at(1, ":") => {
                    self.bump();
                    self.bump();
                    return Ok(Stmt::Case { value: None, span: Span::new(start, self.prev_end()) });
                }
                "return" => {
                    self.bump();
                    let value = if self.is_op(";") { None } else { Some(self.parse_expr()?) };
                    self.semi()?;
                    return Ok(Stmt::Return { value, span: Span::new(start, self.prev_end()) });
                }
                "break" => {
                    self.bump();
                    self.semi()?;
                    return Ok(Stmt::Break(Span::new(start, self.prev_end())));
                }
                "continue" => {
                    self.bump();
                    self.semi()?;
                    return Ok(Stmt::Continue(Span::new(start, self.prev_end())));
                }
                "stop" => {
                    self.bump();
                    self.semi()?;
                    return Ok(Stmt::Stop(Span::new(start, self.prev_end())));
                }
                "goto" => {
                    self.bump();
                    let label = self.parse_expr()?;
                    self.semi()?;
                    return Ok(Stmt::Goto { label, span: Span::new(start, self.prev_end()) });
                }
                "assert" => {
                    self.bump();
                    let cond = self.parse_paren_expr()?;
                    self.semi()?;
                    return Ok(Stmt::Assert { cond, span: Span::new(start, self.prev_end()) });
                }
                _ => {}
            }
            if self.is_op_at(1, ":") && !self.is_op_at(1, "::") {
                let l = self.ident()?;
                self.bump();
                return Ok(Stmt::Label(l));
            }
        }
        let e = self.parse_expr()?;
        self.semi()?;
        Ok(Stmt::Expr(e))
    }

    // ------------------------------------------------------------------ expressions
    pub fn parse_expr(&mut self) -> R<Expr> {
        let lhs = self.parse_unary()?;
        self.parse_expr_from(lhs)
    }

    fn parse_expr_from(&mut self, lhs: Expr) -> R<Expr> {
        let lhs = self.parse_binary_rest(lhs, 255)?;
        // assignment (right associative, lowest)
        if self.kind() == Tk::Op && ASSIGN_OPS.contains(&self.text()) {
            let op = self.bump();
            let op = self.text_of(&op).to_string();
            let rhs = self.parse_expr()?;
            let span = lhs.span().to(rhs.span());
            return Ok(Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs), span });
        }
        Ok(lhs)
    }

    fn cur_binop(&self) -> Option<(String, u8)> {
        match self.kind() {
            Tk::Op => {
                let t = self.text();
                if t == "?" {
                    return Some(("?".into(), TERNARY_PREC));
                }
                binop_prec(t).map(|p| (t.to_string(), p))
            }
            Tk::Ident => {
                let w = self.text().to_ascii_lowercase();
                binop_prec(&w).map(|p| (w, p))
            }
            // a bare macro between two operands on one line acts as an operator (`s joins strings)
            Tk::Macro => {
                let t = self.tok();
                let n = self.tok_at(1);
                let attached_paren = n.kind == Tk::Op && self.text_of(n) == "(" && n.start == t.end;
                let starts_operand = matches!(n.kind, Tk::Ident | Tk::Int | Tk::Float | Tk::Str | Tk::Name | Tk::Macro)
                    || (n.kind == Tk::Op && matches!(self.text_of(n), "(" | "-" | "!" | "~"));
                if !attached_paren && starts_operand && !self.newline_between(self.prev_end(), t.start) {
                    Some((self.text().to_string(), 40))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// precedence climbing; `max` is the loosest precedence allowed (UnrealScript: lower = tighter)
    fn parse_binary_rest(&mut self, mut lhs: Expr, max: u8) -> R<Expr> {
        while let Some((op, prec)) = self.cur_binop() {
            if prec > max {
                break;
            }
            self.bump();
            if op == "?" {
                let a = self.parse_expr_no_assign()?;
                self.expect_op(":")?;
                let b0 = self.parse_unary()?;
                let b = self.parse_binary_rest(b0, TERNARY_PREC)?;
                let span = lhs.span().to(b.span());
                lhs = Expr::Ternary { cond: Box::new(lhs), a: Box::new(a), b: Box::new(b), span };
                continue;
            }
            let mut rhs = self.parse_unary()?;
            // bind tighter operators on the right first (left associative)
            while let Some((_, p2)) = self.cur_binop() {
                if p2 < prec {
                    rhs = self.parse_binary_rest(rhs, p2)?;
                } else {
                    break;
                }
            }
            let span = lhs.span().to(rhs.span());
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_expr_no_assign(&mut self) -> R<Expr> {
        let l = self.parse_unary()?;
        self.parse_binary_rest(l, 255)
    }

    fn parse_unary(&mut self) -> R<Expr> {
        let start = self.tok().start;
        if self.kind() == Tk::Op && matches!(self.text(), "!" | "-" | "~" | "++" | "--" | "+" | "#") {
            let t = self.bump();
            let op = self.text_of(&t).to_string();
            let e = self.parse_unary()?;
            let span = Span::new(start, e.span().end);
            return Ok(Expr::Unary { op, expr: Box::new(e), postfix: false, span });
        }
        let p = self.parse_primary()?;
        self.parse_postfix(p)
    }

    fn parse_args(&mut self) -> R<Vec<Option<Expr>>> {
        // at '('
        self.bump();
        let mut args = vec![];
        if self.eat_op(")") {
            return Ok(args);
        }
        loop {
            if self.is_op(",") {
                args.push(None);
                self.bump();
                continue;
            }
            if self.is_op(")") {
                args.push(None);
                self.bump();
                break;
            }
            args.push(Some(self.parse_expr()?));
            if self.eat_op(",") {
                if self.is_op(")") {
                    args.push(None);
                    self.bump();
                    break;
                }
                continue;
            }
            self.expect_op(")")?;
            break;
        }
        Ok(args)
    }

    fn parse_postfix(&mut self, mut e: Expr) -> R<Expr> {
        loop {
            if self.is_op(".") {
                self.bump();
                let name = self.ident()?;
                let span = e.span().to(name.span);
                e = Expr::Member { obj: Box::new(e), name, span };
                continue;
            }
            if self.is_op("(") {
                let args = self.parse_args()?;
                let span = Span::new(e.span().start, self.prev_end());
                e = Expr::Call { callee: Box::new(e), args, span };
                continue;
            }
            if self.is_op("[") {
                self.bump();
                let idx = self.parse_expr()?;
                self.expect_op("]")?;
                let span = Span::new(e.span().start, self.prev_end());
                e = Expr::Index { obj: Box::new(e), index: Box::new(idx), span };
                continue;
            }
            if self.is_op("++") || self.is_op("--") {
                let t = self.bump();
                let op = self.text_of(&t).to_string();
                let span = Span::new(e.span().start, t.end);
                e = Expr::Unary { op, expr: Box::new(e), postfix: true, span };
                continue;
            }
            break;
        }
        Ok(e)
    }

    fn parse_primary(&mut self) -> R<Expr> {
        let t = self.tok().clone();
        let sp = Span::new(t.start, t.end);
        match t.kind {
            Tk::Int => {
                self.bump();
                Ok(Expr::Lit(Lit::Int, sp))
            }
            Tk::Float => {
                self.bump();
                Ok(Expr::Lit(Lit::Float, sp))
            }
            Tk::Str => {
                self.bump();
                Ok(Expr::Lit(Lit::Str, sp))
            }
            Tk::Name => {
                self.bump();
                Ok(Expr::Lit(Lit::Name, sp))
            }
            Tk::Macro => {
                let s = self.skip_macro();
                Ok(Expr::Macro(s))
            }
            Tk::Op if self.text() == "(" => {
                self.bump();
                let e = self.parse_expr()?;
                self.expect_op(")")?;
                Ok(e)
            }
            Tk::Ident => {
                let w = self.text().to_ascii_lowercase();
                // Class'Name' / Texture2D'Pkg.Obj' object literals
                let next = self.tok_at(1).clone();
                if next.kind == Tk::Name && (next.start == t.end || w == "class") {
                    let id = self.ident()?;
                    let lit = self.bump();
                    let inner = &self.src[lit.start as usize + 1..(lit.end as usize).saturating_sub(1).max(lit.start as usize + 1)];
                    let span = Span::new(t.start, lit.end);
                    if id.is("class") {
                        let (pkg, cls) = match inner.rfind('.') {
                            Some(k) => (Some(&inner[..k]), &inner[k + 1..]),
                            None => (None, inner),
                        };
                        let cstart = lit.start + 1 + pkg.map(|p| p.len() as u32 + 1).unwrap_or(0);
                        let class = Ident { name: cls.to_string(), span: Span::new(cstart, cstart + cls.len() as u32) };
                        let package = pkg.map(|p| Ident { name: p.to_string(), span: Span::new(lit.start + 1, lit.start + 1 + p.len() as u32) });
                        return Ok(Expr::Lit(Lit::Class { class, package }, span));
                    }
                    return Ok(Expr::Lit(Lit::Object { class: id, path: Span::new(lit.start + 1, lit.end.saturating_sub(1)) }, span));
                }
                match w.as_str() {
                    "self" => {
                        self.bump();
                        Ok(Expr::Self_(sp))
                    }
                    "true" | "false" => {
                        self.bump();
                        Ok(Expr::Lit(Lit::Bool, sp))
                    }
                    "none" => {
                        self.bump();
                        Ok(Expr::Lit(Lit::None, sp))
                    }
                    "super" => {
                        self.bump();
                        let mut class = None;
                        if self.is_op("(") {
                            self.bump();
                            class = Some(self.ident()?);
                            self.expect_op(")")?;
                        }
                        Ok(Expr::Super { class, span: Span::new(t.start, self.prev_end()) })
                    }
                    "global" if self.is_op_at(1, ".") => {
                        self.bump();
                        Ok(Expr::Global(sp))
                    }
                    "default" if self.is_op_at(1, ".") => {
                        self.bump();
                        Ok(Expr::Default(sp))
                    }
                    "static" if self.is_op_at(1, ".") => {
                        self.bump();
                        Ok(Expr::Static(sp))
                    }
                    "const" if self.is_op_at(1, ".") => {
                        self.bump();
                        Ok(Expr::Const(sp))
                    }
                    "class" if self.is_op_at(1, "<") => {
                        // class<Foo>(expr)
                        self.bump();
                        self.bump();
                        let c = self.ident()?;
                        self.eat_gt()?;
                        self.expect_op("(")?;
                        let e = self.parse_expr()?;
                        self.expect_op(")")?;
                        Ok(Expr::MetaCast { class: c, expr: Box::new(e), span: Span::new(t.start, self.prev_end()) })
                    }
                    "new" => {
                        self.bump();
                        let mut outer = vec![];
                        if self.is_op("(") {
                            outer = self.parse_args()?;
                        }
                        // class expression: primary + member/index chain (no call):
                        // `new(Outer) Seats[i].Gun.LightClass`
                        let mut c = self.parse_primary()?;
                        loop {
                            if self.is_op(".") {
                                self.bump();
                                let name = self.ident()?;
                                let span = c.span().to(name.span);
                                c = Expr::Member { obj: Box::new(c), name, span };
                            } else if self.is_op("[") {
                                self.bump();
                                let idx = self.parse_expr()?;
                                self.expect_op("]")?;
                                let span = Span::new(c.span().start, self.prev_end());
                                c = Expr::Index { obj: Box::new(c), index: Box::new(idx), span };
                            } else {
                                break;
                            }
                        }
                        let mut template = None;
                        if self.is_op("(") {
                            self.bump();
                            if !self.is_op(")") {
                                template = Some(Box::new(self.parse_expr()?));
                            }
                            self.expect_op(")")?;
                        }
                        Ok(Expr::New { outer, class: Box::new(c), template, span: Span::new(t.start, self.prev_end()) })
                    }
                    _ => {
                        let id = self.ident()?;
                        Ok(Expr::Ident(id))
                    }
                }
            }
            _ => {
                self.err(format!("expected expression, found '{}'", self.text()));
                Err(())
            }
        }
    }
}

pub fn parse(src: &str) -> File {
    Parser::new(src).parse_file()
}
