//! Each lint rule fires on a small example and stays quiet on the fixed version.
use std::path::PathBuf;
use uc_sema::*;

const OBJECT: &str = "class Object native;
struct Vector { var float X, Y, Z; };
native(212) static final operator(16) vector * ( vector A, float B );
native(144) static final operator(16) int * ( int A, int B );
native(171) static final operator(16) float * ( float A, float B );
native(113) final function GotoState(optional name NewState, optional name Label, optional bool bForceEvents, optional bool bKeepStack);
native final function bool IsInState(name TestState, optional bool bTestStateStack);
";
const ACTOR: &str = "class Actor extends Object native;
var vector Location;
var Actor Owner;
native final function SetTimer(float InRate, optional bool inbLoop, optional Name inTimerFunc='Timer', optional Object inObj);
native final function ClearTimer(optional Name inTimerFunc='Timer', optional Object inObj);
native final function SetLocation(vector NewLocation);
native final latent function Sleep(float Seconds);
native final function bool Destroy();
native static final function object DynamicLoadObject(string ObjectName, class ObjectClass, optional bool MayFail);
native final function SetOwner(Actor NewOwner);
native final function GetAxes(rotator A, out vector X, out vector Y, out vector Z);
var deprecated bool bOldFlag;
var bool bNewFlag;
var const int Kind;
native final iterator function AllActors(class<Actor> BaseClass, out Actor Actor);
native final function coerce Actor Spawn(class<Actor> SpawnClass, optional Actor SpawnOwner);
event Destroyed();
simulated event PostBeginPlay() { Owner = None; }
event ReplicatedEvent(name VarName);
";

fn ws(files: &[(&str, &str)]) -> Workspace {
    let mut ws = Workspace::new();
    for (name, text) in [("Object", OBJECT), ("Actor", ACTOR)]
        .iter()
        .chain(files.iter())
    {
        let pkg = if *name == "Object" || *name == "Actor" {
            "Engine"
        } else {
            "Test"
        };
        let (fd, _) = uc_sema::index::summarize(
            PathBuf::from(format!("/src/{}/Classes/{}.uc", pkg, name)),
            (*text).into(),
        );
        ws.upsert(fd, None);
    }
    ws.refresh();
    ws
}

fn codes(src: &str) -> Vec<&'static str> {
    let w = ws(&[("T", src)]);
    let f = w
        .file_id(std::path::Path::new("/src/Test/Classes/T.uc"))
        .unwrap();
    let mut v: Vec<&'static str> = w
        .diagnostics(f)
        .into_iter()
        .map(|d| d.code)
        .filter(|c| *c != "unresolved")
        .collect();
    v.sort();
    v.dedup();
    v
}

fn fires(code: &str, bad: &str, good: &str) {
    let b = codes(bad);
    assert!(
        b.contains(&code),
        "{} did not fire on:\n{}\ngot {:?}",
        code,
        bad,
        b
    );
    let g = codes(good);
    assert!(
        !g.contains(&code),
        "{} fired on the fixed version:\n{}",
        code,
        good
    );
}

#[test]
fn name_literals() {
    fires("unknown-timer", "class T extends Actor; function F() { SetTimer(1, false, 'Tmier'); } function Timer2() {}", "class T extends Actor; function F() { SetTimer(1, false, 'Timer2'); } function Timer2() {}");
    fires(
        "unknown-state",
        "class T extends Actor; function F() { GotoState('Flyng'); } state Flying {}",
        "class T extends Actor; function F() { GotoState('Flying'); } state Flying {}",
    );
    fires("unknown-label", "class T extends Actor; function F() { GotoState('Flying', 'Bgin'); } state Flying { Begin: Sleep(1); }", "class T extends Actor; function F() { GotoState('Flying', 'Begin'); } state Flying { Begin: Sleep(1); }");
    fires(
        "unknown-repnotify",
        "class T extends Actor; var repnotify int Health; simulated event ReplicatedEvent(name VarName) { if (VarName == 'Healht') {} }",
        "class T extends Actor; var repnotify int Health; simulated event ReplicatedEvent(name VarName) { if (VarName == 'Health') {} }",
    );
}

#[test]
fn overrides() {
    fires(
        "near-miss-override",
        "class T extends Actor; event Destroyde() {}",
        "class T extends Actor; event Destroyed() {}",
    );
    fires(
        "dropped-simulated",
        "class T extends Actor; event PostBeginPlay() { Super.PostBeginPlay(); }",
        "class T extends Actor; simulated event PostBeginPlay() { Super.PostBeginPlay(); }",
    );
    fires(
        "missing-super",
        "class T extends Actor; simulated event PostBeginPlay() { Owner = None; }",
        "class T extends Actor; simulated event PostBeginPlay() { Super.PostBeginPlay(); }",
    );
}

#[test]
fn defaults() {
    fires(
        "unknown-default",
        "class T extends Actor; var int Ammo; defaultproperties { Amoo=1 }",
        "class T extends Actor; var int Ammo; defaultproperties { Ammo=1 }",
    );
    fires(
        "duplicate-default",
        "class T extends Actor; var int Ammo; defaultproperties { Ammo=1\nAmmo=2 }",
        "class T extends Actor; var int Ammo; defaultproperties { Ammo=1 }",
    );
}

#[test]
fn calls() {
    fires(
        "arg-count",
        "class T extends Actor; function F() { SetLocation(); }",
        "class T extends Actor; function F(vector V) { SetLocation(V); }",
    );
    fires(
        "latent-call",
        "class T extends Actor; function F() { Sleep(1); }",
        "class T extends Actor; state S { Begin: Sleep(1); }",
    );
    fires(
        "static-instance",
        "class T extends Actor; var int A; static function F() { A = 1; }",
        "class T extends Actor; var int A; static function F() { default.A = 1; }",
    );
    fires(
        "actor-setter",
        "class T extends Actor; function F(vector V) { Location = V; }",
        "class T extends Actor; function F(vector V) { SetLocation(V); }",
    );
}

