//! Copied code: function bodies that are the same as another class's (identifiers renamed
//! still count), and same-named functions in unrelated classes that started as a copy and
//! drifted apart (a fix made to one copy may be missing in the other).

use super::Linter;
use crate::index::sketch_similarity;

impl<'w> Linter<'w> {
    pub(super) fn clone_rules(&mut self) {
        let ws = self.ws;
        let prints = &ws.file(self.fid).prints;
        if prints.is_empty() {
            return;
        }
        let ix = ws.clone_index();
        let class = self.class.clone();
        let path = |f: crate::FileId| ws.file(f).path.to_string_lossy().to_ascii_lowercase();
        let related = |other: &str| ws.is_subclass(&class, other) || ws.is_subclass(other, &class);
        let mut hits = vec![];
        for p in prints {
            // identical (renamed) copies in unrelated classes
            let mut same: Vec<(crate::FileId, u32)> = vec![];
            for &(f, i) in ix.by_body.get(&p.norm_hash).map(|v| v.as_slice()).unwrap_or(&[]) {
                if f == self.fid || ws.is_engine_file(f) || ws.is_excluded(f) {
                    continue;
                }
                let Some(oc) = ws.class_of(f) else { continue };
                if related(&oc.lname) {
                    continue;
                }
                same.push((f, i));
            }
            if p.tokens >= 60 && !same.is_empty() {
                // name an exact copy when there is one; the path keeps the pick stable
                let (f, i) = *same
                    .iter()
                    .min_by_key(|(f, i)| (ws.file(*f).prints[*i as usize].raw_hash != p.raw_hash, path(*f), *i))
                    .unwrap();
                let op = &ws.file(f).prints[i as usize];
                let oc = ws.class_of(f).unwrap();
                let fname = ws.file(f).text[op.name_span.start as usize..op.name_span.end as usize].to_string();
                let more = if same.len() > 1 { format!(" (and {} more)", same.len() - 1) } else { String::new() };
                let exact = op.raw_hash == p.raw_hash;
                hits.push((
                    p.name_span,
                    "duplicate-code",
                    format!("same code as {}.{}{}{}: move it to a shared parent or helper", oc.name, fname, if exact { "" } else { " with renamed identifiers" }, more),
                    Some((f, op.name_span)),
                ));
                continue;
            }
            // drifted copies: same name, unrelated class, mostly the same body
            if p.tokens < 40 {
                continue;
            }
            let mut best: Option<(f32, crate::FileId, u32)> = None;
            let group = ix.by_name.get(&p.lname).map(|v| v.as_slice()).unwrap_or(&[]);
            if group.len() > 400 {
                continue;
            }
            for &(f, i) in group {
                if f == self.fid || ws.is_engine_file(f) || ws.is_excluded(f) {
                    continue;
                }
                let op = &ws.file(f).prints[i as usize];
                if op.norm_hash == p.norm_hash || op.state != p.state {
                    continue;
                }
                // similar size
                let (a, b) = (p.tokens.min(op.tokens), p.tokens.max(op.tokens));
                if a * 10 < b * 7 {
                    continue;
                }
                let Some(oc) = ws.class_of(f) else { continue };
                if related(&oc.lname) {
                    continue;
                }
                let s = sketch_similarity(&p.sketch, &op.sketch);
                let better = match best {
                    None => true,
                    Some(b) => s > b.0 || (s == b.0 && (path(f), i) < (path(b.1), b.2)),
                };
                if s >= 0.75 && better {
                    best = Some((s, f, i));
                }
            }
            if let Some((s, f, i)) = best {
                let op = &ws.file(f).prints[i as usize];
                let oc = ws.class_of(f).unwrap();
                let fname = ws.file(f).text[op.name_span.start as usize..op.name_span.end as usize].to_string();
                hits.push((
                    p.name_span,
                    "drifted-copy",
                    format!("near copy of {}.{} (about {}% the same): a fix made in one may be missing in the other", oc.name, fname, ((s * 100.0).round() as u32).min(99)),
                    Some((f, op.name_span)),
                ));
            }
        }
        for (s, code, msg, rel) in hits {
            self.push(s, code, msg);
            if let Some((f, sp)) = rel {
                self.related(f, sp, "the other copy");
            }
        }
    }
}
