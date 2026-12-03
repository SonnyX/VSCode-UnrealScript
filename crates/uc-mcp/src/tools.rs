//! The tools: lookup, class understanding, checks, crashes and the static analysis reports.

use crate::ctx::Ctx;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use uc_sema::index::FileId;
use uc_sema::{Role, Severity, Sym};
use uc_syntax::ast::*;

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str()).filter(|x| !x.is_empty())
}
fn req<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    s(a, k).ok_or_else(|| format!("missing argument `{}`", k))
}
fn b(a: &Value, k: &str) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(false)
}
fn n(a: &Value, k: &str, d: u64) -> u64 {
    a.get(k).and_then(|v| v.as_u64()).unwrap_or(d)
}
fn strs(a: &Value, k: &str) -> Vec<String> {
    match a.get(k) {
        Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        Some(Value::String(x)) => x.split(',').map(|y| y.trim().to_string()).filter(|y| !y.is_empty()).collect(),
        _ => vec![],
    }
}

const SYM: &str = "Class, Class.Member or Class:State.Function";
const PAGING: &str = "limit (characters, default 4000) and cursor (from the previous answer) page through long answers";

fn tool(name: &str, desc: &str, props: Value, required: &[&str]) -> Value {
    let mut p = props;
    if let Value::Object(m) = &mut p {
        m.insert("limit".into(), json!({"type":"integer","description":"answer size in characters (default 4000)"}));
        m.insert("cursor".into(), json!({"type":"integer","description":"continue a long answer from this line"}));
    }
    json!({ "name": name, "description": desc, "inputSchema": { "type": "object", "properties": p, "required": required } })
}

pub fn list() -> Vec<Value> {
    let sym = json!({"type":"string","description":SYM});
    let _ = PAGING;
    vec![
        // ------------------------------------------------------------ find and navigate
        tool("find_symbol", "Find classes, functions, variables, states, structs, enums, consts and `define macros by name. Pattern: a name, part of one, or a glob with *. Use it instead of grep to learn where something is declared.",
            json!({"pattern":{"type":"string"},"kind":{"type":"string","enum":["class","function","var","state","struct","enum","const","macro"]},"package":{"type":"string"}}), &["pattern"]),
        tool("definition", "The declaration of a symbol with its doc comment, specifiers and signature, and the source of a function body (body: true). Also Class.Struct.Field, Class.EnumValue and `Macro.",
            json!({"symbol":sym,"body":{"type":"boolean","description":"include the function or state body"}}), &["symbol"]),
        tool("references", "Every use of a symbol, resolved through the class chain, states, super, casts and name literals (SetTimer('X'), GotoState('Y')), grouped by file with the line text. Not a text search: only uses of this declaration. `Macro lists the uses of a `define.",
            json!({"symbol":sym,"summary":{"type":"boolean","description":"counts per file only"}}), &["symbol"]),
        tool("callers", "Who calls a function, as a tree up to depth 3. Calls through a base declaration that can dispatch here (virtual) are marked.",
            json!({"symbol":sym,"depth":{"type":"integer","description":"1 to 3 (default 1)"}}), &["symbol"]),
        tool("callees", "What a function calls, as a tree up to depth 3, each resolved to its declaration.",
            json!({"symbol":sym,"depth":{"type":"integer","description":"1 to 3 (default 1)"}}), &["symbol"]),
        tool("overrides", "The override chain of a function: the versions it overrides (up) and every override below it, with whether each calls super.",
            json!({"symbol":sym}), &["symbol"]),
        tool("hierarchy", "Parents and subclasses of a class, with package and abstract/placeable flags.",
            json!({"class":{"type":"string"},"depth":{"type":"integer","description":"subclass levels (default 3)"}}), &["class"]),
        tool("search_code", "Text search over the sources (case-insensitive; * matches anything within a line). Hits show the enclosing class and function. Use for log strings and magic numbers the index can't express; use references for symbols.",
            json!({"pattern":{"type":"string"},"package":{"type":"string"},"max":{"type":"integer","description":"max hits (default 200)"}}), &["pattern"]),
        // ------------------------------------------------------------ understand a class
        tool("class_outline", "The shape of a class without reading it: consts, enums, structs, vars, functions and states, one line each with specifiers. inherited: true adds members from parent classes (stock engine parents only with stock: true).",
            json!({"class":{"type":"string"},"inherited":{"type":"boolean"},"stock":{"type":"boolean"}}), &["class"]),
        tool("member", "One member in depth: declaration, the class that declares it, its effective default value and where it is set (defaultproperties, ini, int), and for functions the override chain.",
            json!({"symbol":sym}), &["symbol"]),
        tool("replication", "A class's network surface: replicated variables with their conditions, RepNotify variables and whether ReplicatedEvent handles them, server and client functions. Includes parent classes.",
            json!({"class":{"type":"string"},"own":{"type":"boolean","description":"only this class, not its parents"}}), &["class"]),
        tool("states", "A class's states: parent state, ignores, labels, functions each state overrides, and the GotoState calls that enter it.",
            json!({"class":{"type":"string"}}), &["class"]),
        tool("defaults", "Effective defaultproperties of a class after inheritance, each with the class that set it; config values from the ini too.",
            json!({"class":{"type":"string"},"key":{"type":"string","description":"only keys containing this"}}), &["class"]),
        tool("writers", "Every assignment to a variable (also += ++ and array changes), with the function, its specifiers (server, client, simulated) and whether the variable replicates. Answers \"can a client change X\".",
            json!({"symbol":sym}), &["symbol"]),
        // ------------------------------------------------------------ check code
        tool("diagnostics", "Lint and syntax findings for files or a package, as the language server shows them: code, severity, line, message. Run after an edit, before committing.",
            json!({"files":{"type":"array","items":{"type":"string"},"description":"paths relative to the source root, absolute, or bare file names"},"package":{"type":"string"},"rules":{"type":"array","items":{"type":"string"},"description":"only these rule codes"},"min_severity":{"type":"string","enum":["error","warning","info","hint"]},"notes":{"type":"boolean","description":"include the why/help lines"}}), &[]),
        tool("explain_rule", "Why a lint rule matters, how to fix it, with a bad and a good example. Without a code: the list of rules.",
            json!({"code":{"type":"string"}}), &[]),
        tool("check_snippet", "Parse and lint a .uc text as if it were saved at path, without writing it to disk. For generated or edited code before it lands.",
            json!({"path":{"type":"string","description":"where the file would live, e.g. MyGame/Classes/MyBotBrain.uc"},"text":{"type":"string"}}), &["path","text"]),
        tool("lint_report", "Counts per rule and the files with the most findings, for a package or the whole tree (whole tree takes about 10 s).",
            json!({"package":{"type":"string"},"rules":{"type":"array","items":{"type":"string"}}}), &[]),
        // ------------------------------------------------------------ analyses
        tool("attack_surface", "Every server RPC a client can call, with what each parameter reaches (taint findings) and whether it is checked or admin-gated. The anti-cheat worklist.",
            json!({"package":{"type":"string"}}), &[]),
        tool("tick_cost", "What a class runs every frame (Tick, PlayerTick, PostRender, per-frame state code) and the world iterations those reach through their calls.",
            json!({"class":{"type":"string"}}), &["class"]),
        tool("clones", "Copies of a function elsewhere in the tree: identical bodies and drifted copies (same function, mostly the same code), with similarity.",
            json!({"symbol":sym}), &["symbol"]),
        // ------------------------------------------------------------ crashes
        tool("crash_report", "Triage a player's crash: minidump and/or Launch log in, verdict, exception, script warnings and native stack out, with script frames mapped to source lines.",
            json!({"paths":{"type":"array","items":{"type":"string"},"description":"a .dmp, a .log, or both"}}), &["paths"]),
        tool("log_script_warnings", "ScriptWarnings and Accessed None lines of a Launch log, grouped by function with counts, mapped to source lines.",
            json!({"path":{"type":"string"}}), &["path"]),
    ]
}

