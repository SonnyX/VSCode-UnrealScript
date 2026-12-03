//! Lint rules: bugs UCC compiles without complaint (name literals, near-miss overrides,
//! network flags, flow mistakes, hot-path costs). Each rule has a stable code so it can be
//! configured per workspace and silenced per line with `// uc-ignore <code>`.
//!
//! The rules run on one file at a time over the parsed body plus the resolved occurrences, so
//! the cost is one extra walk of the file (a few ms) on top of name resolution.

use crate::diag::{Diag, Fix, Severity};
use crate::index::{FileId, FuncSym};
use crate::resolve::{Occ, Role, Sym};
use crate::workspace::{Ty, Workspace};
use std::collections::{HashMap, HashSet};
use uc_syntax::ast::*;

mod flow_rules;
mod repl_rules;
mod structure_rules;
mod taint_rules;
mod range_rules;
mod type_rules;
mod compile_rules;
mod clone_rules;
mod config_rules;

/// Every lint rule: (code, default severity, one-line description). Shown in the extension's
/// settings and used to validate `unrealscript.diagnostics.rules`.
pub const RULES: &[(&str, Severity, &str)] = &[
    (
        "unknown-timer",
        Severity::Warning,
        "SetTimer/ClearTimer/IsTimerActive name a function that does not exist",
    ),
    (
        "timer-params",
        Severity::Info,
        "timer function takes parameters; the timer passes zero/None for them",
    ),
    (
        "unknown-state",
        Severity::Warning,
        "GotoState/PushState/IsInState name a state that does not exist",
    ),
    (
        "unknown-label",
        Severity::Warning,
        "GotoState label does not exist in the target state",
    ),
    (
        "unknown-repnotify",
        Severity::Warning,
        "ReplicatedEvent checks a variable name that does not exist or is not repnotify",
    ),
    (
        "repnotify-unhandled",
        Severity::Info,
        "repnotify variable never handled in ReplicatedEvent",
    ),
    (
        "unknown-default",
        Severity::Warning,
        "defaultproperties key that is not a property; UCC ignores the line",
    ),
    (
        "duplicate-default",
        Severity::Warning,
        "same defaultproperties key set twice; the last one wins",
    ),
    (
        "near-miss-override",
        Severity::Warning,
        "function name is one typo away from an inherited function",
    ),
    (
        "override-params",
        Severity::Error,
        "override has different parameters than the function it overrides",
    ),
    (
        "dropped-simulated",
        Severity::Warning,
        "override drops `simulated`, so it no longer runs on clients",
    ),
    (
        "missing-super",
        Severity::Warning,
        "lifecycle event override never calls Super",
    ),
    (
        "actor-setter",
        Severity::Warning,
        "direct write to an engine-managed Actor field instead of its setter",
    ),
    ("arg-count", Severity::Error, "wrong number of arguments"),
    (
        "latent-call",
        Severity::Error,
        "latent function called outside state code",
    ),
    (
        "static-instance",
        Severity::Error,
        "instance member used in a static function",
    ),
    (
        "default-write",
        Severity::Info,
        "class default changed at runtime; affects every later instance",
    ),
    (
        "runaway-loop",
        Severity::Error,
        "loop with no latent call, break or exit: the script aborts as a runaway loop",
    ),
    (
        "infinite-recursion",
        Severity::Error,
        "function always calls itself",
    ),
    (
        "struct-temp",
        Severity::Warning,
        "assigning to a field of a temporary struct copy has no effect",
    ),
    (
        "foreach-copy",
        Severity::Warning,
        "foreach over a struct array gives copies; changes are lost",
    ),
    (
        "remove-in-loop",
        Severity::Warning,
        "array element removed while counting up; the next element is skipped",
    ),
    (
        "index-out-of-range",
        Severity::Error,
        "array index is always out of range",
    ),
    (
        "client-none",
        Severity::Warning,
        "server-only object used in a simulated function without a Role or NetMode check",
    ),
    (
        "fallthrough",
        Severity::Warning,
        "switch case falls through into the next case",
    ),
    (
        "unchecked-cast",
        Severity::Info,
        "cast result used without a None check",
    ),
    (
        "unchecked-spawn",
        Severity::Warning,
        "Spawn result used without a None check; Spawn can fail",
    ),
    (
        "after-destroy",
        Severity::Info,
        "code runs after Destroy() on a destroyed actor",
    ),
    (
        "state-recursion",
        Severity::Warning,
        "GotoState in EndState, or Destroy in Destroyed",
    ),
    (
        "int-division",
        Severity::Warning,
        "integer division assigned to a float truncates",
    ),
    (
        "enum-mismatch",
        Severity::Warning,
        "comparing values of two different enum types",
    ),
    (
        "float-equality",
        Severity::Hint,
        "exact equality on floats is rarely true",
    ),
    (
        "unassigned-local",
        Severity::Warning,
        "object local is read but never assigned; it is always None",
    ),
    (
        "unused-local",
        Severity::Hint,
        "local variable is never used",
    ),
    (
        "shadowing",
        Severity::Hint,
        "local or parameter hides a class variable",
    ),
    (
        "unreachable",
        Severity::Hint,
        "code after return, break or goto never runs",
    ),
    (
        "missing-return",
        Severity::Hint,
        "function can reach its end without returning a value",
    ),
    (
        "rpc-return",
        Severity::Warning,
        "the result of a replicated function is used on the other machine, where it is never filled in",
    ),
    (
        "config-class",
        Severity::Warning,
        "config variable in a class without config(...)",
    ),
    (
        "spawn-abstract",
        Severity::Error,
        "Spawn of an abstract class always fails",
    ),
    (
        "new-actor",
        Severity::Error,
        "actors must be created with Spawn, not new",
    ),
    (
        "obsolete-ref",
        Severity::Warning,
        "reference to a class in an X- (excluded) folder",
    ),
    (
        "unused-private",
        Severity::Hint,
        "private member is never used",
    ),
    (
        "hot-allactors",
        Severity::Warning,
        "AllActors/DynamicActors in a per-frame function",
    ),
    (
        "hot-reliable",
        Severity::Warning,
        "reliable replicated function called every frame",
    ),
    (
        "client-write",
        Severity::Hint,
        "replicated variable written in simulated code without a Role check; the next update overwrites it on clients",
    ),
    (
        "client-controller",
        Severity::Warning,
        "a pawn's Controller used in simulated code without a None check; it is None for pawns other players own",
    ),
    (
        "simulated-call",
        Severity::Hint,
        "simulated function calls a non-simulated one, which does nothing on clients",
    ),
    (
        "never-cleared",
        Severity::Warning,
        "delegate added to, or looping timer set on, another object and never cleared",
    ),
    (
        "hot-replicated-write",
        Severity::Info,
        "replicated variable written every frame",
    ),
    (
        "hot-expensive",
        Severity::Warning,
        "expensive call (object lookup, config save, console command) every frame",
    ),
    ("hot-spawn", Severity::Info, "Spawn every frame"),
    (
        "delegate-signature",
        Severity::Warning,
        "function assigned to a delegate has different parameters or return type",
    ),
    ("bad-default-value", Severity::Warning, "defaultproperties value does not fit the property's type, or a static array index is out of range"),
    ("byte-overflow", Severity::Warning, "value outside 0..255 stored in a byte"),
    ("unused-var", Severity::Hint, "class variable no code in the workspace uses"),
    ("unused-function", Severity::Hint, "function nothing in the workspace calls"),
    ("server-trust", Severity::Info, "server function stores a client-chosen number without a range check"),
    ("hot-quadratic", Severity::Info, "array Find inside a loop in a per-frame function"),
    ("hot-log", Severity::Info, "logging in a per-frame function"),
    ("out-arg", Severity::Error, "out parameter given something that is not a variable"),
    ("arg-type", Severity::Error, "literal argument of the wrong kind (a string for an object, None for a number)"),
    ("assign-const", Severity::Error, "assignment to a const, a const variable or a function result"),
    ("deprecated-ref", Severity::Warning, "code uses a variable marked deprecated"),
    ("unused-param", Severity::Hint, "parameter the function never uses"),
    ("unused-state", Severity::Hint, "state nothing in the workspace enters"),
    ("unchecked-load", Severity::Warning, "DynamicLoadObject or FindObject result used without a None check"),
    ("magic-number", Severity::Hint, "number literal equal to a const that is already declared"),
    ("none-deref", Severity::Warning, "object is None on every path that reaches this access"),
    ("none-path", Severity::Warning, "object can be None here: an earlier None check or assignment lets the None case through"),
    ("check-after-use", Severity::Info, "None check of an object that was already used without one"),
    ("redundant-none-check", Severity::Hint, "None check whose outcome is already known on every path"),
    ("dead-store", Severity::Hint, "value assigned to a local is never read"),
    ("repl-unread", Severity::Info, "replicated variable that no code reads"),
    ("repl-constant", Severity::Hint, "replicated variable that no code changes"),
    ("repnotify-none", Severity::Warning, "replicated reference used in its RepNotify without a None check; the actor may not have arrived yet"),
    ("early-replicated-read", Severity::Info, "simulated PostBeginPlay/PreBeginPlay reads a replicated variable that clients have not received yet"),
    ("unchecked-return", Severity::Info, "result of a function that can return None is used without a check"),
    ("hot-complexity", Severity::Warning, "per-frame function reaches a walk over every actor through its calls"),
    ("nested-iteration", Severity::Info, "walk over every actor inside another: O(n\u{b2}) per call"),
    ("ini-unknown-key", Severity::Info, "ini key in the class's section that no config variable reads"),
    ("loc-unknown-key", Severity::Hint, "int key in the class's section that no localized variable or Localize call uses"),
    ("loc-missing", Severity::Warning, "Localize call for a key the package's .int file does not have"),
    ("loc-empty", Severity::Info, "localized variable the code reads with no text in the .int file and no default"),
    ("duplicate-code", Severity::Hint, "function body identical to one in an unrelated class (renamed identifiers included)"),
    ("drifted-copy", Severity::Info, "same-named function in an unrelated class that is mostly the same code: a copy that drifted"),
    ("impossible-cast", Severity::Warning, "cast between unrelated classes: always None"),
    ("redundant-cast", Severity::Hint, "cast to a class the value already is"),
    ("impossible-isa", Severity::Warning, "IsA test between unrelated classes: always false"),
    ("type-mismatch", Severity::Error, "object of a class that does not fit where it is stored, passed or returned (UCC: Type mismatch)"),
    ("condition-type", Severity::Error, "if/while condition that is a number, object or string instead of a bool"),
    ("return-value", Severity::Error, "`return` with a value in a function that returns nothing"),
    ("no-effect", Severity::Error, "statement that computes a value and drops it (UCC: Expression has no effect)"),
    ("override-specifiers", Severity::Error, "override differs from the parent in static, latent or iterator (UCC rejects it)"),
    ("string-switch-element", Severity::Warning, "switch on an element of a string array: the engine compares memory, so no case matches"),
    ("index-range", Severity::Warning, "array index (constant or loop counter) past the end of the array"),
    ("divide-by-zero", Severity::Warning, "division by a literal zero"),
    ("zero-divisor", Severity::Info, "divisor that can be 0: an array Length or a counter that may never count"),
    ("none-arg", Severity::Warning, "None passed for a parameter the called function uses as an object without a test"),
    ("client-taint", Severity::Warning, "value sent by the client reaches an array index, loop bound, Spawn or command without a check"),
    ("state-timer", Severity::Warning, "looping timer started in BeginState that the state never clears"),
    ("push-without-pop", Severity::Info, "PushState with no PopState anywhere in the class family"),
    ("array-only-grows", Severity::Info, "dynamic array that code adds to after start-up but nothing shrinks"),
    ("write-only-var", Severity::Hint, "member variable that is assigned but never read"),
    ("duplicate-condition", Severity::Warning, "else-if branch tests the same condition as an earlier branch"),
    ("identical-branches", Severity::Hint, "if and else branches do the same thing"),
    ("same-operands", Severity::Warning, "both operands of a comparison or logic operator are the same expression"),
    ("repeated-chain", Severity::Info, "long member chain evaluated many times in per-frame code"),
    ("struct-copy", Severity::Hint, "large struct passed by value"),
    (
        "empty-body",
        Severity::Warning,
        "`;` right after if/while makes the body empty",
    ),
];

/// rules that only run when turned on in settings (too noisy for every file)
pub const DEFAULT_OFF: &[&str] = &["float-equality", "magic-number"];

pub fn default_severity(code: &str) -> Option<Severity> {
    RULES.iter().find(|r| r.0 == code).map(|r| r.1)
}

/// Per-workspace rule settings: `code -> severity`, or None to turn a rule off.
#[derive(Clone, Debug, Default)]
pub struct RuleConfig {
    pub overrides: HashMap<String, Option<Severity>>,
}

impl RuleConfig {
    /// set one rule from a setting value: off, error, warning, info or hint
    pub fn set(&mut self, code: &str, value: &str) -> bool {
        let s = match value.to_ascii_lowercase().as_str() {
            "off" | "none" => None,
            "error" => Some(Severity::Error),
            "warning" => Some(Severity::Warning),
            "info" | "information" => Some(Severity::Info),
            "hint" => Some(Severity::Hint),
            _ => return false,
        };
        self.overrides.insert(code.to_string(), s);
        true
    }

    /// apply severities and `// uc-ignore` comments
    pub fn apply(&self, text: &str, ds: Vec<Diag>) -> Vec<Diag> {
        let ignores = Ignores::new(text);
        ds.into_iter()
            .filter_map(|mut d| {
                match self.overrides.get(d.code) {
                    Some(o) => d.severity = (*o)?,
                    None if DEFAULT_OFF.contains(&d.code) => return None,
                    None => {}
                }
                if ignores.ignored(text, d.span.start, d.code) {
                    return None;
                }
                Some(d)
            })
            .collect()
    }
}

/// `// uc-ignore code[,code]` silences the same line and the next; `// uc-ignore-file code`
/// the whole file; no code means every rule.
struct Ignores {
    lines: Vec<(u32, Vec<String>)>,
    file: Option<Vec<String>>,
}

impl Ignores {
    fn new(text: &str) -> Self {
        let mut lines = vec![];
        let mut file = None;
        if !text.contains("uc-ignore") {
            return Ignores { lines, file };
        }
        for (ln, l) in text.lines().enumerate() {
            let Some(p) = l.find("uc-ignore") else {
                continue;
            };
            let rest = &l[p + "uc-ignore".len()..];
            let (whole, rest) = match rest.strip_prefix("-file") {
                Some(r) => (true, r),
                None => (false, rest),
            };
            let codes: Vec<String> = rest
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect();
            if whole {
                file.get_or_insert_with(Vec::new).extend(codes.clone());
                if codes.is_empty() {
                    file = Some(vec![]);
                }
            } else {
                lines.push((ln as u32, codes));
            }
        }
        Ignores { lines, file }
    }
    fn ignored(&self, text: &str, off: u32, code: &str) -> bool {
        if let Some(f) = &self.file {
            if f.is_empty() || f.iter().any(|c| c == code) {
                return true;
            }
        }
        if self.lines.is_empty() {
            return false;
        }
        let line = text.as_bytes()[..(off as usize).min(text.len())]
            .iter()
            .filter(|&&b| b == b'\n')
            .count() as u32;
        self.lines.iter().any(|(l, codes)| {
            (*l == line || *l + 1 == line) && (codes.is_empty() || codes.iter().any(|c| c == code))
        })
    }
}

// ---------------------------------------------------------------------------- helpers

/// edit distance where swapping two neighbouring letters counts as one edit
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        d[i][0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let c = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + c);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// pre-order walk of an expression tree
pub fn each_expr<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
    f(e);
    match e {
        Expr::Call { callee, args, .. } => {
            each_expr(callee, f);
            for a in args.iter().flatten() {
                each_expr(a, f);
            }
        }
        Expr::Member { obj, .. } => each_expr(obj, f),
        Expr::Index { obj, index, .. } => {
            each_expr(obj, f);
            each_expr(index, f);
        }
        Expr::Unary { expr, .. } => each_expr(expr, f),
        Expr::Binary { lhs, rhs, .. } => {
            each_expr(lhs, f);
            each_expr(rhs, f);
        }
        Expr::Ternary { cond, a, b, .. } => {
            each_expr(cond, f);
            each_expr(a, f);
            each_expr(b, f);
        }
        Expr::New {
            outer,
            class,
            template,
            ..
        } => {
            for o in outer.iter().flatten() {
                each_expr(o, f);
            }
            each_expr(class, f);
            if let Some(t) = template {
                each_expr(t, f);
            }
        }
        Expr::MetaCast { expr, .. } => each_expr(expr, f),
        _ => {}
    }
}

/// every expression directly inside a statement list (recursing into nested statements)
pub fn each_stmt_expr<'a>(stmts: &'a [Stmt], f: &mut dyn FnMut(&'a Expr)) {
    for s in stmts {
        each_stmt(s, &mut |s| match s {
            Stmt::Expr(e) => each_expr(e, f),
            Stmt::If { cond, .. } | Stmt::While { cond, .. } | Stmt::Assert { cond, .. } => {
                each_expr(cond, f)
            }
            Stmt::DoUntil { cond: Some(c), .. } => each_expr(c, f),
            Stmt::For {
                init, cond, step, ..
            } => {
                for e in [init, cond, step].into_iter().flatten() {
                    each_expr(e, f);
                }
            }
            Stmt::ForEach { iter, .. } => each_expr(iter, f),
            Stmt::Switch { expr, .. } => each_expr(expr, f),
            Stmt::Case { value: Some(v), .. } | Stmt::Return { value: Some(v), .. } => {
                each_expr(v, f)
            }
            Stmt::Goto { label, .. } => each_expr(label, f),
            _ => {}
        });
    }
}

/// an if-branch that switches itself off: it changes state, destroys the actor, or assigns a
/// variable its condition tests (`if (X == None) X = Spawn(...)`), so it does not run every frame
/// `text` (lower case) assigns `name`: `name = ...` / `name += ...`, not `name == ...`
fn assigns_in_text(text: &str, name: &str) -> bool {
    let b = text.as_bytes();
    let mut st = 0;
    while let Some(p) = text[st..].find(name) {
        let a = st + p;
        let e = a + name.len();
        st = e;
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        if (a > 0 && (word(b[a - 1]) || b[a - 1] == b'.')) || (e < b.len() && word(b[e])) {
            continue;
        }
        let rest = text[e..].trim_start();
        let op = rest.as_bytes();
        if op.len() >= 2 && op[0] == b'=' && op[1] != b'=' {
            return true;
        }
        if op.len() >= 2 && matches!(op[0], b'+' | b'-' | b'*' | b'/') && op[1] == b'=' {
            return true;
        }
    }
    false
}

