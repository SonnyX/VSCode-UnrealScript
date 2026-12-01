//! Conversions between LSP positions/URIs and workspace offsets/paths.

use lsp_types::{Position, Range, Uri};
use std::path::PathBuf;
use std::str::FromStr;
use uc_syntax::ast::Span;
use uc_syntax::lexer::LineIndex;

pub fn uri_to_path(u: &Uri) -> Option<PathBuf> {
    let s = u.as_str();
    let rest = s.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(rest.len());
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&rest[i + 1..i + 3], 16) {
                bytes.push(v);
                i += 3;
                continue;
            }
        }
        bytes.push(b[i]);
        i += 1;
    }
    let mut p = String::from_utf8_lossy(&bytes).to_string();
    // file:///c:/x -> c:/x on Windows-style paths
    let pb = p.as_bytes();
    if pb.len() >= 3 && pb[0] == b'/' && pb[2] == b':' && pb[1].is_ascii_alphabetic() {
        p.remove(0);
    }
    Some(PathBuf::from(p))
}

pub fn path_to_uri(p: &std::path::Path) -> Uri {
    let s = p.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for ch in s.chars() {
        match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' | '/' | ':' => out.push(ch),
            c => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("%{:02X}", b));
                }
            }
        }
    }
    Uri::from_str(&out).unwrap_or_else(|_| Uri::from_str("file:///").unwrap())
}

pub struct Lines<'a> {
    pub text: &'a str,
    pub idx: LineIndex,
}

impl<'a> Lines<'a> {
    pub fn new(text: &'a str) -> Self {
        Lines {
            text,
            idx: LineIndex::new(text),
        }
    }
    pub fn pos(&self, off: u32) -> Position {
        let (l, c) = self.idx.pos(self.text, off.min(self.text.len() as u32));
        Position::new(l, c)
    }
    pub fn range(&self, s: Span) -> Range {
        Range::new(self.pos(s.start), self.pos(s.end))
    }
    pub fn offset(&self, p: Position) -> u32 {
        self.idx.offset(self.text, p.line, p.character)
    }
    pub fn span(&self, r: Range) -> Span {
        Span::new(self.offset(r.start), self.offset(r.end))
    }
}
