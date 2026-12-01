//! UDK Launch.log reader: session start, map, script warnings (with the function that raised
//! them), a script call stack if the engine printed one, and the critical error section.

use std::path::Path;

/// `Pkg.Class:State.Func:000B` as printed under script warnings and in script call stacks
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScriptFn {
    pub package: String,
    pub class: String,
    pub state: Option<String>,
    pub func: String,
    /// bytecode offset (hex in the log)
    pub offset: Option<u32>,
}

impl ScriptFn {
    pub fn parse(s: &str) -> Option<ScriptFn> {
        let s = s.trim();
        let (path, rest) = s.split_once(':')?;
        let (package, class) = path.rsplit_once('.').unwrap_or(("", path));
        let mut parts = rest.split(':');
        let fpart = parts.next()?.trim();
        let offset = parts.next().and_then(|o| u32::from_str_radix(o.trim(), 16).ok());
        let (state, func) = match fpart.split_once('.') {
            Some((st, f)) => (Some(st.to_string()), f.to_string()),
            None => (None, fpart.to_string()),
        };
        if func.is_empty() || class.is_empty() {
            return None;
        }
        Some(ScriptFn { package: package.to_string(), class: class.to_string(), state, func, offset })
    }
    pub fn display(&self) -> String {
        let st = self.state.as_ref().map(|s| format!("{}.", s)).unwrap_or_default();
        format!("{}.{}:{}{}", self.package, self.class, st, self.func)
    }
}

#[derive(Clone, Debug)]
pub struct Warning {
    /// seconds since start, from the `[0260.62]` prefix
    pub time: Option<f64>,
    pub message: String,
    pub object: Option<String>,
    pub function: Option<ScriptFn>,
}

#[derive(Clone, Debug, Default)]
pub struct Log {
    /// "11/23/26 16:38:09" as numbers: (year, month, day, hour, min, sec)
    pub opened: Option<(u32, u32, u32, u32, u32, u32)>,
    pub map: Option<String>,
    pub warnings: Vec<Warning>,
    pub script_stack: Vec<ScriptFn>,
    /// lines of the critical error section (message, native addresses)
    pub critical: Vec<String>,
    /// native addresses printed under the critical error
    pub addresses: Vec<u64>,
    pub crash_time: Option<f64>,
    pub last_lines: Vec<String>,
    pub crashed: bool,
    /// index of the line where the crash section starts
    pub crash_line: Option<usize>,
}

fn time_prefix(l: &str) -> (Option<f64>, &str) {
    if let Some(r) = l.strip_prefix('[') {
        if let Some((t, rest)) = r.split_once(']') {
            if let Ok(v) = t.trim().parse::<f64>() {
                return (Some(v), rest.trim_start());
            }
        }
    }
    (None, l)
}

fn numbers(s: &str) -> Vec<u32> {
    s.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect()
}

pub fn read(path: &Path) -> Result<Log, String> {
    let b = std::fs::read(path).map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    Ok(parse(&decode(&b)))
}

/// the first lines only (session start time), for matching a dump to its log
pub fn read_opened(path: &Path) -> Option<(u32, u32, u32, u32, u32, u32)> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 4096];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    parse(&decode(&buf)).opened
}

fn decode(b: &[u8]) -> String {
    if b.len() >= 2 && b[0] == 0xFF && b[1] == 0xFE {
        let u: Vec<u16> = b[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&u);
    }
    String::from_utf8_lossy(b).into_owned()
}