#[test]
fn flow() {
    fires(
        "runaway-loop",
        "class T extends Actor; state S { Begin: Owner = None; goto 'Begin'; }",
        "class T extends Actor; state S { Begin: Sleep(1); goto 'Begin'; }",
    );
    fires(
        "infinite-recursion",
        "class T extends Actor; function F() { F(); }",
        "class T extends Actor; function F(int N) { if (N > 0) F(N - 1); }",
    );
    fires(
        "remove-in-loop",
        "class T extends Actor; var array<int> A; function F() { local int i; for (i = 0; i < A.Length; i++) { A.Remove(i, 1); } }",
        "class T extends Actor; var array<int> A; function F() { local int i; for (i = 0; i < A.Length; i++) { A.Remove(i, 1); i--; } }",
    );
    fires(
        "foreach-copy",
        "class T extends Actor; var array<vector> A; function F() { local vector V; foreach A(V) { V.X = 1; } }",
        "class T extends Actor; var array<vector> A; function F() { local int i; for (i = 0; i < A.Length; i++) { A[i].X = 1; } }",
    );
    fires(
        "index-out-of-range",
        "class T extends Actor; var array<int> A; function int F() { return A[A.Length]; }",
        "class T extends Actor; var array<int> A; function F() { A[A.Length] = 1; }",
    );
    fires("fallthrough", "class T extends Actor; function F(int i) { switch (i) { case 0: i = 1; case 1: i = 2; break; } }", "class T extends Actor; function F(int i) { switch (i) { case 0: i = 1; break; case 1: break; } }");
    fires(
        "unreachable",
        "class T extends Actor; function int F(int i) { return 1; i = 2; }",
        "class T extends Actor; function F(int i) { return; i = 2; }",
    );
    fires(
        "missing-return",
        "class T extends Actor; function int F(int i) { if (i > 0) return 1; }",
        "class T extends Actor; function int F(int i) { if (i > 0) return 1; return 0; }",
    );
    fires(
        "unused-local",
        "class T extends Actor; function F() { local int X; }",
        "class T extends Actor; function F() { local int X; X = 1; SetTimer(X); }",
    );
    fires("unassigned-local", "class T extends Actor; function F() { local Actor A; A.Destroy(); }", "class T extends Actor; function F() { local Actor A; foreach AllActors(class'Actor', A) A.Destroy(); }");
    fires(
        "empty-body",
        "class T extends Actor; function F(int i) { if (i > 0); i = 1; }",
        "class T extends Actor; function F(int i) { if (i > 0) i = 1; }",
    );
}

#[test]
fn hot_path() {
    fires(
        "hot-allactors",
        "class T extends Actor; function Tick(float D) { local Actor A; foreach AllActors(class'Actor', A) {} }",
        "class T extends Actor; function Timer() { local Actor A; foreach AllActors(class'Actor', A) {} }",
    );
}

#[test]
fn settings_and_ignores() {
    let src = "class T extends Actor;\nfunction F() {\n  // uc-ignore unknown-timer\n  SetTimer(1, false, 'Nope');\n  SetTimer(1, false, 'Nope2');\n}\n";
    let w = ws(&[("T", src)]);
    let f = w
        .file_id(std::path::Path::new("/src/Test/Classes/T.uc"))
        .unwrap();
    let all = w.diagnostics(f);
    let cfg = RuleConfig::default();
    let kept = cfg.apply(src, all.clone());
    assert_eq!(kept.iter().filter(|d| d.code == "unknown-timer").count(), 1);
    let mut off = RuleConfig::default();
    off.set("unknown-timer", "off");
    assert_eq!(
        off.apply(src, all)
            .iter()
            .filter(|d| d.code == "unknown-timer")
            .count(),
        0
    );
}

#[test]
fn delegates() {
    fires(
        "delegate-signature",
        "class T extends Actor; delegate OnHit(Actor A); function Handler(int X) {} function F() { OnHit = Handler; }",
        "class T extends Actor; delegate OnHit(Actor A); function Handler(Actor X) {} function F() { OnHit = Handler; }",
    );
    fires(
        "delegate-signature",
        "class T extends Actor; delegate OnHit(Actor A); function Handler() {} defaultproperties { OnHit=Handler }",
        "class T extends Actor; delegate OnHit(Actor A); function Handler(Actor B) {} defaultproperties { OnHit=Handler }",
    );
}

/// applying a rule's quick fix makes the diagnostic go away
fn fix_clears(code: &str, src: &str) -> String {
    let w = ws(&[("T", src)]);
    let f = w
        .file_id(std::path::Path::new("/src/Test/Classes/T.uc"))
        .unwrap();
    let d = w
        .diagnostics(f)
        .into_iter()
        .find(|d| d.code == code)
        .unwrap_or_else(|| panic!("{} not reported", code));
    let fix = d.fix.unwrap_or_else(|| panic!("{} has no fix", code));
    let mut edits = fix.edits.clone();
    edits.sort_by(|a, b| b.0.start.cmp(&a.0.start));
    let mut t = src.to_string();
    for (s, txt) in edits {
        t.replace_range(s.start as usize..s.end as usize, &txt);
    }
    let after = codes(&t);
    assert!(
        !after.contains(&code),
        "{} still reported after fix:\n{}",
        code,
        t
    );
    t
}

#[test]
fn quick_fixes() {
    let t = fix_clears(
        "actor-setter",
        "class T extends Actor; function F(vector V) { Location = V; }",
    );
    assert!(t.contains("SetLocation(V)"), "{}", t);
    fix_clears("fallthrough", "class T extends Actor;\nfunction F(int i)\n{\n\tswitch (i)\n\t{\n\tcase 0:\n\t\ti = 1;\n\tcase 1:\n\t\ti = 2;\n\t\tbreak;\n\t}\n}\n");
    let t = fix_clears("missing-super", "class T extends Actor;\nsimulated event PostBeginPlay()\n{\n\tlocal int X;\n\tX = 1;\n\tSetTimer(X);\n}\n");
    assert!(
        t.find("local int X").unwrap() < t.find("Super.PostBeginPlay();").unwrap(),
        "{}",
        t
    );
    fix_clears(
        "empty-body",
        "class T extends Actor; function F(int i) { if (i > 0); i = 1; }",
    );
    fix_clears(
        "unused-local",
        "class T extends Actor;\nfunction F()\n{\n\tlocal int X;\n}\n",
    );
    fix_clears(
        "unknown-timer",
        "class T extends Actor; function F() { SetTimer(1, false, 'Tmier'); } function Timer() {}",
    );
    fix_clears(
        "unknown-state",
        "class T extends Actor; function F() { GotoState('Flyng'); } state Flying {}",
    );
    fix_clears("index-out-of-range", "class T extends Actor; var array<int> A; function F() { local int i; for (i = 0; i <= A.Length; i++) { A[i] = 0; } }");
}

