//! Crash report for UDK games: read a minidump (`unreal-v*.dmp`) and/or its Launch log and
//! answer "did our UnrealScript have a hand in this?". The language server renders the report
//! with links into the .uc sources; `uc-crash <file>` prints it in a terminal.

pub mod dump;
pub mod log;

use std::path::{Path, PathBuf};

pub use dump::Dump;
pub use log::{Log, ScriptFn};

pub struct Report {
    pub dump_path: Option<PathBuf>,
    pub log_path: Option<PathBuf>,
    pub dump: Option<Dump>,
    pub log: Option<Log>,
    pub notes: Vec<String>,
}

/// where a script function lives in the sources, and the line that most likely raised a warning
pub struct Location {
    pub path: PathBuf,
    /// 0-based
    pub line: u32,
}

/// `unreal-v12791-2026.11.23-16.38.09.dmp` -> (2026, 11, 23, 16, 38, 9)
fn dump_time(p: &Path) -> Option<(u32, u32, u32, u32, u32, u32)> {
    let name = p.file_stem()?.to_string_lossy().to_string();
    let n: Vec<u32> = name
        .rsplit('-')
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .flat_map(|x| x.split('.').map(|y| y.parse::<u32>().ok()).collect::<Vec<_>>())
        .collect::<Option<Vec<_>>>()?;
    (n.len() == 6).then(|| (n[0], n[1], n[2], n[3], n[4], n[5]))
}

/// the Launch log next to a dump whose session started at the time in the dump's name
pub fn matching_log(dmp: &Path) -> Option<PathBuf> {
    let t = dump_time(dmp)?;
    let dir = dmp.parent()?;
    let mut logs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("log")))
        .collect();
    logs.sort();
    logs.into_iter().find(|p| log::read_opened(p) == Some(t))
}

impl Report {
    /// `paths`: a .dmp, a .log, or both
    pub fn open(paths: &[PathBuf]) -> Result<Report, String> {
        let mut r = Report { dump_path: None, log_path: None, dump: None, log: None, notes: vec![] };
        for p in paths {
            let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if ext == "dmp" {
                r.dump = Some(dump::read(p)?);
                r.dump_path = Some(p.clone());
            } else {
                r.log = Some(log::read(p)?);
                r.log_path = Some(p.clone());
            }
        }
        if r.log.is_none() {
            if let Some(d) = &r.dump_path {
                match matching_log(d) {
                    Some(l) => {
                        r.log = log::read(&l).ok();
                        r.log_path = Some(l);
                    }
                    None => r.notes.push(
                        "No Launch log with the same session start was found next to the dump. Ask for the log too (UDKGame\\Logs, the Launch-backup file written right after the crash); it holds the script warnings."
                            .into(),
                    ),
                }
            }
        }
        if r.dump.is_none() && r.log.is_none() {
            return Err("nothing to read: pass a .dmp or a .log".into());
        }
        Ok(r)
    }

