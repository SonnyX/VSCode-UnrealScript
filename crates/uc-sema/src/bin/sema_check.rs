//! Index a source tree and report every identifier the resolver cannot resolve.
//! The tree compiles in UDK, so each report is a resolver gap (or genuinely dead code).
use std::collections::HashMap;
use uc_sema::*;

fn main() {
    let root = std::path::PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("usage: uc-sema-check <Src> [max]"),
    );
    let show: usize = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let t = std::time::Instant::now();
    let files = find_uc_files(&root);
    let mut ws = Workspace::new();
    index_parallel(files, 4, |b| {
        for fd in b {
            ws.upsert(fd, None);
        }
    });
    ws.refresh();
    let (c, l) = uc_sema::config::ConfigIndex::discover(&[root.clone()]);
    ws.set_config(uc_sema::config::ConfigIndex::load(&c, &l));
    println!("indexed {} files in {:?}", ws.files.len(), t.elapsed());
    let t = std::time::Instant::now();
    let (mut total, mut unres) = (0usize, 0usize);
    let mut by_name: HashMap<String, (usize, String)> = HashMap::new();
    for i in 0..ws.files.len() as u32 {
        let fid = FileId(i);
        if ws.is_excluded(fid) {
            continue;
        }
        let text = ws.file(fid).text.clone();
        let path = ws.file(fid).path.clone();
        let li = uc_syntax::lexer::LineIndex::new(&text);
        let errs = ws.file(fid).errors.clone();
        ws.occurrences(fid, None, &mut |o| {
            total += 1;
            let name = &text[o.span.start as usize..o.span.end as usize];
            // reported as syntax errors (stray words) or delegate values in defaults: not resolver gaps
            let stray = errs.iter().any(|e: &uc_syntax::ast::ParseError| e.span.start <= o.span.start && o.span.end <= e.span.end.max(e.span.start + 1));
            let deleg = name.starts_with("__") && name.to_ascii_lowercase().ends_with("__delegate");
            if o.sym.is_none() && matches!(o.role, Role::Ref | Role::Type) && !stray && !deleg {
                unres += 1;
                let name = text[o.span.start as usize..o.span.end as usize].to_string();
                let e = by_name
                    .entry(name.to_ascii_lowercase())
                    .or_insert((0, String::new()));
                e.0 += 1;
                if e.1.is_empty() {
                    let (l, _) = li.pos(&text, o.span.start);
                    let ls = li.offset(&text, l, 0) as usize;
                    let le = text[ls..].find('\n').map(|x| ls + x).unwrap_or(text.len());
                    e.1 = format!(
                        "{}:{}: {}",
                        path.strip_prefix(&root).unwrap_or(&path).display(),
                        l + 1,
                        text[ls..le].trim()
                    );
                }
            }
        });
    }
    println!(
        "{} occurrences, {} unresolved ({} names) in {:?}",
        total,
        unres,
        by_name.len(),
        t.elapsed()
    );
    if std::env::var("SURFACE").is_ok() {
        let md = ws.attack_surface_markdown(&|f, off, label| {
            let fd = ws.file(f);
            let line = fd.text[..off as usize].matches('\n').count() + 1;
            format!("[{}]({}:{})", label, fd.path.strip_prefix(&root).unwrap_or(&fd.path).display(), line)
        });
        println!("{}", md);
        return;
    }
    if std::env::var("LINTTIME").is_ok() {
        let mut v = vec![];
        let only = std::env::var("LINTONLY").ok();
        for i in 0..ws.files.len() as u32 {
            if only.as_ref().is_some_and(|o| !ws.file(FileId(i)).path.to_string_lossy().contains(o.as_str())) {
                continue;
            }
            let t = std::time::Instant::now();
            let n = if std::env::var("OCCONLY").is_ok() {
                let mut k = 0;
                ws.occurrences(FileId(i), None, &mut |_| k += 1);
                k
            } else {
                ws.lint(FileId(i)).len()
            };
            v.push((t.elapsed(), i, n));
        }
        let total: std::time::Duration = v.iter().map(|x| x.0).sum();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        for (t, i, n) in v.iter().take(show) {
            println!(
                "{:?} {} ({} diags)",
                t,
                ws.file(FileId(*i)).path.display(),
                n
            );
        }
        println!("lint total {:?}", total);
        return;
    }
    if std::env::var("DIAG").is_ok() {
        // CODE=a,b shows samples of those rules only; OUT=<file> writes every diagnostic
        let only: Vec<String> = std::env::var("CODE")
            .map(|c| c.split(',').map(|x| x.to_string()).collect())
            .unwrap_or_default();
        let mut dump = std::env::var("OUT")
            .ok()
            .map(|p| std::fs::File::create(p).unwrap());
        let t = std::time::Instant::now();
        let mut counts: HashMap<&'static str, usize> = HashMap::new();
        let mut shown: HashMap<&'static str, usize> = HashMap::new();
        for i in 0..ws.files.len() as u32 {
            for d in ws.diagnostics(FileId(i)) {
                *counts.entry(d.code).or_default() += 1;
                let fd = ws.file(FileId(i));
                let want = if only.is_empty() {
                    d.code != "unresolved" && d.code != "syntax"
                } else {
                    only.iter().any(|c| c == d.code)
                };
                let n = shown.entry(d.code).or_default();
                if want && *n < show || dump.is_some() {
                    let li = uc_syntax::lexer::LineIndex::new(&fd.text);
                    let line = format!(
                        "{}:{} [{}] {}",
                        fd.path.strip_prefix(&root).unwrap_or(&fd.path).display(),
                        li.pos(&fd.text, d.span.start).0 + 1,
                        d.code,
                        d.msg
                    );
                    if let Some(f) = dump.as_mut() {
                        use std::io::Write;
                        let _ = writeln!(f, "{}", line);
                    }
                    if want && *n < show {
                        *n += 1;
                        println!("{}", line);
                    }
                }
            }
        }
        let mut c: Vec<_> = counts.into_iter().collect();
        c.sort_by(|a, b| b.1.cmp(&a.1));
        for (k, n) in c {
            println!("{:8} {}", n, k);
        }
        println!("all diagnostics in {:?}", t.elapsed());
        return;
    }
    let mut v: Vec<_> = by_name.into_iter().collect();
    v.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
    for (n, (c, ex)) in v.into_iter().take(show) {
        println!(
            "{:6} {:24} {}",
            c,
            n,
            ex.chars().take(150).collect::<String>()
        );
    }
}