#[test]
fn values_and_unused() {
    fires(
        "bad-default-value",
        "class T extends Actor; var bool bOn; function F() { bOn = !bOn; } defaultproperties { bOn=Yes }",
        "class T extends Actor; var bool bOn; function F() { bOn = !bOn; } defaultproperties { bOn=true }",
    );
    fires(
        "bad-default-value",
        "class T extends Actor; var int Slots[3]; function F() { Slots[0] = 1; } defaultproperties { Slots(3)=1 }",
        "class T extends Actor; var int Slots[3]; function F() { Slots[0] = 1; } defaultproperties { Slots(2)=1 }",
    );
    fires(
        "byte-overflow",
        "class T extends Actor; var byte Prio; function F() { Prio = 300; }",
        "class T extends Actor; var byte Prio; function F() { Prio = 200; }",
    );
    fires(
        "byte-overflow",
        "class T extends Actor; var byte Prio; function F() { Prio = 1; } defaultproperties { Prio=999 }",
        "class T extends Actor; var byte Prio; function F() { Prio = 1; } defaultproperties { Prio=99 }",
    );
    fires(
        "unused-var",
        "class T extends Actor; var int Spare;",
        "class T extends Actor; var int Spare; function int Get2() { return Spare; } function F() { Get2(); }",
    );
    fires(
        "unused-function",
        "class T extends Actor; function Helper(int N) {}",
        "class T extends Actor; function Helper(int N) {} event Destroyed() { Helper(1); }",
    );
}

#[test]
fn net_and_hot() {
    fires(
        "server-trust",
        "class T extends Actor; var int Credits; reliable server function ServerSet(int N) { Credits = N; }",
        "class T extends Actor; var int Credits; reliable server function ServerSet(int N) { Credits = Clamp(N, 0, 100); }",
    );
    fires(
        "hot-log",
        "class T extends Actor; function Tick(float D) { `log(\"tick\"); }",
        "class T extends Actor; function Timer() { `log(\"tick\"); }",
    );
    fires(
        "hot-quadratic",
        "class T extends Actor; var array<int> L; function Tick(float D) { local int i; for (i = 0; i < 3; i++) { if (L.Find(i) == -1) {} } }",
        "class T extends Actor; var array<int> L; function Tick(float D) { local int i; if (L.Find(3) == -1) {} }",
    );
}

#[test]
fn every_rule_is_documented() {
    for (code, _, _) in uc_sema::RULES {
        let d = uc_sema::explain::explain(code)
            .unwrap_or_else(|| panic!("{} has no explain() entry", code));
        assert!(
            !d.why.is_empty() && !d.help.is_empty(),
            "{} has an empty explanation",
            code
        );
    }
}

#[test]
fn batch3() {
    fires(
        "out-arg",
        "class T extends Actor; function F(rotator R) { local vector X, Y; GetAxes(R, X, Y, X + Y); }",
        "class T extends Actor; function F(rotator R) { local vector X, Y, Z; GetAxes(R, X, Y, Z); }",
    );
    fires(
        "arg-type",
        "class T extends Actor; function F() { SetOwner('Me'); }",
        "class T extends Actor; function F() { SetOwner(None); }",
    );
    fires(
        "assign-const",
        "class T extends Actor; const MaxAmmo = 30; var int Ammo; function F() { MaxAmmo = 40; }",
        "class T extends Actor; const MaxAmmo = 30; var int Ammo; function F() { Ammo = MaxAmmo; }",
    );
    fires(
        "assign-const",
        "class T extends Actor; function F() { Kind = 2; }",
        "class T extends Actor; function F() { bNewFlag = Kind == 2; }",
    );
    fires(
        "deprecated-ref",
        "class T extends Actor; function F() { if (bOldFlag) Owner = None; }",
        "class T extends Actor; function F() { if (bNewFlag) Owner = None; }",
    );
    fires(
        "unused-param",
        "class T extends Actor; var int Health; function Heal(int Amount, Actor Healer) { Health += Amount; } event Destroyed() { Heal(1, None); }",
        "class T extends Actor; var int Health; function Heal(int Amount) { Health += Amount; } event Destroyed() { Heal(1); }",
    );
    fires(
        "unused-state",
        "class T extends Actor; state Husk { }",
        "class T extends Actor; state Husk { } event Destroyed() { GotoState('Husk'); }",
    );
    fires(
        "unchecked-load",
        "class T extends Actor; function F() { DynamicLoadObject(\"A.B\", class'Actor').Destroy(); }",
        "class T extends Actor; function F() { local Object O; O = DynamicLoadObject(\"A.B\", class'Actor'); if (O != None) {} }",
    );
}

#[test]
fn unresolved_context() {
    let msgs = |src: &str| -> Vec<String> {
        let w = ws(&[("T", src)]);
        let f = w
            .file_id(std::path::Path::new("/src/Test/Classes/T.uc"))
            .unwrap();
        w.diagnostics(f)
            .into_iter()
            .filter(|d| d.code == "unresolved")
            .map(|d| d.msg)
            .collect()
    };
    assert!(
        msgs("class T extends Actor; function F() { Super.Destroyd(); }")[0]
            .contains("no parent class of T has a function 'Destroyd' (did you mean 'Destroy'?)")
    );
    assert!(
        msgs("class T extends Actor; state A { ignores Destroyd; }")[0]
            .starts_with("state ignores 'Destroyd'")
    );
    assert!(msgs("class T extends Actor; state A extends B {}")[0].starts_with("no state 'B'"));
    assert!(
        msgs("class T extends Actor; function F() { G(); } state S { function G() {} }")[0]
            .contains("only declared inside state S")
    );
    assert!(msgs("class T extends Actor; var Actr A;")[0].contains("did you mean 'Actor'"));
}

#[test]
fn macros() {
    let mut w = Workspace::new();
    let add = |w: &mut Workspace, path: &str, text: &str| {
        let (fd, _) = uc_sema::index::summarize(PathBuf::from(path), text.into());
        w.upsert(fd, None);
    };
    add(&mut w, "/src/Core/Classes/Object.uc", OBJECT);
    add(
        &mut w,
        "/src/Core/Globals.uci",
        "`define ShowVar(expr) \"`expr\"\n",
    );
    add(
        &mut w,
        "/src/Test/Globals.uci",
        "`define MAXSQUAD 6\n`define WITH_BOTS\n",
    );
    add(
        &mut w,
        "/src/Test/Classes/Balance.uci",
        "`define Cost 300\n",
    );
    add(
        &mut w,
        "/src/Test/Classes/T.uc",
        "class T extends Object;\n`include(Balance.uci)\nfunction F() {\n  local int i;\n  i = `Cost + `MAXSQUAD;\n  `log(`ShowVar(i));\n  i = `Nope;\n`if(`isdefined(WITH_BOTS))\n  i = 1;\n`else\n  i = 2;\n`endif\n`if(`isdefined(debug))\n  i = 3;\n`endif\n}\n",
    );
    w.refresh();
    let f = w
        .file_id(std::path::Path::new("/src/Test/Classes/T.uc"))
        .unwrap();
    assert_eq!(
        w.find_macro(f, "cost").map(|d| d.body),
        Some("300".to_string())
    );
    assert_eq!(
        w.find_macro(f, "maxsquad").map(|d| d.body),
        Some("6".to_string())
    );
    assert!(w.find_macro(f, "showvar").is_some());
    let unknown: Vec<String> = w.unknown_macros(f).into_iter().map(|x| x.1).collect();
    assert_eq!(unknown, vec!["nope".to_string()]);
    let text = w.file(f).text.clone();
    let inactive: Vec<&str> = w
        .inactive_ranges(f)
        .iter()
        .map(|(s, _)| text[s.start as usize..s.end as usize].trim())
        .collect();
    assert_eq!(inactive, vec!["i = 2;", "i = 3;"]);
    w.defines = vec!["debug".into()];
    assert_eq!(w.inactive_ranges(f).len(), 1);
}