    /// warnings raised in the last `window` seconds before the crash, grouped by message and
    /// function: (warning, count, last time)
    pub fn final_warnings(&self, window: f64) -> Vec<(&log::Warning, usize, Option<f64>)> {
        let Some(l) = &self.log else { return vec![] };
        let end = l.crash_time.or_else(|| l.warnings.last().and_then(|w| w.time)).unwrap_or(0.0);
        let mut out: Vec<(&log::Warning, usize, Option<f64>)> = vec![];
        for w in &l.warnings {
            if w.time.is_some_and(|t| t < end - window) {
                continue;
            }
            match out.iter_mut().find(|(x, _, _)| x.message == w.message && x.function == w.function) {
                Some(e) => {
                    e.1 += 1;
                    e.2 = w.time;
                }
                None => out.push((w, 1, w.time)),
            }
        }
        out.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    /// short verdict on whether script code was involved
    pub fn verdict(&self) -> (String, Vec<String>) {
        let mut why = vec![];
        let mut score = 0;
        if let Some(l) = &self.log {
            if !l.script_stack.is_empty() {
                score += 3;
                why.push(format!("the engine printed a script call stack ({} frames): the crash happened while UnrealScript was running", l.script_stack.len()));
            }
            let fw = self.final_warnings(5.0);
            let n: usize = fw.iter().map(|x| x.1).sum();
            if n > 0 {
                score += 1;
                why.push(format!("{} script warnings in the last 5 seconds before the crash", n));
            }
            if fw.iter().any(|(w, _, _)| w.message.starts_with("Accessed None")) {
                score += 1;
                why.push("scripts were reading None references right before the crash; a native function given the same None object crashes instead of warning".into());
            }
            let render = l.critical.iter().any(|c| c.to_ascii_lowercase().contains("rendering thread"));
            if render {
                score -= 3;
                why.push("the crash is on the rendering thread, which does not run UnrealScript".into());
            }
            let rec = log::recurring(&l.addresses);
            if rec.len() >= 2 && !render {
                score += 1;
                why.push(format!(
                    "{} native addresses recur on the crash stack: the same code was re-entered, as the script VM does for nested UnrealScript calls",
                    rec.len()
                ));
            }
        }
        if let Some(d) = &self.dump {
            if let Some((_, a)) = d.access {
                if a < 0x10000 {
                    why.push(format!(
                        "the crashing instruction read address 0x{:x}: a None (null) object plus a field offset",
                        a
                    ));
                    score += 1;
                }
            }
            let rec = log::recurring(&d.stack);
            let render = self.log.as_ref().is_some_and(|l| l.critical.iter().any(|c| c.to_ascii_lowercase().contains("rendering thread")));
            if self.log.as_ref().map_or(true, |l| l.addresses.is_empty()) && rec.len() >= 2 && !render {
                score += 1;
                why.push(format!("{} return addresses recur on the crashing thread's stack (nested script calls look like this)", rec.len()));
            }
        }
        let v = match score {
            s if s >= 3 => "Likely script-related",
            1 | 2 => "Possibly script-related",
            _ => "No sign of UnrealScript involvement",
        };
        (v.to_string(), why)
    }

    /// markdown report; `resolve` maps a script function (and an optional name from the warning,
    /// such as the variable in "Accessed None 'X'") to a source location
    pub fn markdown(&self, resolve: &dyn Fn(&ScriptFn, Option<&str>) -> Option<Location>, link: &dyn Fn(&Location) -> String) -> String {
        let mut s = String::new();
        s.push_str("# Crash report\n\n");
        if let Some(p) = &self.dump_path {
            s.push_str(&format!("- Dump: `{}`\n", p.display()));
        }
        if let Some(p) = &self.log_path {
            s.push_str(&format!("- Log: `{}`\n", p.display()));
        }
        if let Some(l) = &self.log {
            if let Some((y, mo, d, h, mi, se)) = l.opened {
                s.push_str(&format!("- Session started {:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, mo, d, h, mi, se));
                if let Some(t) = l.crash_time {
                    s.push_str(&format!(", crashed after {:.1} s", t));
                }
                s.push('\n');
            }
            if let Some(m) = &l.map {
                s.push_str(&format!("- Map: {}\n", m));
            }
        }
        for n in &self.notes {
            s.push_str(&format!("\n> {}\n", n));
        }
        let (v, why) = self.verdict();
        s.push_str(&format!("\n## {}\n\n", v));
        for w in &why {
            s.push_str(&format!("- {}\n", w));
        }
        if let Some(d) = &self.dump {
            s.push_str("\n## Exception\n\n");
            s.push_str(&format!(
                "- {} (0x{:08X}) at `{}` on thread {} of {}\n",
                dump::exception_name(d.exception_code),
                d.exception_code,
                d.symbolize(d.exception_address),
                d.thread_id,
                d.threads
            ));
            if let Some((kind, addr)) = d.access {
                let k = match kind {
                    0 => "read",
                    1 => "write",
                    8 => "execute",
                    _ => "access",
                };
                s.push_str(&format!("- {} of address 0x{:x}\n", k, addr));
            }
        }
        let fn_link = |f: &ScriptFn, name: Option<&str>| -> String {
            let off = f.offset.map(|o| format!(" (bytecode +0x{:X})", o)).unwrap_or_default();
            match resolve(f, name) {
                Some(loc) => format!("[{}]({}){}", f.display(), link(&loc), off),
                None => format!("`{}`{}", f.display(), off),
            }
        };
        if let Some(l) = &self.log {
            if !l.script_stack.is_empty() {
                s.push_str("\n## Script call stack\n\n");
                for f in &l.script_stack {
                    s.push_str(&format!("1. {}\n", fn_link(f, None)));
                }
            }
            let fw = self.final_warnings(30.0);
            if !fw.is_empty() {
                s.push_str("\n## Script warnings in the last 30 seconds\n\n| Last at | Count | Warning | Where |\n|---|---|---|---|\n");
                for (w, n, t) in fw.iter().take(40) {
                    let name = w.message.split('\'').nth(1);
                    let wh = w.function.as_ref().map(|f| fn_link(f, name)).unwrap_or_default();
                    let at = t.map(|t| format!("{:.2} s", t)).unwrap_or_default();
                    let obj = w.object.as_ref().map(|o| format!("<br>`{}`", o.replace('|', "\\|"))).unwrap_or_default();
                    s.push_str(&format!("| {} | {} | {}{} | {} |\n", at, n, w.message.replace('|', "\\|"), obj, wh));
                }
            }
        }
        // native stack: from the log's critical error, else from the dump's stack scan
        let (addrs, src): (Vec<String>, &str) = match (&self.log, &self.dump) {
            (Some(l), d) if !l.addresses.is_empty() => {
                (
                    l.addresses
                        .iter()
                        .map(|a| {
                            let n = "";
                            // the log prints only the low 32 bits; the dump knows the module base
                            let sym = d
                                .as_ref()
                                .and_then(|d| {
                                    d.modules.iter().find(|m| {
                                        let lo = m.base & 0xFFFF_FFFF;
                                        *a >= lo && *a < lo + m.size as u64
                                    })
                                    .map(|m| format!("{}+0x{:x}", m.short(), a - (m.base & 0xFFFF_FFFF)))
                                })
                                .unwrap_or_else(|| format!("0x{:x}", a));
                            format!("{}{}", sym, n)
                        })
                        .collect(),
                    "the log's critical error",
                )
            }
            (_, Some(d)) if !d.stack.is_empty() => {
                (
                    d.stack
                        .iter()
                        .take(48)
                        .map(|a| {
                            let n = "";
                            format!("{}{}", d.symbolize(*a), n)
                        })
                        .collect(),
                    "a scan of the crashing thread's stack (candidates, not an exact unwind)",
                )
            }
            _ => (vec![], ""),
        };
        if !addrs.is_empty() {
            s.push_str(&format!("\n## Native stack\n\nFrom {}, innermost first. \"re-entered\" marks code that appears more than once on the stack.\n\n```\n", src));
            // collapse consecutive repeats, then mark code that occurs again further out
            let mut runs: Vec<(&String, usize)> = vec![];
            for a in &addrs {
                match runs.last_mut() {
                    Some((x, n)) if *x == a => *n += 1,
                    _ => runs.push((a, 1)),
                }
            }
            for (a, n) in &runs {
                s.push_str(a);
                if runs.iter().filter(|(x, _)| x == a).count() > 1 {
                    s.push_str("  <- re-entered");
                }
                if *n > 1 {
                    s.push_str(&format!("  ({} frames)", n));
                }
                s.push('\n');
            }
            s.push_str("```\n");
        }
        if let Some(l) = &self.log {
            if !l.critical.is_empty() {
                s.push_str("\n## Critical error\n\n```\n");
                for c in l.critical.iter().take(30) {
                    s.push_str(&redact(c));
                    s.push('\n');
                }
                s.push_str("```\n");
            }
            s.push_str("\n## Last log lines before the crash\n\n```\n");
            for c in l.last_lines.iter().rev().take(25).collect::<Vec<_>>().into_iter().rev() {
                s.push_str(&redact(c));
                s.push('\n');
            }
            s.push_str("```\n");
        }
        if let Some(d) = &self.dump {
            let game: Vec<&dump::Module> = d
                .modules
                .iter()
                .filter(|m| {
                    let n = m.short().to_ascii_lowercase();
                    n.starts_with("udk") || n.contains("steam") || n.contains("physx") || n.contains("d3d")
                })
                .collect();
            if !game.is_empty() {
                s.push_str("\n## Game modules\n\n");
                for m in game {
                    s.push_str(&format!("- `{}` at 0x{:x} (size 0x{:x})\n", m.short(), m.base, m.size));
                }
            }
            s.push_str("\nA minidump holds the thread stacks but not the heap, so object and function names cannot be read from it; the script side comes from the log.\n");
        }
        s
    }
}

/// remove personal data from a log line before it goes into a report players may share:
/// Discord user lines, Steam ids (decimal `7656...` and `0x0110...` net ids) and IP addresses
pub fn redact(line: &str) -> String {
    let low = line.to_ascii_lowercase();
    if low.contains("discord") && (low.contains("user") || low.contains("connect") || low.contains("activity") || low.contains("name") || has_digit_run(line, 15)) {
        let at = low.find("discord").unwrap();
        let end = line[at..].find(|c: char| c == ':' || c == ' ').map(|x| at + x + usize::from(line[at + x..].starts_with(':'))).unwrap_or(line.len());
        return format!("{} <Discord user data removed>", &line[..end]);
    }
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < b.len() {
        // 0x0110000100000000-style Steam net id
        if b[i] == b'0' && i + 1 < b.len() && (b[i + 1] == b'x' || b[i + 1] == b'X') && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_hexdigit() {
                j += 1;
            }
            if j - i - 2 == 16 && line[i + 2..j].starts_with("011") {
                out.push_str("<steamid>");
                i = j;
                continue;
            }
        }
        if b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.')) {
            let mut j = i;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b'.') {
                j += 1;
            }
            let tok = &line[i..j];
            let parts: Vec<&str> = tok.split('.').collect();
            if tok.len() == 17 && tok.starts_with("7656") && parts.len() == 1 {
                out.push_str("<steamid>");
                i = j;
                continue;
            }
            // an address, not a version number: a port follows or the text says so
            let near = line[..i].to_ascii_lowercase();
            let near = &near[near.len().saturating_sub(16)..];
            let addr_like = line[j..].starts_with(':') || ["ip", "addr", "from", "host", "connect", "client", "remote", "peer"].iter().any(|w| near.contains(w));
            if addr_like && parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u16>().map(|v| v < 256).unwrap_or(false)) && tok != "0.0.0.0" && tok != "127.0.0.1" {
                out.push_str("<ip>");
                i = j;
                continue;
            }
            out.push_str(tok);
            i = j;
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn has_digit_run(s: &str, n: usize) -> bool {
    let mut run = 0;
    for c in s.chars() {
        if c.is_ascii_digit() {
            run += 1;
            if run >= n {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

#[cfg(test)]
mod redact_tests {
    use super::redact;
    #[test]
    fn removes_personal_data() {
        assert_eq!(redact("Log: discord.dll: connected as user Player#1234 id 123456789012345678"), "Log: discord.dll: <Discord user data removed>");
        assert_eq!(redact("Join from 192.168.1.20:7777 id 76561198000000001"), "Join from <ip>:7777 id <steamid>");
        assert_eq!(redact("UniqueId 0x0110000100ABCDEF ok"), "UniqueId <steamid> ok");
        assert_eq!(redact("Version 5.0.1.2 at 1.5 sec"), "Version 5.0.1.2 at 1.5 sec");
    }
}