pub fn call(cx: &mut Ctx, name: &str, a: &Value) -> Result<String, String> {
    match name {
        "find_symbol" => find_symbol(cx, a),
        "definition" => definition(cx, a),
        "references" => references(cx, a),
        "callers" => callers(cx, a),
        "callees" => callees(cx, a),
        "overrides" => overrides(cx, a),
        "hierarchy" => hierarchy(cx, a),
        "search_code" => search_code(cx, a),
        "class_outline" => class_outline(cx, a),
        "member" => member(cx, a),
        "replication" => replication(cx, a),
        "states" => states(cx, a),
        "defaults" => defaults(cx, a),
        "writers" => writers(cx, a),
        "diagnostics" => diagnostics(cx, a),
        "explain_rule" => explain_rule(a),
        "check_snippet" => check_snippet(cx, a),
        "lint_report" => lint_report(cx, a),
        "attack_surface" => attack_surface(cx, a),
        "tick_cost" => tick_cost(cx, a),
        "clones" => clones(cx, a),
        "crash_report" => crash_report(cx, a),
        "log_script_warnings" => log_warnings(cx, a),
        _ => Err(format!("unknown tool {}", name)),
    }
}

// ---------------------------------------------------------------------------- matching

fn matcher(p: &str) -> impl Fn(&str) -> (bool, bool) {
    let p = p.to_ascii_lowercase();
    let parts: Vec<String> = p.split('*').map(String::from).collect();
    let glob = parts.len() > 1;
    move |x: &str| {
        let x = x.to_ascii_lowercase();
        if x == p {
            return (true, true);
        }
        if !glob {
            return (x.contains(&p), false);
        }
        let mut pos = 0;
        for (i, part) in parts.iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            match x[pos..].find(part.as_str()) {
                Some(k) => {
                    if i == 0 && k != 0 {
                        return (false, false);
                    }
                    pos += k + part.len();
                }
                None => return (false, false),
            }
        }
        let last_ok = parts.last().map(|l| l.is_empty() || x.ends_with(l.as_str())).unwrap_or(true);
        (last_ok, false)
    }
}

fn find_symbol(cx: &Ctx, a: &Value) -> Result<String, String> {
    let m = matcher(req(a, "pattern")?);
    let kind = s(a, "kind");
    let pkg = s(a, "package");
    let want = |k: &str| kind.map(|x| x == k).unwrap_or(true);
    let mut hits: Vec<(bool, String)> = vec![];
    let mut names: Vec<(&String, &FileId)> = cx.ws.class_names().collect();
    names.sort();
    for (_, f) in names {
        let f = *f;
        if pkg.is_some_and(|p| !cx.ws.file(f).package.eq_ignore_ascii_case(p)) {
            continue;
        }
        let Some(c) = cx.ws.class_of(f) else { continue };
        let add = |hits: &mut Vec<(bool, String)>, name: &str, what: &str, off: u32| {
            let (ok, exact) = m(name);
            if ok {
                hits.push((exact, format!("{:<9} {}  {}", what, name, cx.loc(f, off))));
            }
        };
        if want("class") {
            add(&mut hits, &c.name, if c.interface { "interface" } else { "class" }, c.name_span.start);
        }
        if want("var") {
            for v in &c.vars {
                add(&mut hits, &format!("{}.{}", c.name, v.name), "var", v.name_span.start);
            }
        }
        if want("function") {
            for (i, fs) in c.funcs.iter().enumerate() {
                let (ok, exact) = m(&fs.name);
                if ok {
                    hits.push((exact, format!("{:<9} {}  {}", "function", cx.func_name(f, i), cx.loc(f, fs.name_span.start))));
                }
            }
        }
        if want("state") {
            for st in &c.states {
                add(&mut hits, &format!("{}.{}", c.name, st.name), "state", st.name_span.start);
            }
        }
        if want("struct") {
            for st in &c.structs {
                add(&mut hits, &format!("{}.{}", c.name, st.name), "struct", st.name_span.start);
            }
        }
        if want("enum") {
            for e in &c.enums {
                add(&mut hits, &format!("{}.{}", c.name, e.name), "enum", e.name_span.start);
            }
        }
        if want("const") {
            for k in &c.consts {
                add(&mut hits, &format!("{}.{}", c.name, k.name), "const", k.name_span.start);
            }
        }
    }
    if want("macro") {
        for d in cx.ws.all_macros() {
            if pkg.is_some_and(|p| !cx.ws.file(d.file).package.eq_ignore_ascii_case(p)) {
                continue;
            }
            let (ok, exact) = m(&d.name);
            if ok {
                hits.push((exact, format!("{:<9} `{}{}  {}", "macro", d.name, d.params.clone().unwrap_or_default(), cx.loc(d.file, d.name_span.start))));
            }
        }
    }
    // member names match on their own name too (MyPawn.Health for "health")
    hits.sort_by(|x, y| y.0.cmp(&x.0));
    if hits.is_empty() {
        return Ok("no matches".into());
    }
    let mut out = format!("{} matches\n", hits.len());
    for (_, l) in hits {
        out.push_str(&l);
        out.push('\n');
    }
    Ok(out)
}

fn doc_of(cx: &Ctx, f: FileId, d: Option<Span>) -> String {
    d.map(|d| cx.src(f, d).lines().map(|l| l.trim()).collect::<Vec<_>>().join("\n")).unwrap_or_default()
}

