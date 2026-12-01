//! Parse every .uc file under a directory and report parse errors.
use std::path::{Path, PathBuf};

fn walk(p: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            let path = e.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().map(|x| x.eq_ignore_ascii_case("uc")).unwrap_or(false) {
                out.push(path);
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = PathBuf::from(args.get(1).expect("usage: uc-parse-check <dir|file> [max-shown]"));
    let show: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(40);
    let mut files = vec![];
    if root.is_file() { files.push(root.clone()) } else { walk(&root, &mut files) }
    files.sort();
    let t = std::time::Instant::now();
    let (mut bad, mut total_err, mut shown, mut warns) = (0, 0, 0, 0);
    let show_warn = std::env::var("SHOW_WARN").is_ok();
    for f in &files {
        let src = uc_syntax::decode(&std::fs::read(f).unwrap());
        let file = uc_syntax::parser::parse(&src);
        if let Ok(out) = std::env::var("DUMP") {
            use std::io::Write;
            let mut w = std::fs::OpenOptions::new().create(true).append(true).open(&out).unwrap();
            let (mut nf, mut ns, mut nv) = (0, 0, 0);
            for it in &file.items {
                match it {
                    uc_syntax::ast::Item::Function(_) => nf += 1,
                    uc_syntax::ast::Item::State(st) => {
                        ns += 1;
                        nf += st.functions.len();
                    }
                    uc_syntax::ast::Item::Var(v) => nv += v.names.len(),
                    _ => {}
                }
            }
            let cn = file.class.as_ref().map(|c| c.name.name.clone()).unwrap_or_default();
            let pn = file.class.as_ref().and_then(|c| c.parent.as_ref()).map(|p| p.name.clone()).unwrap_or_default();
            writeln!(w, "{}\t{}\t{}\t{}\t{}\t{}", f.strip_prefix(&root).unwrap_or(f).display(), cn, pn, nf, ns, nv).unwrap();
        }
        warns += file.errors.iter().filter(|e| e.warning).count();
        let errs: Vec<_> = file.errors.iter().filter(|e| e.warning == show_warn).collect();
        if !errs.is_empty() {
            if !show_warn {
                bad += 1;
                total_err += errs.len();
            }
            let li = uc_syntax::lexer::LineIndex::new(&src);
            for e in errs.iter().take(2) {
                if shown < show {
                    let (l, c) = li.pos(&src, e.span.start);
                    let ls = li.offset(&src, l, 0) as usize;
                    let le = src[ls..].find('\n').map(|x| ls + x).unwrap_or(src.len());
                    println!("{}:{}:{}: {}\n    {}", f.display(), l + 1, c + 1, e.msg, src[ls..le].trim_end());
                    shown += 1;
                }
            }
        }
    }
    println!("{} files, {} with errors, {} errors, {} warnings, {:?}", files.len(), bad, total_err, warns, t.elapsed());
}
