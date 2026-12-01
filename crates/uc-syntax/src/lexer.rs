//! UnrealScript lexer. Produces tokens with byte spans; comments are kept separately
//! (doc comments feed hover). Preprocessor directives (`` `if``, `` `else``, `` `endif``,
//! `` `define``, `` `include``, `` `undefine``) become trivia; other macros (`` `log(..)``,
//! `` `{debugexec}``) stay as `Macro` tokens for the parser to skip or treat as atoms.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tk {
    Ident,
    Int,
    Float,
    Str,
    Name,
    Macro,
    Op,
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Tk,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug)]
pub struct Comment {
    pub start: u32,
    pub end: u32,
    pub doc: bool,
}

pub struct Lexed {
    pub tokens: Vec<Token>,
    pub comments: Vec<Comment>,
}

const OPS3: [&str; 4] = [">>>", "<<=", ">>=", "..."];
const OPS2: [&str; 22] = [
    "+=", "-=", "*=", "/=", "$=", "@=", "==", "!=", "<=", ">=", "&&", "||", "^^", "++", "--", "<<", ">>", "~=",
    "**", "|=", "&=", "::",
];

fn is_id_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}
fn is_id(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

pub fn lex(src: &str) -> Lexed {
    let b = src.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    let mut tokens = Vec::with_capacity(n / 4);
    let mut comments = Vec::new();
    // `if(...)` style directives need balanced-paren skipping
    while i < n {
        let c = b[i];
        if c == b' ' || c == b'\t' || c == b'\r' || c == b'\n' || c == 0x0c || c == 0x0b || c >= 0x80 && !src.is_char_boundary(i) {
            i += 1;
            continue;
        }
        if c >= 0x80 {
            // non-ASCII outside strings/comments: skip the char
            let ch = src[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        let s = i;
        if c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            let doc = i + 2 < n && b[i + 2] == b'/';
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            comments.push(Comment { start: s as u32, end: i as u32, doc });
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            let doc = i + 2 < n && b[i + 2] == b'*' && !(i + 3 < n && b[i + 3] == b'/');
            // UnrealScript block comments nest
            let mut depth = 0;
            while i < n {
                if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && i + 1 < n && b[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            comments.push(Comment { start: s as u32, end: i as u32, doc });
            continue;
        }
        if c == b'"' || c == b'\'' {
            i += 1;
            while i < n && b[i] != c && b[i] != b'\n' {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            // an unterminated literal ends at the line break, which stays outside the token (line-based defaults)
            if i < n && b[i] == c {
                i += 1;
            }
            i = i.min(n);
            tokens.push(Token { kind: if c == b'"' { Tk::Str } else { Tk::Name }, start: s as u32, end: i as u32 });
            continue;
        }
        if c == b'`' {
            i += 1;
            let braced = i < n && b[i] == b'{';
            if braced {
                i += 1;
            }
            let ns = i;
            while i < n && is_id(b[i]) {
                i += 1;
            }
            let name = src[ns..i].to_ascii_lowercase();
            if braced && i < n && b[i] == b'}' {
                i += 1;
            }
            match name.as_str() {
                "define" | "include" | "undefine" => {
                    // rest of the line (with \ continuations)
                    while i < n && b[i] != b'\n' {
                        if b[i] == b'\\' && i + 1 < n && b[i + 1] == b'\n' {
                            i += 2;
                            continue;
                        }
                        i += 1;
                    }
                    continue;
                }
                "if" | "else" | "endif" | "isdefined" | "notdefined" => {
                    if name == "if" {
                        i = skip_parens(b, i);
                    }
                    continue;
                }
                _ => {
                    tokens.push(Token { kind: Tk::Macro, start: s as u32, end: i as u32 });
                    continue;
                }
            }
        }
        if is_id_start(c) {
            while i < n && is_id(b[i]) {
                i += 1;
            }
            tokens.push(Token { kind: Tk::Ident, start: s as u32, end: i as u32 });
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && i + 1 < n && b[i + 1].is_ascii_digit()) {
            let mut float = false;
            if c == b'0' && i + 1 < n && (b[i + 1] == b'x' || b[i + 1] == b'X') {
                i += 2;
                while i < n && b[i].is_ascii_hexdigit() {
                    i += 1;
                }
            } else {
                while i < n && b[i].is_ascii_digit() {
                    i += 1;
                }
                if i < n && b[i] == b'.' && !(i + 1 < n && is_id_start(b[i + 1]) && b[i + 1] != b'e' && b[i + 1] != b'E' && b[i + 1] != b'f' && b[i + 1] != b'F') {
                    float = true;
                    i += 1;
                    while i < n && b[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < n && (b[i] == b'e' || b[i] == b'E') && i + 1 < n && (b[i + 1].is_ascii_digit() || ((b[i + 1] == b'-' || b[i + 1] == b'+') && i + 2 < n && b[i + 2].is_ascii_digit())) {
                    float = true;
                    i += 2;
                    while i < n && b[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < n && (b[i] == b'f' || b[i] == b'F') {
                    float = true;
                    i += 1;
                }
            }
            tokens.push(Token { kind: if float { Tk::Float } else { Tk::Int }, start: s as u32, end: i as u32 });
            continue;
        }
        let rest = &src[i..];
        let mut len = 1;
        for op in OPS3 {
            if rest.starts_with(op) {
                len = 3;
                break;
            }
        }
        if len == 1 {
            for op in OPS2 {
                if rest.starts_with(op) {
                    len = 2;
                    break;
                }
            }
        }
        i += len;
        tokens.push(Token { kind: Tk::Op, start: s as u32, end: i as u32 });
    }
    tokens.push(Token { kind: Tk::Eof, start: n as u32, end: n as u32 });
    Lexed { tokens, comments }
}

fn skip_parens(b: &[u8], mut i: usize) -> usize {
    let n = b.len();
    while i < n && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    if i >= n || b[i] != b'(' {
        return i;
    }
    let mut depth = 0;
    while i < n {
        match b[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            b'\n' if depth == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    i
}

/// Line index for offset <-> (line, column) conversion. Columns are in UTF-16 units.
pub struct LineIndex {
    starts: Vec<u32>,
}

impl LineIndex {
    pub fn new(src: &str) -> Self {
        let mut starts = vec![0u32];
        for (i, c) in src.bytes().enumerate() {
            if c == b'\n' {
                starts.push(i as u32 + 1);
            }
        }
        LineIndex { starts }
    }
    pub fn pos(&self, src: &str, off: u32) -> (u32, u32) {
        let line = match self.starts.binary_search(&off) {
            Ok(l) => l,
            Err(l) => l - 1,
        };
        let ls = self.starts[line] as usize;
        let off = (off as usize).min(src.len());
        let col = src.get(ls..off).map(|s| s.encode_utf16().count()).unwrap_or(off - ls);
        (line as u32, col as u32)
    }
    pub fn offset(&self, src: &str, line: u32, col: u32) -> u32 {
        let ls = *self.starts.get(line as usize).unwrap_or(&(src.len() as u32)) as usize;
        let mut units = 0u32;
        for (k, ch) in src[ls..].char_indices() {
            if units >= col || ch == '\n' {
                return (ls + k) as u32;
            }
            units += ch.len_utf16() as u32;
        }
        src.len() as u32
    }
    pub fn line_count(&self) -> usize {
        self.starts.len()
    }
}