fn definition(cx: &Ctx, a: &Value) -> Result<String, String> {
    let spec = req(a, "symbol")?;
    let (sym, f, sp) = match cx.resolve(spec.trim_start_matches('`')) {
        Ok(r) if !spec.starts_with('`') => r,
        Ok(_) | Err(_) => {
            // `Name: a preprocessor macro
            let name = spec.trim().trim_start_matches('`').trim_matches(|c| c == '{' || c == '}');
            let defs: Vec<_> = cx.ws.all_macros().into_iter().filter(|d| d.name.eq_ignore_ascii_case(name)).collect();
            if defs.is_empty() {
                return match cx.resolve(spec.trim_start_matches('`')) {
                    Ok(_) => Err(format!("no macro `{}", name)),
                    Err(e) => Err(e),
                };
            }
            let mut out = String::new();
            for d in defs {
                let _ = writeln!(out, "{}  (macro `{})", cx.loc(d.file, d.name_span.start), d.name);
                let _ = writeln!(out, "{}", cx.src(d.file, d.span).trim_end());
            }
            return Ok(out);
        }
    };
    let c = cx.ws.class_of(f).unwrap();
    let mut out = format!("{}  ({} in {})\n", cx.loc(f, sp.start), cx.ws.sym_name(&sym), c.name);
    let (doc, decl, body) = match &sym {
        Sym::Class(_) => {
            let head = cx.src(f, c.span);
            let end = head.find(';').map(|x| x + 1).unwrap_or(head.len().min(300));
            (c.doc, head[..end].split_whitespace().collect::<Vec<_>>().join(" "), None)
        }
        Sym::Func(_, i) => {
            let fs = &c.funcs[*i as usize];
            (fs.doc, cx.flat(f, fs.header), Some(fs.span))
        }
        Sym::Var(_, i) => {
            let v = &c.vars[*i as usize];
            (v.doc, cx.flat(f, v.span), None)
        }
        Sym::State(_, i) => {
            let st = &c.states[*i as usize];
            let head = cx.src(f, st.span);
            let end = head.find('{').unwrap_or(head.len().min(200));
            (st.doc, head[..end].split_whitespace().collect::<Vec<_>>().join(" "), Some(st.span))
        }
        Sym::Const(_, i) => {
            let k = &c.consts[*i as usize];
            (k.doc, cx.flat(f, k.span), None)
        }
        Sym::Struct(sf, i) => {
            let st = cx.ws.struct_sym(*sf, *i);
            let fields: Vec<String> = st.fields.iter().map(|v| format!("  {}", cx.flat(*sf, v.span))).collect();
            (None, format!("struct {}{}\n{}", st.name, st.parent.as_ref().map(|p| format!(" extends {}", p)).unwrap_or_default(), fields.join("\n")), None)
        }
        Sym::Enum(ef, i) => {
            let e = cx.ws.enum_sym(*ef, *i);
            (e.doc, format!("enum {} {{ {} }}", e.name, e.values.iter().map(|v| v.0.clone()).collect::<Vec<_>>().join(", ")), None)
        }
        _ => (None, cx.line_text(f, sp.start), None),
    };
    let d = doc_of(cx, f, doc);
    if !d.is_empty() {
        out.push_str(&d);
        out.push('\n');
    }
    out.push_str(&decl);
    out.push('\n');
    if b(a, "body") {
        if let Some(bs) = body {
            let start = cx.line(f, bs.start);
            out.push('\n');
            for (k, l) in cx.src(f, bs).lines().enumerate() {
                let _ = writeln!(out, "{:>5}  {}", start + k, l);
            }
        }
    }
    Ok(out)
}

/// `true` when the text right after `sp` opens a call
fn is_call(cx: &Ctx, f: FileId, sp: Span) -> bool {
    let t = &cx.ws.file(f).text;
    t.get(sp.end as usize..).map(|r| r.trim_start().starts_with('(')).unwrap_or(false)
}

fn references(cx: &Ctx, a: &Value) -> Result<String, String> {
    let spec = req(a, "symbol")?;
    let sym = match cx.resolve(spec.trim_start_matches('`')) {
        Ok((sym, _, _)) if !spec.starts_with('`') => sym,
        r => {
            let name = spec.trim().trim_start_matches('`').trim_matches(|c| c == '{' || c == '}');
            let defs: Vec<_> = cx.ws.all_macros().into_iter().filter(|d| d.name.eq_ignore_ascii_case(name)).collect();
            if defs.is_empty() {
                return match r {
                    Ok(_) => Err(format!("no macro `{}", name)),
                    Err(e) => Err(e),
                };
            }
            return Ok(macro_references(cx, &defs, b(a, "summary")));
        }
    };
    let refs = cx.ws.references(&sym);
    let refs: Vec<_> = refs.into_iter().filter(|r| !r.2).collect();
    if refs.is_empty() {
        return Ok(format!("no uses of {} (declaration only)", cx.ws.sym_name(&sym)));
    }
    let mut by: BTreeMap<String, Vec<(FileId, Span)>> = BTreeMap::new();
    for (f, sp, _) in refs.iter() {
        by.entry(cx.rel(*f)).or_default().push((*f, *sp));
    }
    let mut out = format!("{} uses in {} files\n", refs.len(), by.len());
    if b(a, "summary") {
        for (p, v) in &by {
            let _ = writeln!(out, "{:>4}  {}", v.len(), p);
        }
        return Ok(out);
    }
    for (p, v) in &by {
        let _ = writeln!(out, "{}", p);
        let mut lines_seen = HashSet::new();
        for (f, sp) in v {
            if !lines_seen.insert(cx.line(*f, sp.start)) {
                continue;
            }
            let fun = cx.enclosing_func(*f, sp.start).map(|i| format!("  [{}]", cx.func_name(*f, i))).unwrap_or_default();
            let _ = writeln!(out, "  {:>5}: {}{}", cx.line(*f, sp.start), cx.line_text(*f, sp.start), fun);
        }
    }
    Ok(out)
}

/// uses of `define macros, per definition
fn macro_references(cx: &Ctx, defs: &[uc_sema::macros::MacroDef], summary: bool) -> String {
    let mut out = String::new();
    for d in defs {
        let uses = cx.ws.macro_uses(d);
        let mut by: BTreeMap<String, Vec<(FileId, Span)>> = BTreeMap::new();
        for (f, sp) in &uses {
            by.entry(cx.rel(*f)).or_default().push((*f, *sp));
        }
        let _ = writeln!(out, "`{} ({}): {} uses in {} files", d.name, cx.loc(d.file, d.name_span.start), uses.len(), by.len());
        for (p, v) in &by {
            if summary {
                let _ = writeln!(out, "{:>4}  {}", v.len(), p);
                continue;
            }
            let _ = writeln!(out, "{}", p);
            let mut lines_seen = HashSet::new();
            for (f, sp) in v {
                if !lines_seen.insert(cx.line(*f, sp.start)) {
                    continue;
                }
                let fun = cx.enclosing_func(*f, sp.start).map(|i| format!("  [{}]", cx.func_name(*f, i))).unwrap_or_default();
                let _ = writeln!(out, "  {:>5}: {}{}", cx.line(*f, sp.start), cx.line_text(*f, sp.start), fun);
            }
        }
    }
    out
}

/// direct callers of one function: (file, call offset, calling function, through a base declaration)
fn caller_sites(cx: &Ctx, f: FileId, i: usize) -> Vec<(FileId, u32, Option<usize>, bool)> {
    let mut out = vec![];
    let mut targets = vec![((f, i), false)];
    // calls of the declarations this one overrides can dispatch here
    let mut cur = (f, i);
    while let Some(up) = cx.ws.overridden(cur.0, cur.1) {
        targets.push((up, true));
        cur = up;
        if targets.len() > 12 {
            break;
        }
    }
    let class = cx.ws.class_of(f).map(|c| c.lname.clone()).unwrap_or_default();
    let mut seen = HashSet::new();
    for ((tf, ti), virt) in targets {
        for (rf, sp, decl) in cx.ws.references(&Sym::Func(tf, ti as u32)) {
            if decl || !seen.insert((rf, sp.start)) {
                continue;
            }
            if !is_call(cx, rf, sp) && !virt {
                // name literals (SetTimer('X')) count as calls
                if !cx.src(rf, sp).starts_with('\'') && !cx.line_text(rf, sp.start).to_ascii_lowercase().contains("timer") {
                    continue;
                }
            }
            if virt {
                // only callers whose object can be this class: same family
                let rc = cx.ws.class_of(rf).map(|c| c.lname.clone()).unwrap_or_default();
                let fam = cx.ws.is_subclass(&rc, &class) || cx.ws.is_subclass(&class, &rc);
                let member_call = cx.ws.file(rf).text[..sp.start as usize].trim_end().ends_with('.');
                if !fam && !member_call {
                    continue;
                }
                if !is_call(cx, rf, sp) {
                    continue;
                }
            }
            out.push((rf, sp.start, cx.enclosing_func(rf, sp.start), virt));
        }
    }
    out
}

