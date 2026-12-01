//! Config and localization: keys the ini and int files set that no variable reads, and texts the
//! code asks for that the int files do not have.
//!
//! - `ini-unknown-key`: `[Package.Class]` keys in .ini files with no `config` variable of that
//!   name in the class or its parents (a renamed or removed variable)
//! - `loc-unknown-key`: `[Class]` keys in `<Package>.int` with no `localized` variable and no
//!   `Localize(...)` call that asks for them
//! - `loc-missing`: `Localize("Section", "Key", "Package")` for a key `Package.int` lacks (the
//!   game shows `?INT?Package.Section.Key?`)
//! - `loc-empty`: a `localized` variable the code reads that has no text in the int files and
//!   no default either

use super::{each_stmt_expr, Linter};
use crate::config::key_base;
use std::collections::HashSet;
use uc_syntax::ast::*;

impl<'w> Linter<'w> {
    fn int_file_loaded(&self, pkg: &str) -> bool {
        self.ws
            .config
            .files
            .iter()
            .zip(&self.ws.config.localization)
            .any(|(p, loc)| *loc && p.file_stem().map(|s| s.to_string_lossy().eq_ignore_ascii_case(pkg)).unwrap_or(false))
    }

    fn file_line(&self, file: u32, line: u32) -> String {
        let p = &self.ws.config.files[file as usize];
        format!("{}:{}", p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), line + 1)
    }

    pub(super) fn config_rules(&mut self, file: &File) {
        let ws = self.ws;
        if ws.config.files.is_empty() || ws.is_engine_file(self.fid) {
            return;
        }
        let Some(c) = ws.class_of(self.fid) else { return };
        let pkg = ws.file(self.fid).package.to_ascii_lowercase();
        let chain = ws.chain(&c.lname);
        let mut config_vars: HashSet<String> = HashSet::new();
        let mut loc_vars: HashSet<String> = HashSet::new();
        for f in &chain {
            let Some(cc) = ws.class_of(*f) else { continue };
            for v in &cc.vars {
                if v.specs.iter().any(|s| s == "config" || s == "globalconfig") {
                    config_vars.insert(v.lname.clone());
                }
                if v.specs.iter().any(|s| s == "localized") {
                    loc_vars.insert(v.lname.clone());
                }
            }
        }
        let mut hits: Vec<(Span, &'static str, String)> = vec![];
        // ---------------------------------------------------------------- ini keys
        let sec = format!("{}.{}", pkg, c.lname);
        if let Some(es) = ws.config.sections.get(&sec) {
            let mut stale: Vec<String> = vec![];
            let mut seen = HashSet::new();
            for e in es {
                if ws.config.localization[e.file as usize] {
                    continue;
                }
                let k = key_base(&e.key);
                if e.key.trim_start().starts_with('/') {
                    continue;
                }
                if k.is_empty() || config_vars.contains(&k) || !seen.insert(k.clone()) {
                    continue;
                }
                stale.push(format!("{} ({})", e.key.trim_start_matches(['+', '-', '.', '!']), self.file_line(e.file, e.line)));
            }
            if !stale.is_empty() {
                let n = stale.len();
                stale.truncate(8);
                hits.push((c.name_span, "ini-unknown-key", format!("[{}] in the ini files sets {} key{} no config variable reads: {}{}", sec, n, if n == 1 { "" } else { "s" }, stale.join(", "), if n > 8 { ", ..." } else { "" })));
            }
        }
        // ---------------------------------------------------------------- int keys
        if let Some(es) = ws.config.sections.get(&c.lname) {
            let asked: HashSet<String> = ws
                .literal_values("localize#1")
                .into_iter()
                .map(|(l, _)| l.trim_matches('"').to_ascii_lowercase())
                .collect();
            let mut stale: Vec<String> = vec![];
            let mut seen = HashSet::new();
            for e in es {
                if !ws.config.localization[e.file as usize] {
                    continue;
                }
                let stem = ws.config.files[e.file as usize].file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                if stem != pkg {
                    continue;
                }
                let k = key_base(&e.key);
                if e.key.trim_start().starts_with('/') {
                    continue;
                }
                if k.is_empty() || loc_vars.contains(&k) || asked.contains(&k) || !seen.insert(k.clone()) {
                    continue;
                }
                stale.push(format!("{} ({})", e.key, self.file_line(e.file, e.line)));
            }
            if !stale.is_empty() {
                let n = stale.len();
                stale.truncate(8);
                hits.push((c.name_span, "loc-unknown-key", format!("[{}] in {}.int has {} key{} no localized variable or Localize call uses: {}{}", c.name, pkg, n, if n == 1 { "" } else { "s" }, stale.join(", "), if n > 8 { ", ..." } else { "" })));
            }
        }
        // ---------------------------------------------------------------- localized variables with no text
        if self.int_file_loaded(&pkg) {
            for v in &c.vars {
                if !v.specs.iter().any(|s| s == "localized") || ws.read_file_count(&v.lname) == 0 {
                    continue;
                }
                // a base class whose subclasses give the text is fine
                let sub_sets = ws.descendants(&c.lname).into_iter().any(|d| {
                    let dl = ws.class_of(d).map(|x| x.lname.clone()).unwrap_or_default();
                    ws.localized_values(&dl, &v.lname).is_some() || ws.effective_defaults(&dl, &v.lname).is_some()
                });
                if !sub_sets && ws.localized_values(&c.lname, &v.lname).is_none() && ws.effective_defaults(&c.lname, &v.lname).is_none() {
                    hits.push((v.name_span, "loc-empty", format!("{} is localized but has no text in {}.int and no default: it reads as an empty string", v.name, pkg)));
                }
            }
        }
        // ---------------------------------------------------------------- Localize calls
        let mut calls: Vec<(Span, String, String, String)> = vec![];
        for (fd, _) in crate::diag::all_funcs(file) {
            let Some(b) = &fd.body else { continue };
            each_stmt_expr(&b.stmts, &mut |e| {
                let Expr::Call { callee, args, span } = e else { return };
                if !matches!(&**callee, Expr::Ident(i) if i.is("localize")) || args.len() < 3 {
                    return;
                }
                let lit = |k: usize| match args.get(k) {
                    Some(Some(Expr::Lit(Lit::Str, sp))) => Some(self.src(*sp).trim().trim_matches('"').to_string()),
                    _ => None,
                };
                if let (Some(s), Some(k), Some(p)) = (lit(0), lit(1), lit(2)) {
                    calls.push((*span, s, k, p));
                }
            });
        }
        for (span, s, k, p) in calls {
            if !self.int_file_loaded(&p) {
                continue;
            }
            let found = ws.config.sections.get(&s.to_ascii_lowercase()).map(|es| {
                es.iter().any(|e| {
                    ws.config.localization[e.file as usize]
                        && key_base(&e.key) == k.to_ascii_lowercase()
                        && ws.config.files[e.file as usize].file_stem().map(|x| x.to_string_lossy().eq_ignore_ascii_case(&p)).unwrap_or(false)
                })
            });
            if found != Some(true) {
                hits.push((span, "loc-missing", format!("{}.int has no [{}] {}: the game shows ?INT?{}.{}.{}?", p, s, k, p, s, k)));
            }
        }
        for (s, code, msg) in hits {
            self.push(s, code, msg);
        }
    }
}