#[test]
fn none_check_fix() {
    let t = fix_clears(
        "unchecked-cast",
        "class T extends Actor;\nfunction F(Actor A)\n{\n\tT(A).Owner = None;\n}\n",
    );
    assert!(
        t.contains("\tif (T(A) != None)\n\t{\n\t\tT(A).Owner = None;\n\t}"),
        "{}",
        t
    );
}

#[test]
fn config_values() {
    let dir = std::env::temp_dir().join(format!("ucsema-cfg-{}", std::process::id()));
    let cfg = dir.join("Config");
    let loc = dir.join("Localization").join("INT");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&loc).unwrap();
    std::fs::write(
        cfg.join("DefaultGame.ini"),
        "[Test.T]\nMaxBots=12\n+Maps=A\n+Maps=B\n",
    )
    .unwrap();
    std::fs::write(loc.join("Test.int"), "[T]\nTitle=\"Hello\"\n").unwrap();
    let mut w = ws(&[("T", "class T extends Actor config(Game); var config int MaxBots; var config array<string> Maps; var localized string Title; defaultproperties { MaxBots=4 }"), ("U", "class U extends T;")]);
    let (c, l) = uc_sema::config::ConfigIndex::discover(&[dir.join("Src")]);
    w.set_config(uc_sema::config::ConfigIndex::load(&c, &l));
    let (from, es) = w.config_values("u", "maxbots").expect("config for U via T");
    assert_eq!(from, "T");
    assert_eq!(es[0].value, "12");
    assert_eq!(w.config_values("t", "maps").unwrap().1.len(), 2);
    assert_eq!(
        w.localized_values("u", "title").unwrap().1[0].value,
        "\"Hello\""
    );
    let (_, d) = w.effective_defaults("u", "maxbots").unwrap();
    assert_eq!(d[0].1, "MaxBots=4");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nested_labels() {
    fires(
        "unknown-label",
        "class T extends Actor; state S { function F() { GotoState(, 'Strafe'); } Begin: if (Owner != None) { Strafx: Sleep(1); } }",
        "class T extends Actor; state S { function F() { GotoState(, 'Strafe'); } Begin: if (Owner != None) { Strafe: Sleep(1); } }",
    );
}

/// patterns an audit of a large game tree found reported wrongly
#[test]
fn audit_false_positives() {
    // a spawn latched by `if (X == None)` runs once, not every frame
    fires(
        "hot-spawn",
        "class T extends Actor; var Actor A; event Tick(float DT) { A = Spawn(class'Actor'); }",
        "class T extends Actor; var Actor A; event Tick(float DT) { if (A == None) A = Spawn(class'Actor'); }",
    );
    // a function Tick only calls under a condition is not per-frame
    fires(
        "hot-spawn",
        "class T extends Actor; event Tick(float DT) { Boom(); } function Boom() { Spawn(class'Actor'); }",
        "class T extends Actor; var int Health; event Tick(float DT) { if (Health <= 0) Boom(); } function Boom() { Spawn(class'Actor'); }",
    );
    // UTVehicle seat variables named from TurretVarPrefix are handled by the parent
    fires(
        "repnotify-unhandled",
        "class T extends Actor; var repnotify vector GunFlashLocation;",
        "class T extends Actor; var repnotify vector GunFlashLocation; defaultproperties { Seats(0)=(TurretVarPrefix=\"Gun\") }",
    );
    // after Destroy(), using locals is fine; touching self is not
    fires(
        "after-destroy",
        "class T extends Actor; var int N; function F() { Destroy(); N = 1; }",
        "class T extends Actor; function F(Actor B) { local Actor D; D = B; Destroy(); if (D != None) D.Destroy(); }",
    );
    // falling into a case that only breaks, or breaking conditionally, is deliberate
    fires(
        "fallthrough",
        "class T extends Actor; function F(int i) { switch (i) { case 0: i = 1; case 1: i = 2; break; } }",
        "class T extends Actor; function F(int i) { switch (i) { case 0: if (i > 0) { i = 1; break; } case 1: i = 2; break; } }",
    );
    // a default written as static storage and read back as default.X
    fires(
        "default-write",
        "class T extends Actor; var int N; function F() { default.N = 1; }",
        "class T extends Actor; var int N; function F() { default.N = default.N + 1; }",
    );
    // a returns-nothing object function is idiomatic; a bool one is a forgotten return
    fires(
        "missing-return",
        "class T extends Actor; function bool F(int i) { if (i > 0) return true; }",
        "class T extends Actor; function Actor F(int i) { if (i > 0) return self; }",
    );
}

#[test]
fn audit_leftovers() {
    // rpc-return: reported where a client uses the result, not for server-side callers
    fires(
        "rpc-return",
        "class T extends Actor; reliable server function bool Buy() { return true; } simulated function F() { if (Buy()) {} }",
        "class T extends Actor; reliable server function bool Buy() { return true; } simulated function F() { Buy(); }",
    );
    fires(
        "rpc-return",
        "class T extends Actor; reliable server function bool Buy() { return true; } simulated function F() { if (Buy()) {} }",
        "class T extends Actor; reliable server function bool Buy() { return true; } simulated function F() { if (Role == ROLE_Authority && Buy()) {} }",
    );
    // hot-reliable: the callee sets the variable the caller tests, so it runs once
    fires(
        "hot-reliable",
        "class T extends Actor; var float Speed; reliable server function Boost() { } event Tick(float D) { if (Speed < 1) Boost(); }",
        "class T extends Actor; var float Speed; reliable server function Boost() { Speed = 10; } event Tick(float D) { if (Speed < 1) Boost(); }",
    );
    // client-none: a cast compared with None is a guard
    fires(
        "client-none",
        "class T extends Actor; simulated function F() { WorldInfo.Game.Reset(); }",
        "class T extends Actor; simulated function F() { if (GameInfo(WorldInfo.Game) == None) return; WorldInfo.Game.Reset(); }",
    );
}