fn callers(cx: &Ctx, a: &Value) -> Result<String, String> {
    let (f, i) = cx.resolve_func(req(a, "symbol")?)?;
    let depth = n(a, "depth", 1).clamp(1, 3) as usize;
    let mut out = format!("callers of {}\n", cx.func_name(f, i));
    let mut seen = HashSet::new();
    fn walk(cx: &Ctx, f: FileId, i: usize, d: usize, max: usize, out: &mut String, seen: &mut HashSet<(FileId, usize)>) {
        let mut sites = caller_sites(cx, f, i);
        sites.sort_by_key(|x| (cx.rel(x.0), x.1));
        for (rf, off, enc, virt) in sites {
            let who = enc.map(|k| cx.func_name(rf, k)).unwrap_or_else(|| "(defaults or state code)".into());
            let _ = writeln!(out, "{}{}  {}{}", "  ".repeat(d), who, cx.loc(rf, off), if virt { "  [via base declaration]" } else { "" });
            if d < max {
                if let Some(k) = enc {
                    if seen.insert((rf, k)) {
                        walk(cx, rf, k, d + 1, max, out, seen);
                    }
                }
            }
        }
    }
    seen.insert((f, i));
    walk(cx, f, i, 1, depth, &mut out, &mut seen);
    if out.lines().count() == 1 {
        out.push_str("  no callers found in script (engine events, timers by computed name and Kismet are not visible)\n");
    }
    Ok(out)
}

fn callee_list(cx: &Ctx, f: FileId, i: usize) -> Vec<(FileId, usize, u32)> {
    let fs = &cx.ws.class_of(f).unwrap().funcs[i];
    let mut out = vec![];
    let mut seen = HashSet::new();
    cx.ws.occurrences(f, Some(fs.span), &mut |o| {
        if o.role != Role::Ref || o.span.start < fs.name_span.end {
            return;
        }
        if let Some(Sym::Func(tf, ti)) = o.sym {
            if is_call(cx, f, o.span) && seen.insert((tf, ti)) {
                out.push((tf, ti as usize, o.span.start));
            }
        }
    });
    out
}

fn callees(cx: &Ctx, a: &Value) -> Result<String, String> {
    let (f, i) = cx.resolve_func(req(a, "symbol")?)?;
    let depth = n(a, "depth", 1).clamp(1, 3) as usize;
    let mut out = format!("calls made by {}\n", cx.func_name(f, i));
    fn walk(cx: &Ctx, f: FileId, i: usize, d: usize, max: usize, out: &mut String, seen: &mut HashSet<(FileId, usize)>) {
        for (tf, ti, off) in callee_list(cx, f, i) {
            let engine = cx.ws.is_engine_file(tf);
            let _ = writeln!(out, "{}{}  line {} → {}{}", "  ".repeat(d), cx.func_name(tf, ti), cx.line(f, off), cx.loc(tf, cx.ws.class_of(tf).unwrap().funcs[ti].name_span.start), if engine { "  [engine]" } else { "" });
            if d < max && !engine && seen.insert((tf, ti)) {
                walk(cx, tf, ti, d + 1, max, out, seen);
            }
        }
    }
    let mut seen = HashSet::new();
    seen.insert((f, i));
    walk(cx, f, i, 1, depth, &mut out, &mut seen);
    Ok(out)
}

fn calls_super(cx: &Ctx, f: FileId, i: usize) -> bool {
    let fs = &cx.ws.class_of(f).unwrap().funcs[i];
    let t = cx.src(f, fs.span).to_ascii_lowercase();
    let needle = format!(".{}(", fs.lname);
    t.match_indices("super").any(|(k, _)| t[k..].split_whitespace().collect::<String>().split('(').next().is_some() && t[k..(k + 80).min(t.len())].replace(' ', "").contains(&needle))
}

fn overrides(cx: &Ctx, a: &Value) -> Result<String, String> {
    let (f, i) = cx.resolve_func(req(a, "symbol")?)?;
    let mut up = vec![];
    let mut cur = (f, i);
    while let Some(x) = cx.ws.overridden(cur.0, cur.1) {
        up.push(x);
        cur = x;
        if up.len() > 30 {
            break;
        }
    }
    let mut out = String::new();
    let line = |x: (FileId, usize)| {
        let fs = &cx.ws.class_of(x.0).unwrap().funcs[x.1];
        format!("{}  {}{}{}", cx.func_name(x.0, x.1), cx.loc(x.0, fs.name_span.start), if calls_super(cx, x.0, x.1) { "  calls super" } else { "" }, if fs.empty_body { "  (empty)" } else { "" })
    };
    out.push_str("overrides (nearest first):\n");
    if up.is_empty() {
        out.push_str("  nothing: this is the first declaration\n");
    }
    for x in &up {
        let _ = writeln!(out, "  {}", line(*x));
    }
    let _ = writeln!(out, "this:\n  {}", line((f, i)));
    let down = cx.ws.overriders(f, i);
    let _ = writeln!(out, "overridden by ({}):", down.len());
    let mut dl: Vec<String> = down.iter().map(|x| line(*x)).collect();
    dl.sort();
    for l in dl {
        let _ = writeln!(out, "  {}", l);
    }
    Ok(out)
}

fn class_flags(cx: &Ctx, f: FileId) -> String {
    let c = cx.ws.class_of(f).unwrap();
    let m: Vec<&str> = c.modifiers.iter().map(|s| s.as_str()).filter(|m| matches!(*m, "abstract" | "placeable" | "native" | "config" | "transient")).collect();
    format!("[{}{}{}]", cx.ws.file(f).package, if m.is_empty() { "" } else { ", " }, m.join(", "))
}

fn hierarchy(cx: &Ctx, a: &Value) -> Result<String, String> {
    let cf = cx.class_file(req(a, "class")?)?;
    let depth = n(a, "depth", 3) as usize;
    let c = cx.ws.class_of(cf).unwrap();
    let mut out = String::from("parents:\n");
    let chain = cx.ws.chain(&c.lname);
    for (k, f) in chain.iter().enumerate().rev() {
        let cc = cx.ws.class_of(*f).unwrap();
        let _ = writeln!(out, "  {}{} {}  {}", "  ".repeat(chain.len() - 1 - k), cc.name, class_flags(cx, *f), cx.rel(*f));
    }
    out.push_str("subclasses:\n");
    fn kids(cx: &Ctx, l: &str, d: usize, max: usize, out: &mut String) {
        let mut ch: Vec<FileId> = cx.ws.children(l).to_vec();
        ch.sort_by_key(|f| cx.ws.class_of(*f).map(|c| c.lname.clone()));
        for f in ch {
            let Some(cc) = cx.ws.class_of(f) else { continue };
            let more = if d == max { format!("  (+{} below)", cx.ws.descendants(&cc.lname).len()) } else { String::new() };
            let _ = writeln!(out, "  {}{} {}{}", "  ".repeat(d - 1), cc.name, class_flags(cx, f), if cx.ws.descendants(&cc.lname).is_empty() { String::new() } else { more });
            if d < max {
                kids(cx, &cc.lname, d + 1, max, out);
            }
        }
    }
    kids(cx, &c.lname, 1, depth.max(1), &mut out);
    Ok(out)
}

