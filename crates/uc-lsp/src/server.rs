//! LSP main loop: progressive indexing on worker threads, requests on the main thread,
//! workspace diagnostics computed while idle.

use crate::actions;
use crate::conv::{path_to_uri, uri_to_path, Lines};
use crate::features;
use crossbeam_channel::{select, Receiver};
use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::*;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uc_sema::{FileData, FileId, Probe, Severity, Sym, Workspace};
use uc_syntax::ast::Span;

#[path = "docs.rs"]
mod docs;
#[path = "extra.rs"]
mod extra;
#[path = "refactor.rs"]
mod refactor;

enum IndexMsg {
    Batch(Vec<FileData>),
    Config(uc_sema::config::ConfigIndex),
    Done { files: usize, took: Duration },
}

struct Server<'c> {
    conn: &'c Connection,
    ws: Workspace,
    open: HashMap<FileId, i32>,
    indexing: bool,
    /// files waiting for full diagnostics (open/changed ones first)
    diag_queue: VecDeque<FileId>,
    queued: HashSet<FileId>,
    /// files that currently show diagnostics
    published: HashSet<FileId>,
    workspace_diags: bool,
    next_id: i32,
    progress: Option<String>,
    indexed: usize,
    semantic_refresh: bool,
    rules: uc_sema::RuleConfig,
}

pub fn run(conn: &Connection) -> Result<(), Box<dyn std::error::Error + Sync + Send>> {
    let caps = capabilities();
    let (id, params) = conn.initialize_start()?;
    let init: InitializeParams = serde_json::from_value(params)?;
    conn.initialize_finish(id, json!({ "capabilities": caps, "serverInfo": { "name": "uc-lsp", "version": env!("CARGO_PKG_VERSION") } }))?;

    let mut roots: Vec<PathBuf> = vec![];
    if let Some(opts) = &init.initialization_options {
        if let Some(arr) = opts.get("sourceRoots").and_then(|v| v.as_array()) {
            roots.extend(arr.iter().filter_map(|v| v.as_str()).map(PathBuf::from));
        }
    }
    if roots.is_empty() {
        for f in init.workspace_folders.clone().unwrap_or_default() {
            if let Some(p) = uri_to_path(&f.uri) {
                roots.push(p);
            }
        }
    }
    #[allow(deprecated)]
    if roots.is_empty() {
        if let Some(p) = init.root_uri.as_ref().and_then(uri_to_path) {
            roots.push(p);
        }
    }
    let mut rules = uc_sema::RuleConfig::default();
    let mut lint_stock = false;
    if let Some(o) = &init.initialization_options {
        apply_rules(&mut rules, o.get("diagnosticRules"));
        lint_stock = o
            .get("lintStockPackages")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    }
    let workspace_diags = init
        .initialization_options
        .as_ref()
        .and_then(|o| o.get("workspaceDiagnostics"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let semantic_refresh = init
        .capabilities
        .workspace
        .as_ref()
        .and_then(|w| w.semantic_tokens.as_ref())
        .and_then(|s| s.refresh_support)
        .unwrap_or(false);

    let (tx, rx) = crossbeam_channel::unbounded::<IndexMsg>();
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 8);
    std::thread::spawn(move || {
        let t = Instant::now();
        let mut files = vec![];
        for r in &roots {
            files.extend(uc_sema::find_uc_files(r));
        }
        let n = files.len();
        let (cfg_dirs, loc_dirs) = uc_sema::config::ConfigIndex::discover(&roots);
        let _ = tx.send(IndexMsg::Config(uc_sema::config::ConfigIndex::load(
            &cfg_dirs, &loc_dirs,
        )));
        uc_sema::index_parallel(files, threads, |b| {
            let _ = tx.send(IndexMsg::Batch(b));
        });
        let _ = tx.send(IndexMsg::Done {
            files: n,
            took: t.elapsed(),
        });
    });

    let mut s = Server {
        conn,
        ws: Workspace::new(),
        open: HashMap::new(),
        indexing: true,
        diag_queue: VecDeque::new(),
        queued: HashSet::new(),
        published: HashSet::new(),
        workspace_diags,
        next_id: 1,
        progress: None,
        indexed: 0,
        semantic_refresh,
        rules,
    };
    s.ws.lint_stock = lint_stock;
    if let Some(o) = &init.initialization_options {
        s.ws.defines = defines_of(o.get("defines"));
    }
    s.progress_begin("Indexing UnrealScript");
    s.main_loop(rx)
}

/// `["debug", "FINAL_RELEASE"]` -> lower-case names
fn defines_of(v: Option<&Value>) -> Vec<String> {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// `{"fallthrough": "off", "unchecked-cast": "hint"}`
fn apply_rules(cfg: &mut uc_sema::RuleConfig, v: Option<&Value>) {
    if let Some(o) = v.and_then(|v| v.as_object()) {
        for (k, v) in o {
            if let Some(s) = v.as_str() {
                cfg.set(k, s);
            }
        }
    }
}

fn capabilities() -> Value {
    let caps = ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::INCREMENTAL),
                ..Default::default()
            },
        )),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![".".into(), "'".into(), "<".into(), "`".into(), "\"".into()]),
            ..Default::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".into(), ",".into()]),
            ..Default::default()
        }),
        definition_provider: Some(OneOf::Left(true)),
        implementation_provider: Some(ImplementationProviderCapability::Simple(true)),
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        code_action_provider: Some(CodeActionProviderCapability::Options(CodeActionOptions {
            code_action_kinds: Some(vec![
                CodeActionKind::QUICKFIX,
                CodeActionKind::REFACTOR,
                CodeActionKind::REFACTOR_REWRITE,
                CodeActionKind::REFACTOR_EXTRACT,
            ]),
            resolve_provider: Some(true),
            ..Default::default()
        })),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
        call_hierarchy_provider: Some(CallHierarchyServerCapability::Simple(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        document_formatting_provider: Some(OneOf::Left(true)),
        document_range_formatting_provider: Some(OneOf::Left(true)),
        document_link_provider: Some(DocumentLinkOptions {
            resolve_provider: Some(false),
            work_done_progress_options: Default::default(),
        }),
        code_lens_provider: Some(CodeLensOptions {
            resolve_provider: Some(true),
        }),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: features::TOKEN_TYPES
                        .iter()
                        .map(|t| SemanticTokenType::new(t))
                        .collect(),
                    token_modifiers: features::TOKEN_MODS
                        .iter()
                        .map(|t| SemanticTokenModifier::new(t))
                        .collect(),
                },
                range: Some(true),
                full: Some(SemanticTokensFullOptions::Bool(true)),
                ..Default::default()
            },
        )),
        ..Default::default()
    };
    let mut v = serde_json::to_value(caps).unwrap();
    v["typeHierarchyProvider"] = json!(true);
    v
}

