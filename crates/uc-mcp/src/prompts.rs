//! Resources (context an agent attaches by URI) and prompts (ready-made tasks).

use crate::ctx::Ctx;
use serde_json::{json, Value};
use std::fmt::Write;

/// served when no `--conventions <file>` is given; a project puts its own rules (which packages
/// new code goes into, which files may change) in that file
const CONVENTIONS: &str = "General rules for code work in this tree (start uc-mcp with --conventions <file> to serve the project's own):
- Folders whose name starts with X- (X-OBSOLETE, X-UNUSED, ...) are never compiled.
- Anything that changes what is replicated needs a check with a real game client; static checks can't see client behaviour.
- Before committing, run the diagnostics tool on the changed files.";

pub fn resources() -> Vec<Value> {
    vec![
        json!({"uri":"uc://rules","name":"Lint rules","description":"every rule with its default severity and one-line description","mimeType":"text/plain"}),
        json!({"uri":"uc://packages","name":"Packages","description":"packages in compile order, with file counts; stock engine packages marked","mimeType":"text/plain"}),
        json!({"uri":"uc://conventions","name":"Code conventions","description":"where new code may go and which existing files may change","mimeType":"text/plain"}),
    ]
}

pub fn templates() -> Vec<Value> {
    vec![
        json!({"uriTemplate":"uc://class/{name}","name":"Class outline","description":"a class's members, one line each","mimeType":"text/plain"}),
        json!({"uriTemplate":"uc://file/{path}","name":"Source range","description":"a source file or a range of it with line numbers: uc://file/MyGame/Classes/MyPawn.uc#L120-180","mimeType":"text/plain"}),
    ]
}

pub fn read_resource(cx: &mut Ctx, uri: &str) -> Result<String, String> {
    if uri == "uc://rules" {
        return crate::tools::call(cx, "explain_rule", &json!({}));
    }
    if uri == "uc://conventions" {
        if let Some(p) = &cx.conventions {
            return std::fs::read_to_string(p).map_err(|e| format!("can't read {}: {}", p.display(), e));
        }
        return Ok(CONVENTIONS.into());
    }
    if uri == "uc://packages" {
        let mut counts: std::collections::BTreeMap<(usize, String), usize> = Default::default();
        for f in cx.files_of_package(None) {
            let p = cx.ws.file(f).package.clone();
            *counts.entry((cx.ws.rank_of(&p), p)).or_default() += 1;
        }
        let mut out = String::from("compile order (from EditPackages), file count\n");
        for ((r, p), k) in counts {
            let stock = uc_sema::workspace::ENGINE_PACKAGES.iter().any(|e| e.eq_ignore_ascii_case(&p));
            let _ = writeln!(out, "{:>4}  {:<28} {:>5}{}", if r == usize::MAX { "-".into() } else { r.to_string() }, p, k, if stock { "  stock" } else { "" });
        }
        return Ok(out);
    }
    if let Some(c) = uri.strip_prefix("uc://class/") {
        return crate::tools::call(cx, "class_outline", &json!({ "class": c }));
    }
    if let Some(rest) = uri.strip_prefix("uc://file/") {
        let (p, range) = rest.split_once("#L").map(|(a, b)| (a, Some(b))).unwrap_or((rest, None));
        let f = cx.file_by_path(p).ok_or_else(|| format!("no indexed file {}", p))?;
        let text = cx.ws.file(f).text.clone();
        let (from, to) = match range {
            Some(r) => {
                let (a, b) = r.split_once('-').unwrap_or((r, r));
                (a.trim_start_matches('L').parse::<usize>().unwrap_or(1), b.trim_start_matches('L').parse::<usize>().unwrap_or(usize::MAX))
            }
            None => (1, usize::MAX),
        };
        let mut out = String::new();
        for (k, l) in text.lines().enumerate() {
            let ln = k + 1;
            if ln >= from && ln <= to {
                let _ = writeln!(out, "{:>5}  {}", ln, l);
            }
        }
        return Ok(out);
    }
    Err(format!("unknown resource {}", uri))
}

pub fn prompts() -> Vec<Value> {
    vec![
        json!({"name":"uc-triage-crash","description":"Triage a crash dump or Launch log and propose a fix","arguments":[{"name":"paths","description":"the .dmp and/or .log","required":true}]}),
        json!({"name":"uc-review","description":"Review changed .uc files: findings, real bugs versus noise","arguments":[{"name":"files","description":"comma-separated paths","required":true}]}),
        json!({"name":"uc-explain","description":"Explain a symbol: what it does, who calls it, what overrides it, how it replicates","arguments":[{"name":"symbol","description":"Class, Class.Member or Class:State.Function","required":true}]}),
        json!({"name":"uc-port","description":"Move or copy a function into another class, then check it","arguments":[{"name":"symbol","required":true},{"name":"target","description":"target class","required":true}]}),
    ]
}

pub fn get_prompt(name: &str, a: &Value) -> Result<Value, String> {
    let g = |k: &str| a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let text = match name {
        "uc-triage-crash" => format!("Triage this crash: {}.\n1. Call crash_report with these paths.\n2. For each script frame or warning it maps to source, read the function with definition (body: true).\n3. Say what failed and why in two or three sentences, then propose the smallest fix as a diff. Check the fix with check_snippet before showing it. Follow uc://conventions on which files may change.", g("paths")),
        "uc-review" => format!("Review these changed UnrealScript files: {}.\n1. Call diagnostics on them with notes: true.\n2. For each finding, read the code around it and decide whether it is a real bug, a style point, or a false positive (say which rule and why).\n3. Report real bugs first with the fix, then the rest in one short list.", g("files")),
        "uc-explain" => format!("Explain {} to me.\nUse definition (body: true), callers (depth 2), callees, overrides and, for a variable, member and writers. Then write: what it does, when it runs, who calls it, which subclasses change it, and whether it replicates. Keep it short and cite file:line.", g("symbol")),
        "uc-port" => format!("Port {} into {}.\n1. Read it with definition (body: true) and its callees and the members it uses (member on each).\n2. Check which of those the target class reaches (class_outline with inherited: true on {}).\n3. Write the function for the target, adapting names, and validate the target file with check_snippet.\n4. Show the diff. Follow uc://conventions.", g("symbol"), g("target"), g("target")),
        _ => return Err(format!("unknown prompt {}", name)),
    };
    Ok(json!({ "messages": [{ "role": "user", "content": { "type": "text", "text": text } }] }))
}