fn search_code(cx: &Ctx, a: &Value) -> Result<String, String> {
    let m = matcher(&format!("*{}*", req(a, "pattern")?.trim_matches('*')));
    let pkg = s(a, "package");
    let max = n(a, "max", 200) as usize;
    let mut out = String::new();
    let mut hits = 0;
    // every source file, .uci includes too (macro definitions live there)
    let files: Vec<FileId> = (0..cx.ws.files.len() as u32)
        .map(FileId)
        .filter(|f| !cx.ws.is_excluded(*f))
        .filter(|f| pkg.map(|p| cx.ws.file(*f).package.eq_ignore_ascii_case(p)).unwrap_or(true))
        .collect();
    let mut files = files;
    files.sort_by_cached_key(|f| cx.rel(*f).to_ascii_lowercase());
    for f in files {
        let t = cx.ws.file(f).text.clone();
        let mut off = 0u32;
        for l in t.split('\n') {
            if m(l).0 {
                hits += 1;
                if hits <= max {
                    let fun = cx.enclosing_func(f, off).map(|i| format!("  [{}]", cx.func_name(f, i))).unwrap_or_default();
                    let _ = writeln!(out, "{}  {}{}", cx.loc(f, off), cx.line_text(f, off), fun);
                }
            }
            off += l.len() as u32 + 1;
        }
    }
    if hits > max {
        let _ = writeln!(out, "… {} hits in all; narrow the pattern or set package", hits);
    }
    if hits == 0 {
        return Ok("no hits".into());
    }
    Ok(out)
}

fn class_outline(cx: &Ctx, a: &Value) -> Result<String, String> {
    let cf = cx.class_file(req(a, "class")?)?;
    let c = cx.ws.class_of(cf).unwrap();
    let files: Vec<FileId> = if b(a, "inherited") {
        cx.ws.chain(&c.lname).into_iter().filter(|f| b(a, "stock") || *f == cf || !cx.ws.is_engine_file(*f)).collect()
    } else {
        vec![cf]
    };
    let mut out = String::new();
    for f in files {
        let cc = cx.ws.class_of(f).unwrap();
        let head = cx.src(f, cc.span);
        let end = head.find(';').map(|x| x + 1).unwrap_or(head.len().min(300));
        let _ = writeln!(out, "{}  ({} lines)\n{}", cx.rel(f), cx.ws.file(f).text.lines().count(), head[..end].split_whitespace().collect::<Vec<_>>().join(" "));
        for k in &cc.consts {
            let _ = writeln!(out, "  const {} = {}  :{}", k.name, k.value, cx.line(f, k.name_span.start));
        }
        for e in &cc.enums {
            let _ = writeln!(out, "  enum {} ({} values)  :{}", e.name, e.values.len(), cx.line(f, e.name_span.start));
        }
        for st in &cc.structs {
            let _ = writeln!(out, "  struct {} ({} fields)  :{}", st.name, st.fields.len(), cx.line(f, st.name_span.start));
        }
        let mut shown = HashSet::new();
        for v in &cc.vars {
            if shown.insert(v.span.start) {
                let _ = writeln!(out, "  {}  :{}", cx.flat(f, v.span), cx.line(f, v.name_span.start));
            }
        }
        for fs in cc.funcs.iter().filter(|x| x.state.is_none()) {
            let _ = writeln!(out, "  {}  :{}", cx.flat(f, fs.header), cx.line(f, fs.name_span.start));
        }
        for st in &cc.states {
            let fns: Vec<&str> = cc.funcs.iter().filter(|x| x.state.as_deref() == Some(st.lname.as_str())).map(|x| x.name.as_str()).collect();
            let _ = writeln!(out, "  state {}{}  :{}  overrides: {}", st.name, st.parent.as_ref().map(|p| format!(" extends {}", p)).unwrap_or_default(), cx.line(f, st.name_span.start), if fns.is_empty() { "-".into() } else { fns.join(", ") });
        }
        out.push('\n');
    }
    Ok(out)
}

fn member(cx: &Ctx, a: &Value) -> Result<String, String> {
    let spec = req(a, "symbol")?;
    let (sym, f, sp) = cx.resolve(spec)?;
    let mut out = definition(cx, &json!({"symbol": spec}))?;
    let class = spec.split(['.', ':']).next().unwrap_or("").to_ascii_lowercase();
    let decl = cx.ws.class_of(f).unwrap();
    if decl.lname != class {
        let _ = writeln!(out, "declared in {} (inherited by {})", decl.name, cx.class_display(&class));
    }
    match sym {
        Sym::Var(_, i) => {
            let v = &decl.vars[i as usize];
            match cx.ws.effective_defaults(&class, &v.lname) {
                Some((df, lines)) => {
                    for (s2, l) in lines {
                        let _ = writeln!(out, "default: {}  ({}, {})", l, cx.ws.class_of(df).map(|c| c.name.clone()).unwrap_or_default(), cx.loc(df, s2.start));
                    }
                }
                None => out.push_str("default: not set in any defaultproperties (zero/None/empty)\n"),
            }
            if let Some((sec, es)) = cx.ws.config_values(&class, &v.lname) {
                for e in es {
                    let _ = writeln!(out, "ini [{}]: {}", sec, e.value);
                }
            }
            if let Some((sec, es)) = cx.ws.localized_values(&class, &v.lname) {
                for e in es {
                    let _ = writeln!(out, "int [{}]: {}", sec, e.value);
                }
            }
            let repl = cx.ws.chain(&class).iter().any(|cf| cx.ws.class_of(*cf).is_some_and(|c| c.replicated.contains(&v.lname)));
            let _ = writeln!(out, "replicated: {}   read in {} files, written in {} files", if repl { "yes" } else { "no" }, cx.ws.read_file_count(&v.lname), cx.ws.write_file_count(&v.lname));
        }
        Sym::Func(_, _) => {
            out.push('\n');
            out.push_str(&overrides(cx, &json!({"symbol": spec}))?);
        }
        _ => {}
    }
    let _ = sp;
    Ok(out)
}

fn replication(cx: &Ctx, a: &Value) -> Result<String, String> {
    let cf = cx.class_file(req(a, "class")?)?;
    let c = cx.ws.class_of(cf).unwrap();
    let files: Vec<FileId> = if b(a, "own") { vec![cf] } else { cx.ws.chain(&c.lname) };
    let mut out = String::new();
    let mut handled = String::new();
    for f in &files {
        let cc = cx.ws.class_of(*f).unwrap();
        if cc.funcs.iter().any(|x| x.lname == "replicatedevent") {
            handled.push_str(&cx.ws.file(*f).text.to_ascii_lowercase());
        }
    }
    for f in files {
        let cc = cx.ws.class_of(f).unwrap();
        let file = cx.ws.parsed(f);
        let mut sect = String::new();
        for it in &file.items {
            if let Item::Replication(r) = it {
                for e in &r.entries {
                    let names: Vec<String> = e
                        .names
                        .iter()
                        .map(|nm| {
                            let notify = cc.var(&nm.lower()).is_some_and(|k| cc.vars[k].specs.iter().any(|s| s == "repnotify"));
                            if notify {
                                let h = handled.contains(&format!("'{}'", nm.lower()));
                                format!("{} (RepNotify{})", nm.name, if h { "" } else { ", not handled in ReplicatedEvent" })
                            } else {
                                nm.name.clone()
                            }
                        })
                        .collect();
                    let _ = writeln!(sect, "  if ({})  {}  :{}", cx.flat(f, e.cond.span()), names.join(", "), cx.line(f, e.cond.span().start));
                }
            }
        }
        for fs in &cc.funcs {
            if fs.has("server") || fs.has("client") {
                let _ = writeln!(sect, "  {}  :{}", cx.flat(f, fs.header), cx.line(f, fs.name_span.start));
            }
        }
        if !sect.is_empty() {
            let _ = writeln!(out, "{} ({})\n{}", cc.name, cx.rel(f), sect);
        }
    }
    if out.is_empty() {
        out = "nothing replicated in this class chain".into();
    }
    Ok(out)
}