fn params<P: serde::de::DeserializeOwned>(req: &Request) -> Result<P, String> {
    serde_json::from_value(req.params.clone()).map_err(|e| e.to_string())
}

impl<'c> Server<'c> {
    fn main_loop(
        &mut self,
        rx: Receiver<IndexMsg>,
    ) -> Result<(), Box<dyn std::error::Error + Sync + Send>> {
        let mut rx = Some(rx);
        loop {
            let busy = !self.diag_queue.is_empty();
            let lsp = &self.conn.receiver;
            let never = crossbeam_channel::never();
            let irx = rx.as_ref().unwrap_or(&never);
            let msg: Option<Result<Message, IndexMsg>> = if busy {
                select! {
                    recv(lsp) -> m => Some(Ok(m?)),
                    recv(irx) -> m => match m { Ok(m) => Some(Err(m)), Err(_) => { rx = None; continue } },
                    default(Duration::ZERO) => None,
                }
            } else {
                select! {
                    recv(lsp) -> m => Some(Ok(m?)),
                    recv(irx) -> m => match m { Ok(m) => Some(Err(m)), Err(_) => { rx = None; continue } },
                }
            };
            match msg {
                Some(Ok(Message::Request(req))) => {
                    if self.conn.handle_shutdown(&req)? {
                        return Ok(());
                    }
                    let id = req.id.clone();
                    let resp = match self.request(&req) {
                        Ok(v) => Response::new_ok(id, v),
                        Err(e) => Response {
                            id,
                            result: None,
                            error: Some(lsp_server::ResponseError {
                                code: -32603,
                                message: e,
                                data: None,
                            }),
                        },
                    };
                    self.conn.sender.send(Message::Response(resp))?;
                }
                Some(Ok(Message::Notification(n))) => self.notification(n),
                Some(Ok(Message::Response(_))) => {}
                Some(Err(IndexMsg::Batch(b))) => {
                    self.indexed += b.len();
                    for fd in b {
                        // an open document's editor text wins over the disk copy
                        if let Some(id) = self.ws.file_id(&fd.path) {
                            if self.open.contains_key(&id) {
                                continue;
                            }
                        }
                        self.ws.upsert(fd, None);
                    }
                    let n = self.indexed;
                    self.progress_report(&format!("{} files", n));
                }
                Some(Err(IndexMsg::Config(c))) => {
                    self.log(&format!(
                        "config: {} .ini/.int files, {} sections",
                        c.files.len(),
                        c.sections.len()
                    ));
                    self.ws.set_config(c);
                }
                Some(Err(IndexMsg::Done { files, took })) => {
                    self.indexing = false;
                    self.ws.refresh();
                    self.progress_end(&format!("{} files in {:.1}s", files, took.as_secs_f32()));
                    self.log(&format!("indexed {} files in {:?}", files, took));
                    // open files first, then (optionally) everything else
                    let open: Vec<FileId> = self.open.keys().copied().collect();
                    for f in open {
                        self.queue_diag(f, true);
                    }
                    if self.workspace_diags {
                        for i in 0..self.ws.files.len() as u32 {
                            self.queue_diag(FileId(i), false);
                        }
                    }
                    if self.semantic_refresh {
                        self.send_request("workspace/semanticTokens/refresh", Value::Null);
                    }
                }
                None => self.diag_work(),
            }
        }
    }

    // ------------------------------------------------------------------ plumbing
    fn send_request(&mut self, method: &str, params: Value) {
        let id = RequestId::from(self.next_id);
        self.next_id += 1;
        let _ = self.conn.sender.send(Message::Request(Request::new(
            id,
            method.to_string(),
            params,
        )));
    }
    fn notify(&self, method: &str, params: impl serde::Serialize) {
        let _ = self
            .conn
            .sender
            .send(Message::Notification(Notification::new(
                method.to_string(),
                params,
            )));
    }
    fn log(&self, msg: &str) {
        self.notify(
            "window/logMessage",
            LogMessageParams {
                typ: MessageType::INFO,
                message: msg.to_string(),
            },
        );
    }
    fn progress_begin(&mut self, title: &str) {
        let token = "uc-lsp/index".to_string();
        self.send_request("window/workDoneProgress/create", json!({ "token": token }));
        self.notify("$/progress", json!({ "token": token, "value": { "kind": "begin", "title": title, "cancellable": false } }));
        self.progress = Some(token);
    }
    fn progress_report(&self, msg: &str) {
        if let Some(t) = &self.progress {
            self.notify(
                "$/progress",
                json!({ "token": t, "value": { "kind": "report", "message": msg } }),
            );
        }
    }
    fn progress_end(&mut self, msg: &str) {
        if let Some(t) = self.progress.take() {
            self.notify(
                "$/progress",
                json!({ "token": t, "value": { "kind": "end", "message": msg } }),
            );
        }
    }