#[test]
fn network_rules() {
    fires(
        "client-write",
        "class T extends Actor; var int Team; replication { if (bNetDirty) Team; } reliable client function ClientSet() { Team = 1; }",
        "class T extends Actor; var int Team; replication { if (bNetDirty) Team; } reliable client function ClientSet() { if (Role == ROLE_Authority) Team = 1; }",
    );
    fires(
        "simulated-call",
        "class T extends Actor; function Paint() { Kind2 = 1; } var int Kind2; simulated event Tick(float D) { Paint(); }",
        "class T extends Actor; simulated function Paint() { Kind2 = 1; } var int Kind2; simulated event Tick(float D) { Paint(); }",
    );
    // a simulated helper only server code calls never runs on a client
    fires(
        "simulated-call",
        "class T extends Actor; function Paint() { Kind2 = 1; } var int Kind2; simulated function F() { Paint(); } simulated event Tick(float D) { F(); }",
        "class T extends Actor; function Paint() { Kind2 = 1; } var int Kind2; simulated function F() { Paint(); } function Tick2() { F(); } event Tick(float D) { Tick2(); }",
    );
    fires(
        "never-cleared",
        "class T extends Actor; function F(Actor A) { A.SetTimer(1, true, 'Ping', self); } function Ping() {}",
        "class T extends Actor; function F(Actor A) { A.SetTimer(1, true, 'Ping', self); } event Destroyed() { Owner.ClearTimer('Ping', self); } function Ping() {}",
    );
}

#[test]
fn flow_rules() {
    fires(
        "none-path",
        "class T extends Actor; function F(Actor A) { if (A == None) { Kind2 = 1; } A.SetOwner(self); } var int Kind2;",
        "class T extends Actor; function F(Actor A) { if (A == None) { return; } A.SetOwner(self); } var int Kind2;",
    );
    // a bool local carries the check: no path with A None reaches the access
    fires(
        "none-path",
        "class T extends Actor; function F(Actor A) { local bool b; if (A != None) b = true; if (A == None) Kind2 = 1; A.SetOwner(self); } var int Kind2;",
        "class T extends Actor; function F(Actor A) { local bool b; if (A != None) b = true; if (b) A.SetOwner(self); } var int Kind2;",
    );
    // correlated through a number: the None case only happens when K is 2
    fires(
        "none-path",
        "class T extends Actor; function F(Actor A, int K) { if (A == None && K != 2) return; A.SetOwner(self); }",
        "class T extends Actor; function F(Actor A, int K) { if (A == None && K != 2) return; if (K == 0) A.SetOwner(self); }",
    );
    fires(
        "none-deref",
        "class T extends Actor; function F() { local Actor A; A.SetOwner(self); A = Owner; Kind2 = 1; } var int Kind2;",
        "class T extends Actor; function F() { local Actor A; A = Owner; A.SetOwner(self); Kind2 = 1; } var int Kind2;",
    );
    fires(
        "check-after-use",
        "class T extends Actor; function F(Actor A) { A.SetOwner(self); if (A != None) Kind2 = 1; } var int Kind2;",
        "class T extends Actor; function F(Actor A) { if (A != None) { A.SetOwner(self); Kind2 = 1; } } var int Kind2;",
    );
    // short-circuit: `A != None && A.X` is the guarded form
    fires(
        "check-after-use",
        "class T extends Actor; function bool F(Actor A) { return A.Kind == 1 && A != None; }",
        "class T extends Actor; function bool F(Actor A) { return A != None && A.Kind == 1; }",
    );
    fires(
        "redundant-none-check",
        "class T extends Actor; function F(Actor A) { if (A != None) { if (A != None) A.SetOwner(self); } }",
        "class T extends Actor; function F(Actor A) { if (A != None) { A.SetOwner(self); } }",
    );
    // a call may change a member, so a second check of a member is not redundant
    fires(
        "redundant-none-check",
        "class T extends Actor; function F() { if (Owner != None) { if (Owner != None) Kind2 = 1; } } var int Kind2;",
        "class T extends Actor; function F() { if (Owner != None) { SetOwner(None); if (Owner != None) Kind2 = 1; } } var int Kind2;",
    );
    fires(
        "dead-store",
        "class T extends Actor; function int F(int A) { local int X; X = A * 2; X = A * 3; return X; }",
        "class T extends Actor; function int F(int A) { local int X; X = A * 2; X += A * 3; return X; }",
    );
    // out parameters and macro arguments are read by someone else
    fires(
        "dead-store",
        "class T extends Actor; function F(int A, out int B) { local int X; X = A * 2; B = A; }",
        "class T extends Actor; function F(int A, out int B) { local int X; X = A * 2; `log(X); B = A; }",
    );
}

#[test]
fn summary_rules() {
    fires(
        "unchecked-return",
        "class T extends Actor; function Actor Find(int K) { if (K > 0) return Owner; return None; } function F() { local Actor A; A = Find(1); A.SetOwner(self); }",
        "class T extends Actor; function Actor Find(int K) { if (K > 0) return Owner; return None; } function F() { local Actor A; A = Find(1); if (A != None) A.SetOwner(self); }",
    );
    fires(
        "hot-complexity",
        "class T extends Actor; event Tick(float DT) { Scan(); } function Scan() { Look(); } function Look() { local Actor A; foreach AllActors(class'Actor', A) { A.SetOwner(self); } }",
        "class T extends Actor; event Tick(float DT) { } function Scan() { Look(); } function Look() { local Actor A; foreach AllActors(class'Actor', A) { A.SetOwner(self); } }",
    );
    fires(
        "nested-iteration",
        "class T extends Actor; function F() { local Actor A, B; foreach AllActors(class'Actor', A) { foreach AllActors(class'Actor', B) { B.SetOwner(A); } } }",
        "class T extends Actor; function F() { local Actor A, B; foreach AllActors(class'Actor', A) { A.SetOwner(self); } foreach AllActors(class'Actor', B) { B.SetOwner(self); } }",
    );
}