fn states(cx: &Ctx, a: &Value) -> Result<String, String> {
    let cf = cx.class_file(req(a, "class")?)?;
    let c = cx.ws.class_of(cf).unwrap();
    let mut fam = cx.ws.chain(&c.lname);
    fam.extend(cx.ws.descendants(&c.lname));
    let mut out = String::new();
    for f in cx.ws.chain(&c.lname) {
        let cc = cx.ws.class_of(f).unwrap();
        if cc.states.is_empty() || (f != cf && cx.ws.is_engine_file(f)) {
            continue;
        }
        let _ = writeln!(out, "{} ({})", cc.name, cx.rel(f));
        for st in &cc.states {
            let fns: Vec<&str> = cc.funcs.iter().filter(|x| x.state.as_deref() == Some(st.lname.as_str())).map(|x| x.name.as_str()).collect();
            let _ = writeln!(out, "  state {}{}{}  :{}", st.name, st.parent.as_ref().map(|p| format!(" extends {}", p)).unwrap_or_default(), if st.specs.is_empty() { String::new() } else { format!(" [{}]", st.specs.join(" ")) }, cx.line(f, st.name_span.start));
            if !fns.is_empty() {
                let _ = writeln!(out, "    functions: {}", fns.join(", "));
            }
            if !st.ignores.is_empty() {
                let _ = writeln!(out, "    ignores: {}", st.ignores.join(", "));
            }
            if !st.labels.is_empty() {
                let _ = writeln!(out, "    labels: {}", st.labels.join(", "));
            }
            let needle = format!("'{}'", st.lname);
            let mut entries = vec![];
            for g in &fam {
                let t = cx.ws.file(*g).text.to_ascii_lowercase();
                for (k, _) in t.match_indices(&needle) {
                    let before = t[..k].trim_end();
                    if before.ends_with("gotostate(") || before.ends_with("pushstate(") {
                        let fun = cx.enclosing_func(*g, k as u32).map(|i| cx.func_name(*g, i)).unwrap_or_default();
                        entries.push(format!("{} {}", fun, cx.loc(*g, k as u32)));
                    }
                }
            }
            if !entries.is_empty() {
                entries.truncate(12);
                let _ = writeln!(out, "    entered from: {}", entries.join("; "));
            }
        }
    }
    if out.is_empty() {
        out = "no states in this class chain".into();
    }
    Ok(out)
}

fn defaults(cx: &Ctx, a: &Value) -> Result<String, String> {
    let cf = cx.class_file(req(a, "class")?)?;
    let c = cx.ws.class_of(cf).unwrap();
    let filt = s(a, "key").map(|k| k.to_ascii_lowercase());
    // root first, so subclasses overwrite
    let mut eff: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    for f in cx.ws.chain(&c.lname).into_iter().rev() {
        let cc = cx.ws.class_of(f).unwrap();
        if !cc.has_defaults {
            continue;
        }
        let file = cx.ws.parsed(f);
        for it in &file.items {
            if let Item::Defaults(d) = it {
                // array entries (Key(0)=, Key.Add()) accumulate per key; a subclass's line replaces the parent's
                let mut mine: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for e in &d.entries {
                    match e {
                        DefaultEntry::Prop { key, span, .. } => mine.entry(key.lower()).or_default().push(cx.flat(f, *span)),
                        DefaultEntry::SubObject { name, class, span, .. } => {
                            let k = format!("(object {})", name.as_ref().map(|x| x.name.clone()).unwrap_or_default());
                            mine.entry(k.to_ascii_lowercase()).or_default().push(format!("Begin Object{}{} … End Object  :{}", class.as_ref().map(|x| format!(" Class={}", x.name)).unwrap_or_default(), name.as_ref().map(|x| format!(" Name={}", x.name)).unwrap_or_default(), cx.line(f, span.start)));
                        }
                    }
                }
                for (k, v) in mine {
                    eff.insert(k, (v.join("  |  "), cc.name.clone(), cx.rel(f)));
                }
            }
        }
    }
    let mut out = format!("effective defaults of {} ({} keys)\n", c.name, eff.len());
    for (k, (v, by, _)) in &eff {
        if filt.as_ref().is_some_and(|x| !k.contains(x.as_str())) {
            continue;
        }
        let _ = writeln!(out, "  {}    [{}]", v, by);
    }
    // config vars: the ini wins at runtime
    for f in cx.ws.chain(&c.lname) {
        for v in &cx.ws.class_of(f).unwrap().vars {
            if filt.as_ref().is_some_and(|x| !v.lname.contains(x.as_str())) {
                continue;
            }
            if let Some((sec, es)) = cx.ws.config_values(&c.lname, &v.lname) {
                for e in es {
                    let _ = writeln!(out, "  ini [{}] {}={}", sec, v.name, e.value);
                }
            }
        }
    }
    Ok(out)
}

fn is_write(cx: &Ctx, f: FileId, sp: Span) -> Option<&'static str> {
    let t = &cx.ws.file(f).text;
    let mut rest = t.get(sp.end as usize..)?.trim_start();
    // skip an index or a field path: X[i] = / X.Y =
    if rest.starts_with('[') {
        let close = rest.find(']')?;
        rest = rest[close + 1..].trim_start();
    }
    let before = t[..sp.start as usize].trim_end();
    if before.ends_with("++") || before.ends_with("--") {
        return Some("++/--");
    }
    if rest.starts_with("++") || rest.starts_with("--") {
        return Some("++/--");
    }
    for op in ["+=", "-=", "*=", "/=", "$=", "@=", "|=", "&="] {
        if rest.starts_with(op) {
            return Some("compound");
        }
    }
    if rest.starts_with('=') && !rest.starts_with("==") {
        return Some("=");
    }
    let r = rest.to_ascii_lowercase();
    for m in [".additem(", ".removeitem(", ".insertitem(", ".remove(", ".insert(", ".add(", ".length="] {
        if r.replace(' ', "").starts_with(m) {
            return Some("array");
        }
    }
    None
}

fn writers(cx: &Ctx, a: &Value) -> Result<String, String> {
    let spec = req(a, "symbol")?;
    let (sym, f, _) = cx.resolve(spec)?;
    let Sym::Var(_, vi) = sym else { return Err(format!("{} is not a variable", spec)) };
    let v = &cx.ws.class_of(f).unwrap().vars[vi as usize];
    let repl = cx.ws.chain(&cx.ws.class_of(f).unwrap().lname).iter().chain(cx.ws.descendants(&cx.ws.class_of(f).unwrap().lname).iter()).any(|cf| cx.ws.class_of(*cf).is_some_and(|c| c.replicated.contains(&v.lname)));
    let mut out = format!("writes of {} ({}; {})\n", cx.ws.sym_name(&sym), cx.flat(f, v.span).trim_end_matches(';'), if repl { "replicated" } else { "not replicated" });
    let mut k = 0;
    for (rf, sp, decl) in cx.ws.references(&sym) {
        if decl {
            continue;
        }
        let Some(kind) = is_write(cx, rf, sp) else { continue };
        k += 1;
        let (fun, specs) = match cx.enclosing_func(rf, sp.start) {
            Some(i) => {
                let fs = &cx.ws.class_of(rf).unwrap().funcs[i];
                let side: Vec<&str> = fs.specs.iter().map(|s| s.as_str()).filter(|s| matches!(*s, "server" | "client" | "simulated" | "reliable" | "unreliable" | "exec" | "static")).collect();
                (cx.func_name(rf, i), if side.is_empty() { String::new() } else { format!(" [{}]", side.join(" ")) })
            }
            None => ("(state code)".into(), String::new()),
        };
        let t = cx.ws.file(rf).text[..sp.start as usize].to_ascii_lowercase();
        let guard = ["role==role_authority", "role == role_authority", "netmode != nm_client", "netmode!=nm_client", "worldinfo.game != none"].iter().any(|g| t[t.len().saturating_sub(600)..].contains(g));
        let _ = writeln!(out, "  {}{}  {} ({}){}\n      {}", fun, specs, cx.loc(rf, sp.start), kind, if guard { "  authority test nearby" } else { "" }, cx.line_text(rf, sp.start));
    }
    if k == 0 {
        out.push_str("  no writes in script: only defaults, ini or native code set it\n");
    }
    Ok(out)
}

