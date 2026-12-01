//! Attack surface: every `server` function a client can call, with its parameters, whether the
//! body checks each one, and the `client-taint` / `server-trust` findings inside it.

use crate::index::FileId;
use crate::lint::{each_expr, each_stmt, each_stmt_expr};
use crate::workspace::Workspace;
use std::collections::HashSet;
use uc_syntax::ast::*;

pub struct RpcParam {
    pub name: String,
    pub ty: String,
    /// appears in a condition, switch or clamp
    pub checked: bool,
}

pub struct Rpc {
    pub file: FileId,
    pub class: String,
    pub name: String,
    pub name_span: Span,
    pub reliable: bool,
    pub params: Vec<RpcParam>,
    /// a condition mentions admin rights or a permission check
    pub gated: bool,
    /// (span, code, message) of the taint findings inside the function
    pub findings: Vec<(Span, &'static str, String)>,
}

const CLAMPS: &[&str] = &["clamp", "fclamp", "min", "max", "fmin", "fmax"];

impl Workspace {
    /// the server functions of every non-engine class
    pub fn attack_surface(&self) -> Vec<Rpc> {
        let mut out = vec![];
        for i in 0..self.files.len() as u32 {
            let f = FileId(i);
            if self.is_engine_file(f) {
                continue;
            }
            let Some(c) = self.class_of(f) else { continue };
            let has = |specs: &[String], s: &str| specs.iter().any(|x| x.eq_ignore_ascii_case(s));
            let rpc = |fu: &crate::index::FuncSym| has(&fu.specs, "server") && (has(&fu.specs, "reliable") || has(&fu.specs, "unreliable")) && fu.has_body;
            if !c.funcs.iter().any(|fu| rpc(fu)) {
                continue;
            }
            let file = self.parsed(f);
            let text = &self.file(f).text;
            let decls = crate::diag::all_funcs(&file);
            let diags: Vec<_> = self.diagnostics(f).into_iter().filter(|d| matches!(d.code, "client-taint" | "server-trust")).collect();
            for fu in &c.funcs {
                if !rpc(fu) {
                    continue;
                }
                let Some(decl) = decls.iter().map(|x| x.0).find(|d| d.name.span == fu.name_span) else { continue };
                let Some(b) = &decl.body else { continue };
                let mut checked: HashSet<String> = HashSet::new();
                let mut conds: Vec<String> = vec![];
                let add = |e: &Expr, set: &mut HashSet<String>| {
                    each_expr(e, &mut |x| {
                        if let Expr::Ident(i) = x {
                            set.insert(i.lower());
                        }
                    })
                };
                for s in &b.stmts {
                    each_stmt(s, &mut |st| {
                        if let Stmt::If { cond, .. } | Stmt::Switch { expr: cond, .. } | Stmt::While { cond, .. } = st {
                            add(cond, &mut checked);
                            let sp = cond.span();
                            conds.push(text[sp.start as usize..sp.end as usize].to_ascii_lowercase());
                        }
                    });
                }
                each_stmt_expr(&b.stmts, &mut |e| match e {
                    Expr::Ternary { cond, .. } => add(cond, &mut checked),
                    Expr::Call { callee, args, .. } => {
                        if let Expr::Ident(n) = &**callee {
                            if CLAMPS.contains(&n.lower().as_str()) {
                                for a in args.iter().flatten() {
                                    add(a, &mut checked);
                                }
                            }
                        }
                    }
                    _ => {}
                });
                let gated = conds.iter().any(|c| c.contains("admin") || c.contains("canexecute") || c.contains("cheat") || c.contains("permission"));
                let params = decl
                    .params
                    .iter()
                    .map(|p| {
                        let sp = p.ty.span();
                        RpcParam {
                            name: p.name.name.clone(),
                            ty: text[sp.start as usize..sp.end as usize].to_string(),
                            checked: checked.contains(&p.name.lower()),
                        }
                    })
                    .collect();
                let findings = diags
                    .iter()
                    .filter(|d| d.span.start >= fu.span.start && d.span.end <= fu.span.end)
                    .map(|d| (d.span, d.code, d.msg.clone()))
                    .collect();
                out.push(Rpc {
                    file: f,
                    class: c.name.clone(),
                    name: fu.name.clone(),
                    name_span: fu.name_span,
                    reliable: has(&fu.specs, "reliable"),
                    params,
                    gated,
                    findings,
                });
            }
        }
        out.sort_by(|a, b| (b.findings.len(), &a.class, &a.name).cmp(&(a.findings.len(), &b.class, &b.name)));
        out
    }

    /// markdown report of [`Workspace::attack_surface`]; `link(file, offset, label)` renders a
    /// link to a source position
    pub fn attack_surface_markdown(&self, link: &dyn Fn(FileId, u32, &str) -> String) -> String {
        let rpcs = self.attack_surface();
        let with = rpcs.iter().filter(|r| !r.findings.is_empty()).count();
        let unchecked: usize = rpcs.iter().map(|r| r.params.iter().filter(|p| !p.checked).count()).sum();
        let mut md = String::from("# Attack surface\n\n");
        md.push_str(&format!(
            "{} server functions a client can call, in {} classes. {} have findings; {} parameters are never checked.\n\n",
            rpcs.len(),
            rpcs.iter().map(|r| &r.class).collect::<HashSet<_>>().len(),
            with,
            unchecked
        ));
        md.push_str("A parameter counts as checked when it appears in an `if`, `switch`, `?:` condition or a `Clamp`/`Min`/`Max`. *Gated* functions test admin rights or a permission first.\n\n");
        let mut section = |title: &str, list: &mut dyn Iterator<Item = &Rpc>| {
            let mut body = String::new();
            for r in list {
                let params: Vec<String> = r
                    .params
                    .iter()
                    .map(|p| if p.checked { format!("{} {}", p.ty, p.name) } else { format!("{} **{}**", p.ty, p.name) })
                    .collect();
                body.push_str(&format!(
                    "- {}.{}({}){}{}\n",
                    r.class,
                    link(r.file, r.name_span.start, &r.name),
                    params.join(", "),
                    if r.reliable { "" } else { " *unreliable*" },
                    if r.gated { " *gated*" } else { "" }
                ));
                for (sp, code, msg) in &r.findings {
                    body.push_str(&format!("  - {} `{}` {}\n", link(r.file, sp.start, "line"), code, msg));
                }
            }
            if !body.is_empty() {
                md.push_str(&format!("## {}\n\n{}\n", title, body));
            }
        };
        section("With findings", &mut rpcs.iter().filter(|r| !r.findings.is_empty()));
        section("Unchecked parameters (bold)", &mut rpcs.iter().filter(|r| r.findings.is_empty() && r.params.iter().any(|p| !p.checked)));
        section("Everything checked or no parameters", &mut rpcs.iter().filter(|r| r.findings.is_empty() && r.params.iter().all(|p| p.checked)));
        md
    }
}
