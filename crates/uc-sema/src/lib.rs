//! UnrealScript semantic model: workspace index, inheritance, state-aware dispatch, Super
//! resolution and expression typing. Independent of any editor protocol, so a compiler can
//! share it with the language server.
pub mod config;
pub mod diag;
pub mod explain;
pub mod flow;
pub mod index;
pub mod lint;
pub mod macros;
pub mod resolve;
pub mod summary;
pub mod surface;
pub mod workspace;

pub use diag::{Diag, Severity};
pub use index::{FileData, FileId};
pub use lint::{RuleConfig, RULES};
pub use resolve::{Occ, Probe, Role, Sym};
pub use workspace::{Ty, Workspace};

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// all `.uc` and `.uci` files under a directory
pub fn find_uc_files(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let ft = match e.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_dir() {
                let n = e.file_name();
                let n = n.to_string_lossy();
                if !n.starts_with('.') && n != "node_modules" && n != "target" {
                    stack.push(p);
                }
            } else if p
                .extension()
                .map(|x| x.eq_ignore_ascii_case("uc") || x.eq_ignore_ascii_case("uci"))
                .unwrap_or(false)
            {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Read and summarise files on `threads` worker threads, calling `sink` with each batch as it
/// completes (progressive indexing).
pub fn index_parallel(files: Vec<PathBuf>, threads: usize, mut sink: impl FnMut(Vec<FileData>)) {
    let files = Arc::new(files);
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (tx, rx) = std::sync::mpsc::channel::<Vec<FileData>>();
    let mut hs = vec![];
    for _ in 0..threads.max(1) {
        let files = files.clone();
        let next = next.clone();
        let tx = tx.clone();
        hs.push(std::thread::spawn(move || {
            let mut batch = vec![];
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= files.len() {
                    break;
                }
                let Ok(bytes) = std::fs::read(&files[i]) else {
                    continue;
                };
                let text: Arc<str> = uc_syntax::decode(&bytes).into();
                let (fd, _) = index::summarize(files[i].clone(), text);
                batch.push(fd);
                if batch.len() >= 128 {
                    let _ = tx.send(std::mem::take(&mut batch));
                }
            }
            if !batch.is_empty() {
                let _ = tx.send(batch);
            }
        }));
    }
    drop(tx);
    for b in rx {
        sink(b);
    }
    for h in hs {
        let _ = h.join();
    }
}