// ---------------------------------------------------------------------------- checks

fn sev_rank(s: Severity) -> u8 {
    match s {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
        Severity::Hint => 3,
    }
}
fn sev_name(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
        Severity::Hint => "hint",
    }
}

fn diags_for(cx: &Ctx, f: FileId, rules: &[String], min: u8) -> Vec<uc_sema::Diag> {
    let cfg = uc_sema::RuleConfig::default();
    let ds = cfg.apply(&cx.ws.file(f).text, cx.ws.diagnostics(f));
    ds.into_iter().filter(|d| sev_rank(d.severity) <= min && (rules.is_empty() || rules.iter().any(|r| r == d.code))).collect()
}

fn min_sev(a: &Value) -> u8 {
    match s(a, "min_severity") {
        Some("error") => 0,
        Some("warning") => 1,
        Some("info") => 2,
        _ => 3,
    }
}

fn diagnostics(cx: &Ctx, a: &Value) -> Result<String, String> {
    let files = strs(a, "files");
    let rules = strs(a, "rules");
    let min = min_sev(a);
    let ids: Vec<FileId> = if !files.is_empty() {
        files.iter().map(|p| cx.file_by_path(p).ok_or_else(|| format!("no indexed file {}", p))).collect::<Result<_, _>>()?
    } else if let Some(p) = s(a, "package") {
        cx.files_of_package(Some(p))
    } else {
        return Err("give files or package".into());
    };
    let mut out = String::new();
    let mut total = 0;
    for f in ids {
        let mut ds = diags_for(cx, f, &rules, min);
        ds.sort_by_key(|d| d.span.start);
        if ds.is_empty() {
            continue;
        }
        let _ = writeln!(out, "{}", cx.rel(f));
        for d in ds {
            total += 1;
            let _ = writeln!(out, "  {:>5} {} [{}] {}", cx.line(f, d.span.start), sev_name(d.severity), d.code, d.msg);
            for (rf, rs, label) in &d.related {
                let _ = writeln!(out, "        {}: {}", label, cx.loc(*rf, rs.start));
            }
            if b(a, "notes") {
                for nt in &d.notes {
                    let _ = writeln!(out, "        {}", nt);
                }
            }
        }
    }
    if total == 0 {
        return Ok("no findings".into());
    }
    Ok(format!("{} findings\n{}", total, out))
}

fn explain_rule(a: &Value) -> Result<String, String> {
    match s(a, "code") {
        Some(c) => {
            let d = uc_sema::explain::explain(c).ok_or_else(|| format!("no rule {}", c))?;
            let sev = uc_sema::lint::default_severity(c).map(sev_name).unwrap_or("warning");
            let short = uc_sema::RULES.iter().find(|r| r.0 == c).map(|r| r.2).unwrap_or("");
            Ok(format!("{} ({})\n{}\n\nwhy: {}\nfix: {}\n\nbad:\n{}\n\ngood:\n{}\n", c, sev, short, d.why, d.help, d.bad, d.good))
        }
        None => {
            let mut out = String::new();
            for (c, sv, desc) in uc_sema::RULES {
                let _ = writeln!(out, "{:<24} {:<7} {}", c, sev_name(*sv), desc);
            }
            Ok(out)
        }
    }
}

fn check_snippet(cx: &mut Ctx, a: &Value) -> Result<String, String> {
    let p = req(a, "path")?;
    let text = req(a, "text")?.to_string();
    let path = cx.file_by_path(p).map(|f| cx.ws.file(f).path.clone()).unwrap_or_else(|| cx.abs_path(p));
    let old = cx.ws.file_id(&path).map(|f| cx.ws.file(f).text.clone());
    let f = cx.ws.set_text(&path, std::sync::Arc::from(text));
    cx.ws.refresh();
    let mut ds = diags_for(cx, f, &[], 3);
    ds.sort_by_key(|d| d.span.start);
    let mut out = String::new();
    for d in &ds {
        let _ = writeln!(out, "  {:>5} {} [{}] {}", cx.line(f, d.span.start), sev_name(d.severity), d.code, d.msg);
    }
    // put the index back as it was on disk
    cx.ws.set_text(&path, old.unwrap_or_else(|| std::sync::Arc::from("")));
    cx.ws.refresh();
    if ds.is_empty() {
        return Ok("parses and lints clean".into());
    }
    Ok(format!("{} findings\n{}", ds.len(), out))
}

fn lint_report(cx: &Ctx, a: &Value) -> Result<String, String> {
    let rules = strs(a, "rules");
    let files = cx.files_of_package(s(a, "package"));
    let mut by_rule: HashMap<&'static str, usize> = HashMap::new();
    let mut by_file: Vec<(usize, String)> = vec![];
    for f in &files {
        let ds = diags_for(cx, *f, &rules, 3);
        if ds.is_empty() {
            continue;
        }
        for d in &ds {
            *by_rule.entry(d.code).or_default() += 1;
        }
        by_file.push((ds.len(), cx.rel(*f)));
    }
    let mut r: Vec<_> = by_rule.into_iter().collect();
    r.sort_by(|x, y| y.1.cmp(&x.1));
    by_file.sort_by(|x, y| y.0.cmp(&x.0));
    let mut out = format!("{} files, {} findings\n\nper rule:\n", files.len(), r.iter().map(|x| x.1).sum::<usize>());
    for (c, k) in &r {
        let _ = writeln!(out, "  {:>6}  {}", k, c);
    }
    out.push_str("\nfiles with the most findings:\n");
    for (k, p) in by_file.iter().take(25) {
        let _ = writeln!(out, "  {:>6}  {}", k, p);
    }
    Ok(out)
}

fn attack_surface(cx: &Ctx, a: &Value) -> Result<String, String> {
    let pkg = s(a, "package").map(|p| p.to_ascii_lowercase());
    let mut rpcs = cx.ws.attack_surface();
    if let Some(p) = &pkg {
        rpcs.retain(|r| cx.ws.file(r.file).package.eq_ignore_ascii_case(p));
    }
    rpcs.sort_by(|x, y| (y.findings.len(), &x.class, &x.name).cmp(&(x.findings.len(), &y.class, &y.name)));
    let mut out = format!("{} server RPCs\n", rpcs.len());
    for r in &rpcs {
        let params: Vec<String> = r.params.iter().map(|p| format!("{} {}{}", p.ty, p.name, if p.checked { "" } else { " (unchecked)" })).collect();
        let _ = writeln!(out, "{}.{}({})  {}{}{}", r.class, r.name, params.join(", "), cx.loc(r.file, r.name_span.start), if r.reliable { "" } else { "  unreliable" }, if r.gated { "  admin-gated" } else { "" });
        for (sp, code, msg) in &r.findings {
            let _ = writeln!(out, "    {} [{}] {}", cx.line(r.file, sp.start), code, msg);
        }
    }
    Ok(out)
}