#[test]
fn replication_audit() {
    fires(
        "repl-unread",
        "class T extends Actor; var int Hits; replication { if (bNetDirty) Hits; } function F() { Hits = 3; }",
        "class T extends Actor; var int Hits; replication { if (bNetDirty) Hits; } function F() { Hits = 3; } simulated function int G() { return Hits; }",
    );
    fires(
        "repl-constant",
        "class T extends Actor; var int Hits; replication { if (bNetDirty) Hits; } simulated function int G() { return Hits; }",
        "class T extends Actor; var int Hits; replication { if (bNetDirty) Hits; } function F() { Hits++; } simulated function int G() { return Hits; }",
    );
    fires(
        "repnotify-none",
        "class T extends Actor; var repnotify Actor Target; replication { if (bNetDirty) Target; } simulated event ReplicatedEvent(name VarName) { if (VarName == 'Target') Target.SetOwner(self); }",
        "class T extends Actor; var repnotify Actor Target; replication { if (bNetDirty) Target; } simulated event ReplicatedEvent(name VarName) { if (VarName == 'Target' && Target != None) Target.SetOwner(self); }",
    );
    fires(
        "early-replicated-read",
        "class T extends Actor; var int Team; replication { if (bNetDirty) Team; } simulated event PostBeginPlay() { Paint(Team); } simulated function Paint(int K) { Team = K; }",
        "class T extends Actor; var int Team; replication { if (bNetDirty) Team; } simulated event PostNetBeginPlay() { Paint(Team); } simulated function Paint(int K) { Team = K; }",
    );
}

#[test]
fn structure_rules() {
    fires(
        "write-only-var",
        "class T extends Actor; var Actor Last; function F() { Last = None; }",
        "class T extends Actor; var Actor Last; function F() { Last = None; } function G() { if (Last == None) { Last = Owner; } }",
    );
    fires(
        "state-timer",
        "class T extends Actor; function Pulse() { } state Busy { function BeginState(name P) { SetTimer(1.0, true, 'Pulse'); } }",
        "class T extends Actor; function Pulse() { } state Busy { function BeginState(name P) { SetTimer(1.0, true, 'Pulse'); } function EndState(name N) { ClearTimer('Pulse'); } }",
    );
    fires(
        "duplicate-condition",
        "class T extends Actor; function F(int K) { if (K == 0) Destroyed(); else if (K == 0) PostBeginPlay(); }",
        "class T extends Actor; function F(int K) { if (K == 0) Destroyed(); else if (K == 1) PostBeginPlay(); }",
    );
    fires(
        "identical-branches",
        "class T extends Actor; function F(int K) { if (K == 0) Destroyed(); else Destroyed(); }",
        "class T extends Actor; function F(int K) { if (K == 0) Destroyed(); else PostBeginPlay(); }",
    );
    fires(
        "same-operands",
        "class T extends Actor; function bool F(Actor A, Actor B) { return A.Owner == A.Owner; }",
        "class T extends Actor; function bool F(Actor A, Actor B) { return A.Owner == B.Owner; }",
    );
    fires(
        "array-only-grows",
        "class T extends Actor; var array<Actor> Seen; function Touch2(Actor A) { Seen.AddItem(A); }",
        "class T extends Actor; var array<Actor> Seen; function Touch2(Actor A) { Seen.AddItem(A); } function Forget(Actor A) { Seen.RemoveItem(A); }",
    );
    fires(
        "struct-copy",
        "class T extends Actor; struct Big { var int A, B, C, D, E, F, G, H; }; var Big S; function Use(Big X) { } event Tick(float D) { Use(S); }",
        "class T extends Actor; struct Big { var int A, B, C, D, E, F, G, H; }; var Big S; function Use(const out Big X) { } event Tick(float D) { Use(S); }",
    );
    fires(
        "push-without-pop",
        "class T extends Actor; function F() { PushState('Busy'); } state Busy { }",
        "class T extends Actor; function F() { PushState('Busy'); } state Busy { Begin: PopState(); }",
    );
}

#[test]
fn client_taint() {
    fires(
        "client-taint",
        "class T extends Actor; var array<int> Slots; reliable server function ServerSet(int Slot) { Slots[Slot] = 1; }",
        "class T extends Actor; var array<int> Slots; reliable server function ServerSet(int Slot) { if (Slot < 0 || Slot >= 4) return; Slots[Slot] = 1; }",
    );
    // through a local and a helper of the same class
    fires(
        "client-taint",
        "class T extends Actor; reliable server function ServerMake(class<Actor> C) { local class<Actor> K; K = C; Make(K); } function Make(class<Actor> M) { Spawn(M); }",
        "class T extends Actor; reliable server function ServerMake(class<Actor> C) { local class<Actor> K; if (C == class'Actor') { K = C; Make(K); } } function Make(class<Actor> M) { Spawn(M); }",
    );
    fires(
        "client-taint",
        "class T extends Actor; reliable server function ServerRepeat(int N) { local int i; for (i = 0; i < N; i++) Destroyed(); }",
        "class T extends Actor; reliable server function ServerRepeat(int N) { local int i; for (i = 0; i < Min(N, 8); i++) Destroyed(); }",
    );
    // static arrays drop out-of-range writes
    let c = codes("class T extends Actor; var int Fixed[4]; reliable server function ServerSet(int Slot) { Fixed[Slot] = 1; }");
    assert!(!c.contains(&"client-taint"));
}

#[test]
fn range_rules() {
    fires(
        "index-range",
        "class T extends Actor; var int Slots[4]; function F() { local int i; for (i = 0; i <= 4; i++) Slots[i] = 0; }",
        "class T extends Actor; var int Slots[4]; function F() { local int i; for (i = 0; i < 4; i++) Slots[i] = 0; }",
    );
    fires(
        "index-out-of-range",
        "class T extends Actor; var array<int> L; function F() { local int i; for (i = 0; i <= L.Length; i++) L[i] = 0; }",
        "class T extends Actor; var array<int> L; function F() { local int i; for (i = 0; i <= L.Length; i++) { if (i == L.Length) break; L[i] = 0; } }",
    );
    fires(
        "index-range",
        "class T extends Actor; var int Slots[4]; function F() { Slots[4] = 1; }",
        "class T extends Actor; var int Slots[4]; function F() { Slots[3] = 1; }",
    );
    fires(
        "zero-divisor",
        "class T extends Actor; function float F() { local Actor A; local int N; local float S; N = 0; foreach AllActors(class'Actor', A) { S += 1; N++; } return S / N; }",
        "class T extends Actor; function float F() { local Actor A; local int N; local float S; N = 0; foreach AllActors(class'Actor', A) { S += 1; N++; } if (N == 0) return 0; return S / N; }",
    );
    fires(
        "divide-by-zero",
        "class T extends Actor; function float F(float X) { return X / 0; }",
        "class T extends Actor; function float F(float X) { return X / 2; }",
    );
    fires(
        "none-arg",
        "class T extends Actor; function Heal(Actor P) { P.SetOwner(self); } function F() { Heal(None); }",
        "class T extends Actor; function Heal(Actor P) { if (P == None) return; P.SetOwner(self); } function F() { Heal(None); }",
    );
}

