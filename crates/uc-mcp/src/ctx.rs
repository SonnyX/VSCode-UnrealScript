//! The loaded source trees: indexing, refresh on change, symbol lookup and text helpers.

use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime};
use uc_sema::index::FileId;
use uc_sema::{Sym, Workspace};
use uc_syntax::ast::Span;

pub struct Ctx {
    pub ws: Workspace,
    pub roots: Vec<PathBuf>,
    mtimes: HashMap<PathBuf, SystemTime>,
    last_scan: Instant,
    /// the project's own code rules (`--conventions <file>`), served as uc://conventions
    pub conventions: Option<PathBuf>,
}

/// default answer size in characters
pub const BUDGET: usize = 4000;

impl Ctx {
    pub fn load(roots: Vec<PathBuf>) -> Ctx {
        let t = Instant::now();
        let mut ws = Workspace::new();
        let mut files = vec![];
        for r in &roots {
            files.extend(uc_sema::find_uc_files(r));
        }
        let mut mtimes = HashMap::new();
        for f in &files {
            if let Ok(m) = std::fs::metadata(f).and_then(|m| m.modified()) {
                mtimes.insert(f.clone(), m);
            }
        }
        uc_sema::index_parallel(files, 4, |b| {
            for fd in b {
                ws.upsert(fd, None);
            }
        });
        ws.refresh();
        let (c, l) = uc_sema::config::ConfigIndex::discover(&roots);
        ws.set_config(uc_sema::config::ConfigIndex::load(&c, &l));
        eprintln!("uc-mcp: indexed {} files in {:?}", ws.files.len(), t.elapsed());
        Ctx { ws, roots, mtimes, last_scan: Instant::now(), conventions: None }
    }

    /// pick up files changed, added or removed on disk since the last look (at most every 2 s)
    pub fn refresh(&mut self) {
        if self.last_scan.elapsed().as_secs_f32() < 2.0 {
            return;
        }
        self.last_scan = Instant::now();
        let mut seen = std::collections::HashSet::new();
        for r in self.roots.clone() {
            for f in uc_sema::find_uc_files(&r) {
                let m = std::fs::metadata(&f).and_then(|m| m.modified()).ok();
                if m.is_some() && self.mtimes.get(&f) != m.as_ref() {
                    // decode like the initial index does: files may be UTF-16 or Latin-1
                    if let Ok(bytes) = std::fs::read(&f) {
                        self.ws.set_text(&f, Arc::from(uc_syntax::decode(&bytes)));
                        self.mtimes.insert(f.clone(), m.unwrap());
                    }
                }
                seen.insert(f);
            }
        }
        // deleted files: empty them so they stop declaring anything
        let gone: Vec<PathBuf> = self.mtimes.keys().filter(|p| !seen.contains(*p)).cloned().collect();
        for g in gone {
            self.ws.set_text(&g, Arc::from(""));
            self.mtimes.remove(&g);
        }
        self.ws.refresh();
    }

    /// `Package/Classes/File.uc` relative to the root it came from
    pub fn rel(&self, f: FileId) -> String {
        let p = &self.ws.file(f).path;
        for r in &self.roots {
            if let Ok(x) = p.strip_prefix(r) {
                return x.to_string_lossy().replace('\\', "/");
            }
        }
        p.to_string_lossy().replace('\\', "/")
    }

    pub fn line(&self, f: FileId, off: u32) -> usize {
        let t = &self.ws.file(f).text;
        t[..(off as usize).min(t.len())].matches('\n').count() + 1
    }

    /// `File.uc:LINE`
    pub fn loc(&self, f: FileId, off: u32) -> String {
        format!("{}:{}", self.rel(f), self.line(f, off))
    }

    /// the trimmed source line holding `off`
    pub fn line_text(&self, f: FileId, off: u32) -> String {
        let t = &self.ws.file(f).text;
        let o = (off as usize).min(t.len());
        let s = t[..o].rfind('\n').map(|x| x + 1).unwrap_or(0);
        let e = t[o..].find('\n').map(|x| o + x).unwrap_or(t.len());
        let l = t[s..e].trim();
        if l.len() > 160 {
            format!("{}…", &l[..l.char_indices().nth(157).map(|x| x.0).unwrap_or(l.len())])
        } else {
            l.to_string()
        }
    }