/// `callee_body` gives the lower-case body text of a called function (one level deep), so a call
/// that sets the tested variable counts like an assignment in the branch
fn one_shot(cond: &Expr, branch: &Stmt, callee_body: &dyn Fn(&Expr) -> Option<String>) -> bool {
    let mut names: HashSet<String> = HashSet::new();
    each_expr(cond, &mut |e| match e {
        Expr::Ident(i) | Expr::Member { name: i, .. } => {
            names.insert(i.lower());
        }
        _ => {}
    });
    // change detection: `if (X != LastX)` runs only when something changed
    if names
        .iter()
        .any(|n| n.starts_with("last") || n.starts_with("old") || n.starts_with("prev"))
    {
        return true;
    }
    let mut hit = false;
    each_stmt_expr(std::slice::from_ref(branch), &mut |x| match x {
        Expr::Call { callee, .. } => {
            if let Some(n) = callee_name(callee) {
                let l = n.lower();
                // SetHidden(false) under `if (bHidden)`
                if l == "gotostate"
                    || l == "destroy"
                    || (l.starts_with("set")
                        && names
                            .iter()
                            .any(|c| c.trim_start_matches('b') == &l[3..] || *c == l[3..]))
                {
                    hit = true;
                }
            }
        }
        Expr::Binary { op, lhs, .. } if is_assign(op) => {
            if let Some(r) = root_ident(lhs) {
                if names.contains(&r.lower()) {
                    hit = true;
                }
            }
        }
        _ => {}
    });
    if !hit {
        // a call that always runs in the branch and sets the tested variable (one level deep)
        each_steady_expr(std::slice::from_ref(branch), &mut |x| {
            if let Expr::Call { callee, .. } = x {
                if !hit {
                    if let Some(body) = callee_body(callee) {
                        hit = names.iter().any(|n| assigns_in_text(&body, n));
                    }
                }
            }
        });
    }
    hit
}

/// like each_stmt_expr, but only expressions that run every time the list runs: if-branches and
/// switch cases are left out (a per-frame function calling `Died()` under `if (Health <= 0)` does
/// not make Died per-frame), loop bodies are kept
fn each_steady_expr<'a>(stmts: &'a [Stmt], f: &mut dyn FnMut(&'a Expr)) {
    for s in stmts {
        match s {
            Stmt::If { cond, .. } => each_expr(cond, f),
            Stmt::Switch { expr, .. } => each_expr(expr, f),
            Stmt::Block(b) => each_steady_expr(&b.stmts, f),
            Stmt::While { cond, body, .. } => {
                each_expr(cond, f);
                each_steady_expr(std::slice::from_ref(&**body), f);
            }
            Stmt::DoUntil { cond, body, .. } => {
                if let Some(c) = cond {
                    each_expr(c, f);
                }
                each_steady_expr(std::slice::from_ref(&**body), f);
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                ..
            } => {
                for e in [init, cond, step].into_iter().flatten() {
                    each_expr(e, f);
                }
                each_steady_expr(std::slice::from_ref(&**body), f);
            }
            Stmt::ForEach { iter, body, .. } => {
                each_expr(iter, f);
                each_steady_expr(std::slice::from_ref(&**body), f);
            }
            other => each_stmt_expr(std::slice::from_ref(other), f),
        }
    }
}

/// pre-order walk of statements
pub fn each_stmt<'a>(s: &'a Stmt, f: &mut dyn FnMut(&'a Stmt)) {
    f(s);
    match s {
        Stmt::Block(b) => {
            for x in &b.stmts {
                each_stmt(x, f);
            }
        }
        Stmt::If { then, els, .. } => {
            each_stmt(then, f);
            if let Some(e) = els {
                each_stmt(e, f);
            }
        }
        Stmt::While { body, .. }
        | Stmt::DoUntil { body, .. }
        | Stmt::For { body, .. }
        | Stmt::ForEach { body, .. } => each_stmt(body, f),
        Stmt::Switch { body, .. } => {
            for x in body {
                each_stmt(x, f);
            }
        }
        _ => {}
    }
}

pub(crate) fn is_assign_op(op: &str) -> bool {
    is_assign(op)
}

fn is_assign(op: &str) -> bool {
    matches!(
        op,
        "=" | "+=" | "-=" | "*=" | "/=" | "$=" | "@=" | "|=" | "&=" | "%="
    )
}

/// the variable at the root of `a.b[c].d`
/// a condition seen so far in the function restricts the code to one side of the network
fn net_guarded(guards: &str) -> bool {
    ["role", "authority", "netmode", "islocal", "isserver", "isclient", "bnetowner", "worldinfo.game!=none", "game)!=none"]
        .iter()
        .any(|g| guards.contains(g))
}

fn root_ident(e: &Expr) -> Option<&Ident> {
    match e {
        Expr::Ident(i) => Some(i),
        Expr::Member { obj, .. } | Expr::Index { obj, .. } => root_ident(obj),
        _ => None,
    }
}

/// name of a called function: `Foo(...)` or `x.Foo(...)`
fn callee_name(callee: &Expr) -> Option<&Ident> {
    match callee {
        Expr::Ident(i) => Some(i),
        Expr::Member { name, .. } => Some(name),
        _ => None,
    }
}

fn terminates(s: &Stmt) -> bool {
    match s {
        Stmt::Return { .. }
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Goto { .. }
        | Stmt::Stop(_) => true,
        Stmt::Block(b) => b
            .stmts
            .iter()
            .rev()
            .find(|x| !matches!(x, Stmt::Empty(_)))
            .map(terminates)
            .unwrap_or(false),
        Stmt::If {
            then, els: Some(e), ..
        } => terminates(then) && terminates(e),
        _ => false,
    }
}

/// every path ends in a return (or an endless loop)
fn returns(stmts: &[Stmt]) -> bool {
    let Some(last) = stmts
        .iter()
        .rev()
        .find(|x| !matches!(x, Stmt::Empty(_) | Stmt::Label(_)))
    else {
        return false;
    };
    match last {
        Stmt::Return { .. } | Stmt::Goto { .. } | Stmt::Stop(_) | Stmt::Error(_) => true,
        Stmt::Block(b) => returns(&b.stmts),
        Stmt::If {
            then, els: Some(e), ..
        } => returns(std::slice::from_ref(then)) && returns(std::slice::from_ref(e)),
        Stmt::While { cond, .. } => is_true(cond),
        Stmt::For { cond: None, .. } => true,
        Stmt::Switch { body, .. } => body
            .iter()
            .any(|s| matches!(s, Stmt::Case { value: None, .. })),
        Stmt::Expr(Expr::Macro(_)) => true,
        _ => false,
    }
}

fn is_true(e: &Expr) -> bool {
    matches!(e, Expr::Lit(Lit::Bool, _)) // literal `true` (false loops are not loops)
}

const LIFECYCLE: &[&str] = &[
    "prebeginplay",
    "postbeginplay",
    "postnetbeginplay",
    "postinitanimtree",
    "destroyed",
    "reset",
    "replicatedevent",
];

const HOT_ROOTS: &[&str] = &[
    "tick",
    "playertick",
    "playermove",
    "processmove",
    "drawhud",
    "postrender",
    "calcview",
    "calccamera",
    "getplayerviewpoint",
    "updaterotation",
    "processviewrotation",
    "playerinput",
];

/// Actor fields that must go through a setter (field, setter)
const ACTOR_SETTERS: &[(&str, &str)] = &[
    ("location", "SetLocation"),
    ("rotation", "SetRotation"),
    ("physics", "SetPhysics"),
    ("base", "SetBase"),
    ("owner", "SetOwner"),
    ("bhidden", "SetHidden"),
    ("drawscale", "SetDrawScale"),
    ("drawscale3d", "SetDrawScale3D"),
    ("bcollideactors", "SetCollision"),
    ("bblockactors", "SetCollision"),
];

/// timer functions: (name, index of the name argument, index of the object argument)
const TIMER_FUNCS: &[(&str, usize, usize)] = &[
    ("settimer", 2, 3),
    ("cleartimer", 0, 1),
    ("istimeractive", 0, 1),
    ("pausetimer", 1, 2),
    ("istimerpaused", 0, 1),
    ("gettimercount", 0, 1),
    ("gettimerrate", 0, 1),
    ("getremainingtimefortimer", 0, 1),
    ("modifytimertimedilation", 0, 2),
    ("resettimertimedilation", 0, 1),
];

const EXPENSIVE: &[&str] = &[
    "dynamicloadobject",
    "findobject",
    "consolecommand",
    "saveconfig",
    "staticsaveconfig",
];

struct FnCx<'a> {
    decl: Option<&'a FuncDecl>,
    lname: String,
    state: Option<String>,
    state_code: bool,
    hot: bool,
    guards: String,
    writes: Vec<u32>,
    /// loop nesting depth at the current statement
    loops: u32,
    /// span of the current expression statement (a call that is the whole statement discards its result)
    stmt_expr: Span,
    /// the enclosing if/else limits this code to clients (Some(true)) or the server (Some(false))
    side: Option<bool>,
}

pub struct Linter<'w> {
    ws: &'w Workspace,
    fid: FileId,
    class: String,
    text: std::sync::Arc<str>,
    occ: HashMap<u32, Occ>,
    out: Vec<Diag>,
    is_actor: bool,
    server_only: bool,
    repl_vars: HashSet<String>,
    /// how many classes in the family (ancestors + subclasses) define each function name
    defs: HashMap<String, usize>,
    /// numeric const values of the class chain (value bits -> const name; None when ambiguous)
    consts: HashMap<u64, Option<String>>,
    /// defaultproperties blocks
    default_spans: Vec<Span>,
    /// class -> its ancestors and descendants (state lookups walk the whole tree)
    family: std::cell::RefCell<HashMap<String, std::rc::Rc<Vec<FileId>>>>,
    /// file text in lower case without whitespace (built on first use)
    ltext: std::cell::OnceCell<String>,
    /// functions of this file that can run on a client (built on first use)
    client_reach: std::cell::OnceCell<HashSet<String>>,
    /// binary operator overloads visible here: op -> (left, right, result)
    operators: std::cell::OnceCell<HashMap<String, Vec<(Ty, Ty, Ty)>>>,
}

impl Workspace {
    /// all lint diagnostics for a file (on top of [`Workspace::diagnostics`]' resolver checks)
    pub fn lint(&self, fid: FileId) -> Vec<Diag> {
        let mut occ = HashMap::new();
        if self.wants_lint(fid) {
            self.occurrences(fid, None, &mut |o| {
                occ.insert(o.span.start, o);
            });
        }
        self.lint_with(fid, occ)
    }

    /// lint rules apply to this file (a class outside the stock packages)
    pub fn wants_lint(&self, fid: FileId) -> bool {
        // a class shadowed by another file of the same name resolves against that one: skip it
        self.class_of(fid)
            .map(|c| !c.lname.is_empty() && self.class_file(&c.lname) == Some(fid))
            .unwrap_or(false)
            && (self.lint_stock || !self.is_engine_file(fid))
    }

    /// lint with the file's occurrences already computed (keyed by span start)
    pub fn lint_with(&self, fid: FileId, occ: HashMap<u32, Occ>) -> Vec<Diag> {
        if !self.wants_lint(fid) {
            return vec![];
        }
        let c = self.class_of(fid).unwrap();
        let class = c.lname.clone();
        let is_actor = self.is_subclass(&class, "actor");
        let server_only = [
            "gameinfo",
            "mutator",
            "aicontroller",
            "gamerules",
            "accesscontrol",
            "broadcasthandler",
        ]
        .iter()
        .any(|b| self.is_subclass(&class, b));
        let mut l = Linter {
            ws: self,
            fid,
            class,
            text: self.file(fid).text.clone(),
            occ,
            out: vec![],
            is_actor,
            server_only,
            repl_vars: HashSet::new(),
            defs: HashMap::new(),
            consts: HashMap::new(),
            default_spans: vec![],
            family: Default::default(),
            ltext: Default::default(),
            client_reach: Default::default(),
            operators: Default::default(),
        };
        l.run();
        // `i <= A.Length` is reported (with its fix) by index-out-of-range; drop the range copy
        let oob: HashSet<u32> = l.out.iter().filter(|d| d.code == "index-out-of-range").map(|d| d.span.start).collect();
        if !oob.is_empty() {
            l.out.retain(|d| !(d.code == "index-range" && oob.contains(&d.span.start)));
        }
        l.out
    }
}

impl Workspace {
    /// static type of an expression in `fid` (for refactors such as extract local)
    pub fn expr_type(&self, fid: FileId, e: &Expr) -> Option<Ty> {
        let mut occ = HashMap::new();
        self.occurrences(fid, Some(e.span()), &mut |o| {
            occ.insert(o.span.start, o);
        });
        let class = self.class_of(fid)?.lname.clone();
        let l = Linter {
            ws: self,
            fid,
            class,
            text: self.file(fid).text.clone(),
            occ,
            out: vec![],
            is_actor: false,
            server_only: false,
            repl_vars: HashSet::new(),
            defs: HashMap::new(),
            consts: HashMap::new(),
            default_spans: vec![],
            family: Default::default(),
            ltext: Default::default(),
            client_reach: Default::default(),
            operators: Default::default(),
        };
        l.ty(e)
    }
}