    fn file_of(&self, uri: &Uri) -> Result<FileId, String> {
        let p = uri_to_path(uri).ok_or("not a file uri")?;
        self.ws
            .file_id(&p)
            .ok_or_else(|| "file not indexed yet".to_string())
    }
    fn text(&self, f: FileId) -> Arc<str> {
        self.ws.file(f).text.clone()
    }
    fn offset(&self, f: FileId, p: Position) -> u32 {
        let t = self.text(f);
        Lines::new(&t).offset(p)
    }
    fn location(&self, f: FileId, s: Span) -> Location {
        let t = self.text(f);
        Location::new(path_to_uri(&self.ws.file(f).path), Lines::new(&t).range(s))
    }

    // ------------------------------------------------------------------ diagnostics
    fn queue_diag(&mut self, f: FileId, front: bool) {
        if front {
            self.diag_queue.retain(|x| *x != f);
            self.diag_queue.push_front(f);
            self.queued.insert(f);
        } else if self.queued.insert(f) {
            self.diag_queue.push_back(f);
        }
    }

    /// a slice of background work between messages
    fn diag_work(&mut self) {
        if self.indexing {
            // syntax-only for open files while the index fills
            if let Some(f) = self.diag_queue.pop_front() {
                self.queued.remove(&f);
                let d = self.ws.syntax_diagnostics(f);
                self.publish(f, d);
            }
            return;
        }
        let deadline = Instant::now() + Duration::from_millis(50);
        // yield to the editor as soon as a message is waiting
        while Instant::now() < deadline && self.conn.receiver.is_empty() {
            let Some(f) = self.diag_queue.pop_front() else {
                break;
            };
            self.queued.remove(&f);
            let d = self.ws.diagnostics(f);
            self.publish(f, d);
        }
    }

    fn publish(&mut self, f: FileId, ds: Vec<uc_sema::Diag>) {
        let ds = self.rules.apply(&self.text(f), ds);
        if ds.is_empty() && !self.published.contains(&f) {
            return;
        }
        let text = self.text(f);
        let l = Lines::new(&text);
        let diagnostics: Vec<Diagnostic> = ds
            .iter()
            .map(|d| Diagnostic {
                range: l.range(d.span),
                severity: Some(match d.severity {
                    Severity::Error => DiagnosticSeverity::ERROR,
                    Severity::Warning => DiagnosticSeverity::WARNING,
                    Severity::Info => DiagnosticSeverity::INFORMATION,
                    Severity::Hint => DiagnosticSeverity::HINT,
                }),
                code: Some(NumberOrString::String(d.code.to_string())),
                source: Some("unrealscript".into()),
                message: d.full_message(),
                code_description: uc_sema::explain::explain(d.code)
                    .and_then(|_| format!("{}#{}", uc_sema::explain::DOCS_URL, d.code).parse().ok())
                    .map(|href| CodeDescription { href }),
                related_information: if d.related.is_empty() {
                    None
                } else {
                    Some(
                        d.related
                            .iter()
                            .map(|(rf, sp, label)| {
                                let rt = self.ws.file(*rf).text.clone();
                                DiagnosticRelatedInformation {
                                    location: Location::new(path_to_uri(&self.ws.file(*rf).path), Lines::new(&rt).range(*sp)),
                                    message: label.clone(),
                                }
                            })
                            .collect(),
                    )
                },
                // the quick fix travels with the diagnostic (ranges, so it survives as the client keeps it)
                data: d.fix.as_ref().map(|fx| {
                    json!({ "fix": { "title": fx.title, "edits": fx.edits.iter().map(|(sp, t)| json!({ "range": l.range(*sp), "text": t })).collect::<Vec<_>>() } })
                }),
                tags: if d.unnecessary {
                    Some(vec![DiagnosticTag::UNNECESSARY])
                } else {
                    None
                },
                ..Default::default()
            })
            .collect();
        if diagnostics.is_empty() {
            self.published.remove(&f);
        } else {
            self.published.insert(f);
        }
        self.notify(
            "textDocument/publishDiagnostics",
            PublishDiagnosticsParams {
                uri: path_to_uri(&self.ws.file(f).path),
                diagnostics,
                version: self.open.get(&f).copied(),
            },
        );
    }