pub fn parse(text: &str) -> Log {
    let mut log = Log::default();
    let lines: Vec<&str> = text.lines().collect();
    let mut last_time = None;
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i].trim_end_matches('\r');
        let (t, l) = time_prefix(raw);
        if t.is_some() {
            last_time = t;
        }
        if log.opened.is_none() && l.contains("Log file open") {
            let n = numbers(l.split("Log file open").nth(1).unwrap_or(""));
            if n.len() >= 6 {
                // MM/DD/YY HH:MM:SS
                log.opened = Some((2000 + n[2] % 100, n[0], n[1], n[3], n[4], n[5]));
            }
        }
        for key in ["LoadMap: ", "Browse: "] {
            if let Some(p) = l.find(key) {
                let m = l[p + key.len()..].split(['?', ' ']).next().unwrap_or("").trim();
                if !m.is_empty() && !m.eq_ignore_ascii_case("entry") {
                    log.map = Some(m.rsplit(['/', '\\']).next().unwrap_or(m).to_string());
                }
            }
        }
        if let Some(msg) = l.strip_prefix("ScriptWarning: ").or_else(|| l.strip_prefix("Warning: ScriptWarning: ")) {
            let mut w = Warning { time: t.or(last_time), message: msg.trim().to_string(), object: None, function: None };
            let mut k = i + 1;
            while k < lines.len() && k <= i + 3 && (lines[k].starts_with('\t') || lines[k].starts_with("    ")) {
                let x = lines[k].trim();
                if let Some(f) = x.strip_prefix("Function ") {
                    w.function = ScriptFn::parse(f);
                } else if w.object.is_none() {
                    w.object = Some(x.to_string());
                }
                k += 1;
            }
            log.warnings.push(w);
            i = k;
            continue;
        }
        if l.contains("Script call stack") || l.contains("Script Stack") {
            let mut k = i + 1;
            while k < lines.len() {
                let x = time_prefix(lines[k].trim_end()).1.trim();
                let x = x.strip_prefix("Critical: ").unwrap_or(x).trim();
                if let Some(f) = x.strip_prefix("Function ") {
                    if let Some(sf) = ScriptFn::parse(f) {
                        log.script_stack.push(sf);
                    }
                } else if !x.is_empty() {
                    break;
                }
                k += 1;
            }
        }
        if l.contains("=== Critical error: ===") || l.starts_with("Critical: ") && !log.crashed {
            log.crashed = true;
            log.crash_time = t.or(last_time);
            // the engine may print the stack twice (appError, then "=== Critical error ==="): keep
            // the first block of addresses only
            let mut block = 0; // 0 before, 1 inside, 2 after the first address block
            for x in &lines[i..lines.len().min(i + 200)] {
                let x = x.trim_end();
                let addrs: Vec<u64> = x
                    .split("Address = ")
                    .skip(1)
                    .filter_map(|part| u64::from_str_radix(part.split_whitespace().next().unwrap_or("").trim_start_matches("0x"), 16).ok())
                    .collect();
                if !addrs.is_empty() {
                    if block < 2 {
                        block = 1;
                        log.addresses.extend(addrs);
                    }
                } else if block == 1 && !x.is_empty() {
                    block = 2;
                }
                if !x.is_empty() {
                    log.critical.push(x.to_string());
                }
            }
            log.crash_line = Some(i);
            break;
        }
        i += 1;
    }
    // the lines before the crash section (that section is shown on its own)
    let end = log.crash_line.unwrap_or(lines.len());
    let tail = end.saturating_sub(40);
    log.last_lines = lines[tail..end].iter().map(|s| s.trim_end().to_string()).collect();
    log
}


/// addresses that occur more than once on the stack (the same code re-entered, as the script VM
/// does for every nested UnrealScript call), most frequent first
pub fn recurring(addrs: &[u64]) -> Vec<(u64, usize)> {
    let mut v: Vec<(u64, usize)> = vec![];
    // the same frame twice in a row is one frame printed twice, not a re-entry
    let mut prev = None;
    for a in addrs {
        if prev == Some(*a) {
            continue;
        }
        prev = Some(*a);
        match v.iter_mut().find(|(x, _)| x == a) {
            Some(e) => e.1 += 1,
            None => v.push((*a, 1)),
        }
    }
    v.retain(|(_, n)| *n > 1);
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v
}