impl<'w> Linter<'w> {
    fn push(&mut self, span: Span, code: &'static str, msg: impl Into<String>) {
        let sev = default_severity(code).unwrap_or(Severity::Warning);
        let mut d = Diag {
            span,
            severity: sev,
            msg: msg.into(),
            unnecessary: false,
            code,
            fix: None,
            notes: vec![],
            related: vec![],
        };
        if matches!(
            code,
            "unused-local"
                | "unreachable"
                | "unused-private"
                | "unused-var"
                | "unused-function"
                | "unused-param"
                | "unused-state"
                | "dead-store"
                | "write-only-var"
                | "redundant-cast"
        ) {
            d.unnecessary = true;
        }
        if let Some(e) = crate::explain::explain(code) {
            d.notes.push(format!("note: {}", e.why));
            d.notes.push(format!("help: {}", e.help));
        }
        self.out.push(d);
    }
    /// add a labelled secondary location to the last diagnostic
    fn related(&mut self, f: FileId, span: Span, label: impl Into<String>) {
        if let Some(d) = self.out.last_mut() {
            d.related.push((f, span, label.into()));
        }
    }
    /// add a specific note before the generic ones
    fn note(&mut self, text: impl Into<String>) {
        if let Some(d) = self.out.last_mut() {
            d.notes.insert(0, format!("note: {}", text.into()));
        }
    }
    /// report with a quick fix
    fn push_fix(
        &mut self,
        span: Span,
        code: &'static str,
        msg: impl Into<String>,
        title: impl Into<String>,
        edits: Vec<(Span, String)>,
    ) {
        self.push(span, code, msg);
        self.out.last_mut().unwrap().fix = Some(Fix {
            title: title.into(),
            edits,
        });
    }
    /// the delegate declaration behind a delegate property or `var delegate<X> V`
    fn delegate_of(&self, s: Option<Sym>) -> Option<(FileId, usize)> {
        match s? {
            Sym::Func(f, i) => {
                let fs = self.ws.class_of(f)?.funcs.get(i as usize)?;
                (fs.kind == FuncKind::Delegate).then_some((f, i as usize))
            }
            Sym::Var(f, i) => {
                let c = self.ws.class_of(f)?;
                if let TypeRef::Delegate { class, func, .. } = &c.vars.get(i as usize)?.ty {
                    let owner = class
                        .as_ref()
                        .map(|x| x.lower())
                        .unwrap_or_else(|| c.lname.clone());
                    return self.ws.find_func(&owner, None, &func.lower());
                }
                None
            }
            _ => None,
        }
    }
    /// handler must match the delegate's parameters and return type
    fn check_delegate(&mut self, at: Span, d: (FileId, usize), h: (FileId, usize)) {
        let (dc, hc) = (
            self.ws.class_of(d.0).unwrap(),
            self.ws.class_of(h.0).unwrap(),
        );
        let (df, hf) = (&dc.funcs[d.1], &hc.funcs[h.1]);
        if hf.kind == FuncKind::Delegate && hf.lname == df.lname {
            return; // assigning the delegate to itself / its default
        }
        let ty =
            |owner: &str, t: &Option<TypeRef>| t.as_ref().map(|t| self.ws.resolve_type(owner, t));
        let mut why = None;
        if df.params.len() != hf.params.len() {
            why = Some(format!(
                "{} takes {} parameters, {} takes {}",
                df.name,
                df.params.len(),
                hf.name,
                hf.params.len()
            ));
        } else {
            for (a, b) in df.params.iter().zip(&hf.params) {
                let (ta, tb) = (
                    self.ws.resolve_type(&dc.lname, &a.ty),
                    self.ws.resolve_type(&hc.lname, &b.ty),
                );
                if ta != tb && ta != Ty::Unknown && tb != Ty::Unknown {
                    why = Some(format!(
                        "parameter {} is {} in {} but {} in {}",
                        a.name,
                        self.ws.ty_name(&ta),
                        df.name,
                        self.ws.ty_name(&tb),
                        hf.name
                    ));
                    break;
                }
            }
            let (ra, rb) = (ty(&dc.lname, &df.ret), ty(&hc.lname, &hf.ret));
            if why.is_none() && ra != rb && ra != Some(Ty::Unknown) && rb != Some(Ty::Unknown) {
                why = Some(format!(
                    "{} returns {} but {} returns {}",
                    df.name,
                    ra.map(|t| self.ws.ty_name(&t)).unwrap_or("nothing".into()),
                    hf.name,
                    rb.map(|t| self.ws.ty_name(&t)).unwrap_or("nothing".into())
                ));
            }
        }
        if let Some(w) = why {
            let (dspan, hspan) = (df.name_span, hf.name_span);
            self.push(
                at,
                "delegate-signature",
                format!("{} does not match delegate {}: {}", hf.name, df.name, w),
            );
            self.related(d.0, dspan, "delegate declared here");
            self.related(h.0, hspan, "handler declared here");
        }
    }
    /// class, ancestors and subclasses
    fn family(&self, class: &str) -> Vec<FileId> {
        let mut v = self.ws.chain(class);
        v.extend(self.ws.descendants(class));
        v
    }
    /// report an unknown name literal, offering the closest known name
    fn push_suggest(
        &mut self,
        sp: Span,
        code: &'static str,
        msg: String,
        got: &str,
        names: Vec<String>,
    ) {
        let gl = got.to_ascii_lowercase();
        let best = names
            .into_iter()
            .filter(|n| n.len().abs_diff(gl.len()) <= 2)
            .map(|n| (edit_distance(&n.to_ascii_lowercase(), &gl), n))
            .filter(|(d, _)| *d <= 2 && *d < gl.len() / 2 + 1)
            .min_by_key(|(d, _)| *d);
        match best {
            Some((_, n)) => self.push_fix(
                sp,
                code,
                format!("{} (did you mean '{}'?)", msg, n),
                format!("Change to '{}'", n),
                vec![(sp, format!("'{}'", n))],
            ),
            None => self.push(sp, code, msg),
        }
    }
    /// leading whitespace of the line holding `off`
    fn indent_at(&self, off: u32) -> String {
        let ls = self.text[..off as usize]
            .rfind('\n')
            .map(|x| x + 1)
            .unwrap_or(0);
        self.text[ls..]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect()
    }
    fn nl(&self) -> &'static str {
        if self.text.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        }
    }
    /// wrap the one-line statement containing `e` in `if (e != None) { ... }`
    fn none_guard(&self, e: Span) -> Option<(Span, String)> {
        let text = &self.text;
        let ls = text[..e.start as usize]
            .rfind('\n')
            .map(|x| x + 1)
            .unwrap_or(0);
        let le = text[e.end as usize..]
            .find('\n')
            .map(|x| e.end as usize + x)
            .unwrap_or(text.len());
        let line = text[ls..le].trim_end_matches('\r');
        let indent: String = line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let stmt = line.trim();
        let low = stmt.to_ascii_lowercase();
        let starts_kw = [
            "return", "if ", "if(", "for ", "for(", "while", "foreach", "else", "case ", "local ",
            "switch", "do", "until", "}", "{", "default",
        ]
        .iter()
        .any(|k| low.starts_with(k));
        if starts_kw
            || !stmt.ends_with(';')
            || stmt.matches(';').count() != 1
            || stmt.contains("//")
            || stmt.contains('"')
        {
            return None;
        }
        let expr = &text[e.start as usize..e.end as usize];
        if expr.contains('\n') {
            return None;
        }
        let nl = self.nl();
        let start = ls + indent.len();
        Some((
            Span::new(start as u32, (ls + line.len()) as u32),
            format!(
                "if ({} != None){nl}{i}{{{nl}{i}\t{}{nl}{i}}}",
                expr,
                stmt,
                nl = nl,
                i = indent
            ),
        ))
    }
    /// span of the whole line(s) covering `s`, including the line break
    fn line_span(&self, s: Span) -> Span {
        let a = self.text[..s.start as usize]
            .rfind('\n')
            .map(|x| x + 1)
            .unwrap_or(0);
        let b = self.text[s.end as usize..]
            .find('\n')
            .map(|x| s.end as usize + x + 1)
            .unwrap_or(self.text.len());
        Span::new(a as u32, b as u32)
    }
    fn src(&self, s: Span) -> &str {
        self.text
            .get(s.start as usize..s.end as usize)
            .unwrap_or("")
    }
    /// source text for comparing expressions: whitespace dropped and identifiers lower-cased,
    /// but string literals kept as written (string `==` is case-sensitive, appStrcmp)
    fn norm(&self, s: Span) -> String {
        let mut out = String::new();
        let mut in_str = false;
        let mut esc = false;
        for c in self.src(s).chars() {
            if in_str {
                out.push(c);
                if esc {
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    in_str = false;
                }
            } else if c == '"' {
                in_str = true;
                out.push(c);
            } else if !c.is_whitespace() {
                out.push(c.to_ascii_lowercase());
            }
        }
        out
    }
    fn occ_of(&self, e: &Expr) -> Option<&Occ> {
        match e {
            Expr::Ident(i) => self.occ.get(&i.span.start),
            Expr::Member { name, .. } => self.occ.get(&name.span.start),
            Expr::Call { callee, .. } => self.occ_of(callee),
            _ => None,
        }
    }
    fn sym(&self, e: &Expr) -> Option<&Sym> {
        self.occ_of(e).and_then(|o| o.sym.as_ref())
    }
    fn fsym(&self, s: &Sym) -> Option<(&'w FuncSym, &'w str)> {
        match s {
            Sym::Func(f, i) => {
                let c = self.ws.class_of(*f)?;
                Some((c.funcs.get(*i as usize)?, c.lname.as_str()))
            }
            _ => None,
        }
    }
    fn ty(&self, e: &Expr) -> Option<Ty> {
        match e {
            Expr::Lit(l, _) => match l {
                Lit::Int => Some(Ty::Int),
                Lit::Float => Some(Ty::Float),
                Lit::Str => Some(Ty::Str),
                Lit::Name => Some(Ty::Name),
                Lit::Bool => Some(Ty::Bool),
                Lit::None => Some(Ty::None),
                Lit::Class { class, .. } => Some(Ty::Class(Some(class.lower()))),
                Lit::Object { class, .. } => Some(Ty::Object(class.lower())),
            },
            Expr::Self_(_) => Some(Ty::Object(self.class.clone())),
            Expr::Call { callee, .. } => match self.sym(callee) {
                Some(Sym::Class(f)) => self.ws.class_of(*f).map(|c| Ty::Object(c.lname.clone())),
                _ => self.occ_of(callee).and_then(|o| o.ty.clone()),
            },
            Expr::Ident(_) | Expr::Member { .. } => self.occ_of(e).and_then(|o| o.ty.clone()),
            Expr::Index { obj, .. } => match self.ty(obj)? {
                Ty::Array(i) => Some(*i),
                t => Some(t),
            },
            Expr::Binary { op, lhs, rhs, .. } => match op.as_str() {
                "==" | "!=" | "<" | ">" | "<=" | ">=" | "~=" | "&&" | "||" | "^^" => Some(Ty::Bool),
                "$" | "@" => Some(Ty::Str),
                _ => {
                    let (a, b) = (self.ty(lhs), self.ty(rhs));
                    self.operator_result(op, a.as_ref(), b.as_ref())
                }
            },
            Expr::Unary { expr, op, .. } => {
                if op == "!" {
                    Some(Ty::Bool)
                } else {
                    self.ty(expr)
                }
            }
            _ => None,
        }
    }
    /// result type of `a op b` from the declared operator overloads (`vector * float` is a
    /// vector); exact operand types first, then byte -> int -> float promotion
    fn operator_result(&self, op: &str, a: Option<&Ty>, b: Option<&Ty>) -> Option<Ty> {
        let table = self.operators.get_or_init(|| {
            let mut m: HashMap<String, Vec<(Ty, Ty, Ty)>> = HashMap::new();
            for f in self.ws.chain(&self.class) {
                let Some(c) = self.ws.class_of(f) else { continue };
                for fs in &c.funcs {
                    if fs.kind != FuncKind::Operator || fs.params.len() != 2 {
                        continue;
                    }
                    let Some(r) = &fs.ret else { continue };
                    let t = |x: &TypeRef| self.ws.resolve_type(&c.lname, x);
                    m.entry(fs.name.to_ascii_lowercase()).or_default().push((t(&fs.params[0].ty), t(&fs.params[1].ty), t(r)));
                }
            }
            m
        });
        let cands = table.get(&op.to_ascii_lowercase())?;
        let same = |x: &Ty, y: &Ty| match (x, y) {
            (Ty::Object(_), Ty::Object(_)) | (Ty::Object(_), Ty::None) | (Ty::Class(_), Ty::Class(_)) => true,
            (Ty::Enum(..), Ty::Byte) | (Ty::Byte, Ty::Enum(..)) => true,
            _ => std::mem::discriminant(x) == std::mem::discriminant(y) && (!matches!(x, Ty::Struct(..)) || x == y),
        };
        let rank = |t: &Ty| match t {
            Ty::Byte | Ty::Enum(..) => Some(0),
            Ty::Int => Some(1),
            Ty::Float => Some(2),
            _ => None,
        };
        let fits = |param: &Ty, arg: &Ty| same(param, arg) || matches!((rank(arg), rank(param)), (Some(x), Some(y)) if x <= y);
        match (a, b) {
            (Some(a), Some(b)) => {
                if let Some(c) = cands.iter().find(|c| same(&c.0, a) && same(&c.1, b)) {
                    return Some(c.2.clone());
                }
                // the closest promotion: the candidate with the smallest operand ranks
                cands
                    .iter()
                    .filter(|c| fits(&c.0, a) && fits(&c.1, b))
                    .min_by_key(|c| rank(&c.0).unwrap_or(9) + rank(&c.1).unwrap_or(9))
                    .map(|c| c.2.clone())
            }
            _ => {
                // unknown operand: only an answer all overloads agree on
                let first = &cands.first()?.2;
                cands.iter().all(|c| &c.2 == first).then(|| first.clone())
            }
        }
    }

    fn name_lit(&self, e: &Expr) -> Option<(String, Span)> {
        if let Expr::Lit(Lit::Name, s) = e {
            let t = self.src(*s).trim_matches('\'').to_string();
            return Some((t, *s));
        }
        None
    }
    /// any function with this name in the class, its ancestors or subclasses (any state)
    fn func_anywhere(&self, class: &str, l: &str) -> Option<&'w FuncSym> {
        let mut files = self.ws.chain(class);
        if files.is_empty() {
            return Some(&EMPTY_FUNC); // unknown class: don't report
        }
        files.extend(self.ws.descendants(class));
        for f in files {
            if let Some(c) = self.ws.class_of(f) {
                if let Some(fs) = c.funcs.iter().find(|x| x.lname == l) {
                    return Some(fs);
                }
            }
        }
        None
    }
    /// a client-side write that mirrors the server: the same assignment appears elsewhere in the
    /// class (the server runs it too), or the value comes only from replicated state and literals
    fn client_mirror(&self, lhs: &Expr, rhs: &Expr) -> bool {
        let stmt = format!("{}={};", self.norm(lhs.span()), self.norm(rhs.span()));
        if self.ltext().matches(stmt.as_str()).count() >= 2 {
            return true;
        }
        let mut only_repl = true;
        let mut any = false;
        each_expr(rhs, &mut |x| match x {
            Expr::Call { .. } => only_repl = false,
            Expr::Ident(i) => match self.sym(x) {
                Some(Sym::Var(..)) => {
                    any = true;
                    if !self.repl_vars.contains(&i.lower()) {
                        only_repl = false;
                    }
                }
                Some(Sym::Local { .. }) => only_repl = false,
                _ => {}
            },
            _ => {}
        });
        any && only_repl
    }

    /// functions of this class a client can reach: client RPCs and simulated events or
    /// overrides the engine calls, then simulated functions they call outside server-only
    /// branches. A simulated function only server code calls never runs on a client.
    fn client_reachable(&self, lname: &str) -> bool {
        self.client_reach
            .get_or_init(|| {
                let file = self.ws.parsed(self.fid);
                let funcs: Vec<&FuncDecl> = crate::diag::all_funcs(&file).into_iter().map(|(f, _)| f).collect();
                let parent = self.ws.class_of(self.fid).and_then(|c| c.parent.clone()).map(|p| p.to_ascii_lowercase());
                let mut reach: HashSet<String> = HashSet::new();
                for fd in &funcs {
                    let n = fd.name.lower();
                    let sim = fd.has("simulated") && !fd.has("server");
                    let inherited = parent.as_ref().is_some_and(|p| self.ws.find_func(p, None, &n).is_some());
                    if fd.has("client") || sim && (matches!(fd.kind, FuncKind::Event) || inherited || self.ws.ident_file_count(&n) > 1) {
                        reach.insert(n);
                    }
                }
                loop {
                    let mut grew = false;
                    for fd in &funcs {
                        if !reach.contains(&fd.name.lower()) {
                            continue;
                        }
                        let Some(b) = &fd.body else { continue };
                        let mut server_part: Vec<Span> = vec![];
                        for st in &b.stmts {
                            each_stmt(st, &mut |x| {
                                if let Stmt::If { cond, then, .. } = x {
                                    let t = self.norm(cond.span());
                                    if (t.contains("role_authority") && !t.contains("role<role_authority") && !t.contains("role!=role_authority"))
                                        || t.contains("isserver")
                                        || t.contains("nm_dedicatedserver")
                                        || t.contains("worldinfo.game!=none")
                                    {
                                        server_part.push(then.span());
                                    }
                                }
                            });
                        }
                        let mut found = vec![];
                        each_stmt_expr(&b.stmts, &mut |e| {
                            if let Expr::Call { callee, .. } = e {
                                if let Expr::Ident(i) = &**callee {
                                    let sp = e.span();
                                    if !server_part.iter().any(|o| o.start <= sp.start && sp.end <= o.end) {
                                        found.push(i.lower());
                                    }
                                }
                            }
                        });
                        for n in found {
                            if funcs.iter().any(|f| f.name.lower() == n && f.has("simulated")) && reach.insert(n) {
                                grew = true;
                            }
                        }
                    }
                    if !grew {
                        break;
                    }
                }
                reach
            })
            .contains(lname)
    }

    /// the class (or a parent) sets bOnlyRelevantToOwner: only the owning client ever has it
    fn owner_only(&self) -> bool {
        self.ws.chain(&self.class).iter().any(|f| {
            let t: String = self.ws.file(*f).text.to_ascii_lowercase().split_whitespace().collect();
            t.contains("bonlyrelevanttoowner=true")
        })
    }

    fn ltext(&self) -> &str {
        self.ltext
            .get_or_init(|| self.text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase())
    }
    fn state_anywhere(&self, class: &str, l: &str) -> Vec<FileId> {
        let fam = self.family.borrow().get(class).cloned();
        let fam = fam.unwrap_or_else(|| {
            let mut files = self.ws.chain(class);
            files.extend(self.ws.descendants(class));
            let rc = std::rc::Rc::new(files);
            self.family.borrow_mut().insert(class.to_string(), rc.clone());
            rc
        });
        fam.iter()
            .copied()
            .filter(|f| self.ws.class_of(*f).map(|c| c.state(l).is_some()).unwrap_or(false))
            .collect()
    }
    fn class_known(&self, class: &str) -> bool {
        self.ws.class(class).is_some()
    }

    // ------------------------------------------------------------------ driver
    fn run(&mut self) {
        let file = self.ws.parsed(self.fid);
        // replicated variables of this class and its ancestors
        for f in self.ws.chain(&self.class) {
            if let Some(c) = self.ws.class_of(f) {
                self.repl_vars.extend(c.replicated.iter().cloned());
            }
        }
        let mut fam = self.ws.chain(&self.class);
        fam.extend(self.ws.descendants(&self.class));
        for f in fam {
            if let Some(c) = self.ws.class_of(f) {
                for x in &c.funcs {
                    *self.defs.entry(x.lname.clone()).or_default() += 1;
                }
            }
        }
        // only this class's own consts: inherited engine consts (trace flags, ...) match too many literals
        for f in [self.fid] {
            if let Some(c) = self.ws.class_of(f) {
                for k in &c.consts {
                    if let Ok(v) = k.value.trim().trim_end_matches(['f', 'F']).parse::<f64>() {
                        if v.abs() > 2.0 && v.fract() == 0.0 || v.fract() != 0.0 && v.abs() > 0.0 {
                            self.consts
                                .entry(v.to_bits())
                                .and_modify(|e| {
                                    if e.as_deref() != Some(k.name.as_str()) {
                                        *e = None
                                    }
                                })
                                .or_insert(Some(k.name.clone()));
                        }
                    }
                }
            }
        }
        for it in &file.items {
            if let Item::Defaults(d) = it {
                self.default_spans.push(d.span);
            }
        }
        self.class_rules(&file);
        let hot = self.hot_functions(&file);
        for it in &file.items {
            match it {
                Item::Function(fd) => self.function(fd, None, &hot),
                Item::State(sd) => {
                    let st = sd.name.lower();
                    for fd in &sd.functions {
                        self.function(fd, Some(&st), &hot);
                    }
                    let mut cx = FnCx {
                        decl: None,
                        lname: String::new(),
                        state: Some(st.clone()),
                        state_code: true,
                        hot: false,
                        guards: String::new(),
                        writes: vec![],
                        loops: 0,
                        stmt_expr: Span::new(u32::MAX, u32::MAX),
                        side: None,
                    };
                    self.stmts(&sd.code, &mut cx);
                    self.state_loops(&sd.code);
                    self.flow(&sd.code, None);
                }
                Item::Defaults(d) => self.defaults(&d.entries),
                _ => {}
            }
        }
        self.unused_members();
        self.replication_audit(&file);
        self.structure_rules(&file);
        self.clone_rules();
        self.config_rules(&file);
        self.occurrence_rules();
    }

    /// functions reached every frame: engine per-frame events, fast looping timers, and
    /// same-file functions they call
    fn hot_functions(&self, file: &File) -> HashSet<String> {
        let funcs: Vec<(&FuncDecl, Option<String>)> = crate::diag::all_funcs(file);
        let mut hot: HashSet<String> = funcs
            .iter()
            .filter(|(f, _)| HOT_ROOTS.contains(&f.name.lower().as_str()))
            .map(|(f, _)| f.name.lower())
            .collect();
        // SetTimer(0.05, true, 'Foo')
        for (f, _) in &funcs {
            let Some(b) = &f.body else { continue };
            each_stmt_expr(&b.stmts, &mut |e| {
                if let Expr::Call { callee, args, .. } = e {
                    if callee_name(callee)
                        .map(|n| n.is("settimer"))
                        .unwrap_or(false)
                    {
                        let rate = args
                            .first()
                            .and_then(|a| a.as_ref())
                            .map(|a| self.src(a.span()).trim().parse::<f32>().unwrap_or(1.0))
                            .unwrap_or(1.0);
                        let looping = args
                            .get(1)
                            .and_then(|a| a.as_ref())
                            .map(|a| self.src(a.span()).trim().eq_ignore_ascii_case("true"))
                            .unwrap_or(false);
                        if rate < 0.1 && looping {
                            if let Some((n, _)) = args
                                .get(2)
                                .and_then(|a| a.as_ref())
                                .and_then(|a| self.name_lit(a))
                            {
                                hot.insert(n.to_ascii_lowercase());
                            }
                        }
                    }
                }
            });
        }
        let own: HashSet<String> = funcs.iter().map(|(f, _)| f.name.lower()).collect();
        for _ in 0..4 {
            let mut add = vec![];
            for (f, _) in &funcs {
                if !hot.contains(&f.name.lower()) {
                    continue;
                }
                let Some(b) = &f.body else { continue };
                each_steady_expr(&b.stmts, &mut |e| {
                    if let Expr::Call { callee, .. } = e {
                        if let Expr::Ident(i) = &**callee {
                            if own.contains(&i.lower()) && !hot.contains(&i.lower()) {
                                add.push(i.lower());
                            }
                        }
                    }
                });
            }
            if add.is_empty() {
                break;
            }
            hot.extend(add);
        }
        hot
    }

    // ------------------------------------------------------------------ class level
    fn class_rules(&mut self, file: &File) {
        let ws = self.ws;
        let Some(c) = ws.class_of(self.fid) else {
            return;
        };
        // inherited global functions for near-miss checks
        let mut inherited: Vec<&FuncSym> = vec![];
        if let Some(p) = &c.parent {
            for f in ws.chain(p) {
                if let Some(pc) = ws.class_of(f) {
                    inherited.extend(
                        pc.funcs
                            .iter()
                            .filter(|x| x.state.is_none() && !x.has("private") && !x.has("static")),
                    );
                }
            }
        }
        let inherited_names: HashSet<&str> = inherited.iter().map(|f| f.lname.as_str()).collect();
        for (i, f) in c.funcs.iter().enumerate() {
            match ws.overridden(self.fid, i) {
                Some((of, oi)) => {
                    let base = &ws.class_of(of).unwrap().funcs[oi];
                    let owner = &ws.class_of(of).unwrap().name;
                    // parameter types must match (UCC rejects other mismatches, but we report early);
                    // a private parent function is not overridden: UCC lets it be redefined freely
                    if base.params.len() == f.params.len() && !base.has("private") {
                        // "Redefinition differs only by return type"
                        let rt = |c: &str, r: &Option<TypeRef>| r.as_ref().map(|t| ws.resolve_type(c, t));
                        let (a, b) = (rt(&c.lname, &f.ret), rt(&ws.class_of(of).unwrap().lname, &base.ret));
                        let known = |t: &Option<Ty>| t.as_ref().map(|x| *x != Ty::Unknown).unwrap_or(true);
                        if a != b && known(&a) && known(&b) && base.kind == f.kind {
                            let show = |t: &Option<Ty>| t.as_ref().map(|x| ws.ty_name(x)).unwrap_or("nothing".into());
                            self.push(f.name_span, "override-params", format!("{}.{} returns {}, this override returns {}", owner, base.name, show(&b), show(&a)));
                        }
                        for (p, bp) in f.params.iter().zip(&base.params) {
                            let a = ws.resolve_type(&c.lname, &p.ty);
                            let b = ws.resolve_type(&ws.class_of(of).unwrap().lname, &bp.ty);
                            if a != b && a != Ty::Unknown && b != Ty::Unknown {
                                self.push(
                                    p.name_span,
                                    "override-params",
                                    format!(
                                        "{}.{} declares '{}' as {}, this override as {}",
                                        owner,
                                        base.name,
                                        bp.name,
                                        ws.ty_name(&b),
                                        ws.ty_name(&a)
                                    ),
                                );
                                self.related(
                                    of,
                                    bp.name_span,
                                    format!("declared as {} here", ws.ty_name(&b)),
                                );
                            }
                        }
                    }
                    if self.is_actor
                        && !self.server_only
                        && base.has("simulated")
                        && !f.has("simulated")
                        && !f.has("static")
                        && f.has_body
                    {
                        self.push(
                            f.name_span,
                            "dropped-simulated",
                            format!(
                                "{} overrides a simulated function but is not simulated",
                                f.name
                            ),
                        );
                        self.note(format!("{}.{} is simulated, so it also runs on clients; this override replaces it there with nothing", owner, base.name));
                        self.related(of, base.name_span, "simulated function overridden here");
                    }
                    if f.state.is_none() && LIFECYCLE.contains(&f.lname.as_str()) {
                        self.missing_super(file, f, of, oi);
                    }
                }
                None => {
                    if f.state.is_some()
                        || inherited.is_empty()
                        || f.lname.len() < 5
                        || f.has("private")
                        || f.has("static")
                    {
                        continue;
                    }
                    let max = 1;
                    let a = f.lname.as_str();
                    let near = inherited.iter().find(|b| {
                        let bb = b.lname.as_str();
                        // same first 3 letters (Get/Set pairs are different functions), no added prefix/suffix
                        a.get(..3) == bb.get(..3)
                            && (bb.len() as i64 - a.len() as i64).abs() <= max as i64
                            && !(a.starts_with(bb)
                                || bb.starts_with(a)
                                || a.ends_with(bb)
                                || bb.ends_with(a))
                            && edit_distance(bb, a) <= max
                    });
                    // an inserted capital letter starts a new word: a different function (AddDebugCText)
                    let new_word = near
                        .map(|b| {
                            let (x, y): (Vec<char>, Vec<char>) =
                                (f.name.chars().collect(), b.name.chars().collect());
                            let (long, short) = if x.len() > y.len() {
                                (&x, &y)
                            } else {
                                (&y, &x)
                            };
                            long.len() != short.len()
                                && long
                                    .iter()
                                    .zip(short.iter().chain(std::iter::once(&' ')))
                                    .find(|(p, q)| !p.eq_ignore_ascii_case(q))
                                    .map(|(p, _)| p.is_ascii_uppercase())
                                    .unwrap_or(false)
                        })
                        .unwrap_or(false);
                    if let Some(b) = near.filter(|_| !new_word) {
                        if !inherited_names.contains(a)
                            && !c.funcs.iter().any(|x| x.lname == b.lname)
                            && !a
                                .chars()
                                .last()
                                .map(|c| c.is_ascii_digit())
                                .unwrap_or(false)
                        {
                            let (bn, bspan) = (b.name.clone(), b.name_span);
                            let bfile = ws
                                .chain(c.parent.as_deref().unwrap_or(""))
                                .into_iter()
                                .find(|x| {
                                    ws.class_of(*x)
                                        .map(|k| {
                                            k.funcs
                                                .iter()
                                                .any(|q| q.name_span == bspan && q.lname == b.lname)
                                        })
                                        .unwrap_or(false)
                                });
                            self.push_fix(
                                f.name_span,
                                "near-miss-override",
                                format!(
                                    "'{}' does not override anything; did you mean '{}'?",
                                    f.name, bn
                                ),
                                format!("Rename to {}", bn),
                                vec![(f.name_span, bn.clone())],
                            );
                            if let Some(bf) = bfile {
                                self.related(bf, bspan, "inherited function with a similar name");
                            }
                        }
                    }
                }
            }
        }
        // config vars need a config class
        let has_config = ws.chain(&c.lname).iter().any(|f| {
            ws.class_of(*f)
                .map(|x| x.modifiers.iter().any(|m| m == "config"))
                .unwrap_or(false)
        });
        if !has_config {
            for v in &c.vars {
                if v.specs.iter().any(|s| s == "config" || s == "globalconfig") {
                    self.push(v.name_span, "config-class", format!("{} is config but {} has no config(...) file; it is never loaded or saved", v.name, c.name));
                }
            }
        }
        // repnotify vars that no ReplicatedEvent mentions
        if !c.modifiers.iter().any(|m| m == "native")
            && c.vars
                .iter()
                .any(|v| v.specs.iter().any(|s| s == "repnotify"))
        {
            let mut files = ws.chain(&c.lname);
            let desc = ws.descendants(&c.lname);
            if desc.len() <= 300 {
                files.extend(desc);
                let texts: Vec<String> = files
                    .iter()
                    .map(|f| ws.file(*f).text.to_ascii_lowercase())
                    .collect();
                for v in &c.vars {
                    if v.specs.iter().any(|s| s == "repnotify") {
                        let needle = format!("'{}'", v.lname);
                        // UTVehicle builds seat property names from TurretVarPrefix
                        // ("TurretLeft" + "FlashLocation") and handles them in its ReplicatedEvent
                        let by_prefix = texts.iter().any(|t| {
                            t.match_indices("turretvarprefix").any(|(i, _)| {
                                let rest = t[i + 15..]
                                    .trim_start()
                                    .trim_start_matches('=')
                                    .trim_start();
                                rest.strip_prefix('"')
                                    .and_then(|r| r.split('"').next())
                                    .map(|p| !p.is_empty() && v.lname.starts_with(p))
                                    .unwrap_or(false)
                            })
                        });
                        if !by_prefix && !texts.iter().any(|t| t.contains(&needle)) {
                            self.push(
                                v.name_span,
                                "repnotify-unhandled",
                                format!(
                                    "{} is repnotify but no ReplicatedEvent handles '{}'",
                                    v.name, v.name
                                ),
                            );
                        }
                    }
                }
            }
        }
        // unused private members
        if !c.funcs.iter().any(|f| f.has("private"))
            && !c
                .vars
                .iter()
                .any(|v| v.specs.iter().any(|s| s == "private"))
        {
            return;
        }
        let lt = self.text.to_ascii_lowercase();
        let count = |w: &str| -> usize {
            let b = lt.as_bytes();
            let mut n = 0;
            let mut s = 0;
            while let Some(p) = lt[s..].find(w) {
                let a = s + p;
                let e = a + w.len();
                let ok_l = a == 0 || !(b[a - 1].is_ascii_alphanumeric() || b[a - 1] == b'_');
                let ok_r = e >= b.len() || !(b[e].is_ascii_alphanumeric() || b[e] == b'_');
                if ok_l && ok_r {
                    n += 1;
                }
                s = e;
            }
            n
        };
        for f in &c.funcs {
            if f.has("private") && count(&f.lname) <= 1 {
                self.push(
                    f.name_span,
                    "unused-private",
                    format!("private function {} is never used", f.name),
                );
            }
        }
        for v in &c.vars {
            if v.specs.iter().any(|s| s == "private") && count(&v.lname) <= 1 {
                self.push(
                    v.name_span,
                    "unused-private",
                    format!("private variable {} is never used", v.name),
                );
            }
        }
    }

    fn missing_super(&mut self, file: &File, f: &FuncSym, of: FileId, oi: usize) {
        // the base must do something worth calling
        let bc = self.ws.class_of(of).unwrap();
        let base = &bc.funcs[oi];
        if !base.has_body || base.empty_body {
            return;
        }
        let Some((fd, _)) = crate::diag::all_funcs(file)
            .into_iter()
            .find(|(d, s)| d.name.lower() == f.lname && s.is_none())
        else {
            return;
        };
        let Some(b) = &fd.body else { return };
        let mut calls = false;
        each_stmt_expr(&b.stmts, &mut |e| {
            if let Expr::Member { obj, name, .. } = e {
                if matches!(**obj, Expr::Super { .. }) && name.lower() == f.lname {
                    calls = true;
                }
            }
        });
        if !calls {
            let args: Vec<String> = fd.params.iter().map(|p| p.name.name.clone()).collect();
            let call = format!("Super.{}({});", fd.name.name, args.join(", "));
            // after the local declarations (UnrealScript wants them first)
            let first = b
                .stmts
                .iter()
                .find(|s| !matches!(s, Stmt::Local(_) | Stmt::Const(_) | Stmt::Empty(_)));
            let edit = match first {
                Some(st) => (
                    Span::new(st.span().start, st.span().start),
                    format!("{}{}{}", call, self.nl(), self.indent_at(st.span().start)),
                ),
                None => {
                    let at = b.span.end.saturating_sub(1);
                    (
                        Span::new(at, at),
                        format!("\t{}{}{}", call, self.nl(), self.indent_at(fd.span.start)),
                    )
                }
            };
            self.push_fix(
                f.name_span,
                "missing-super",
                format!(
                    "{} never calls Super.{}(); {}.{} does setup work",
                    f.name, f.name, bc.name, base.name
                ),
                format!("Call Super.{}", fd.name.name),
                vec![edit],
            );
            self.related(
                of,
                base.name_span,
                format!("{}.{} is not empty", bc.name, base.name),
            );
        }
    }

    // ------------------------------------------------------------------ defaults
    fn defaults(&mut self, entries: &[DefaultEntry]) {
        let mut seen: HashMap<String, Span> = HashMap::new();
        for e in entries {
            match e {
                DefaultEntry::Prop { key, index, op, .. } => {
                    if op.is_some() {
                        continue;
                    }
                    if let DefaultEntry::Prop { value, .. } = e {
                        self.default_value(key, *index, *value);
                    }
                    // OnFoo=Handler
                    if let DefaultEntry::Prop { value, .. } = e {
                        let v = self.src(*value).trim().to_string();
                        if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        {
                            let d = self.ws.find_func(&self.class, None, &key.lower()).filter(
                                |(f, i)| {
                                    self.ws.class_of(*f).unwrap().funcs[*i].kind
                                        == FuncKind::Delegate
                                },
                            );
                            let h = self
                                .ws
                                .find_func(&self.class, None, &v.to_ascii_lowercase());
                            if let (Some(d), Some(h)) = (d, h) {
                                self.check_delegate(*value, d, h);
                            }
                        }
                    }
                    let k = format!(
                        "{}{}",
                        key.lower(),
                        index.map(|i| self.norm(i)).unwrap_or_default()
                    );
                    if let Some(prev) = seen.insert(k, key.span) {
                        self.push_fix(
                            key.span,
                            "duplicate-default",
                            format!(
                                "{} is set twice in defaultproperties; this later value wins",
                                key.name
                            ),
                            "Remove the earlier line",
                            vec![(self.line_span(prev), String::new())],
                        );
                        self.related(self.fid, prev, "first set here (ignored)");
                    }
                }
                DefaultEntry::SubObject { entries, .. } => self.sub_defaults(entries),
            }
        }
    }

    fn sub_defaults(&mut self, entries: &[DefaultEntry]) {
        // subobjects belong to other classes: only duplicates are checked
        let mut seen: HashMap<String, Span> = HashMap::new();
        for e in entries {
            if let DefaultEntry::Prop {
                key,
                index,
                op: None,
                ..
            } = e
            {
                let k = format!(
                    "{}{}",
                    key.lower(),
                    index.map(|i| self.norm(i)).unwrap_or_default()
                );
                if let Some(prev) = seen.insert(k, key.span) {
                    self.push(
                        key.span,
                        "duplicate-default",
                        format!(
                            "{} is set twice in this object; this later value wins",
                            key.name
                        ),
                    );
                    self.related(self.fid, prev, "first set here (ignored)");
                }
            } else if let DefaultEntry::SubObject { entries, .. } = e {
                self.sub_defaults(entries);
            }
        }
    }

    /// value of a class default must fit the property's type
    fn default_value(&mut self, key: &Ident, index: Option<Span>, value: Span) {
        let Some((vf, vi)) = self.ws.find_var(&self.class, &key.lower()) else {
            return;
        };
        let owner = self.ws.class_of(vf).unwrap();
        let var = &owner.vars[vi];
        let ty = self.ws.resolve_type(&owner.lname, &var.ty);
        let v = self
            .src(value)
            .trim()
            .trim_end_matches(';')
            .trim()
            .to_string();
        let vl = v.to_ascii_lowercase();
        let bare = !v.is_empty()
            && v.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' || c == '+');
        let known_name = |l: &str| {
            self.ws.find_const(&self.class, l).is_some()
                || self.ws.any_const(l).is_some()
                || self.ws.find_enum_value(&self.class, l).is_some()
        };
        let num = v.trim_end_matches(['f', 'F']).parse::<f64>().ok();
        let (vspan, vname) = (var.name_span, var.name.clone());
        let mut bad: Option<String> = None;
        if bare {
            match &ty {
                Ty::Enum(f, e) => {
                    let es = self.ws.enum_sym(*f, *e);
                    if num.is_none()
                        && !es.values.iter().any(|(n, _)| n.eq_ignore_ascii_case(&v))
                        && !known_name(&vl)
                    {
                        let near = es
                            .values
                            .iter()
                            .map(|(n, _)| (edit_distance(&n.to_ascii_lowercase(), &vl), n.clone()))
                            .filter(|(d, _)| *d <= 3)
                            .min_by_key(|(d, _)| *d)
                            .map(|x| x.1);
                        bad = Some(match near {
                            Some(n) => format!(
                                "'{}' is not a value of {} (did you mean '{}'?)",
                                v, es.name, n
                            ),
                            None => format!("'{}' is not a value of {}", v, es.name),
                        });
                    }
                }
                Ty::Bool => {
                    if !matches!(vl.as_str(), "true" | "false" | "1" | "0") && !known_name(&vl) {
                        bad = Some(format!("'{}' is not a bool (true or false)", v));
                    }
                }
                Ty::Int | Ty::Float => {
                    if num.is_none() && !known_name(&vl) {
                        bad = Some(format!("'{}' is not a number", v));
                    }
                }
                Ty::Byte => {
                    if let Some(n) = num {
                        if !(0.0..=255.0).contains(&n) {
                            self.push(
                                value,
                                "byte-overflow",
                                format!("{} does not fit in a byte (0..255)", v),
                            );
                            self.related(vf, vspan, format!("{} is a byte", vname));
                        }
                    } else if !known_name(&vl) {
                        bad = Some(format!("'{}' is not a number or enum value", v));
                    }
                }
                _ => {}
            }
        }
        if let Some(m) = bad {
            let tn = self.ws.ty_name(&ty);
            self.push(value, "bad-default-value", m);
            self.related(vf, vspan, format!("{} is declared as {} here", vname, tn));
        }
        // static array index
        let var = &self.ws.class_of(vf).unwrap().vars[vi];
        if let (Some(ix), true) = (index, var.dim) {
            let it = self
                .src(ix)
                .trim_matches(|c| c == '(' || c == ')' || c == '[' || c == ']')
                .trim()
                .to_string();
            let decl = self
                .ws
                .file(vf)
                .text
                .get(var.span.start as usize..var.span.end as usize)
                .unwrap_or("")
                .to_string();
            let dl = decl.to_ascii_lowercase();
            let owner_l = self.ws.class_of(vf).unwrap().lname.clone();
            let size = dl.find(&format!("{}[", var.lname)).and_then(|p| {
                let r = &decl[p + var.lname.len() + 1..];
                let inner = r.split(']').next()?.trim().to_string();
                inner.parse::<i64>().ok().or_else(|| {
                    let (cf, ci) = self.ws.find_const(&owner_l, &inner.to_ascii_lowercase())?;
                    self.ws.class_of(cf)?.consts[ci]
                        .value
                        .trim()
                        .parse::<i64>()
                        .ok()
                })
            });
            let vn = var.name.clone();
            if let (Some(n), Some(sz)) = (it.parse::<i64>().ok(), size) {
                if n < 0 || n >= sz {
                    self.push(
                        ix,
                        "bad-default-value",
                        format!(
                            "index {} is outside {}[{}] (valid: 0..{})",
                            n,
                            vn,
                            sz,
                            sz - 1
                        ),
                    );
                    self.related(vf, vspan, format!("declared with {} elements here", sz));
                }
            }
        }
    }

    fn in_defaults(&self, sp: Span) -> bool {
        self.default_spans
            .iter()
            .any(|d| d.start <= sp.start && sp.end <= d.end)
    }

    /// can be passed to an `out` parameter
    fn is_lvalue(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(_) | Expr::Member { .. } => !matches!(
                self.sym(e),
                Some(
                    Sym::Const(..)
                        | Sym::Func(..)
                        | Sym::Class(..)
                        | Sym::EnumValue(..)
                        | Sym::State(..)
                )
            ),
            Expr::Lit(..)
            | Expr::Binary { .. }
            | Expr::Ternary { .. }
            | Expr::Unary { .. }
            | Expr::New { .. }
            | Expr::Self_(_)
            | Expr::MetaCast { .. } => false,
            Expr::Call { .. } => false,
            _ => true,
        }
    }

    /// parameters a function never reads, when its signature is not fixed by an override,
    /// an interface or a delegate
    fn unused_params(&mut self, fd: &FuncDecl, b: &Block, state: Option<&str>) {
        if fd.params.is_empty() || b.stmts.iter().all(|s| matches!(s, Stmt::Empty(_))) {
            return;
        }
        // a stub that only returns a constant keeps the signature for its callers
        let real: Vec<&Stmt> = b
            .stmts
            .iter()
            .filter(|s| !matches!(s, Stmt::Empty(_)))
            .collect();
        if real.len() == 1
            && matches!(
                real[0],
                Stmt::Return { value: None, .. }
                    | Stmt::Return {
                        value: Some(Expr::Lit(..)),
                        ..
                    }
            )
        {
            return;
        }
        let lname = fd.name.lower();
        let ws = self.ws;
        let Some(c) = ws.class_of(self.fid) else {
            return;
        };
        if fd.specs.iter().any(|s| {
            matches!(
                s.lower().as_str(),
                "event" | "delegate" | "native" | "operator" | "preoperator" | "postoperator"
            )
        }) || self.defs.get(&lname).copied().unwrap_or(0) > 1
            || c.modifiers.iter().any(|m| m == "native")
            || ["gfxmovieplayer", "gfxobject", "gfxmoviewidget"]
                .iter()
                .any(|x| ws.is_subclass(&c.lname, x))
        {
            return;
        }
        // Kismet handlers (OnFoo(SeqAct_X Action)) keep the engine's signature
        if fd.params.iter().any(|p| matches!(&p.ty, TypeRef::Named { name, .. } if name.lower().starts_with("seqact") || name.lower().starts_with("seqevent"))) {
            return;
        }
        if let Some(i) = c.func(state, &lname) {
            if ws.overridden(self.fid, i).is_some() || !ws.overriders(self.fid, i).is_empty() {
                return;
            }
        }
        // interface functions keep their signature
        for iface in &c.implements {
            if ws.chain(&iface.to_ascii_lowercase()).iter().any(|f| {
                ws.class_of(*f)
                    .map(|x| x.funcs.iter().any(|g| g.lname == lname))
                    .unwrap_or(false)
            }) {
                return;
            }
        }
        // used as a delegate value somewhere in this file (not just called)
        let lt = self.text.to_ascii_lowercase();
        let bytes = lt.as_bytes();
        let mut st = 0;
        while let Some(p) = lt[st..].find(&lname) {
            let a = st + p;
            let e = a + lname.len();
            st = e;
            let word = (a == 0 || !(bytes[a - 1].is_ascii_alphanumeric() || bytes[a - 1] == b'_'))
                && (e >= bytes.len() || !(bytes[e].is_ascii_alphanumeric() || bytes[e] == b'_'));
            if word && !lt[e..].trim_start().starts_with('(') {
                return;
            }
        }
        let body = self.src(b.span).to_ascii_lowercase();
        let bb = body.as_bytes();
        for p in &fd.params {
            let pl = p.name.lower();
            let mut used = false;
            let mut st = 0;
            while let Some(q) = body[st..].find(&pl) {
                let a = st + q;
                let e = a + pl.len();
                st = e;
                if (a == 0 || !(bb[a - 1].is_ascii_alphanumeric() || bb[a - 1] == b'_'))
                    && (e >= bb.len() || !(bb[e].is_ascii_alphanumeric() || bb[e] == b'_'))
                {
                    used = true;
                    break;
                }
            }
            if !used {
                self.push(
                    p.name.span,
                    "unused-param",
                    format!("parameter {} is never used", p.name.name),
                );
            }
        }
    }

    /// server functions storing client-chosen numbers without a check
    fn server_trust(&mut self, fd: &FuncDecl, b: &Block) {
        if !fd.has("server") || !(fd.has("reliable") || fd.has("unreliable")) {
            return;
        }
        let body = self.src(b.span).to_ascii_lowercase();
        let whole = Stmt::Block(b.clone());
        for p in &fd.params {
            let t = self.ws.resolve_type(&self.class, &p.ty);
            let numeric = matches!(t, Ty::Int | Ty::Float)
                || matches!(&t, Ty::Struct(f, i) if self.ws.struct_sym(*f, *i).lname == "vector");
            // a rotator wraps around: every value is a valid direction
            if !numeric {
                continue;
            }
            let pl = p.name.lower();
            // checked somewhere: in a condition or a clamp
            let mut checked = false;
            each_stmt(&whole, &mut |st| {
                if let Stmt::If { cond, .. } | Stmt::While { cond, .. } = st {
                    if self.src(cond.span()).to_ascii_lowercase().contains(&pl) {
                        checked = true;
                    }
                }
            });
            for f in [
                "clamp(", "fclamp(", "fmin(", "fmax(", "min(", "max(", "vsize(", "normal(", "?",
            ] {
                let mut st = 0;
                while let Some(at) = body[st..].find(f) {
                    let a = st + at;
                    if body[a..].split(';').next().unwrap_or("").contains(&pl) {
                        checked = true;
                    }
                    st = a + f.len();
                }
            }
            if checked {
                continue;
            }
            let mut hit = None;
            each_stmt_expr(&b.stmts, &mut |e| {
                if let Expr::Binary { op, lhs, rhs, .. } = e {
                    if op == "="
                        && hit.is_none()
                        && matches!(&**rhs, Expr::Ident(i) if i.is(&p.name.name))
                    {
                        if let Some(r) = root_ident(lhs) {
                            if matches!(
                                self.occ.get(&r.span.start).and_then(|o| o.sym.as_ref()),
                                Some(Sym::Var(..))
                            ) {
                                hit = Some((e.span(), r.name.clone()));
                            }
                        }
                    }
                }
            });
            if let Some((sp, var)) = hit {
                self.push(
                    sp,
                    "server-trust",
                    format!(
                        "{} stores the client's {} without a range check",
                        fd.name.name, p.name.name
                    ),
                );
                self.note(format!(
                    "{} is sent by the client, so a modified client chooses the value of {}",
                    p.name.name, var
                ));
            }
        }
    }

    /// variables and functions nothing in the workspace uses
    fn unused_members(&mut self) {
        let ws = self.ws;
        let Some(c) = ws.class_of(self.fid) else {
            return;
        };
        if c.modifiers
            .iter()
            .any(|m| m == "native" || m == "nativereplication")
            || c.interface
        {
            return;
        }
        let gfx = ["gfxmovieplayer", "gfxobject", "gfxmoviewidget"]
            .iter()
            .any(|b| ws.is_subclass(&c.lname, b));
        let lt = self.text.to_ascii_lowercase();
        // identifier occurrence counts over the whole file text (comments and strings included), built once
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for w in lt.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if !w.is_empty() {
                *counts.entry(w).or_default() += 1;
            }
        }
        let words = |w: &str| -> usize { counts.get(w).copied().unwrap_or(0) };
        let fid = self.fid;
        let only_here = |l: &str| ws.ident_file_count(l) <= 1;
        let _ = fid;
        let mut hits: Vec<(Span, &'static str, String)> = vec![];
        for v in &c.vars {
            let decl = self.src(v.span).trim_start().to_ascii_lowercase();
            let editable = decl.starts_with("var(") || decl.starts_with("var (");
            let skip = editable
                || v.specs.iter().any(|s| {
                    matches!(
                        s.as_str(),
                        "config"
                            | "globalconfig"
                            | "localized"
                            | "native"
                            | "private"
                            | "export"
                            | "edinline"
                            | "repnotify"
                    )
                })
                || self.repl_vars.contains(&v.lname);
            if skip || words(&v.lname) > 1 || !only_here(&v.lname) {
                continue;
            }
            hits.push((
                v.name_span,
                "unused-var",
                format!("{} is never used", v.name),
            ));
        }
        for s in &c.states {
            if s.specs.iter().any(|x| x == "auto")
                || self.state_anywhere(&c.lname, &s.lname).len() > 1
                || words(&s.lname) > 1
                || !only_here(&s.lname)
            {
                continue;
            }
            hits.push((
                s.name_span,
                "unused-state",
                format!("state {} is never entered", s.name),
            ));
        }
        let actor = ws.is_subclass(&c.lname, "actor");
        for (i, f) in c.funcs.iter().enumerate() {
            let skip = f.state.is_some()
                || gfx
                // animation notifies, Kismet and Matinee call parameterless actor functions by name from content
                || (actor && f.params.is_empty())
                || f.kind != FuncKind::Function
                || f.specs.iter().any(|s| matches!(s.as_str(), "exec" | "native" | "private" | "event" | "server" | "client" | "delegate"))
                || f.params.iter().any(|p| matches!(&p.ty, TypeRef::Named { name, .. } if name.lower().starts_with("seqact") || name.lower().starts_with("seqevent")))
                || ws.overridden(fid, i).is_some()
                || !ws.overriders(fid, i).is_empty();
            if skip || words(&f.lname) > 1 || !only_here(&f.lname) {
                continue;
            }
            hits.push((
                f.name_span,
                "unused-function",
                format!("{} is never called", f.name),
            ));
        }
        for (sp, code, m) in hits {
            self.push(sp, code, m);
        }
    }

    // ------------------------------------------------------------------ occurrences
    fn occurrence_rules(&mut self) {
        let mut dep = vec![];
        for o in self.occ.values() {
            if let (Some(Sym::Var(f, i)), Role::Ref) = (&o.sym, o.role) {
                if let Some(v) = self.ws.class_of(*f).and_then(|c| c.vars.get(*i as usize)) {
                    if v.specs.iter().any(|s| s == "deprecated") && !self.in_defaults(o.span) {
                        dep.push((o.span, v.name.clone(), *f, v.name_span));
                    }
                }
            }
        }
        dep.sort_by_key(|d| d.0.start);
        for (sp, n, f, vs) in dep {
            self.push(sp, "deprecated-ref", format!("{} is deprecated", n));
            self.related(f, vs, "marked deprecated here");
        }
        let cur = self
            .ws
            .file(self.fid)
            .path
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        if cur.contains("/x-") {
            return;
        }
        let mut hits = vec![];
        for o in self.occ.values() {
            if let (Some(Sym::Class(f)), Role::Ref | Role::Type) = (&o.sym, o.role) {
                let p = self
                    .ws
                    .file(*f)
                    .path
                    .to_string_lossy()
                    .replace('\\', "/")
                    .to_ascii_lowercase();
                if p.contains("/x-") {
                    hits.push((
                        o.span,
                        self.ws
                            .class_of(*f)
                            .map(|c| c.name.clone())
                            .unwrap_or_default(),
                    ));
                }
            }
        }
        hits.sort_by_key(|h| h.0.start);
        for (s, n) in hits {
            self.push(
                s,
                "obsolete-ref",
                format!("{} lives in an X- folder that the real build leaves out", n),
            );
        }
    }

    // ------------------------------------------------------------------ functions
    fn function(&mut self, fd: &FuncDecl, state: Option<&str>, hot: &HashSet<String>) {
        let Some(b) = &fd.body else { return };
        let lname = fd.name.lower();
        let mut cx = FnCx {
            decl: Some(fd),
            lname: lname.clone(),
            state: state.map(|s| s.to_string()),
            state_code: false,
            hot: hot.contains(&lname),
            guards: String::new(),
            writes: vec![],
            loops: 0,
            stmt_expr: Span::new(u32::MAX, u32::MAX),
            side: None,
        };
        self.stmts(&b.stmts, &mut cx);
        self.locals(fd, b);
        self.server_trust(fd, b);
        self.client_taint(fd);
        self.range_rules(fd);
        self.type_rules(fd);
        self.compile_rules(fd);
        self.unused_params(fd, b, state);
        self.recursion(fd, b, state);
        self.flow(&b.stmts, Some(fd));
        self.complexity(fd, cx.hot);
        self.body_rules(fd, cx.hot);
        // returning nothing to mean None / '' / zero struct is idiomatic for references and
        // strings; for bool and numbers it usually is a forgotten return
        let value_ret = match &fd.ret {
            Some(TypeRef::Named { name, .. }) => {
                matches!(name.lower().as_str(), "bool" | "int" | "float" | "byte")
            }
            _ => false,
        };
        if value_ret && !fd.has("native") && !returns(&b.stmts) {
            self.push(
                fd.name.span,
                "missing-return",
                format!(
                    "{} can reach its end without a return value (returns zero/None)",
                    fd.name.name
                ),
            );
        }
        // simulated code touching server-only objects
        if fd.has("simulated") && self.is_actor && !self.server_only {
            let body = self.norm(b.span);
            let guarded = [
                "role",
                "netmode",
                // `WorldInfo.Game != None`, `MyGameInfo(WorldInfo.Game) == None`
                "game!=none",
                "game==none",
                "game)!=none",
                "game)==none",
                "if(game",
                "if(!game",
                "isserver",
                "isclient",
                "islocal",
                "authority",
            ]
            .iter()
            .any(|g| body.contains(g));
            if !guarded {
                let mut hits = vec![];
                each_stmt_expr(&b.stmts, &mut |e| {
                    if let Expr::Member { obj, .. } = e {
                        if let Expr::Member { name, obj: o2, .. } = &**obj {
                            if name.is("game")
                                && matches!(&**o2, Expr::Ident(i) if i.is("worldinfo"))
                            {
                                hits.push(e.span());
                            }
                        }
                    }
                });
                for s in hits {
                    self.push(
                        s,
                        "client-none",
                        "WorldInfo.Game is None on clients; guard with Role == ROLE_Authority",
                    );
                }
            }
        }
    }

    /// Spawn can fail for collision: not for Info/Controller classes (no collision) or with
    /// bNoCollisionFail = true
    fn spawn_can_fail(&self, call: &Expr) -> bool {
        let Expr::Call { args, .. } = call else {
            return true;
        };
        if let Some(Some(a)) = args.get(6) {
            if self.src(a.span()).trim().eq_ignore_ascii_case("true") {
                return false;
            }
        }
        if let Some(Some(Expr::Lit(Lit::Class { class, .. }, _))) = args.first() {
            let c = class.lower();
            if ["info", "controller"]
                .iter()
                .any(|b| self.ws.is_subclass(&c, b))
            {
                return false;
            }
        }
        true
    }

    /// the statement touches this object: `self`, or a member variable or function of it
    /// (locals and other actors are fine to use after Destroy())
    fn uses_self(&self, s: &Stmt) -> bool {
        let mut hit = false;
        each_stmt_expr(std::slice::from_ref(s), &mut |e| match e {
            Expr::Self_(_) => hit = true,
            Expr::Ident(i) => {
                if matches!(
                    self.occ.get(&i.span.start).and_then(|o| o.sym.as_ref()),
                    Some(Sym::Var(..) | Sym::Func(..))
                ) {
                    hit = true;
                }
            }
            _ => {}
        });
        hit
    }

    fn stmts(&mut self, stmts: &[Stmt], cx: &mut FnCx) {
        let mut dead = false;
        let mut destroyed = false;
        for (k, s) in stmts.iter().enumerate() {
            if matches!(s, Stmt::Label(_) | Stmt::Case { .. }) {
                dead = false;
                destroyed = false;
            } else if dead
                && !matches!(
                    s,
                    Stmt::Empty(_)
                        | Stmt::Local(_)
                        | Stmt::Const(_)
                        | Stmt::Break(_)
                        | Stmt::Return { value: None, .. }
                )
            {
                self.push(s.span(), "unreachable", "this code never runs");
                dead = false; // one report per run
            } else if destroyed
                && !matches!(
                    s,
                    Stmt::Empty(_) | Stmt::Return { .. } | Stmt::Break(_) | Stmt::Local(_)
                )
                && self.uses_self(s)
            {
                self.push(
                    s.span(),
                    "after-destroy",
                    "runs after Destroy(); the actor is already destroyed",
                );
                destroyed = false;
            }
            self.stmt(s, cx);
            // `return;` followed by code switches the rest off on purpose (a disabled
            // function); a lone `return X;` at the end after an if/else that returns is defensive
            let last_return = matches!(stmts.get(k + 1), Some(Stmt::Return { .. }))
                && stmts[k + 2..].iter().all(|x| matches!(x, Stmt::Empty(_)));
            if terminates(s) && !matches!(s, Stmt::Return { value: None, .. }) && !last_return {
                dead = true;
            }
            if let Stmt::Expr(Expr::Call { callee, .. }) = s {
                if callee_name(callee)
                    .map(|n| n.is("destroy"))
                    .unwrap_or(false)
                    && (matches!(**callee, Expr::Ident(_))
                        || matches!(&**callee, Expr::Member { obj, .. } if matches!(**obj, Expr::Self_(_))))
                {
                    destroyed = cx.lname != "destroyed";
                }
            }
            let _ = k;
        }
    }

    /// a value that changes every frame: it uses the frame time (DeltaTime, an Interp, TimeSeconds)
    fn per_frame_value(&self, rhs: &Expr, cx: &FnCx) -> bool {
        let t = self.src(rhs.span()).to_ascii_lowercase();
        ["deltatime", "interp", "lerp", "timeseconds"]
            .iter()
            .any(|k| t.contains(k))
            || cx
                .decl
                .map(|d| {
                    d.params.iter().any(|p| {
                        let n = p.name.lower();
                        t.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .any(|w| w == n)
                    })
                })
                .unwrap_or(false)
    }

    fn stmt(&mut self, s: &Stmt, cx: &mut FnCx) {
        match s {
            Stmt::Expr(e) => {
                cx.stmt_expr = e.span();
                self.expr_tree(e, cx)
            }
            Stmt::Block(b) => self.stmts(&b.stmts, cx),
            Stmt::If {
                cond, then, els, ..
            } => {
                cx.guards.push_str(&self.norm(cond.span()));
                cx.guards.push('\n');
                self.expr_tree(cond, cx);
                if matches!(**then, Stmt::Empty(_))
                    && els.is_none()
                    && self.src(then.span()).trim() == ";"
                {
                    self.push_fix(
                        then.span(),
                        "empty-body",
                        "`;` ends the if statement; the next line always runs",
                        "Remove the ';'",
                        vec![(then.span(), String::new())],
                    );
                }
                let hot = cx.hot;
                let body = |c: &Expr| -> Option<String> {
                    let (f, i) = match self.sym(c)? {
                        Sym::Func(f, i) => (*f, *i as usize),
                        _ => return None,
                    };
                    let fs = self.ws.class_of(f)?.funcs.get(i)?;
                    let t = &self.ws.file(f).text;
                    t.get(fs.span.start as usize..fs.span.end as usize).map(|x| x.to_ascii_lowercase())
                };
                let (then_once, else_once) = if hot {
                    (one_shot(cond, then, &body), els.as_ref().map(|e| one_shot(cond, e, &body)).unwrap_or(false))
                } else {
                    (false, false)
                };
                cx.hot = hot && !then_once;
                // which side of the network each branch runs on
                let c = self.norm(cond.span());
                let client = ["role<role_authority", "netmode==nm_client", "role==role_simulatedproxy", "role==role_autonomousproxy", "role!=role_authority"]
                    .iter()
                    .any(|p| c.contains(p));
                let server = ["role==role_authority", "netmode!=nm_client", "role>=role_authority"].iter().any(|p| c.contains(p));
                let side = cx.side;
                // `A && B` limits the then-branch, `A || B` the else-branch
                let then_side = if client != server && !c.contains("||") { Some(client) } else { side };
                let else_side = if client != server && !c.contains("&&") { Some(!client) } else { side };
                cx.side = then_side;
                self.stmt(then, cx);
                cx.side = side;
                if let Some(e) = els {
                    cx.side = else_side;
                    cx.hot = hot && !else_once;
                    self.stmt(e, cx);
                    cx.side = side;
                }
                cx.hot = hot;
            }
            Stmt::While { cond, body, .. } => {
                cx.guards.push_str(&self.norm(cond.span()));
                self.expr_tree(cond, cx);
                if matches!(**body, Stmt::Empty(_)) {
                    self.push(
                        body.span(),
                        "empty-body",
                        "`;` ends the while statement; the loop body is empty",
                    );
                }
                if is_true(cond)
                    && self.src(cond.span()).trim().eq_ignore_ascii_case("true")
                    && !self.loop_exits(body, cx.state_code)
                {
                    self.push(
                        s.span(),
                        "runaway-loop",
                        "while (true) without break, return or a latent call never ends",
                    );
                }
                cx.loops += 1;
                self.stmt(body, cx);
                cx.loops -= 1;
            }
            Stmt::DoUntil { body, cond, .. } => {
                if let Some(c) = cond {
                    self.expr_tree(c, cx);
                }
                cx.loops += 1;
                self.stmt(body, cx);
                cx.loops -= 1;
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                ..
            } => {
                for e in [init, cond, step].into_iter().flatten() {
                    self.expr_tree(e, cx);
                }
                self.for_loop(cond.as_ref(), step.as_ref(), body);
                cx.loops += 1;
                self.stmt(body, cx);
                cx.loops -= 1;
            }
            Stmt::ForEach { iter, body, .. } => {
                self.expr_tree(iter, cx);
                self.foreach(iter, body, cx);
                cx.loops += 1;
                self.stmt(body, cx);
                cx.loops -= 1;
            }
            Stmt::Switch { expr, body, .. } => {
                self.expr_tree(expr, cx);
                self.switch(expr, body, cx);
                self.stmts(body, cx);
            }
            Stmt::Return { value: Some(v), .. } | Stmt::Case { value: Some(v), .. } => {
                self.expr_tree(v, cx)
            }
            Stmt::Assert { cond, .. } => self.expr_tree(cond, cx),
            _ => {}
        }
    }

    /// a loop body that can leave the loop (or yield, in state code)
    fn loop_exits(&self, body: &Stmt, state_code: bool) -> bool {
        let mut exits = false;
        each_stmt(body, &mut |s| {
            if matches!(
                s,
                Stmt::Break(_) | Stmt::Return { .. } | Stmt::Goto { .. } | Stmt::Stop(_)
            ) {
                exits = true;
            }
        });
        if exits {
            return true;
        }
        let mut found = false;
        each_stmt_expr(std::slice::from_ref(body), &mut |e| {
            if let Expr::Call { callee, .. } = e {
                match self.sym(callee).and_then(|s| self.fsym(s)) {
                    Some((fs, _)) => {
                        if (state_code && fs.has("latent"))
                            || matches!(fs.lname.as_str(), "gotostate" | "destroy" | "popstate")
                        {
                            found = true;
                        }
                    }
                    None => found = true, // unknown call: assume it may exit
                }
            }
        });
        found
    }

    /// state code: `Label: ... goto 'Label';` with nothing that waits
    fn state_loops(&mut self, code: &[Stmt]) {
        let labels: Vec<(usize, String)> = code
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                if let Stmt::Label(l) = s {
                    Some((i, l.lower()))
                } else {
                    None
                }
            })
            .collect();
        for (gi, s) in code.iter().enumerate() {
            let Stmt::Goto { label, span } = s else {
                continue;
            };
            let target = match label {
                Expr::Ident(i) => i.lower(),
                Expr::Lit(Lit::Name, _) => self
                    .name_lit(label)
                    .map(|x| x.0.to_ascii_lowercase())
                    .unwrap_or_default(),
                _ => continue,
            };
            let Some((li, _)) = labels.iter().find(|(_, n)| *n == target) else {
                continue;
            };
            if *li > gi {
                continue;
            }
            let seg = Stmt::Block(Block {
                stmts: code[*li..gi].to_vec(),
                span: *span,
            });
            let mut exits = false;
            each_stmt(&seg, &mut |x| {
                if matches!(x, Stmt::Return { .. } | Stmt::Stop(_)) {
                    exits = true;
                }
                if let Stmt::Goto { label: l2, .. } = x {
                    if self.norm(l2.span()).trim_matches('\'') != target {
                        exits = true;
                    }
                }
            });
            if !exits && !self.loop_exits(&seg, true) {
                self.push(*span, "runaway-loop", "this goto loops back without Sleep or another latent call; UDK aborts it as a runaway loop");
            }
        }
    }

    fn for_loop(&mut self, cond: Option<&Expr>, step: Option<&Expr>, body: &Stmt) {
        let Some(Expr::Binary { op, lhs, rhs, .. }) = cond else {
            return;
        };
        let Expr::Ident(i) = &**lhs else { return };
        let Expr::Member { obj: arr, name, .. } = &**rhs else {
            return;
        };
        if !name.is("length") {
            return;
        }
        let arr_t = self.norm(arr.span());
        if op == "<=" {
            let mut indexed = false;
            // A[i] as the target of `=`: execDynArrayElement grows the array on a write past
            // the end instead of failing
            let mut written: HashSet<u32> = HashSet::new();
            let mut read = false;
            each_stmt_expr(std::slice::from_ref(body), &mut |e| {
                if let Expr::Binary { op, lhs, .. } = e {
                    if op == "=" {
                        written.insert(lhs.span().start);
                    }
                }
            });
            each_stmt_expr(std::slice::from_ref(body), &mut |e| {
                if let Expr::Index { obj, index, span } = e {
                    if self.norm(obj.span()) == arr_t
                        && matches!(&**index, Expr::Ident(x) if x.is(&i.name))
                    {
                        indexed = true;
                        if !written.contains(&span.start) {
                            read = true;
                        }
                    }
                }
            });
            // `if (i == A.Length) { ...; break/continue }` handles the extra step before reading
            let bt: String = self
                .src(body.span())
                .to_ascii_lowercase()
                .split_whitespace()
                .collect();
            let ln = format!("{}.length", arr_t);
            let handled = bt.contains(&format!("{}=={}", i.lower(), ln))
                || bt.contains(&format!("{}=={}", ln, i.lower()));
            if indexed && !handled {
                let c = cond.unwrap().span();
                let fixed = self.src(c).replacen("<=", "<", 1);
                self.push_fix(
                    c,
                    "index-out-of-range",
                    if read {
                        format!(
                            "{} <= {}.Length reads one past the end",
                            i.name,
                            self.src(arr.span())
                        )
                    } else {
                        format!(
                            "{} <= {}.Length: the write at {} == Length appends an element, so Length keeps pace with {} and the loop never ends",
                            i.name,
                            self.src(arr.span()),
                            i.name,
                            i.name
                        )
                    },
                    "Change <= to <",
                    vec![(c, fixed)],
                );
            }
            return;
        }
        if op != "<" {
            return;
        }
        let up = step
            .map(|s| {
                matches!(s, Expr::Unary { op, .. } if op == "++")
                    || matches!(s, Expr::Binary { op, .. } if op == "+=")
            })
            .unwrap_or(false);
        if !up {
            return;
        }
        let mut removes = None;
        let mut adjusts = false;
        each_stmt_expr(std::slice::from_ref(body), &mut |e| match e {
            Expr::Call { callee, args, .. } => {
                if let Expr::Member { obj, name, .. } = &**callee {
                    if name.is("remove")
                        && self.norm(obj.span()) == arr_t
                        && matches!(args.first(), Some(Some(Expr::Ident(x))) if x.is(&i.name))
                    {
                        removes = Some(e.span());
                    }
                }
            }
            Expr::Unary { op, expr, .. }
                if op == "--" && matches!(&**expr, Expr::Ident(x) if x.is(&i.name)) =>
            {
                adjusts = true
            }
            Expr::Binary { op, lhs, .. }
                if is_assign(op) && matches!(&**lhs, Expr::Ident(x) if x.is(&i.name)) =>
            {
                adjusts = true
            }
            _ => {}
        });
        let mut leaves = false;
        each_stmt(body, &mut |s| {
            if matches!(s, Stmt::Break(_) | Stmt::Return { .. }) {
                leaves = true;
            }
        });
        if let Some(sp) = removes {
            if !adjusts && !leaves {
                self.push(sp, "remove-in-loop", format!("removing {}[{}] while counting up skips the next element; loop downwards or decrement {}", self.src(arr.span()), i.name, i.name));
            }
        }
    }

    fn foreach(&mut self, iter: &Expr, body: &Stmt, _cx: &FnCx) {
        // `foreach Arr(S)` over a struct array
        let Expr::Call { callee, args, .. } = iter else {
            return;
        };
        let Some(Ty::Array(inner)) = self.ty(callee) else {
            return;
        };
        if !matches!(*inner, Ty::Struct(..)) {
            return;
        }
        let Some(Some(Expr::Ident(s))) = args.first() else {
            return;
        };
        let arr_t = self.norm(callee.span());
        let mut written: Option<Span> = None;
        let mut lhs_roots: Vec<u32> = vec![];
        let mut reads: Vec<u32> = vec![];
        let mut used = false;
        each_stmt_expr(std::slice::from_ref(body), &mut |e| match e {
            Expr::Binary { op, lhs, .. } if is_assign(op) => {
                if let Some(r) = root_ident(lhs).filter(|r| r.is(&s.name)) {
                    lhs_roots.push(r.span.start);
                    if written.is_none() {
                        written = Some(lhs.span());
                    }
                }
                if self.norm(lhs.span()).starts_with(&format!("{}[", arr_t)) {
                    used = true;
                }
            }
            Expr::Ident(i) if i.is(&s.name) => reads.push(i.span.start),
            _ => {}
        });
        // the copy is read after the change (used locally): fine
        if let Some(w) = written {
            if reads.iter().any(|r| *r > w.start && !lhs_roots.contains(r)) {
                used = true;
            }
        }
        if let (Some(w), false) = (written, used) {
            self.push(
                w,
                "foreach-copy",
                format!(
                    "{} is a copy of the array element; this change is lost",
                    s.name
                ),
            );
        }
    }

    fn switch(&mut self, expr: &Expr, body: &[Stmt], cx: &FnCx) {
        // fallthrough between non-empty cases
        let mut seg_has_code = false;
        let mut seg_cond_break = false;
        let mut last: Option<&Stmt> = None;
        for (i, s) in body.iter().enumerate() {
            if let Stmt::Case { span, .. } = s {
                // falling into `default: break;` changes nothing
                let into_break = matches!(body.get(i + 1), Some(Stmt::Break(_)));
                // a case that breaks only under a condition falls through on purpose
                if seg_has_code
                    && !seg_cond_break
                    && !into_break
                    && !last.map(terminates).unwrap_or(false)
                {
                    let gap_start = last.map(|l| l.span().end).unwrap_or(span.start);
                    let gap = self
                        .text
                        .get(gap_start as usize..span.start as usize)
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if !gap.contains("fall") && !gap.contains("through") {
                        let ls = self.line_span(*span).start;
                        let ind = last
                            .map(|l| self.indent_at(l.span().start))
                            .unwrap_or_default();
                        let edit = (Span::new(ls, ls), format!("{}break;{}", ind, self.nl()));
                        self.push_fix(*span, "fallthrough", "the case above falls through into this one; add break if that is not intended", "Add break", vec![edit]);
                    }
                }
                seg_has_code = false;
                seg_cond_break = false;
                last = None;
                continue;
            }
            if !matches!(s, Stmt::Empty(_)) {
                seg_has_code = true;
                last = Some(s);
                if let Stmt::If { .. } = s {
                    each_stmt(s, &mut |x| {
                        if matches!(x, Stmt::Break(_) | Stmt::Return { .. }) {
                            seg_cond_break = true;
                        }
                    });
                }
            }
        }
        // switch (VarName) in ReplicatedEvent
        if cx.lname == "replicatedevent" {
            if let Expr::Ident(id) = expr {
                if cx
                    .decl
                    .and_then(|d| d.params.first())
                    .map(|p| p.name.is(&id.name))
                    .unwrap_or(false)
                {
                    for s in body {
                        if let Stmt::Case { value: Some(v), .. } = s {
                            self.repnotify_name(v);
                        }
                    }
                }
            }
        }
    }

    fn repnotify_name(&mut self, v: &Expr) {
        let Some((n, sp)) = self.name_lit(v) else {
            return;
        };
        let l = n.to_ascii_lowercase();
        match self.ws.find_var(&self.class, &l) {
            None => {
                // a subclass may declare it
                let desc = self.ws.descendants(&self.class);
                if !desc.iter().any(|f| {
                    self.ws
                        .class_of(*f)
                        .map(|c| c.var(&l).is_some())
                        .unwrap_or(false)
                }) {
                    self.push(
                        sp,
                        "unknown-repnotify",
                        format!(
                            "no variable '{}' in this class or its parents or subclasses",
                            n
                        ),
                    );
                }
            }
            Some((f, i)) => {
                let v = &self.ws.class_of(f).unwrap().vars[i];
                if !v.specs.iter().any(|s| s == "repnotify") {
                    let vs = v.name_span;
                    self.push(
                        sp,
                        "unknown-repnotify",
                        format!(
                            "{} is not repnotify, so ReplicatedEvent is never called for it",
                            v.name
                        ),
                    );
                    self.related(f, vs, "declared without repnotify here");
                }
            }
        }
    }

    /// rules on every expression of a statement
    fn expr_tree(&mut self, root: &Expr, cx: &mut FnCx) {
        let mut all: Vec<&Expr> = vec![];
        each_expr(root, &mut |e| all.push(e));
        for e in &all {
            if let Expr::Ternary { cond, .. } = e {
                let g = self.norm(cond.span());
                cx.guards.push_str(&g);
                cx.guards.push('\n');
            }
        }
        // `A[A.Length] = x` appends: index targets of assignments are writes
        cx.writes.clear();
        for e in &all {
            if let Expr::Binary { op, lhs, .. } = e {
                if is_assign(op) {
                    let mut l: &Expr = lhs;
                    loop {
                        cx.writes.push(l.span().start);
                        match l {
                            Expr::Member { obj, .. } | Expr::Index { obj, .. } => l = obj,
                            _ => break,
                        }
                    }
                }
            }
        }
        for e in all {
            self.expr(e, cx);
        }
    }

    fn expr(&mut self, e: &Expr, cx: &mut FnCx) {
        if let Expr::Macro(sp) = e {
            let t = self.src(*sp).to_ascii_lowercase();
            if cx.hot
                && ((t.starts_with("`log") && !t.starts_with("`logd")) || t.starts_with("`warn"))
            {
                self.push(
                    *sp,
                    "hot-log",
                    "logging in a function that runs every frame",
                );
            }
            return;
        }
        if let Expr::Lit(Lit::Int | Lit::Float, sp) = e {
            if !self.consts.is_empty() {
                let s = self
                    .src(*sp)
                    .trim()
                    .trim_end_matches(['f', 'F'])
                    .to_string();
                if let Ok(v) = s.parse::<f64>() {
                    // 0..10 are counts and indices far more often than named constants
                    let small = v.fract() == 0.0 && (0.0..=10.0).contains(&v);
                    if let Some(Some(n)) = self.consts.get(&v.to_bits()).filter(|_| !small) {
                        let n = n.clone();
                        self.push_fix(
                            *sp,
                            "magic-number",
                            format!("{} has the same value as const {}", s, n),
                            format!("Use {}", n),
                            vec![(*sp, n.clone())],
                        );
                    }
                }
            }
        }
        let simulated = self.is_actor
            && !self.server_only
            && cx.decl.is_some_and(|d| d.has("simulated") && !d.has("server") && !d.has("static"));
        match e {
            Expr::Call { callee, args, span } => self.call(e, callee, args, *span, cx),
            Expr::Binary { op, lhs, rhs, span } => {
                if op == "=" {
                    self.assign(lhs, rhs, cx);
                }
                // 27: a replicated variable of this actor written in code only clients run: the server
                // never sees the change, and its next update puts the server's value back
                // (ReplicatedEvent / PostNetReceive writes react to what just arrived: deliberate)
                let client_only = cx.decl.is_some_and(|d| d.has("client") && (d.has("reliable") || d.has("unreliable")))
                    || cx.side == Some(true) && !cx.decl.is_some_and(|d| d.name.is("replicatedevent") || d.name.is("postnetreceive"));
                let movement = |n: &str| {
                    matches!(n, "velocity" | "acceleration" | "location" | "rotation" | "physics" | "base" | "angularvelocity")
                };
                if is_assign(op) && self.is_actor && client_only && cx.side != Some(false) {
                    let own = match &**lhs {
                        Expr::Ident(i) => Some(i),
                        Expr::Index { obj, .. } => match &**obj {
                            Expr::Ident(i) => Some(i),
                            _ => None,
                        },
                        Expr::Member { .. } => root_ident(lhs).filter(|r| {
                            matches!(self.occ.get(&r.span.start).and_then(|o| o.ty.as_ref()), Some(Ty::Struct(..)))
                        }),
                        _ => None,
                    };
                    if let Some(r) = own {
                        if matches!(self.occ.get(&r.span.start).and_then(|o| o.sym.as_ref()), Some(Sym::Var(..)))
                            && self.repl_vars.contains(&r.lower())
                            && !movement(&r.lower())
                            // a client function storing what the server sent it is a deliberate sync
                            && !self.per_frame_value(rhs, cx)
                            && !self.client_mirror(lhs, rhs)
                        {
                            self.push(
                                lhs.span(),
                                "client-write",
                                format!(
                                    "{} is replicated from the server, but only clients run this write: the server keeps its own value and puts it back at its next change",
                                    r.name
                                ),
                            );
                        }
                    }
                }
                if is_assign(op) && cx.hot {
                    if let Some(r) = root_ident(lhs) {
                        if matches!(
                            self.occ.get(&r.span.start).and_then(|o| o.sym.as_ref()),
                            Some(Sym::Var(..))
                        ) && self.repl_vars.contains(&r.lower())
                            && !cx.guards.contains(&r.lower())
                            // movement state is the engine's to replicate; a constant write only sends once
                            && !matches!(r.lower().as_str(), "velocity" | "acceleration" | "location" | "rotation" | "angularvelocity")
                            && self.per_frame_value(rhs, cx)
                        {
                            self.push(lhs.span(), "hot-replicated-write", format!("{} is replicated and changes every frame, so it is sent at every net update", r.name));
                        }
                    }
                }
                if op == "==" || op == "!=" {
                    let (a, b) = (self.ty(lhs), self.ty(rhs));
                    if let (Some(Ty::Enum(f1, e1)), Some(Ty::Enum(f2, e2))) = (&a, &b) {
                        // a bare enum value that both enums define (TEAM_UNOWNED in two enums)
                        // compares fine; the resolver just picked one of them
                        let shared = |x: &Expr, other: &crate::index::EnumSym| matches!(x, Expr::Ident(i) if other.values.iter().any(|(v, _)| v.eq_ignore_ascii_case(&i.name)));
                        let (s1, s2) = (self.ws.enum_sym(*f1, *e1), self.ws.enum_sym(*f2, *e2));
                        if (f1, e1) != (f2, e2)
                            && s1.lname != s2.lname
                            && !shared(lhs, s2)
                            && !shared(rhs, s1)
                        {
                            self.push(
                                *span,
                                "enum-mismatch",
                                format!(
                                    "compares {} with {}",
                                    self.ws.ty_name(a.as_ref().unwrap()),
                                    self.ws.ty_name(b.as_ref().unwrap())
                                ),
                            );
                        }
                    }
                    // exact on purpose: time stamps, clamp/interp targets, change detection (`!=` on stored values)
                    let txt = |e: &Expr| self.src(e.span()).to_ascii_lowercase();
                    let (lt, rt) = (txt(lhs), txt(rhs));
                    let arith = |e: &Expr| matches!(e, Expr::Binary { op, .. } if matches!(op.as_str(), "+" | "-" | "*" | "/"));
                    let exact_ok = [&lt, &rt].iter().any(|t| {
                        t.contains("time")
                            || ["fclamp", "finterp", "fmin", "fmax", "round(", "fceil", "ffloor"]
                                .iter()
                                .any(|f| t.contains(f))
                    }) || (op == "!=" && !arith(lhs) && !arith(rhs));
                    if a == Some(Ty::Float)
                        && b == Some(Ty::Float)
                        && !exact_ok
                        && !matches!(**lhs, Expr::Lit(..))
                        && !matches!(**rhs, Expr::Lit(..))
                    {
                        self.push(
                            *span,
                            "float-equality",
                            "exact float comparison; compare with a tolerance",
                        );
                    }
                    if cx.lname == "replicatedevent" {
                        let first = cx
                            .decl
                            .and_then(|d| d.params.first())
                            .map(|p| p.name.name.clone());
                        if let Some(p) = first {
                            if matches!(&**lhs, Expr::Ident(i) if i.is(&p)) {
                                self.repnotify_name(rhs);
                            } else if matches!(&**rhs, Expr::Ident(i) if i.is(&p)) {
                                self.repnotify_name(lhs);
                            }
                        }
                    }
                }
            }
            Expr::Index { obj, index, span } if !cx.writes.contains(&span.start) => {
                if let Expr::Member { obj: o2, name, .. } = &**index {
                    if name.is("length") && self.norm(o2.span()) == self.norm(obj.span()) {
                        self.push(
                            *span,
                            "index-out-of-range",
                            "index Length is one past the last element",
                        );
                    }
                }
            }
            Expr::Member { obj, span, .. } => {
                // 28: Pawn.Controller is None on clients for pawns other players own
                // weapons, HUDs and controllers run their simulated code on the owning client, where it exists
                let owned_other = || {
                    ["inventory", "inventorymanager", "playercontroller", "hud", "playerinput"]
                        .iter()
                        .any(|b| self.ws.is_subclass(&self.class, b))
                        || self.owner_only()
                };
                if simulated && !net_guarded(&cx.guards) && !cx.guards.contains("controller") {
                    let ctrl = match &**obj {
                        Expr::Ident(i) | Expr::Member { name: i, .. } if i.is("controller") => {
                            match self.sym(obj) {
                                Some(Sym::Var(f, _)) => self.ws.class_of(*f).is_some_and(|c| c.lname == "pawn"),
                                _ => false,
                            }
                        }
                        _ => false,
                    };
                    if ctrl && !owned_other() {
                        self.push(
                            obj.span(),
                            "client-controller",
                            "a pawn's Controller only exists on the server and the owning client; on other clients this is None (check it first)",
                        );
                    }
                }
                if let Expr::Call { callee, args, .. } = &**obj {
                    match self.sym(callee) {
                        Some(Sym::Class(cf)) if args.len() == 1 => {
                            let ct = self.norm(obj.span());
                            let cname = self
                                .ws
                                .class_of(*cf)
                                .map(|c| c.lname.clone())
                                .unwrap_or_default();
                            // only values that differ per call (locals, parameters, call results) can
                            // be of another class; member fields like WorldInfo.Game follow the
                            // project's own conventions
                            let inner = args[0].as_ref();
                            let per_call = match inner {
                                Some(Expr::Ident(i)) => matches!(
                                    self.occ.get(&i.span.start).and_then(|o| o.sym.as_ref()),
                                    Some(Sym::Local { .. })
                                ),
                                Some(Expr::Call { callee: c2, .. }) => {
                                    !matches!(self.sym(c2), Some(Sym::Class(_)))
                                }
                                _ => false,
                            };
                            // an upcast (value already of that class) cannot fail
                            let upcast = match inner.and_then(|x| self.ty(x)) {
                                Some(Ty::Object(c)) => self.ws.is_subclass(&c, &cname),
                                _ => false,
                            };
                            if per_call
                                && !upcast
                                && !cx.guards.contains(&ct)
                                && !cx.guards.contains(&format!("'{}'", cname))
                            {
                                let sp = obj.span();
                                match self.none_guard(sp) {
                                    Some(edit) => self.push_fix(
                                        sp,
                                        "unchecked-cast",
                                        "cast can return None here",
                                        "Add None check",
                                        vec![edit],
                                    ),
                                    None => {
                                        self.push(sp, "unchecked-cast", "cast can return None here")
                                    }
                                }
                            }
                        }
                        Some(Sym::Func(..))
                            if callee_name(callee)
                                .map(|n| n.is("dynamicloadobject") || n.is("findobject"))
                                .unwrap_or(false) =>
                        {
                            let n = callee_name(callee).unwrap().name.clone();
                            self.push(obj.span(), "unchecked-load", format!("{} returns None when the object is missing; store and check the result", n));
                        }
                        Some(Sym::Func(..))
                            if callee_name(callee).map(|n| n.is("spawn")).unwrap_or(false)
                                && self.spawn_can_fail(obj) =>
                        {
                            self.push(obj.span(), "unchecked-spawn", "Spawn returns None when the spot is blocked; store and check the result");
                        }
                        _ => {}
                    }
                }
                let _ = span;
            }
            Expr::New { class, span, .. } => {
                if let Some(Ty::Class(Some(c))) = self.ty(class) {
                    if self.ws.is_subclass(&c, "actor") {
                        self.push(*span, "new-actor", "actors must be created with Spawn");
                    }
                }
            }
            Expr::Ident(i) => {
                // instance members inside static functions
                if cx.decl.map(|d| d.has("static")).unwrap_or(false) {
                    if let Some(o) = self.occ.get(&i.span.start) {
                        if o.role == Role::Ref {
                            match &o.sym {
                                Some(Sym::Var(f, _))
                                    if self
                                        .ws
                                        .class_of(*f)
                                        .map(|c| !c.lname.is_empty())
                                        .unwrap_or(false) =>
                                {
                                    let (vf, vi) = match &o.sym {
                                        Some(Sym::Var(a, b)) => (*a, *b),
                                        _ => unreachable!(),
                                    };
                                    let vs =
                                        self.ws.class_of(vf).unwrap().vars[vi as usize].name_span;
                                    self.push_fix(
                                        i.span,
                                        "static-instance",
                                        format!(
                                            "{} is an instance variable, used in a static function",
                                            i.name
                                        ),
                                        format!("Use default.{}", i.name),
                                        vec![(i.span, format!("default.{}", i.name))],
                                    );
                                    self.related(vf, vs, "instance variable declared here");
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn assign(&mut self, lhs: &Expr, rhs: &Expr, cx: &FnCx) {
        match lhs {
            Expr::Ident(_) | Expr::Member { .. } => match self.sym(lhs).cloned() {
                Some(Sym::Const(f, i)) => {
                    let n = self
                        .ws
                        .class_of(f)
                        .and_then(|c| c.consts.get(i as usize))
                        .map(|c| c.name.clone())
                        .unwrap_or_default();
                    self.push(
                        lhs.span(),
                        "assign-const",
                        format!("{} is a const; it cannot be assigned", n),
                    );
                    if let Some(c) = self.ws.class_of(f).and_then(|c| c.consts.get(i as usize)) {
                        let sp = c.name_span;
                        self.related(f, sp, "declared as const here");
                    }
                }
                Some(Sym::Var(f, i)) if !self.in_defaults(lhs.span()) => {
                    if let Some(v) = self.ws.class_of(f).and_then(|c| c.vars.get(i as usize)) {
                        if v.specs.iter().any(|s| s == "const") {
                            let (n, sp) = (v.name.clone(), v.name_span);
                            self.push(lhs.span(), "assign-const", format!("{} is declared const; only native code and defaultproperties can set it", n));
                            self.related(f, sp, "declared const here");
                        }
                    }
                }
                _ => {}
            },
            Expr::Lit(..) | Expr::Call { .. } if !matches!(lhs, Expr::Call { callee, .. } if matches!(self.sym(callee), Some(Sym::Class(_)))) =>
            {
                self.push(
                    lhs.span(),
                    "assign-const",
                    format!("cannot assign to {}", expr_kind(lhs)),
                );
            }
            _ => {}
        }
        if self.ty(lhs) == Some(Ty::Byte) {
            let v = match rhs {
                Expr::Lit(Lit::Int, sp) => self.src(*sp).trim().parse::<i64>().ok(),
                Expr::Unary { op, expr, .. } if op == "-" => match &**expr {
                    Expr::Lit(Lit::Int, sp) => self.src(*sp).trim().parse::<i64>().ok().map(|x| -x),
                    _ => None,
                },
                _ => None,
            };
            if let Some(v) = v.filter(|v| !(0..=255).contains(v)) {
                self.push(
                    rhs.span(),
                    "byte-overflow",
                    format!(
                        "{} does not fit in a byte (0..255); it becomes {}",
                        v,
                        v.rem_euclid(256)
                    ),
                );
            }
        }
        // OnFoo = Handler
        if let (Some(d), Some(Sym::Func(hf, hi))) = (
            self.delegate_of(self.sym(lhs).cloned()),
            self.sym(rhs).cloned(),
        ) {
            if matches!(rhs, Expr::Ident(_) | Expr::Member { .. }) {
                self.check_delegate(rhs.span(), d, (hf, hi as usize));
            }
        }
        // F().X = y on a struct returned by value
        if let Expr::Member { obj, .. } = lhs {
            if let Expr::Call { callee, .. } = &**obj {
                if !matches!(self.sym(callee), Some(Sym::Class(_)))
                    && matches!(self.ty(obj), Some(Ty::Struct(..)))
                {
                    self.push(
                        lhs.span(),
                        "struct-temp",
                        "the function returns a copy; this assignment changes nothing",
                    );
                }
            }
            // default.X = ...
            let is_default = matches!(&**obj, Expr::Default(_))
                || matches!(&**obj, Expr::Member { name, .. } if name.is("default"));
            // a default the code also reads as default.X elsewhere is used as static storage on purpose
            let used_as_storage = if let Expr::Member { name, .. } = lhs {
                let needle = format!("default.{}", name.lower());
                self.text.to_ascii_lowercase().matches(&needle).count() > 1
            } else {
                false
            };
            // class'X'.default.Y = Z; class'X'.static.StaticSaveConfig(); writes a config setting
            let saves_config = {
                let e = lhs.span().end as usize;
                let after = self
                    .text
                    .get(e..(e + 300).min(self.text.len()))
                    .unwrap_or("");
                after.to_ascii_lowercase().contains("staticsaveconfig")
            };
            if is_default && !used_as_storage && !saves_config {
                self.push(
                    lhs.span(),
                    "default-write",
                    "changes the class default for every instance created after this",
                );
            }
        }
        // direct writes to engine-managed Actor fields
        if self.is_actor && self.class != "actor" {
            let target = match lhs {
                Expr::Ident(i) => Some(i),
                Expr::Member { name, obj, .. }
                    if !matches!(&**obj, Expr::Default(_))
                        && !matches!(&**obj, Expr::Member { name: n, .. } if n.is("default")) =>
                {
                    Some(name)
                }
                _ => None,
            };
            if let Some(t) = target {
                if let Some(Sym::Var(f, _)) =
                    self.occ.get(&t.span.start).and_then(|o| o.sym.as_ref())
                {
                    if self
                        .ws
                        .class_of(*f)
                        .map(|c| c.lname == "actor")
                        .unwrap_or(false)
                    {
                        if let Some((_, setter)) = ACTOR_SETTERS.iter().find(|(n, _)| t.is(n)) {
                            let msg = format!("use {}(); writing {} directly skips collision, attachment and replication updates", setter, t.name);
                            if *setter == "SetCollision" {
                                self.push(lhs.span(), "actor-setter", msg);
                            } else {
                                let prefix = match lhs {
                                    Expr::Member { obj, .. } => {
                                        format!("{}.", self.src(obj.span()))
                                    }
                                    _ => String::new(),
                                };
                                let whole = lhs.span().to(rhs.span());
                                let text =
                                    format!("{}{}({})", prefix, setter, self.src(rhs.span()));
                                self.push_fix(
                                    lhs.span(),
                                    "actor-setter",
                                    msg,
                                    format!("Use {}()", setter),
                                    vec![(whole, text)],
                                );
                            }
                        }
                    }
                }
            }
        }
        // float = int / int
        if let (
            Some(Ty::Float),
            Expr::Binary {
                op,
                lhs: a,
                rhs: b,
                span,
            },
        ) = (self.ty(lhs), rhs)
        {
            let lit = |x: &Expr| matches!(x, Expr::Lit(..));
            if op == "/"
                && !lit(a)
                && !lit(b)
                && matches!(self.ty(a), Some(Ty::Int | Ty::Byte))
                && matches!(self.ty(b), Some(Ty::Int | Ty::Byte))
            {
                self.push(*span, "int-division", "integer division happens before the conversion to float; cast one side to float");
            }
        }
        let _ = cx;
    }

    fn call(&mut self, e: &Expr, callee: &Expr, args: &[Option<Expr>], span: Span, cx: &FnCx) {
        let _ = e;
        let Some(name) = callee_name(callee) else {
            return;
        };
        let lname = name.lower();
        let sym = self.sym(callee).cloned();
        let fs = sym.as_ref().and_then(|s| self.fsym(s));
        if let Some((fs, owner)) = fs {
            // 29: non-simulated functions of an actor do not run on clients that merely simulate it
            if matches!(callee, Expr::Ident(_))
                && self.is_actor
                && !self.server_only
                && cx.decl.is_some_and(|d| d.has("simulated") && !d.has("static"))
                && !net_guarded(&cx.guards)
                && matches!(fs.kind, FuncKind::Function | FuncKind::Event)
                && !fs.has("simulated")
                && !fs.has("native")
                && !fs.has("static")
                && !fs.has("server")
                && !fs.has("client")
                && !fs.has("exec")
                && !fs.empty_body
                // server-side by design: relevancy, damage, and functions that check the net role themselves
                && !matches!(fs.lname.as_str(), "forcenetrelevant" | "takedamage" | "takeradiusdamage" | "died" | "destroyed")
                && !self.ws.class(owner).and_then(|c| self.ws.class_file(&c.lname)).is_some_and(|f| {
                    let t = self.ws.file(f).text.get(fs.span.start as usize..fs.span.end as usize).unwrap_or("").to_ascii_lowercase();
                    t.contains("role") || t.contains("netmode")
                })
                && self.ws.class(owner).is_some_and(|c| self.ws.is_subclass(&c.lname, "actor"))
                && !["playercontroller", "pawn", "inventory", "inventorymanager", "hud", "playerinput"]
                    .iter()
                    .any(|b| self.ws.is_subclass(&self.class, b))
                // UT weapons' Tick calls the server-side lock check; it tests the role itself
                && fs.lname != "checktargetlock"
                && cx.decl.is_some_and(|d| self.client_reachable(&d.name.lower()))
            {
                self.push(
                    span,
                    "simulated-call",
                    format!(
                        "{} is not simulated; on clients that only simulate this actor the call does nothing",
                        fs.name
                    ),
                );
            }
            // 30: a delegate added to another object, or a looping timer set on one, that is never cleared
            if let Expr::Member { obj, .. } = callee {
                if !matches!(&**obj, Expr::Self_(_)) {
                    let lname = fs.lname.as_str();
                    let lt = self.ltext();
                    let missing = if lname.starts_with("add") && lname.ends_with("delegate") && lname.len() > 11 {
                        let clear = format!("clear{}", &lname[3..]);
                        (!lt.contains(&clear)).then(|| format!("{} is never called in this class", clear))
                    } else if lname == "settimer"
                        // only a timer that calls back into this object (inObj = self) outlives it
                        && args.get(3).and_then(|a| a.as_ref()).is_some_and(|a| matches!(a, Expr::Self_(_)))
                        && args.get(1).and_then(|a| a.as_ref()).is_some_and(|a| self.src(a.span()).trim().eq_ignore_ascii_case("true"))
                    {
                        args.get(2)
                            .and_then(|a| a.as_ref())
                            .map(|a| self.src(a.span()).trim().to_ascii_lowercase())
                            .filter(|t| !lt.contains(&format!("cleartimer({}", t)))
                            .map(|t| format!("no ClearTimer({}) in this class", t))
                    } else {
                        None
                    };
                    let missing = missing.filter(|_| !lt.contains("clearalltimers("));
                    if let Some(m) = missing {
                        self.push(
                            span,
                            "never-cleared",
                            format!(
                                "the other object keeps calling into this one after it is gone: {} (clear it in Destroyed or your cleanup)",
                                m
                            ),
                        );
                    }
                }
            }
            // a replicated call from the other machine never gets a return value or out parameter back
            if (fs.has("server") || fs.has("client")) && (fs.has("reliable") || fs.has("unreliable")) {
                let out_arg = fs.params.iter().enumerate().any(|(k, p)| {
                    p.specs.iter().any(|s| s == "out") && args.get(k).is_some_and(|a| a.is_some())
                });
                let ret_used = fs.ret.is_some() && cx.stmt_expr != span;
                let caller = cx.decl;
                let g = &cx.guards;
                let local = if fs.has("server") {
                    // server code calling a server function: a plain local call
                    // non-simulated code of an actor nobody owns only runs on the server; non-actor
                    // objects (rcon commands, game rules) are server-side too
                    let owned = ["playercontroller", "pawn", "inventory", "inventorymanager", "playerinput", "hud"]
                        .iter()
                        .any(|b| self.ws.is_subclass(&self.class, b));
                    self.server_only
                        || !self.is_actor
                        || (!owned && caller.is_some_and(|d| !d.has("simulated") && !d.has("client")))
                        || caller.is_some_and(|d| d.has("server"))
                        || (g.contains("role_authority") && !g.contains("role<role_authority"))
                        || g.contains("netmode!=nm_client")
                } else {
                    caller.is_some_and(|d| d.has("client"))
                        || g.contains("islocal")
                        || g.contains("role<role_authority")
                        || g.contains("netmode==nm_client")
                };
                if (ret_used || out_arg) && !local {
                    let what = if ret_used { "return value" } else { "out parameter" };
                    let side = if fs.has("server") { "a client" } else { "the server" };
                    self.push(
                        span,
                        "rpc-return",
                        format!(
                            "{} is replicated: called on {} it runs on the other machine, so this {} is never filled in",
                            fs.name, side, what
                        ),
                    );
                }
            }
            // argument count
            if fs.kind != FuncKind::Operator
                && fs.kind != FuncKind::PreOperator
                && fs.kind != FuncKind::PostOperator
            {
                if args.len() > fs.params.len()
                    && !(args.len() == fs.params.len() + 1
                        && args.last().map(|a| a.is_none()).unwrap_or(false))
                {
                    self.push(
                        span,
                        "arg-count",
                        format!(
                            "{} takes {} arguments, {} given",
                            fs.name,
                            fs.params.len(),
                            args.len()
                        ),
                    );
                } else {
                    for (k, p) in fs.params.iter().enumerate() {
                        if p.specs.iter().any(|s| s == "optional") {
                            continue;
                        }
                        if args.get(k).map(|a| a.is_none()).unwrap_or(true) {
                            self.push(
                                span,
                                "arg-count",
                                format!("{} needs argument '{}'", fs.name, p.name),
                            );
                            break;
                        }
                    }
                }
            }
            if !matches!(
                fs.kind,
                FuncKind::Operator | FuncKind::PreOperator | FuncKind::PostOperator
            ) {
                for (k, p) in fs.params.iter().enumerate() {
                    let Some(Some(a)) = args.get(k) else { continue };
                    if p.specs.iter().any(|s| s == "out") && !self.is_lvalue(a) {
                        self.push(
                            a.span(),
                            "out-arg",
                            format!("'{}' is an out parameter of {}; it needs a variable to write to, not {}", p.name, fs.name, expr_kind(a)),
                        );
                        continue;
                    }
                    if let Expr::Lit(l, _) = a {
                        let pt = self.ws.resolve_type(owner, &p.ty);
                        if let Some(what) = lit_mismatch(l, &pt) {
                            let tn = self.ws.ty_name(&pt);
                            self.push(
                                a.span(),
                                "arg-type",
                                format!(
                                    "{} expects {} for '{}', but this is {}",
                                    fs.name, tn, p.name, what
                                ),
                            );
                        }
                    }
                }
            }
            if fs.has("latent") && !cx.state_code {
                self.push(
                    span,
                    "latent-call",
                    format!(
                        "{} is latent and can only be called from state code",
                        fs.name
                    ),
                );
            }
            if cx.decl.map(|d| d.has("static")).unwrap_or(false)
                && matches!(callee, Expr::Ident(_))
                && !fs.has("static")
                && fs.kind != FuncKind::Delegate
            {
                if !self
                    .ws
                    .class(owner)
                    .map(|c| c.lname == "object")
                    .unwrap_or(false)
                    || !fs.has("native")
                {
                    self.push(
                        span,
                        "static-instance",
                        format!(
                            "{} is not static; a static function cannot call it on self",
                            fs.name
                        ),
                    );
                }
            }
            if cx.hot {
                let replicated = (fs.has("server") || fs.has("client")) && fs.has("reliable");
                // a server function called on the server is a plain local call
                let local = fs.has("server") && cx.guards.contains("role_authority") && !cx.guards.contains("role<role_authority");
                if replicated && !local {
                    self.push(span, "hot-reliable", format!("{} is reliable and called every frame; this can overflow the reliable buffer", fs.name));
                }
                if EXPENSIVE.contains(&lname.as_str()) {
                    self.push(
                        span,
                        "hot-expensive",
                        format!("{} every frame is expensive; cache the result", fs.name),
                    );
                }
                if lname == "spawn" {
                    self.push(
                        span,
                        "hot-spawn",
                        "Spawn every frame; reuse or pool the actor",
                    );
                }
            }
            // lifecycle recursion
            if (lname == "gotostate" && cx.lname == "endstate")
                || (lname == "destroy"
                    && cx.lname == "destroyed"
                    && matches!(callee, Expr::Ident(_)))
            {
                self.push(
                    span,
                    "state-recursion",
                    if lname == "gotostate" {
                        "GotoState inside EndState starts a new state change while one is running; the state it was leaving for may be skipped".to_string()
                    } else {
                        "Destroy() inside Destroyed() runs while the actor is already being destroyed".to_string()
                    },
                );
            }
            // timers
            if owner == "actor" {
                if let Some((_, ni, oi)) = TIMER_FUNCS.iter().find(|t| t.0 == lname) {
                    self.timer(callee, args, *ni, *oi);
                }
            }
            if matches!(lname.as_str(), "gotostate" | "pushstate" | "isinstate")
                && matches!(owner, "object" | "actor")
            {
                self.goto_state(callee, args, &lname, cx);
            }
            if lname == "spawn" {
                if let Some(Some(Expr::Lit(Lit::Class { class, .. }, sp))) = args.first() {
                    if self
                        .ws
                        .class(&class.lower())
                        .map(|c| c.modifiers.iter().any(|m| m == "abstract"))
                        .unwrap_or(false)
                    {
                        self.push(
                            *sp,
                            "spawn-abstract",
                            format!("{} is abstract; Spawn returns None", class.name),
                        );
                    }
                }
            }
        } else if matches!(sym, None) && cx.hot && EXPENSIVE.contains(&lname.as_str()) {
            self.push(
                span,
                "hot-expensive",
                format!("{} every frame is expensive; cache the result", name.name),
            );
        }
        // name(S) interns a new name every frame
        if cx.hot
            && lname == "name"
            && args.len() == 1
            && !matches!(sym, Some(Sym::Func(..) | Sym::Var(..) | Sym::Local { .. }))
        {
            if !matches!(args[0], Some(Expr::Lit(..))) {
                self.push(span, "hot-expensive", "name(...) on a string every frame looks up (and may grow) the global name table; cache the name");
            }
        }
        // Find inside a loop in a hot function
        if cx.hot && cx.loops > 0 && lname == "find" {
            if let Expr::Member { obj, .. } = callee {
                if matches!(self.ty(obj), Some(Ty::Array(_))) {
                    self.push(
                        span,
                        "hot-quadratic",
                        format!("{}.Find inside a loop, every frame", self.src(obj.span())),
                    );
                }
            }
        }
        // AllActors in a hot function
        if cx.hot && matches!(lname.as_str(), "allactors" | "dynamicactors") {
            self.push(
                span,
                "hot-allactors",
                format!("{} walks every actor; this runs every frame", name.name),
            );
        }
    }

    fn target_class(&self, callee: &Expr, obj_arg: Option<&Expr>) -> Option<String> {
        if let Some(o) = obj_arg {
            return match self.ty(o) {
                Some(Ty::Object(c)) => Some(c),
                _ => None,
            };
        }
        match callee {
            Expr::Member { obj, .. } => match &**obj {
                Expr::Self_(_) => Some(self.class.clone()),
                o => match self.ty(o) {
                    Some(Ty::Object(c)) => Some(c),
                    _ => None,
                },
            },
            _ => Some(self.class.clone()),
        }
    }

    fn timer(&mut self, callee: &Expr, args: &[Option<Expr>], ni: usize, oi: usize) {
        let Some(Some(a)) = args.get(ni) else { return };
        let Some((n, sp)) = self.name_lit(a) else {
            return;
        };
        if n.is_empty() || n.eq_ignore_ascii_case("none") {
            return;
        }
        let obj = args.get(oi).and_then(|x| x.as_ref());
        let Some(tc) = self.target_class(callee, obj) else {
            return;
        };
        if !self.class_known(&tc) {
            return;
        }
        match self.func_anywhere(&tc, &n.to_ascii_lowercase()) {
            None => {
                let cn = self
                    .ws
                    .class(&tc)
                    .map(|c| c.name.clone())
                    .unwrap_or(tc.clone());
                let msg = format!(
                    "no function '{}' in {} or its parents or subclasses; the timer never fires",
                    n, cn
                );
                let names: Vec<String> = self
                    .family(&tc)
                    .iter()
                    .filter_map(|f| self.ws.class_of(*f))
                    .flat_map(|c| c.funcs.iter().map(|x| x.name.clone()))
                    .collect();
                self.push_suggest(sp, "unknown-timer", msg, &n, names);
            }
            Some(f) => {
                // only SetTimer starts a call; ClearTimer / IsTimerActive just name it
                let starts = callee_name(callee)
                    .map(|c| c.is("settimer"))
                    .unwrap_or(false);
                let required = |f: &FuncSym| {
                    f.params
                        .iter()
                        .any(|p| !p.specs.iter().any(|s| s == "optional"))
                };
                // found only in subclasses: the timer may run any of them, so report only when
                // every one of them needs arguments
                let ln = n.to_ascii_lowercase();
                let in_chain = self.ws.chain(&tc).iter().any(|&f| {
                    self.ws
                        .class_of(f)
                        .is_some_and(|c| c.funcs.iter().any(|x| x.lname == ln))
                });
                let all_required = in_chain
                    || self.ws.descendants(&tc).iter().all(|&f| {
                        self.ws.class_of(f).is_none_or(|c| {
                            c.funcs.iter().filter(|x| x.lname == ln).all(|x| required(x))
                        })
                    });
                if starts && required(f) && all_required {
                    self.push(sp, "timer-params", format!("{} takes parameters; the timer calls it with zero/None for all of them", f.name));
                }
            }
        }
    }

    fn goto_state(&mut self, callee: &Expr, args: &[Option<Expr>], lname: &str, cx: &FnCx) {
        let Some(tc) = self.target_class(callee, None) else {
            return;
        };
        if !self.class_known(&tc) {
            return;
        }
        let state = args
            .first()
            .and_then(|a| a.as_ref())
            .and_then(|a| self.name_lit(a));
        let mut state_files = vec![];
        let mut state_l = cx.state.clone();
        if let Some((n, sp)) = &state {
            if n.is_empty() || n.eq_ignore_ascii_case("none") || n.eq_ignore_ascii_case("auto") {
                return;
            }
            let l = n.to_ascii_lowercase();
            state_files = self.state_anywhere(&tc, &l);
            if state_files.is_empty() {
                let cn = self
                    .ws
                    .class(&tc)
                    .map(|c| c.name.clone())
                    .unwrap_or(tc.clone());
                let names: Vec<String> = self
                    .family(&tc)
                    .iter()
                    .filter_map(|f| self.ws.class_of(*f))
                    .flat_map(|c| c.states.iter().map(|x| x.name.clone()))
                    .collect();
                self.push_suggest(
                    *sp,
                    "unknown-state",
                    format!("no state '{}' in {} or its parents or subclasses", n, cn),
                    n,
                    names,
                );
                return;
            }
            state_l = Some(l);
        } else if args.first().map(|a| a.is_some()).unwrap_or(false) {
            return; // computed state name
        }
        if lname != "gotostate" {
            return;
        }
        let Some(Some(la)) = args.get(1) else { return };
        let Some((label, lsp)) = self.name_lit(la) else {
            return;
        };
        if label.is_empty() || label.eq_ignore_ascii_case("none") {
            return;
        }
        let Some(sl) = state_l else { return };
        if state_files.is_empty() {
            state_files = self.state_anywhere(&tc, &sl);
        }
        let ll = label.to_ascii_lowercase();
        let has_label = |f: &FileId, state: Option<&str>| {
            self.ws
                .class_of(*f)
                .map(|c| {
                    c.states.iter().any(|s| {
                        state.map(|x| s.lname == x).unwrap_or(true)
                            && s.labels.iter().any(|x| *x == ll)
                    })
                })
                .unwrap_or(false)
        };
        let found = state_files.iter().any(|f| has_label(f, Some(&sl)));
        // labels can also come from a parent state (`state B extends A`): only report when no state declares it at all
        if !found && !state_files.is_empty() {
            let anywhere = self
                .ws
                .chain(&tc)
                .into_iter()
                .chain(self.ws.descendants(&tc))
                .any(|f| has_label(&f, None));
            if !anywhere {
                self.push(
                    lsp,
                    "unknown-label",
                    format!("state {} has no label '{}'", sl, label),
                );
            }
        }
    }

    // ------------------------------------------------------------------ locals
    fn locals(&mut self, fd: &FuncDecl, b: &Block) {
        struct L {
            name: String,
            span: Span,
            obj: bool,
            reads: usize,
            written: bool,
            param: bool,
            out: bool,
            /// the whole `local` line when it declares only this name
            decl: Option<Span>,
        }
        let mut ls: Vec<L> = vec![];
        for p in &fd.params {
            ls.push(L {
                name: p.name.name.clone(),
                span: p.name.span,
                obj: false,
                reads: 0,
                written: true,
                param: true,
                out: p.specs.iter().any(|s| s.is("out")),
                decl: None,
            });
        }
        for v in fd.locals() {
            let t = self.ws.resolve_type(&self.class, &v.ty);
            for n in &v.names {
                ls.push(L {
                    name: n.name.name.clone(),
                    span: n.name.span,
                    obj: matches!(t, Ty::Object(_) | Ty::Class(_)),
                    reads: 0,
                    written: false,
                    param: false,
                    out: false,
                    decl: (v.names.len() == 1).then_some(v.span),
                });
            }
        }
        if ls.is_empty() {
            return;
        }
        let idx: HashMap<u32, usize> = ls
            .iter()
            .enumerate()
            .map(|(i, l)| (l.span.start, i))
            .collect();
        let decl_of = |o: Option<&Occ>| -> Option<usize> {
            match o.and_then(|o| o.sym.as_ref()) {
                Some(Sym::Local { decl, .. }) => idx.get(&decl.start).copied(),
                _ => None,
            }
        };
        let mut writes: Vec<usize> = vec![];
        let mut reads: Vec<usize> = vec![];
        each_stmt_expr(&b.stmts, &mut |e| {
            match e {
                Expr::Ident(i) => {
                    if let Some(k) = decl_of(self.occ.get(&i.span.start)) {
                        reads.push(k);
                    }
                }
                Expr::Binary { op, lhs, .. } if is_assign(op) => {
                    if let Some(r) = root_ident(lhs) {
                        if let Some(k) = decl_of(self.occ.get(&r.span.start)) {
                            writes.push(k);
                        }
                    }
                }
                Expr::Unary { op, expr, .. } if op == "++" || op == "--" => {
                    if let Some(r) = root_ident(expr) {
                        if let Some(k) = decl_of(self.occ.get(&r.span.start)) {
                            writes.push(k);
                        }
                    }
                }
                Expr::Call { callee, args, .. } => {
                    let fs = self.sym(callee).and_then(|s| self.fsym(s)).map(|x| x.0);
                    for (j, a) in args.iter().enumerate() {
                        let Some(a) = a else { continue };
                        let out = match fs {
                            Some(f) => f
                                .params
                                .get(j)
                                .map(|p| p.specs.iter().any(|s| s == "out"))
                                .unwrap_or(true),
                            None => true,
                        };
                        if out {
                            if let Some(r) = root_ident(a) {
                                if let Some(k) = decl_of(self.occ.get(&r.span.start)) {
                                    writes.push(k);
                                }
                            }
                        }
                    }
                    // A.AddItem(x), A.Insert(...)
                    if let Expr::Member { obj, name, .. } = &**callee {
                        let array_op = [
                            "add",
                            "additem",
                            "insert",
                            "insertitem",
                            "remove",
                            "removeitem",
                            "sort",
                        ]
                        .iter()
                        .any(|m| name.is(m));
                        if let Some(r) = root_ident(obj).filter(|_| array_op) {
                            if let Some(k) = decl_of(self.occ.get(&r.span.start)) {
                                writes.push(k);
                            }
                        }
                    }
                }
                _ => {}
            }
        });
        for k in writes {
            ls[k].written = true;
        }
        for k in reads {
            ls[k].reads += 1;
        }
        let class = self.class.clone();
        for l in &ls {
            if !l.param && l.reads == 0 {
                let alone = l.decl.filter(|d| {
                    let line = self
                        .src(self.line_span(*d))
                        .trim()
                        .trim_end_matches(';')
                        .trim()
                        .to_string();
                    line == self.src(*d).trim().trim_end_matches(';').trim()
                });
                match alone {
                    Some(d) => {
                        let line = self.line_span(d);
                        self.push_fix(
                            l.span,
                            "unused-local",
                            format!("{} is never used", l.name),
                            format!("Remove local {}", l.name),
                            vec![(line, String::new())],
                        );
                    }
                    None => self.push(l.span, "unused-local", format!("{} is never used", l.name)),
                }
            } else if !l.param && l.obj && !l.written {
                self.push(
                    l.span,
                    "unassigned-local",
                    format!("{} is never assigned, so it is always None", l.name),
                );
            }
            if let Some((vf, vi)) = self
                .ws
                .find_var(&class, &l.name.to_ascii_lowercase())
                .filter(|_| !l.out)
            {
                let vs = self.ws.class_of(vf).unwrap().vars[vi].name_span;
                self.push(
                    l.span,
                    "shadowing",
                    format!("{} hides the class variable with the same name", l.name),
                );
                self.related(vf, vs, "class variable declared here");
            }
        }
    }

    fn recursion(&mut self, fd: &FuncDecl, b: &Block, state: Option<&str>) {
        let l = fd.name.lower();
        // a state version or override elsewhere may break the cycle
        let other_defs = self.defs.get(&l).copied().unwrap_or(0);
        for s in &b.stmts {
            let e = match s {
                Stmt::Expr(e) => e,
                Stmt::Return { value: Some(e), .. } => e,
                Stmt::Local(_) | Stmt::Const(_) | Stmt::Empty(_) => continue,
                _ => break,
            };
            let call = match e {
                Expr::Binary { op, rhs, .. } if is_assign(op) => &**rhs,
                x => x,
            };
            if let Expr::Call { callee, span, .. } = call {
                let me = match &**callee {
                    Expr::Ident(i) => i.is(&fd.name.name) && other_defs <= 1,
                    Expr::Member { obj, name, .. } => {
                        name.is(&fd.name.name)
                            && (matches!(&**obj, Expr::Global(_)) && state.is_none()
                                || matches!(&**obj, Expr::Self_(_)) && other_defs <= 1)
                    }
                    _ => false,
                };
                if me {
                    self.push(
                        *span,
                        "infinite-recursion",
                        format!("{} always calls itself", fd.name.name),
                    );
                    return;
                }
            }
            if matches!(s, Stmt::Return { .. }) {
                break;
            }
        }
    }
}

static EMPTY_FUNC: FuncSym = FuncSym {
    name: String::new(),
    lname: String::new(),
    state: None,
    kind: FuncKind::Function,
    specs: Vec::new(),
    ret: None,
    params: Vec::new(),
    name_span: Span { start: 0, end: 0 },
    span: Span { start: 0, end: 0 },
    header: Span { start: 0, end: 0 },
    doc: None,
    has_body: false,
    empty_body: true,
};

/// what kind of expression this is, for messages
fn expr_kind(e: &Expr) -> &'static str {
    match e {
        Expr::Lit(..) => "a literal",
        Expr::Call { .. } => "a function result",
        Expr::Binary { .. } | Expr::Unary { .. } | Expr::Ternary { .. } => "a computed value",
        Expr::New { .. } => "a new object",
        Expr::Self_(_) => "self",
        Expr::MetaCast { .. } => "a cast",
        _ => "this expression",
    }
}

/// a literal that can never convert to the parameter type: the kind it is, for the message
fn lit_mismatch(l: &Lit, t: &Ty) -> Option<&'static str> {
    let objectish = matches!(
        t,
        Ty::Object(_) | Ty::Class(_) | Ty::Struct(..) | Ty::Delegate(_) | Ty::Array(_)
    );
    match l {
        Lit::Str if objectish => Some("a string"),
        Lit::Name if objectish => Some("a name"),
        Lit::Int | Lit::Float if objectish => Some("a number"),
        Lit::Bool if objectish => Some("a bool"),
        Lit::None
            if matches!(
                t,
                Ty::Int | Ty::Float | Ty::Byte | Ty::Bool | Ty::Struct(..) | Ty::Array(_)
            ) =>
        {
            Some("None")
        }
        Lit::Class { .. }
            if matches!(
                t,
                Ty::Int | Ty::Float | Ty::Byte | Ty::Bool | Ty::Struct(..)
            ) =>
        {
            Some("a class")
        }
        _ => None,
    }
}