#[test]
fn type_rules() {
    let codes_of = |t: &str| {
        let w = ws(&[("Pawn", "class Pawn extends Actor; var Controller Controller;"), ("Controller", "class Controller extends Actor; var Pawn Pawn;"), ("Bot", "class Bot extends Controller;"), ("T", t)]);
        let f = w.file_id(std::path::Path::new("/src/Test/Classes/T.uc")).unwrap();
        w.diagnostics(f).into_iter().map(|d| d.code).collect::<Vec<_>>()
    };
    assert!(codes_of("class T extends Actor; function F(Pawn P) { local Bot B; B = Bot(P); }").contains(&"impossible-cast"));
    assert!(!codes_of("class T extends Actor; function F(Pawn P) { local Bot B; B = Bot(P.Controller); }").contains(&"impossible-cast"));
    assert!(codes_of("class T extends Actor; function F(Bot B) { local Controller C; C = Controller(B); }").contains(&"redundant-cast"));
    assert!(codes_of("class T extends Actor; function bool F(Pawn P) { return P.IsA('Bot'); }").contains(&"impossible-isa"));
    // refined by what the local holds
    assert!(codes_of("class T extends Actor; function F() { local Actor A; local Bot B; A = Spawn(class'Pawn'); B = Bot(A); }").contains(&"impossible-cast"));
    assert!(!codes_of("class T extends Actor; function F(Actor X) { local Actor A; local Bot B; A = Spawn(class'Pawn'); A = X; B = Bot(A); }").contains(&"impossible-cast"));
}

#[test]
fn clone_rules() {
    let body = |v: &str, extra: &str| format!("{{ local int i; local Actor A; for (i = 0; i < 10; i++) {{ A = Spawn(class'Actor'); if (A != None) {{ A.SetOwner(self); A.SetOwner(Owner); }} {v} = {v} + i * 2; }} if ({v} > 100) {{ {v} = 100; }} {extra} }}");
    let a = format!("class A extends Actor; var int Total; function Fill() {}", body("Total", ""));
    let b = format!("class T extends Actor; var int Sum; function Fill() {}", body("Sum", ""));
    let w = ws(&[("A", a.as_str()), ("T", b.as_str())]);
    let f = w.file_id(std::path::Path::new("/src/Test/Classes/T.uc")).unwrap();
    assert!(w.diagnostics(f).iter().any(|d| d.code == "duplicate-code"));
    let c = format!("class T extends Actor; var int Sum; function Fill() {}", body("Sum", "SetOwner(None); Sum = 3;"));
    let w = ws(&[("A", a.as_str()), ("T", c.as_str())]);
    let f = w.file_id(std::path::Path::new("/src/Test/Classes/T.uc")).unwrap();
    let codes: Vec<_> = w.diagnostics(f).iter().map(|d| d.code).collect();
    assert!(codes.contains(&"drifted-copy") && !codes.contains(&"duplicate-code"), "{:?}", codes);
}

