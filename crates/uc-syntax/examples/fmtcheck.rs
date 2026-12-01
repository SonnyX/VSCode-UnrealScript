//! Format every .uc under a folder: check tokens unchanged, idempotent, count changed lines.
use uc_syntax::format::{format, format_lines, FormatOptions};
use uc_syntax::lexer::lex;
fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(d).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out)
        } else if p
            .extension()
            .map(|x| x.eq_ignore_ascii_case("uc"))
            .unwrap_or(false)
        {
            out.push(p)
        }
    }
}
fn main() {
    let root = std::env::args().nth(1).unwrap();
    let show = std::env::args().nth(2);
    let mut files = vec![];
    walk(std::path::Path::new(&root), &mut files);
    let opt = FormatOptions::default();
    let (mut lines, mut changed, mut bad_tok, mut non_idem) = (0, 0, 0, 0);
    let mut per: Vec<(usize, String)> = vec![];
    for f in &files {
        let src = uc_syntax::decode(&std::fs::read(f).unwrap());
        let out = format(&src, opt);
        let toks = |s: &str| {
            let l = lex(s);
            l.tokens
                .iter()
                .map(|t| s[t.start as usize..t.end as usize].to_string())
                .collect::<Vec<_>>()
        };
        if toks(&src) != toks(&out) {
            bad_tok += 1;
            eprintln!("TOKENS CHANGED {}", f.display());
        }
        if !format_lines(&out, opt).is_empty() {
            non_idem += 1;
            eprintln!("NOT IDEMPOTENT {}", f.display());
        }
        // changed lines ignoring trailing-whitespace-only edits
        let n = format_lines(&src, opt)
            .iter()
            .filter(|(i, l)| {
                src.lines()
                    .nth(*i)
                    .map(|o| {
                        let w = |x: &str| {
                            let ws = &x[..x.len() - x.trim_start().len()];
                            ws.chars()
                                .map(|c| if c == '\t' { 4 } else { 1 })
                                .sum::<usize>()
                        };
                        o.trim() != l.trim() || w(o) != w(l)
                    })
                    .unwrap_or(true)
            })
            .count();
        lines += src.lines().count();
        changed += n;
        per.push((n, f.display().to_string()));
        if let Some(s) = &show {
            if f.display().to_string().contains(s.as_str()) {
                for ((a, b), i) in src.lines().zip(out.lines()).zip(0..) {
                    if a.trim_end() != b && a.replace("    ", "\t") != b {
                        println!("{:5}- {}\n{:5}+ {}", i + 1, a, i + 1, b);
                    }
                }
            }
        }
    }
    per.sort();
    for (n, f) in per.iter().rev().take(15) {
        println!("{n:6} {f}");
    }
    println!(
        "files {} lines {} reindented {} tokens-changed {} non-idempotent {}",
        files.len(),
        lines,
        changed,
        bad_tok,
        non_idem
    );
}
