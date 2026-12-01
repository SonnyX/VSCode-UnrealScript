//! Config (.ini) and localization (.int) files: which values a `config` or `localized` property
//! really gets outside the script.
//!
//! Config lives next to the source (`<Src>/../Config` or `<root>/UDKGame/Config`): a class
//! `config(Game)` reads `[Package.Class]` from DefaultGame.ini / UDKGame.ini. Localized text reads
//! `[Class]` from `Localization/INT/<Package>.int`.

use crate::workspace::Workspace;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct IniEntry {
    pub file: u32,
    /// 0-based line
    pub line: u32,
    /// key as written, with any `+`/`-`/`.`/`!` prefix and `[n]`/`(n)` index
    pub key: String,
    pub value: String,
}

#[derive(Default, Debug)]
pub struct ConfigIndex {
    pub files: Vec<PathBuf>,
    /// lower-case section name -> entries (in file order)
    pub sections: HashMap<String, Vec<IniEntry>>,
    /// which file each section is localization (.int) or config (.ini)
    pub localization: Vec<bool>,
}

/// `+Foo[2]` -> `foo`
pub fn key_base(k: &str) -> String {
    let k = k.trim().trim_start_matches(['+', '-', '.', '!']);
    let end = k.find(['[', '(']).unwrap_or(k.len());
    k[..end].trim().to_ascii_lowercase()
}

impl ConfigIndex {
    fn add_file(&mut self, path: PathBuf, text: &str, loc: bool) {
        let fi = self.files.len() as u32;
        self.files.push(path);
        self.localization.push(loc);
        let mut section: Option<String> = None;
        for (ln, line) in text.lines().enumerate() {
            let l = line.trim();
            if l.is_empty() || l.starts_with(';') {
                continue;
            }
            if l.starts_with('[') {
                section = l.find(']').map(|e| l[1..e].trim().to_ascii_lowercase());
                continue;
            }
            let (Some(sec), Some(eq)) = (&section, l.find('=')) else {
                continue;
            };
            self.sections
                .entry(sec.clone())
                .or_default()
                .push(IniEntry {
                    file: fi,
                    line: ln as u32,
                    key: l[..eq].trim().to_string(),
                    value: l[eq + 1..].trim().to_string(),
                });
        }
    }

    /// load every .ini in the config folders and every .int in Localization/INT
    pub fn load(config_dirs: &[PathBuf], loc_dirs: &[PathBuf]) -> Self {
        let mut ix = ConfigIndex::default();
        let read = |dirs: &[PathBuf], ext: &str, loc: bool, ix: &mut ConfigIndex| {
            for d in dirs {
                let Ok(rd) = std::fs::read_dir(d) else {
                    continue;
                };
                let mut paths: Vec<PathBuf> = rd
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.extension()
                            .map(|x| x.eq_ignore_ascii_case(ext))
                            .unwrap_or(false)
                    })
                    .collect();
                paths.sort();
                for p in paths {
                    if let Ok(b) = std::fs::read(&p) {
                        let t = uc_syntax::decode(&b);
                        ix.add_file(p, &t, loc);
                    }
                }
            }
        };
        read(config_dirs, "ini", false, &mut ix);
        read(loc_dirs, "int", true, &mut ix);
        ix
    }

    /// Config and Localization/INT folders near the source roots
    pub fn discover(roots: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut cfg = vec![];
        let mut loc = vec![];
        for r in roots {
            let mut dir: Option<&Path> = Some(r.as_path());
            for _ in 0..4 {
                let Some(d) = dir else { break };
                for base in [d.to_path_buf(), d.join("UDKGame")] {
                    let c = base.join("Config");
                    if c.is_dir() && !cfg.contains(&c) {
                        cfg.push(c);
                    }
                    let l = base.join("Localization").join("INT");
                    if l.is_dir() && !loc.contains(&l) {
                        loc.push(l);
                    }
                }
                if !cfg.is_empty() {
                    break;
                }
                dir = d.parent();
            }
        }
        (cfg, loc)
    }
}

impl Workspace {
    /// ini lines that set `var` for `class` or the nearest parent that has any; returns the
    /// class whose section matched
    pub fn config_values(&self, class: &str, var: &str) -> Option<(String, Vec<&IniEntry>)> {
        let var = var.to_ascii_lowercase();
        for f in self.chain(class) {
            let Some(c) = self.class_of(f) else { continue };
            let sec = format!("{}.{}", self.file(f).package.to_ascii_lowercase(), c.lname);
            let Some(es) = self.config.sections.get(&sec) else {
                continue;
            };
            let hits: Vec<&IniEntry> = es
                .iter()
                .filter(|e| !self.config.localization[e.file as usize] && key_base(&e.key) == var)
                .collect();
            if !hits.is_empty() {
                return Some((c.name.clone(), hits));
            }
        }
        None
    }

    /// localization lines for a `localized` property (`[Class]` in `<Package>.int`)
    pub fn localized_values(&self, class: &str, var: &str) -> Option<(String, Vec<&IniEntry>)> {
        let var = var.to_ascii_lowercase();
        for f in self.chain(class) {
            let Some(c) = self.class_of(f) else { continue };
            let Some(es) = self.config.sections.get(&c.lname) else {
                continue;
            };
            let pkg = self.file(f).package.to_ascii_lowercase();
            let hits: Vec<&IniEntry> = es
                .iter()
                .filter(|e| {
                    self.config.localization[e.file as usize]
                        && key_base(&e.key) == var
                        && self.config.files[e.file as usize]
                            .file_stem()
                            .map(|s| s.to_string_lossy().eq_ignore_ascii_case(&pkg))
                            .unwrap_or(false)
                })
                .collect();
            if !hits.is_empty() {
                return Some((c.name.clone(), hits));
            }
        }
        None
    }

    /// `defaultproperties` lines that set `var`, from `class` or the nearest parent that sets it
    pub fn effective_defaults(
        &self,
        class: &str,
        var: &str,
    ) -> Option<(crate::index::FileId, Vec<(uc_syntax::ast::Span, String)>)> {
        use uc_syntax::ast::{DefaultEntry, Item};
        let var = var.to_ascii_lowercase();
        for f in self.chain(class) {
            if !self.class_of(f).map(|c| c.has_defaults).unwrap_or(false) {
                continue;
            }
            let file = self.parsed(f);
            let text = self.file(f).text.clone();
            let mut hits = vec![];
            for it in &file.items {
                if let Item::Defaults(d) = it {
                    for e in &d.entries {
                        if let DefaultEntry::Prop { key, span, .. } = e {
                            if key.lower() == var {
                                let line: String = text[span.start as usize..span.end as usize]
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                hits.push((*span, line));
                            }
                        }
                    }
                }
            }
            if !hits.is_empty() {
                return Some((f, hits));
            }
        }
        None
    }
}