#[test]
fn config_rules() {
    let dir = std::env::temp_dir().join(format!("uc-cfg-test-{}", std::process::id()));
    let (cfg, loc) = (dir.join("Config"), dir.join("Localization").join("INT"));
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&loc).unwrap();
    std::fs::write(cfg.join("DefaultGame.ini"), "[Test.T]\nLimit=4\nLimitt=5\n").unwrap();
    std::fs::write(loc.join("Test.int"), "[T]\nTitle=\"Hi\"\nOldTitle=\"x\"\n[Msgs]\nHello=\"Hello\"\n").unwrap();
    let mut w = ws(&[("T", "class T extends Actor config(Game); var config int Limit; var localized string Title; var localized string Empty2; function string F() { return Title $ Empty2 $ Localize(\"Msgs\", \"Hello\", \"Test\") $ Localize(\"Msgs\", \"Bye\", \"Test\"); }")]);
    w.set_config(uc_sema::config::ConfigIndex::load(&[cfg], &[loc]));
    let f = w.file_id(std::path::Path::new("/src/Test/Classes/T.uc")).unwrap();
    let d = w.diagnostics(f);
    let has = |c: &str, m: &str| d.iter().any(|x| x.code == c && x.msg.contains(m));
    assert!(has("ini-unknown-key", "Limitt"), "{:?}", d.iter().map(|x| (x.code, x.msg.clone())).collect::<Vec<_>>());
    assert!(!has("ini-unknown-key", "Limit ("));
    assert!(has("loc-unknown-key", "OldTitle"));
    assert!(has("loc-missing", "Bye") && !has("loc-missing", "Hello"));
    assert!(has("loc-empty", "Empty2") && !has("loc-empty", "Title"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compile_rules() {
    let codes_of = |t: &str| {
        let w = ws(&[("Pawn", "class Pawn extends Actor; var Controller Controller;"), ("Controller", "class Controller extends Actor; var Pawn Pawn;"), ("T", t)]);
        let f = w.file_id(std::path::Path::new("/src/Test/Classes/T.uc")).unwrap();
        w.diagnostics(f).into_iter().map(|d| d.code).collect::<Vec<_>>()
    };
    let pairs = [
        ("type-mismatch", "class T extends Actor; function F() { local Pawn P; P = Owner; }", "class T extends Actor; function F() { local Pawn P; P = Pawn(Owner); }"),
        ("type-mismatch", "class T extends Actor; function F(Controller C) { local Pawn P; P = C; }", "class T extends Actor; function F(Controller C) { local Pawn P; P = C.Pawn; }"),
        ("type-mismatch", "class T extends Actor; function G(Pawn P) { } function F() { G(Owner); }", "class T extends Actor; function G(Actor P) { } function F() { G(Owner); }"),
        ("type-mismatch", "class T extends Actor; function Pawn F() { return Owner; }", "class T extends Actor; function Actor F() { return Owner; }"),
        ("type-mismatch", "class T extends Actor; function F() { local Controller C; C = Spawn(class'Pawn'); }", "class T extends Actor; function F() { local Pawn P; P = Spawn(class'Pawn'); }"),
        ("return-value", "class T extends Actor; function F() { return 1; }", "class T extends Actor; function int F() { return 1; }"),
        ("type-mismatch", "class T extends Actor; function F() { local int I; I = Owner; }", "class T extends Actor; function F() { local int I; I = Kind; }"),
        ("type-mismatch", "class T extends Actor; function F() { local Actor A; A = 'Name'; }", "class T extends Actor; function F() { local Actor A; A = None; }"),
        ("type-mismatch", "class T extends Actor; function F() { local float D; D = Location * 2.0; }", "class T extends Actor; function F() { local vector D; D = Location * 2.0; }"),
        ("condition-type", "class T extends Actor; function F() { if (Owner) Destroy(); }", "class T extends Actor; function F() { if (Owner != None) Destroy(); }"),
        ("condition-type", "class T extends Actor; function F() { if (!Kind) Destroy(); }", "class T extends Actor; function F() { if (Kind == 0) Destroy(); }"),
        // UCC: Expression has no effect
        ("no-effect", "class T extends Actor; function F() { local int I; I == 1; }", "class T extends Actor; function F() { local int I; I = 1; I++; }"),
        ("no-effect", "class T extends Actor; function F() { Pawn(Owner); }", "class T extends Actor; function F() { Pawn(Owner).Destroy(); }"),
        // execSwitch memcmps the FStrings of a dynamic array element
        ("string-switch-element", "class T extends Actor; var array<string> A; function F() { switch (A[0]) { case \"x\": Destroy(); } }", "class T extends Actor; var array<string> A; function F() { local string S; S = A[0]; switch (S) { case \"x\": Destroy(); } }"),
        // an enum takes only its own enum (ConversionCost: illegal enum cast)
        ("type-mismatch", "class T extends Actor; enum EA { A_One }; enum EB { B_One }; var EA X; var EB Y; function F() { X = Y; }", "class T extends Actor; enum EA { A_One }; enum EB { B_One }; var EA X; var EB Y; function F() { X = A_One; X = EA(Y); }"),
        ("type-mismatch", "class T extends Actor; enum EA { A_One }; var EA X; function F(byte B) { X = B; }", "class T extends Actor; enum EA { A_One }; var EA X; function F(byte B) { B = X; }"),
        // an out parameter takes exactly its type
        ("type-mismatch", "class T extends Actor; function G(out int I) { } function F() { local byte B; G(B); }", "class T extends Actor; function G(out int I) { } function F() { local int B; G(B); }"),
    ];
    for (code, bad, good) in pairs {
        assert!(codes_of(bad).contains(&code), "{} did not fire on {}: {:?}", code, bad, codes_of(bad));
        assert!(!codes_of(good).contains(&code), "{} fired on {}", code, good);
    }
}

#[test]
fn override_rules_follow_ucc() {
    let codes_of = |p: &str, t: &str| {
        let w = ws(&[("P", p), ("T", t)]);
        let f = w.file_id(std::path::Path::new("/src/Test/Classes/T.uc")).unwrap();
        w.diagnostics(f).into_iter().map(|d| d.code).collect::<Vec<_>>()
    };
    // static must match
    assert!(codes_of("class P extends Actor; static function int G() { return 1; }", "class T extends P; function int G() { return 2; }").contains(&"override-specifiers"));
    assert!(!codes_of("class P extends Actor; static function int G() { return 1; }", "class T extends P; static function int G() { return 2; }").contains(&"override-specifiers"));
    // `const` and `public` are not held by UDK's compiler
    assert!(!codes_of("class P extends Actor; native function vector L() const;", "class T extends P; function vector L() { return vect(0,0,0); }").contains(&"override-specifiers"));
    // return type is part of the signature
    assert!(codes_of("class P extends Actor; function int G() { return 1; }", "class T extends P; function float G() { return 2; }").contains(&"override-params"));
    // a private parent function is not overridden: any signature, even final
    let c = codes_of("class P extends Actor; final private function G(int A) { }", "class T extends P; function G() { }");
    assert!(!c.contains(&"override-params") && !c.contains(&"override-final"), "{:?}", c);
}

#[test]
fn engine_semantics() {
    let diags = |t: &str| {
        let w = ws(&[("T", t)]);
        let f = w.file_id(std::path::Path::new("/src/Test/Classes/T.uc")).unwrap();
        w.diagnostics(f).into_iter().map(|d| (d.code, d.msg)).collect::<Vec<_>>()
    };
    // string == is case-sensitive (appStrcmp); names are not
    let d = diags("class T extends Actor; function int F(string S, name N) { if (S == \"Abc\") return 1; else if (S == \"abc\") return 2; if (N == 'Abc') return 3; else if (N == 'abc') return 4; return 0; }");
    assert_eq!(d.iter().filter(|x| x.0 == "duplicate-condition").count(), 1, "{:?}", d);
    // a negative index fails even for writes; a write past the end grows the array
    let d = diags("class T extends Actor; var array<int> A; function F() { local int i; A[-1] = 2; for (i = 0; i <= A.Length; i++) A[i] = i; }");
    assert!(d.iter().any(|x| x.0 == "index-out-of-range" && x.1.contains("negative")), "{:?}", d);
    assert!(d.iter().any(|x| x.0 == "index-out-of-range" && x.1.contains("never ends")), "{:?}", d);
    // a static array index is clamped
    let d = diags("class T extends Actor; var int S[4]; function int F() { return S[4]; }");
    assert!(d.iter().any(|x| x.0 == "index-range" && x.1.contains("S[3]")), "{:?}", d);
}

#[test]
fn timer_params_in_subclasses() {
    // the timer target's static type lacks the function: every subclass version must need
    // arguments before the timer is reported, whatever order the files were indexed in
    let caller = "class T extends Actor;\nfunction Go() { Owner.SetTimer(0.4,, 'Swap'); }\n";
    let needs = "class B extends Actor;\nfunction Swap(int Team) { }\n";
    let opt = "class C extends Actor;\nfunction Swap(optional int Team) { }\n";
    let get = |files: &[(&str, &str)]| -> bool {
        let w = ws(files);
        let f = w.file_id(std::path::Path::new("/src/Test/Classes/T.uc")).unwrap();
        w.diagnostics(f).iter().any(|d| d.code == "timer-params")
    };
    assert!(!get(&[("T", caller), ("B", needs), ("C", opt)]));
    assert!(!get(&[("C", opt), ("B", needs), ("T", caller)]));
    assert!(get(&[("T", caller), ("B", needs)]));
}

#[test]
fn wrong_literal_argument_reported_once() {
    let w = ws(&[(
        "T",
        "class T extends Actor;\nstruct Sock { var int H; };\nfunction Use(Sock S) { }\nfunction F() { Use(1); }\n",
    )]);
    let f = w.file_id(std::path::Path::new("/src/Test/Classes/T.uc")).unwrap();
    let codes: Vec<&str> = w.diagnostics(f).iter().map(|d| d.code).filter(|c| *c == "arg-type" || *c == "type-mismatch").collect();
    assert_eq!(codes, vec!["arg-type"]);
}
