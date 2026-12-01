//! Try context completion at real call sites: `complete_probe <Src> <pattern>...`; for each
//! pattern (e.g. `SetTimer(` or `GotoState('`), the cursor goes right after its first
//! occurrences in a few files and the top items are printed.
use uc_lsp::complete::{context, Extra};
use uc_sema::*;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let root = std::path::PathBuf::from(&a[1]);
    let mut ws = Workspace::new();
    index_parallel(find_uc_files(&root), 4, |b| {
        for fd in b {
            ws.upsert(fd, None);
        }
    });
    ws.refresh();
    for pat in &a[2..] {
        println!("=== {}", pat);
        let mut shown = 0;
        for i in (0..ws.files.len() as u32).step_by(7) {
            let f = FileId(i);
            if ws.is_engine_file(f) {
                continue;
            }
            let text = ws.file(f).text.clone();
            let Some(p) = text.find(pat.as_str()) else { continue };
            let off = p + pat.len();
            let t = std::time::Instant::now();
            let r = context(&ws, f, off);
            let el = t.elapsed();
            let line = text[p..].lines().next().unwrap_or("").trim().to_string();
            let items: Vec<String> = match r {
                Some((Extra::Replace(mut v), _)) | Some((Extra::Prepend(mut v), _)) => {
                    v.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
                    v.iter().take(8).map(|i| i.label.clone()).collect()
                }
                None => vec!["<none>".into()],
            };
            println!("{} | {} | {:?}\n   -> {:?}", ws.file(f).path.file_name().unwrap().to_string_lossy(), line, el, items);
            shown += 1;
            if shown >= 4 {
                break;
            }
        }
    }
}