    pub fn src(&self, f: FileId, s: Span) -> &str {
        let t = &self.ws.file(f).text;
        t.get(s.start as usize..(s.end as usize).min(t.len())).unwrap_or("")
    }

    /// source of a span on one line (whitespace runs collapsed)
    pub fn flat(&self, f: FileId, s: Span) -> String {
        self.src(f, s).split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// a file by a path relative to a root, an absolute path, or a bare file name
    pub fn file_by_path(&self, p: &str) -> Option<FileId> {
        let pb = PathBuf::from(p);
        if let Some(f) = self.ws.file_id(&pb) {
            return Some(f);
        }
        for r in &self.roots {
            if let Some(f) = self.ws.file_id(&r.join(p)) {
                return Some(f);
            }
        }
        let want = p.replace('\\', "/").to_ascii_lowercase();
        (0..self.ws.files.len() as u32).map(FileId).find(|f| {
            let r = self.rel(*f).to_ascii_lowercase();
            r == want || r.ends_with(&format!("/{}", want))
        })
    }

    /// where a path on disk belongs (for files not indexed yet)
    pub fn abs_path(&self, p: &str) -> PathBuf {
        let pb = PathBuf::from(p);
        if pb.is_absolute() {
            return pb;
        }
        self.roots.first().map(|r| r.join(p)).unwrap_or(pb)
    }

    /// display name of a function: `Class.Func` or `Class:State.Func`
    pub fn func_name(&self, f: FileId, i: usize) -> String {
        let Some(c) = self.ws.class_of(f) else { return "?".into() };
        let fs = &c.funcs[i];
        match &fs.state {
            Some(s) => {
                let sn = c.state(s).map(|k| c.states[k].name.clone()).unwrap_or(s.clone());
                format!("{}:{}.{}", c.name, sn, fs.name)
            }
            None => format!("{}.{}", c.name, fs.name),
        }
    }

    /// the function (index into the class's funcs) whose body holds `off`
    pub fn enclosing_func(&self, f: FileId, off: u32) -> Option<usize> {
        let c = self.ws.class_of(f)?;
        c.funcs.iter().position(|x| x.span.start <= off && off < x.span.end)
    }

    pub fn class_file(&self, name: &str) -> Result<FileId, String> {
        self.ws.class_file(&name.to_ascii_lowercase()).ok_or_else(|| {
            let l = name.to_ascii_lowercase();
            let mut near: Vec<&String> = self.ws.class_names().map(|(n, _)| n).filter(|n| n.contains(&l) || uc_sema::lint::edit_distance(n, &l) <= 2).collect();
            near.sort();
            near.truncate(8);
            if near.is_empty() {
                format!("no class {}", name)
            } else {
                format!("no class {}; similar: {}", name, near.iter().map(|s| self.class_display(s)).collect::<Vec<_>>().join(", "))
            }
        })
    }

    pub fn class_display(&self, lname: &str) -> String {
        self.ws.class(lname).map(|c| c.name.clone()).unwrap_or(lname.to_string())
    }

    /// resolve `Class`, `Class.Member` or `Class:State.Function` (member lookup follows the
    /// class chain and state dispatch)
    pub fn resolve(&self, spec: &str) -> Result<(Sym, FileId, Span), String> {
        let spec = spec.trim();
        let (class, state, member) = if let Some((c, rest)) = spec.split_once(':') {
            let (s, m) = rest.split_once('.').ok_or("write Class:State.Function")?;
            (c, Some(s.to_ascii_lowercase()), Some(m))
        } else if let Some((c, m)) = spec.split_once('.') {
            (c, None, Some(m))
        } else {
            (spec, None, None)
        };
        let cf = self.class_file(class)?;
        let c = self.ws.class_of(cf).unwrap();
        let cl = c.lname.clone();
        let Some(m) = member else { return Ok((Sym::Class(cf), cf, c.name_span)) };
        let ml = m.to_ascii_lowercase();
        if let Some((f, i)) = self.ws.find_func(&cl, state.as_deref(), &ml) {
            let fs = &self.ws.class_of(f).unwrap().funcs[i];
            return Ok((Sym::Func(f, i as u32), f, fs.name_span));
        }
        if state.is_none() {
            if let Some((f, i)) = self.ws.find_var(&cl, &ml) {
                return Ok((Sym::Var(f, i as u32), f, self.ws.class_of(f).unwrap().vars[i].name_span));
            }
            if let Some((f, i)) = self.ws.find_state(&cl, &ml) {
                return Ok((Sym::State(f, i as u32), f, self.ws.class_of(f).unwrap().states[i].name_span));
            }
            if let Some((f, i)) = self.ws.find_const(&cl, &ml) {
                return Ok((Sym::Const(f, i as u32), f, self.ws.class_of(f).unwrap().consts[i as usize].name_span));
            }
            if let Some((f, i)) = self.ws.find_struct(&cl, &ml) {
                return Ok((Sym::Struct(f, i), f, self.ws.struct_sym(f, i).name_span));
            }
            if let Some((f, i)) = self.ws.find_enum(&cl, &ml) {
                return Ok((Sym::Enum(f, i), f, self.ws.enum_sym(f, i).name_span));
            }
            // Class.Struct.Field
            if let Some((sn, fname)) = m.split_once('.') {
                if let Some((sf, si)) = self.ws.find_struct(&cl, &sn.to_ascii_lowercase()) {
                    if let Some((ff, fi, k)) = self.ws.find_field(sf, si, &fname.to_ascii_lowercase()) {
                        let span = self.ws.struct_sym(ff, fi).fields[k].name_span;
                        return Ok((Sym::Field(ff, fi, k as u32), ff, span));
                    }
                    return Err(format!("struct {} has no field {}", self.ws.struct_sym(sf, si).name, fname));
                }
            }
            // an enum value declared in the class chain
            for f in self.ws.chain(&cl) {
                if let Some(cc) = self.ws.class_of(f) {
                    for (ei, e) in cc.enums.iter().enumerate() {
                        if let Some(k) = e.values.iter().position(|v| v.0.eq_ignore_ascii_case(m)) {
                            return Ok((Sym::EnumValue(f, ei as u32, k as u32), f, e.values[k].1));
                        }
                    }
                }
            }
            // a function that only exists inside states
            for f in self.ws.chain(&cl) {
                if let Some(cc) = self.ws.class_of(f) {
                    let hits: Vec<String> = cc.funcs.iter().enumerate().filter(|(_, x)| x.lname == ml && x.state.is_some()).map(|(i, _)| self.func_name(f, i)).collect();
                    if !hits.is_empty() {
                        return Err(format!("{} is only declared in states: {}", m, hits.join(", ")));
                    }
                }
            }
        }
        Err(format!("{} has no member {}", c.name, m))
    }

    /// a function symbol from a spec, as (file, index)
    pub fn resolve_func(&self, spec: &str) -> Result<(FileId, usize), String> {
        match self.resolve(spec)?.0 {
            Sym::Func(f, i) => Ok((f, i as usize)),
            _ => Err(format!("{} is not a function", spec)),
        }
    }

    pub fn files_of_package(&self, pkg: Option<&str>) -> Vec<FileId> {
        (0..self.ws.files.len() as u32)
            .map(FileId)
            .filter(|f| !self.ws.is_excluded(*f) && self.ws.class_of(*f).is_some())
            .filter(|f| pkg.map(|p| self.ws.file(*f).package.eq_ignore_ascii_case(p)).unwrap_or(true))
            .collect()
    }
}

/// cut an answer to the budget; `cursor` (a line number) continues where the last part ended
pub fn page(text: &str, args: &Value) -> String {
    let limit = args.get("limit").and_then(|v| v.as_u64()).map(|v| v as usize).unwrap_or(BUDGET).max(500);
    let cursor = args.get("cursor").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0) as usize;
    let lines: Vec<&str> = text.lines().collect();
    if cursor == 0 && text.len() <= limit {
        return text.to_string();
    }
    if cursor >= lines.len() && cursor > 0 {
        return format!("nothing at cursor={}: the answer has {} lines\n", cursor, lines.len());
    }
    let mut out = String::new();
    let mut i = cursor.min(lines.len());
    while i < lines.len() && (out.is_empty() || out.len() + lines[i].len() < limit) {
        out.push_str(lines[i]);
        out.push('\n');
        i += 1;
    }
    if i < lines.len() {
        out.push_str(&format!("… {} more lines; call again with cursor={} to continue\n", lines.len() - i, i));
    }
    out
}
