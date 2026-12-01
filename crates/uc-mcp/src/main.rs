//! UnrealScript MCP server: the same code understanding the language server gives VS Code,
//! for agents. Speaks MCP (JSON-RPC 2.0, one message per line) over stdio.
//!
//! `uc-mcp --src <Development/Src> [--src <another tree>] [--conventions <file>]`
//!
//! Every answer is plain text sized for an agent's context (about 4,000 characters by
//! default; `limit` and `cursor` page through the rest), with locations written as
//! `Package/Classes/File.uc:LINE` relative to the source root.

mod ctx;
mod prompts;
mod tools;

use serde_json::{json, Value};
use std::io::{BufRead, Write};

const PROTOCOL: &str = "2025-06-18";

fn main() {
    let mut roots = vec![];
    let mut conventions = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--src" => roots.extend(args.next().map(std::path::PathBuf::from)),
            "--conventions" => conventions = args.next().map(std::path::PathBuf::from),
            "--help" | "-h" => {
                eprintln!("usage: uc-mcp --src <Src folder> [--src <Src folder>...] [--conventions <rules file>]");
                return;
            }
            other => roots.push(std::path::PathBuf::from(other)),
        }
    }
    if roots.is_empty() {
        let cwd = std::env::current_dir().unwrap_or_default();
        roots.push(if cwd.join("Src").is_dir() { cwd.join("Src") } else { cwd });
    }
    let mut cx = ctx::Ctx::load(roots);
    cx.conventions = conventions;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let r = json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("parse error: {}", e)}});
                let _ = writeln!(out, "{}", r);
                let _ = out.flush();
                continue;
            }
        };
        // a batch is not used by MCP clients; answer single messages only
        let Some(method) = msg.get("method").and_then(|m| m.as_str()) else { continue };
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let result = handle(&mut cx, method, &params);
        let Some(id) = id else { continue }; // a notification
        let r = match result {
            Ok(v) => json!({"jsonrpc":"2.0","id":id,"result":v}),
            Err((code, m)) => json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":m}}),
        };
        let _ = writeln!(out, "{}", r);
        let _ = out.flush();
    }
}

fn handle(cx: &mut ctx::Ctx, method: &str, p: &Value) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => {
            let v = p.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or(PROTOCOL);
            Ok(json!({
                "protocolVersion": v,
                "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                "serverInfo": { "name": "uc-mcp", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "UnrealScript code index for this project. Symbols are written Class, Class.Member or Class:State.Function. Prefer these tools over grep: references and callers resolve names through the class chain, states and name literals. Locations are Package/Classes/File.uc:LINE relative to the source root. Answers are paged: pass the cursor an answer ends with to read on."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools::list() })),
        "tools/call" => {
            let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = p.get("arguments").cloned().unwrap_or(json!({}));
            cx.refresh();
            let (text, err) = match tools::call(cx, name, &args) {
                Ok(t) => (t, false),
                Err(e) => (e, true),
            };
            let text = ctx::page(&text, &args);
            Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": err }))
        }
        "resources/list" => Ok(json!({ "resources": prompts::resources() })),
        "resources/templates/list" => Ok(json!({ "resourceTemplates": prompts::templates() })),
        "resources/read" => {
            let uri = p.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            cx.refresh();
            let text = prompts::read_resource(cx, uri).map_err(|e| (-32002, e))?;
            Ok(json!({ "contents": [{ "uri": uri, "mimeType": "text/plain", "text": text }] }))
        }
        "prompts/list" => Ok(json!({ "prompts": prompts::prompts() })),
        "prompts/get" => {
            let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = p.get("arguments").cloned().unwrap_or(json!({}));
            prompts::get_prompt(name, &args).map_err(|e| (-32602, e))
        }
        m if m.starts_with("notifications/") => Ok(Value::Null),
        _ => Err((-32601, format!("unknown method {}", method))),
    }
}