    // ------------------------------------------------------------------ notifications
    fn notification(&mut self, n: Notification) {
        match n.method.as_str() {
            "textDocument/didOpen" => {
                let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(n.params) else {
                    return;
                };
                let Some(path) = uri_to_path(&p.text_document.uri) else {
                    return;
                };
                let f = self.ws.set_text(&path, p.text_document.text.into());
                self.open.insert(f, p.text_document.version);
                self.ws.refresh();
                self.queue_diag(f, true);
            }
            "textDocument/didChange" => {
                let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(n.params) else {
                    return;
                };
                let Some(path) = uri_to_path(&p.text_document.uri) else {
                    return;
                };
                let Some(f) = self.ws.file_id(&path) else {
                    return;
                };
                let mut text = self.text(f).to_string();
                for ch in p.content_changes {
                    match ch.range {
                        Some(r) => {
                            let l = Lines::new(&text);
                            let s = l.span(r);
                            text.replace_range(s.start as usize..s.end as usize, &ch.text);
                        }
                        None => text = ch.text,
                    }
                }
                let f = self.ws.set_text(&path, text.into());
                self.open.insert(f, p.text_document.version);
                self.ws.refresh();
                self.queue_diag(f, true);
            }
            "textDocument/didClose" => {
                let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(n.params) else {
                    return;
                };
                let Some(path) = uri_to_path(&p.text_document.uri) else {
                    return;
                };
                if let Some(f) = self.ws.file_id(&path) {
                    self.open.remove(&f);
                    // fall back to the disk version
                    if let Ok(b) = std::fs::read(&path) {
                        self.ws.set_text(&path, uc_syntax::decode(&b).into());
                        self.ws.refresh();
                    }
                    if !self.workspace_diags {
                        self.publish(f, vec![]);
                        self.published.remove(&f);
                    }
                }
            }
            "workspace/didChangeConfiguration" => {
                // settings.unrealscript.diagnostics.{rules,lintStockPackages}
                let d = n
                    .params
                    .get("settings")
                    .and_then(|s| s.get("unrealscript"))
                    .and_then(|u| u.get("diagnostics"))
                    .cloned();
                let defines = n
                    .params
                    .get("settings")
                    .and_then(|s| s.get("unrealscript"))
                    .map(|u| defines_of(u.get("defines")));
                let mut changed = false;
                if let Some(df) = defines {
                    if df != self.ws.defines {
                        self.ws.defines = df;
                        changed = true;
                    }
                }
                if d.is_none() && changed {
                    let files: Vec<FileId> = self.open.keys().copied().collect();
                    for f in files {
                        self.queue_diag(f, true);
                    }
                }
                if let Some(d) = d {
                    let mut cfg = uc_sema::RuleConfig::default();
                    apply_rules(&mut cfg, d.get("rules"));
                    self.rules = cfg;
                    if let Some(b) = d.get("lintStockPackages").and_then(|v| v.as_bool()) {
                        self.ws.lint_stock = b;
                    }
                    let files: Vec<FileId> = if self.workspace_diags {
                        (0..self.ws.files.len() as u32).map(FileId).collect()
                    } else {
                        self.open.keys().copied().collect()
                    };
                    for f in files {
                        self.queue_diag(f, self.open.contains_key(&f));
                    }
                }
            }
            "workspace/didChangeWatchedFiles" => {
                let Ok(p) = serde_json::from_value::<DidChangeWatchedFilesParams>(n.params) else {
                    return;
                };
                for ch in p.changes {
                    let Some(path) = uri_to_path(&ch.uri) else {
                        continue;
                    };
                    if let Some(f) = self.ws.file_id(&path) {
                        if self.open.contains_key(&f) {
                            continue;
                        }
                    }
                    if ch.typ == FileChangeType::DELETED {
                        if let Some(f) = self.ws.file_id(&path) {
                            self.ws.set_text(&path, "".into());
                            self.publish(f, vec![]);
                        }
                    } else if let Ok(b) = std::fs::read(&path) {
                        let f = self.ws.set_text(&path, uc_syntax::decode(&b).into());
                        if self.workspace_diags {
                            self.queue_diag(f, false);
                        }
                    }
                }
                self.ws.refresh();
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------ requests
    fn request(&mut self, req: &Request) -> Result<Value, String> {
        let v = match req.method.as_str() {
            "textDocument/hover" => {
                let p: HoverParams = params(req)?;
                let f = self.file_of(&p.text_document_position_params.text_document.uri)?;
                let off = self.offset(f, p.text_document_position_params.position);
                if let Some(h) = self.macro_hover(f, off) {
                    return Ok(h);
                }
                match self.ws.occurrence_at(f, off) {
                    Some(o) if o.sym.is_some() => {
                        let mut md =
                            features::hover(&self.ws, o.sym.as_ref().unwrap(), o.ty.as_ref());
                        if let Some(Sym::Var(vf, vi)) = &o.sym {
                            md.push_str(&self.var_hover_extra(f, *vf, *vi as usize));
                        }
                        let t = self.text(f);
                        json!(Hover {
                            contents: HoverContents::Markup(MarkupContent {
                                kind: MarkupKind::Markdown,
                                value: md
                            }),
                            range: Some(Lines::new(&t).range(o.span))
                        })
                    }
                    _ => Value::Null,
                }
            }
            "textDocument/definition" | "textDocument/declaration" => {
                let p: GotoDefinitionParams = params(req)?;
                let f = self.file_of(&p.text_document_position_params.text_document.uri)?;
                let off = self.offset(f, p.text_document_position_params.position);
                if let Some(d) = self.macro_definition(f, off) {
                    return Ok(d);
                }
                let sym = self.ws.occurrence_at(f, off).and_then(|o| o.sym);
                match sym.as_ref().and_then(|s| self.ws.definition_location(s)) {
                    Some((df, sp)) => {
                        let mut locs = vec![self.location(df, sp)];
                        if let Some(Sym::Var(vf, vi)) = &sym {
                            locs.extend(self.var_ini_locations(f, *vf, *vi as usize));
                        }
                        if locs.len() == 1 {
                            json!(locs[0])
                        } else {
                            json!(locs)
                        }
                    }
                    None => Value::Null,
                }
            }
            "textDocument/implementation" => {
                let p: GotoDefinitionParams = params(req)?;
                let f = self.file_of(&p.text_document_position_params.text_document.uri)?;
                let off = self.offset(f, p.text_document_position_params.position);
                let mut locs = vec![];
                match self.ws.occurrence_at(f, off).and_then(|o| o.sym) {
                    Some(Sym::Func(ff, i)) => {
                        for (of, oi) in self.ws.overriders(ff, i as usize) {
                            locs.push(
                                self.location(
                                    of,
                                    self.ws.class_of(of).unwrap().funcs[oi].name_span,
                                ),
                            );
                        }
                    }
                    Some(Sym::Class(cf)) => {
                        let lname = self.ws.class_of(cf).unwrap().lname.clone();
                        for d in self.ws.descendants(&lname) {
                            locs.push(self.location(d, self.ws.class_of(d).unwrap().name_span));
                        }
                    }
                    _ => {}
                }
                json!(locs)
            }
            "textDocument/references" => {
                let p: ReferenceParams = params(req)?;
                let f = self.file_of(&p.text_document_position.text_document.uri)?;
                let off = self.offset(f, p.text_document_position.position);
                let Some(s) = self.ws.occurrence_at(f, off).and_then(|o| o.sym) else {
                    if let Some(r) = self.macro_references(f, off, p.context.include_declaration) {
                        return Ok(r);
                    }
                    return Ok(json!([]));
                };
                let refs = self.ws.references(&s);
                let locs: Vec<Location> = refs
                    .into_iter()
                    .filter(|(_, _, d)| p.context.include_declaration || !d)
                    .map(|(rf, sp, _)| self.location(rf, sp))
                    .collect();
                json!(locs)
            }
            "textDocument/documentHighlight" => {
                let p: DocumentHighlightParams = params(req)?;
                let f = self.file_of(&p.text_document_position_params.text_document.uri)?;
                let off = self.offset(f, p.text_document_position_params.position);
                let Some(s) = self.ws.occurrence_at(f, off).and_then(|o| o.sym) else {
                    return Ok(Value::Null);
                };
                let t = self.text(f);
                let l = Lines::new(&t);
                let mut out = vec![];
                self.ws.occurrences(f, None, &mut |o| {
                    if o.sym.as_ref() == Some(&s) {
                        out.push(DocumentHighlight {
                            range: l.range(o.span),
                            kind: Some(if o.role == uc_sema::Role::Decl {
                                DocumentHighlightKind::WRITE
                            } else {
                                DocumentHighlightKind::READ
                            }),
                        });
                    }
                });
                json!(out)
            }
            "textDocument/documentSymbol" => {
                let p: DocumentSymbolParams = params(req)?;
                let f = self.file_of(&p.text_document.uri)?;
                json!(features::document_symbols(&self.ws, f))
            }
            "workspace/symbol" => {
                let p: WorkspaceSymbolParams = params(req)?;
                json!(features::workspace_symbols(&self.ws, &p.query))
            }
            "textDocument/semanticTokens/full" => {
                let p: SemanticTokensParams = params(req)?;
                let f = self.file_of(&p.text_document.uri)?;
                json!(SemanticTokens {
                    result_id: None,
                    data: features::semantic_tokens(&self.ws, f, None)
                })
            }
            "textDocument/semanticTokens/range" => {
                let p: SemanticTokensRangeParams = params(req)?;
                let f = self.file_of(&p.text_document.uri)?;
                let t = self.text(f);
                let span = Lines::new(&t).span(p.range);
                json!(SemanticTokens {
                    result_id: None,
                    data: features::semantic_tokens(&self.ws, f, Some(span))
                })
            }
            "textDocument/foldingRange" => {
                let p: FoldingRangeParams = params(req)?;
                let f = self.file_of(&p.text_document.uri)?;
                json!(features::folding(&self.ws, f))
            }
            "textDocument/completion" => {
                let p: CompletionParams = params(req)?;
                let f = self.file_of(&p.text_document_position.text_document.uri)?;
                json!(self.completion(f, p.text_document_position.position))
            }
            "textDocument/signatureHelp" => {
                let p: SignatureHelpParams = params(req)?;
                let f = self.file_of(&p.text_document_position_params.text_document.uri)?;
                match self.signature_help(f, p.text_document_position_params.position) {
                    Some(s) => json!(s),
                    None => Value::Null,
                }
            }
            "textDocument/prepareRename" => {
                let p: TextDocumentPositionParams = params(req)?;
                let f = self.file_of(&p.text_document.uri)?;
                let off = self.offset(f, p.position);
                match self.ws.occurrence_at(f, off) {
                    Some(o) => match o.sym {
                        Some(Sym::Builtin(_)) | None => return Err("nothing to rename here".into()),
                        Some(Sym::Class(_)) => return Err("classes can't be renamed here: maps, configs and packages refer to them by name".into()),
                        Some(_) => {
                            let t = self.text(f);
                            json!(Lines::new(&t).range(o.span))
                        }
                    },
                    None => Value::Null,
                }
            }
            "textDocument/rename" => {
                let p: RenameParams = params(req)?;
                let f = self.file_of(&p.text_document_position.text_document.uri)?;
                let off = self.offset(f, p.text_document_position.position);
                let s = self
                    .ws
                    .occurrence_at(f, off)
                    .and_then(|o| o.sym)
                    .ok_or("nothing to rename here")?;
                let syms = match &s {
                    Sym::Func(ff, i) => self
                        .ws
                        .override_family(*ff, *i as usize)
                        .into_iter()
                        .map(|(a, b)| Sym::Func(a, b as u32))
                        .collect(),
                    Sym::Class(_) | Sym::Builtin(_) => return Err("this can't be renamed".into()),
                    _ => vec![s.clone()],
                };
                let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
                let mut seen = HashSet::new();
                for s in syms {
                    for (rf, sp, _) in self.ws.references(&s) {
                        if seen.insert((rf, sp.start)) {
                            let loc = self.location(rf, sp);
                            changes
                                .entry(loc.uri)
                                .or_default()
                                .push(TextEdit::new(loc.range, p.new_name.clone()));
                        }
                    }
                }
                json!(WorkspaceEdit {
                    changes: Some(changes),
                    ..Default::default()
                })
            }
            "textDocument/codeAction" => {
                let p: CodeActionParams = params(req)?;
                let f = self.file_of(&p.text_document.uri)?;
                json!(self.code_actions(f, &p))
            }
            "codeAction/resolve" => {
                let mut a: CodeAction = params(req)?;
                let data = a.data.clone().unwrap_or(Value::Null);
                if data.get("kind").and_then(|k| k.as_str()) == Some("fold") {
                    let uri: Uri =
                        serde_json::from_value(data["uri"].clone()).map_err(|e| e.to_string())?;
                    let f = self.file_of(&uri)?;
                    let plan = actions::fold_base(&self.ws, f)?;
                    a.edit = Some(self.workspace_edit(plan.edits));
                    self.log(&plan.summary);
                    self.notify(
                        "window/showMessage",
                        ShowMessageParams {
                            typ: MessageType::INFO,
                            message: plan.summary,
                        },
                    );
                }
                json!(a)
            }
            "textDocument/prepareCallHierarchy" => self.prepare_call_hierarchy(req)?,
            "callHierarchy/incomingCalls" => self.incoming_calls(req)?,
            "callHierarchy/outgoingCalls" => self.outgoing_calls(req)?,
            "textDocument/codeLens" => self.code_lens(req)?,
            "textDocument/inlayHint" => self.inlay_hints(req)?,
            "codeLens/resolve" => self.code_lens_resolve(req)?,
            "unrealscript/overridable" => self.overridable_request(req)?,
            "unrealscript/override" => self.override_request(req)?,
            "unrealscript/replication" => self.replication_request(req)?,
            "unrealscript/attackSurface" => self.attack_surface_request()?,
            "unrealscript/crashReport" => self.crash_request(req)?,
            "textDocument/formatting" => self.formatting(req, false)?,
            "textDocument/rangeFormatting" => self.formatting(req, true)?,
            "textDocument/documentLink" => self.document_links(req)?,
            "textDocument/prepareTypeHierarchy" => {
                let p: TextDocumentPositionParams = params(req)?;
                let f = self.file_of(&p.text_document.uri)?;
                let off = self.offset(f, p.position);
                let cf = match self.ws.occurrence_at(f, off).and_then(|o| o.sym) {
                    Some(Sym::Class(cf)) => Some(cf),
                    _ => self.ws.class_of(f).map(|_| f),
                };
                match cf.and_then(|cf| features::type_item(&self.ws, cf)) {
                    Some(it) => json!([it]),
                    None => Value::Null,
                }
            }
            "typeHierarchy/supertypes" | "typeHierarchy/subtypes" => {
                let item: Value = req.params.get("item").cloned().unwrap_or(Value::Null);
                let lname = item
                    .get("data")
                    .and_then(|d| d.as_str())
                    .unwrap_or("")
                    .to_string();
                let mut out = vec![];
                if let Some(c) = self.ws.class(&lname) {
                    if req.method == "typeHierarchy/supertypes" {
                        let mut names: Vec<String> = c.parent.iter().cloned().collect();
                        names.extend(c.implements.iter().cloned());
                        for n in names {
                            if let Some(pf) = self.ws.class_file(&n) {
                                out.extend(features::type_item(&self.ws, pf));
                            }
                        }
                    } else {
                        let kids: Vec<FileId> = self.ws.children(&lname).to_vec();
                        for k in kids {
                            out.extend(features::type_item(&self.ws, k));
                        }
                    }
                }
                json!(out)
            }
            _ => return Err(format!("unsupported request {}", req.method)),
        };
        Ok(v)
    }

    fn workspace_edit(&self, edits: Vec<actions::Edit>) -> WorkspaceEdit {
        let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
        for e in edits {
            let loc = self.location(e.file, e.span);
            // keep the file's line endings
            let crlf = self.text(e.file).contains("\r\n");
            let mut t = e.text.replace("\r\n", "\n");
            if crlf {
                t = t.replace('\n', "\r\n");
            }
            changes
                .entry(loc.uri)
                .or_default()
                .push(TextEdit::new(loc.range, t));
        }
        WorkspaceEdit {
            changes: Some(changes),
            ..Default::default()
        }
    }

    fn code_actions(&self, f: FileId, p: &CodeActionParams) -> Vec<CodeActionOrCommand> {
        let mut out = vec![];
        let t = self.text(f);
        let l = Lines::new(&t);
        let span = l.span(p.range);
        let file = self.ws.parsed(f);
        for d in &p.context.diagnostics {
            let Some(NumberOrString::String(code)) = &d.code else {
                continue;
            };
            // fix computed by the rule
            if let Some(fx) = d.data.as_ref().and_then(|v| v.get("fix")) {
                let title = fx
                    .get("title")
                    .and_then(|t| t.as_str())
                    .unwrap_or("Fix")
                    .to_string();
                let edits: Vec<TextEdit> = fx
                    .get("edits")
                    .and_then(|e| e.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|e| {
                                Some(TextEdit::new(
                                    serde_json::from_value(e.get("range")?.clone()).ok()?,
                                    e.get("text")?.as_str()?.to_string(),
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !edits.is_empty() {
                    out.push(CodeActionOrCommand::CodeAction(CodeAction {
                        title,
                        kind: Some(CodeActionKind::QUICKFIX),
                        diagnostics: Some(vec![d.clone()]),
                        edit: Some(WorkspaceEdit {
                            changes: Some(
                                [(p.text_document.uri.clone(), edits)].into_iter().collect(),
                            ),
                            ..Default::default()
                        }),
                        is_preferred: Some(true),
                        ..Default::default()
                    }));
                }
            }
            // "did you mean 'X'?"
            if let Some(i) = d
                .message
                .find("did you mean '")
                .filter(|_| d.data.is_none())
            {
                let rest = &d.message[i + 14..];
                if let Some(j) = rest.find('\'') {
                    let edit = TextEdit::new(d.range, rest[..j].to_string());
                    out.push(CodeActionOrCommand::CodeAction(CodeAction {
                        title: format!("Change to '{}'", &rest[..j]),
                        kind: Some(CodeActionKind::QUICKFIX),
                        diagnostics: Some(vec![d.clone()]),
                        edit: Some(WorkspaceEdit {
                            changes: Some(
                                [(p.text_document.uri.clone(), vec![edit])]
                                    .into_iter()
                                    .collect(),
                            ),
                            ..Default::default()
                        }),
                        is_preferred: Some(true),
                        ..Default::default()
                    }));
                }
            }
            if uc_sema::lint::default_severity(code).is_none() {
                continue;
            }
            // `// uc-ignore code` above the line
            let line = d.range.start.line;
            let ls = l.offset(Position::new(line, 0)) as usize;
            let indent: String = t[ls..]
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            let nl = if t.contains("\r\n") { "\r\n" } else { "\n" };
            let edit = TextEdit::new(
                Range::new(Position::new(line, 0), Position::new(line, 0)),
                format!("{}// uc-ignore {}{}", indent, code, nl),
            );
            out.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Ignore {} on this line", code),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![d.clone()]),
                edit: Some(WorkspaceEdit {
                    changes: Some(
                        [(p.text_document.uri.clone(), vec![edit])]
                            .into_iter()
                            .collect(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            }));
        }
        // redundant overrides under the cursor
        for (fd, state) in uc_sema::diag::all_funcs(&file) {
            if fd.span.start <= span.end && span.start <= fd.span.end {
                if let Some(why) = self.ws.redundant_override(f, fd, state.as_deref()) {
                    let e = actions::remove_function(&self.ws, f, fd);
                    out.push(CodeActionOrCommand::CodeAction(CodeAction {
                        title: format!("Remove redundant override {}", fd.name.name),
                        kind: Some(CodeActionKind::QUICKFIX),
                        diagnostics: None,
                        edit: Some(self.workspace_edit(vec![e])),
                        is_preferred: Some(true),
                        disabled: None,
                        command: None,
                        data: None,
                    }));
                    let _ = why;
                }
            }
        }
        // fold base class: offered on the class declaration
        if let Some(cd) = &file.class {
            if span.start <= cd.span.end + 1 {
                match actions::can_fold(&self.ws, f) {
                    Ok((_, bname, cname)) => {
                        out.push(CodeActionOrCommand::CodeAction(CodeAction {
                            title: format!("Fold base class {} into {}", bname, cname),
                            kind: Some(CodeActionKind::REFACTOR_REWRITE),
                            data: Some(json!({ "kind": "fold", "uri": p.text_document.uri })),
                            ..Default::default()
                        }))
                    }
                    Err(why) => out.push(CodeActionOrCommand::CodeAction(CodeAction {
                        title: "Fold base class into this class".into(),
                        kind: Some(CodeActionKind::REFACTOR_REWRITE),
                        disabled: Some(CodeActionDisabled { reason: why }),
                        ..Default::default()
                    })),
                }
            }
        }
        self.extra_actions(f, p, &mut out);
        self.refactor_actions(f, p, &mut out);
        out
    }

    fn completion(&self, f: FileId, pos: Position) -> CompletionResponse {
        let t = self.text(f);
        let l = Lines::new(&t);
        let off = l.offset(pos) as usize;
        let b = t.as_bytes();
        let mut ws_ = off;
        while ws_ > 0 && (b[ws_ - 1].is_ascii_alphanumeric() || b[ws_ - 1] == b'_') {
            ws_ -= 1;
        }
        let mut we = off;
        while we < b.len() && (b[we].is_ascii_alphanumeric() || b[we] == b'_') {
            we += 1;
        }
        if let Some(r) = self.macro_completion(f, ws_) {
            return r;
        }
        let extra = crate::complete::context(&self.ws, f, off);
        let mut first: Vec<CompletionItem> = vec![];
        match extra {
            Some((crate::complete::Extra::Replace(mut items), range)) => {
                if let Some(r) = range {
                    for it in &mut items {
                        let new_text = it.insert_text.take().unwrap_or_else(|| it.label.clone());
                        it.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range: r, new_text }));
                        it.filter_text.get_or_insert_with(|| it.label.clone());
                    }
                }
                return CompletionResponse::List(CompletionList { is_incomplete: false, items });
            }
            Some((crate::complete::Extra::Prepend(items), _)) => first = items,
            None => {}
        }
        let prefix = &t[ws_..off];
        let before = t[..ws_].trim_end_matches([' ', '\t']);
        let mut items = vec![];
        let line_start = t[..ws_].rfind('\n').map(|x| x + 1).unwrap_or(0);
        let line_before = t[line_start..ws_].to_ascii_lowercase();
        let lb = line_before.trim_end();
        if lb.ends_with("class'")
            || lb.ends_with("class<")
            || lb.ends_with("extends")
            || lb.ends_with("within")
            || lb.ends_with("new")
        {
            features::classes_and_types(&self.ws, &prefix.to_ascii_lowercase(), &mut items);
            items.retain(|i| {
                i.kind == Some(CompletionItemKind::CLASS)
                    || i.kind == Some(CompletionItemKind::INTERFACE)
            });
            return CompletionResponse::List(CompletionList {
                is_incomplete: prefix.is_empty(),
                items,
            });
        }
        // probe with a placeholder identifier
        let placeholder = "zzUcCompletionProbe";
        let mut text2 = String::with_capacity(t.len() + 32);
        text2.push_str(&t[..ws_]);
        text2.push_str(placeholder);
        let rest = &t[we..];
        let next = rest.trim_start_matches([' ', '\t']).chars().next();
        if matches!(next, None | Some('\n') | Some('\r') | Some('}')) {
            text2.push(';');
        }
        text2.push_str(rest);
        match self.ws.probe(f, &text2, ws_ as u32) {
            Some(Probe::Member {
                recv: Some(ty),
                is_super,
            }) => features::complete_members(&self.ws, &ty, is_super, &mut items),
            Some(Probe::Member { recv: None, .. }) => {}
            Some(p @ Probe::Scope { .. }) => {
                features::complete_scope(&self.ws, &p, prefix, &mut items)
            }
            None => {
                if before.ends_with('.') {
                    // member access the parser couldn't place; nothing sensible to offer
                } else {
                    features::complete_decl(&self.ws, prefix, &mut items);
                }
            }
        }
        if !first.is_empty() {
            let have: std::collections::HashSet<String> = first.iter().map(|i| i.label.to_ascii_lowercase()).collect();
            items.retain(|i| !have.contains(&i.label.to_ascii_lowercase()));
            first.extend(items);
            items = first;
        }
        CompletionResponse::List(CompletionList {
            is_incomplete: prefix.len() < 2,
            items,
        })
    }

    fn signature_help(&self, f: FileId, pos: Position) -> Option<SignatureHelp> {
        let t = self.text(f);
        let l = Lines::new(&t);
        let off = l.offset(pos) as usize;
        let b = t.as_bytes();
        // walk back to the unclosed '(' of this call
        let (mut depth, mut commas, mut i) = (0i32, 0u32, off);
        let open = loop {
            if i == 0 {
                return None;
            }
            i -= 1;
            match b[i] {
                b')' | b']' => depth += 1,
                b'(' | b'[' => {
                    if depth == 0 {
                        if b[i] == b'[' {
                            return None;
                        }
                        break i;
                    }
                    depth -= 1;
                }
                b',' if depth == 0 => commas += 1,
                b';' | b'{' | b'}' => return None,
                _ => {}
            }
        };
        let mut e = open;
        while e > 0 && (b[e - 1] == b' ' || b[e - 1] == b'\t') {
            e -= 1;
        }
        let mut s = e;
        while s > 0 && (b[s - 1].is_ascii_alphanumeric() || b[s - 1] == b'_') {
            s -= 1;
        }
        if s == e {
            return None;
        }
        // close the call so the statement parses, then resolve the callee
        let line_end = t[off..].find('\n').map(|x| off + x).unwrap_or(t.len());
        let text2 = format!("{}();{}", &t[..open], &t[line_end..]);
        let o = self.ws.occurrence_in_text(f, &text2, s as u32)?;
        let Some(Sym::Func(ff, fi)) = o.sym else {
            return None;
        };
        let fs = &self.ws.class_of(ff)?.funcs[fi as usize];
        let ft = self.ws.file(ff).text.clone();
        let label = ft[fs.header.start as usize..fs.header.end as usize]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut params_info = vec![];
        for p in &fs.params {
            let pt = format!(
                "{} {}",
                self.ws
                    .ty_name(&self.ws.resolve_type(&self.ws.class_of(ff)?.lname, &p.ty)),
                p.name
            );
            let label = if p.specs.is_empty() {
                pt
            } else {
                format!("{} {}", p.specs.join(" "), pt)
            };
            params_info.push(ParameterInformation {
                label: ParameterLabel::Simple(p.name.clone()),
                documentation: Some(Documentation::String(label)),
            });
        }
        let doc = fs
            .doc
            .map(|d| features::clean_doc(&ft[d.start as usize..d.end as usize]));
        Some(SignatureHelp {
            signatures: vec![SignatureInformation {
                label,
                documentation: doc.map(|d| {
                    Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: d,
                    })
                }),
                parameters: Some(params_info),
                active_parameter: Some(commas),
            }],
            active_signature: Some(0),
            active_parameter: Some(commas),
        })
    }
}