const PER_FRAME: &[&str] = &["tick", "playertick", "postrender", "drawhud", "playermove", "processmove", "updaterotation", "getplayerviewpoint", "calcview", "calccamera"];

fn tick_cost(cx: &Ctx, a: &Value) -> Result<String, String> {
    let cf = cx.class_file(req(a, "class")?)?;
    let c = cx.ws.class_of(cf).unwrap();
    let mut out = String::new();
    let mut seen = HashSet::new();
    for f in cx.ws.chain(&c.lname) {
        let cc = cx.ws.class_of(f).unwrap();
        for (i, fs) in cc.funcs.iter().enumerate() {
            if !PER_FRAME.contains(&fs.lname.as_str()) || !seen.insert((fs.lname.clone(), fs.state.clone())) {
                continue;
            }
            let cost = cx.ws.cost(f, i);
            let calls = callee_list(cx, f, i).len();
            let iter = if cost.n == 0 { "no world iterations".to_string() } else { format!("{} world iteration{} deep via {}", cost.n, if cost.n > 1 { "s" } else { "" }, cost.chain.join(" → ")) };
            let _ = writeln!(out, "{}  {}\n    {} calls; {}", cx.func_name(f, i), cx.loc(f, fs.name_span.start), calls, iter);
        }
    }
    // looping timers
    let mut fam = cx.ws.chain(&c.lname);
    fam.retain(|f| !cx.ws.is_engine_file(*f));
    for f in fam {
        let t = cx.ws.file(f).text.to_ascii_lowercase();
        for (k, _) in t.match_indices("settimer(") {
            let call = &t[k..(k + 120).min(t.len())];
            if call.split(',').nth(1).is_some_and(|x| x.trim() == "true") {
                let _ = writeln!(out, "looping timer  {}  {}", cx.loc(f, k as u32), cx.line_text(f, k as u32));
            }
        }
    }
    if out.is_empty() {
        out = "nothing in this class chain runs every frame".into();
    }
    Ok(out)
}

fn pname(cx: &Ctx, f: FileId, p: &uc_sema::index::FuncPrint) -> String {
    cx.ws.class_of(f).and_then(|c| c.funcs.iter().position(|x| x.name_span == p.name_span)).map(|i| cx.func_name(f, i)).unwrap_or_else(|| p.lname.to_string())
}

fn clones(cx: &Ctx, a: &Value) -> Result<String, String> {
    let (f, i) = cx.resolve_func(req(a, "symbol")?)?;
    let fs = &cx.ws.class_of(f).unwrap().funcs[i];
    let Some(me) = cx.ws.file(f).prints.iter().find(|p| p.name_span == fs.name_span) else {
        return Ok("this function is too short to compare (under 40 tokens)".into());
    };
    let idx = cx.ws.clone_index();
    let mut out = String::new();
    let mut same = vec![];
    if let Some(v) = idx.by_body.get(&me.norm_hash) {
        for (of, pi) in v.iter() {
            if (*of, *pi) == (f, 0) && cx.ws.file(*of).prints[*pi as usize].name_span == me.name_span {
                continue;
            }
            let p = &cx.ws.file(*of).prints[*pi as usize];
            if *of == f && p.name_span == me.name_span {
                continue;
            }
            same.push(format!("  {}  {}{}", pname(cx, *of, p), cx.loc(*of, p.name_span.start), if p.raw_hash == me.raw_hash { "  (identical text)" } else { "  (same code, other names)" }));
        }
    }
    let _ = writeln!(out, "{} ({} tokens)\nsame body ({}):", cx.func_name(f, i), me.tokens, same.len());
    for l in same {
        let _ = writeln!(out, "{}", l);
    }
    let mut near = vec![];
    if let Some(v) = idx.by_name.get(&me.lname) {
        for (of, pi) in v.iter() {
            let p = &cx.ws.file(*of).prints[*pi as usize];
            if (*of == f && p.name_span == me.name_span) || p.norm_hash == me.norm_hash {
                continue;
            }
            let sim = uc_sema::index::sketch_similarity(&me.sketch, &p.sketch);
            if sim >= 0.5 {
                near.push((sim, format!("  {:>3.0}%  {}  {}  ({} tokens)", (sim * 100.0).min(99.0), pname(cx, *of, p), cx.loc(*of, p.name_span.start), p.tokens)));
            }
        }
    }
    near.sort_by(|x, y| y.0.partial_cmp(&x.0).unwrap());
    let _ = writeln!(out, "same name, similar body ({}):", near.len());
    for (_, l) in near {
        let _ = writeln!(out, "{}", l);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------- crashes

fn resolver(cx: &Ctx) -> impl Fn(&uc_crash::ScriptFn, Option<&str>) -> Option<uc_crash::Location> + '_ {
    move |f: &uc_crash::ScriptFn, name: Option<&str>| {
        let cf = cx.ws.class_file(&f.class.to_ascii_lowercase())?;
        let c = cx.ws.class_of(cf)?;
        let lf = f.func.to_ascii_lowercase();
        let ls = f.state.as_ref().map(|s| s.to_ascii_lowercase());
        let mut found = None;
        for file in cx.ws.chain(&c.lname) {
            let Some(cc) = cx.ws.class_of(file) else { continue };
            let hit = cc.funcs.iter().find(|x| x.lname == lf && x.state == ls).or_else(|| cc.funcs.iter().find(|x| x.lname == lf && x.state.is_none()));
            if let Some(fs) = hit {
                found = Some((file, fs.name_span.start, fs.span));
                break;
            }
        }
        let (file, mut off, span) = found?;
        let t = cx.ws.file(file).text.clone();
        if let Some(nm) = name.filter(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
            let body = t.get(span.start as usize..span.end as usize).unwrap_or("").to_ascii_lowercase();
            let ln = nm.to_ascii_lowercase();
            let bb = body.as_bytes();
            let mut st = 0;
            while let Some(p) = body[st..].find(&ln) {
                let a0 = st + p;
                let e = a0 + ln.len();
                st = e;
                let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
                if (a0 > 0 && word(bb[a0 - 1])) || (e < bb.len() && word(bb[e])) {
                    continue;
                }
                if body[e..].trim_start().starts_with('.') {
                    off = span.start + a0 as u32;
                    break;
                }
            }
        }
        let line = t[..off as usize].matches('\n').count() as u32;
        Some(uc_crash::Location { path: cx.ws.file(file).path.clone(), line })
    }
}

fn link_of<'a>(cx: &'a Ctx) -> impl Fn(&uc_crash::Location) -> String + 'a {
    move |l: &uc_crash::Location| {
        let rel = cx.ws.file_id(&l.path).map(|f| cx.rel(f)).unwrap_or_else(|| l.path.display().to_string());
        format!("{}:{}", rel, l.line + 1)
    }
}

fn crash_report(cx: &Ctx, a: &Value) -> Result<String, String> {
    let paths: Vec<std::path::PathBuf> = strs(a, "paths").into_iter().map(Into::into).collect();
    if paths.is_empty() {
        return Err("give paths: a .dmp and/or a Launch .log".into());
    }
    let report = uc_crash::Report::open(&paths)?;
    Ok(report.markdown(&resolver(cx), &link_of(cx)))
}

fn log_warnings(cx: &Ctx, a: &Value) -> Result<String, String> {
    let p = std::path::PathBuf::from(req(a, "path")?);
    let report = uc_crash::Report::open(&[p])?;
    let md = report.markdown(&resolver(cx), &link_of(cx));
    // the warnings part of the report
    let start = md.find("## Script warnings").or_else(|| md.find("Script warnings")).unwrap_or(0);
    Ok(md[start..].to_string())
}
