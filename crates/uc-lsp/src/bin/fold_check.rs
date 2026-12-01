//! Apply "fold base class into this class" to many classes and check each result:
//! it must parse, resolve no worse than before (for the class and its subclasses), and every
//! function the class could dispatch to before must still resolve afterwards.
//! usage: uc-fold-check <Src> [package,...] [max]
use std::collections::HashSet;
use std::sync::Arc;
use uc_lsp::actions;
use uc_sema::*;

fn unresolved(ws: &Workspace, f: FileId) -> usize {
    let mut n = 0;
    ws.occurrences(f, None, &mut |o| {
        if o.sym.is_none() && matches!(o.role, Role::Ref | Role::Type) {
            n += 1;
        }
    });
    n
}

fn keys(ws: &Workspace, class: &str) -> HashSet<(Option<String>, String)> {
    let mut k = HashSet::new();
    for f in ws.chain(class) {
        for fs in &ws.class_of(f).unwrap().funcs {
            k.insert((fs.state.clone(), fs.lname.clone()));
        }
    }
    k
}

fn apply(text: &str, mut edits: Vec<(usize, actions::Edit)>) -> String {
    edits.sort_by(|a, b| (b.1.span.start, b.0).cmp(&(a.1.span.start, a.0)));
    let mut t = text.to_string();
    for (_, e) in edits {
        t.replace_range(e.span.start as usize..e.span.end as usize, &e.text);
    }
    t
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = std::path::PathBuf::from(&args[1]);
    let pkgs: Vec<String> = args
        .get(2)
        .map(|s| {
            s.split(',')
                .filter(|x| !x.is_empty())
                .map(|x| x.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let max: usize = args
        .get(3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(usize::MAX);
    let mut ws = Workspace::new();
    index_parallel(find_uc_files(&root), 4, |b| {
        for fd in b {
            ws.upsert(fd, None);
        }
    });
    ws.refresh();
    let mut targets = vec![];
    for i in 0..ws.files.len() as u32 {
        let f = FileId(i);
        let Some(c) = ws.class_of(f) else { continue };
        if c.lname.is_empty() || ws.class_file(&c.lname) != Some(f) {
            continue;
        }
        if !pkgs.is_empty() && !pkgs.contains(&ws.file(f).package.to_ascii_lowercase()) {
            continue;
        }
        if actions::can_fold(&ws, f).is_ok() {
            targets.push(f);
        }
    }
    targets.truncate(max);
    let (mut ok, mut bad) = (0, 0);
    let t0 = std::time::Instant::now();
    for f in targets {
        let c = ws.class_of(f).unwrap().clone();
        let path = ws.file(f).path.clone();
        let orig: Arc<str> = ws.file(f).text.clone();
        let mut check_files = vec![f];
        check_files.extend(ws.descendants(&c.lname));
        // the base's own unresolved names move into the class, so they count as "before" too
        let base = c.parent.as_deref().and_then(|p| ws.class_file(p));
        let before: usize = check_files
            .iter()
            .chain(base.iter())
            .map(|x| unresolved(&ws, *x))
            .sum();
        let kb = keys(&ws, &c.lname);
        let plan = match actions::fold_base(&ws, f) {
            Ok(p) => p,
            Err(e) => {
                println!("SKIP {}: {}", c.name, e);
                continue;
            }
        };
        let edits: Vec<(usize, actions::Edit)> = plan.edits.into_iter().enumerate().collect();
        if edits.iter().any(|(_, e)| e.file != f) {
            println!("NOTE {}: edits other files", c.name);
        }
        let new = apply(&orig, edits);
        ws.set_text(&path, new.clone().into());
        ws.refresh();
        let syn: Vec<_> = ws
            .file(f)
            .errors
            .iter()
            .filter(|e| !e.warning)
            .map(|e| e.msg.clone())
            .collect();
        let after: usize = check_files.iter().map(|x| unresolved(&ws, *x)).sum();
        let ka = keys(&ws, &c.lname);
        let lost: Vec<_> = kb
            .iter()
            .filter(|k| ws.find_func(&c.lname, k.0.as_deref(), &k.1).is_none())
            .collect();
        let _ = ka;
        if !syn.is_empty() || after > before || !lost.is_empty() {
            bad += 1;
            let mut names = vec![];
            for x in &check_files {
                let t = ws.file(*x).text.clone();
                let li = uc_syntax::lexer::LineIndex::new(&t);
                ws.occurrences(*x, None, &mut |o| {
                    if o.sym.is_none()
                        && matches!(o.role, Role::Ref | Role::Type)
                        && names.len() < 4
                    {
                        names.push(format!(
                            "{}:{}",
                            &t[o.span.start as usize..o.span.end as usize],
                            li.pos(&t, o.span.start).0 + 1
                        ));
                    }
                });
                for e in ws.file(*x).errors.iter().filter(|e| !e.warning).take(2) {
                    names.push(format!("err@{}", li.pos(&t, e.span.start).0 + 1));
                }
            }
            println!("   {:?}", names);
            println!(
                "FAIL {} ({}): syntax {:?} unresolved {}->{} lost {:?}",
                c.name,
                plan.summary,
                syn.iter().take(3).collect::<Vec<_>>(),
                before,
                after,
                lost.iter().take(5).collect::<Vec<_>>()
            );
            if std::env::var("DUMP").is_ok() {
                std::fs::write(format!("/tmp/fold_{}.uc", c.name), &new).unwrap();
            }
        } else {
            ok += 1;
        }
        ws.set_text(&path, orig);
        ws.refresh();
    }
    println!(
        "{} folded cleanly, {} with problems, {:?}",
        ok,
        bad,
        t0.elapsed()
    );
}
