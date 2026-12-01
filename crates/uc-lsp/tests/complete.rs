//! Context completion offers what fits where the cursor (`|`) is.
use std::path::PathBuf;
use uc_lsp::complete::{context, Extra};
use uc_sema::*;

const OBJECT: &str = "class Object native;
native(113) final function GotoState(optional name NewState, optional name Label, optional bool bForceEvents, optional bool bKeepStack);
native final function bool IsInState(name TestState, optional bool bTestStateStack);
native final function bool IsA(name ClassName);
";
const ACTOR: &str = "class Actor extends Object native;
enum EPhysics { PHYS_None, PHYS_Walking, PHYS_Falling };
var EPhysics Physics;
var Actor Owner;
delegate OnHit(Actor Other);
native final function SetTimer(float InRate, optional bool inbLoop, optional Name inTimerFunc='Timer', optional Object inObj);
native final function ClearTimer(optional Name inTimerFunc='Timer', optional Object inObj);
native function ConsoleCommand(string Command);
native final function SetPhysics(EPhysics NewPhysics);
event Touch(Actor Other) { }
function bool Ready(int K) { return true; }
";

fn labels(files: &[(&str, &str)], main: &str) -> Vec<String> {
    let mut ws = Workspace::new();
    let mut src = String::new();
    let mut off = 0;
    for (name, text) in [("Object", OBJECT), ("Actor", ACTOR)].iter().chain(files.iter()) {
        let pkg = if *name == "Object" || *name == "Actor" { "Engine" } else { "Test" };
        let mut t = text.to_string();
        if *name == main {
            off = t.find('|').unwrap();
            t.remove(off);
            src = t.clone();
        }
        let (fd, _) = uc_sema::index::summarize(PathBuf::from(format!("/src/{}/Classes/{}.uc", pkg, name)), t.into());
        ws.upsert(fd, None);
    }
    ws.refresh();
    let _ = src;
    let f = ws.file_id(std::path::Path::new(&format!("/src/Test/Classes/{}.uc", main))).unwrap();
    match context(&ws, f, off) {
        Some((Extra::Replace(v), _)) | Some((Extra::Prepend(v), _)) => {
            let mut v: Vec<_> = v.into_iter().map(|i| (i.sort_text.unwrap_or_default(), i.label)).collect();
            v.sort();
            v.into_iter().map(|x| x.1).collect()
        }
        None => vec![],
    }
}

fn one(src: &str) -> Vec<String> {
    labels(&[("T", src)], "T")
}

#[test]
fn timers() {
    let l = one("class T extends Actor; function Tick2() { SetTimer(1.0, true, '|'); } function Pulse() { } function Hit(int D) { }");
    assert!(l.contains(&"Pulse".to_string()), "{:?}", l);
    // parameterless functions come before ones that need arguments
    let p = l.iter().position(|x| x == "Pulse").unwrap();
    let h = l.iter().position(|x| x == "Hit").unwrap();
    assert!(p < h, "{:?}", l);
    let l = one("class T extends Actor; function Tick2() { ClearTimer('Pu|'); } function Pulse() { }");
    assert!(l.contains(&"Pulse".to_string()), "{:?}", l);
    // the timer's object decides the class
    let l = labels(
        &[("U", "class U extends Actor; function Boom() { }"), ("T", "class T extends Actor; var U Other2; function F() { SetTimer(1.0, false, '|', Other2); }")],
        "T",
    );
    assert!(l.contains(&"Boom".to_string()), "{:?}", l);
}

#[test]
fn states_and_labels() {
    let l = one("class T extends Actor; function F() { GotoState('|'); } state Idle { } state Busy { Begin: Sleep2: }");
    assert!(l.contains(&"Idle".to_string()) && l.contains(&"Busy".to_string()), "{:?}", l);
    let l = one("class T extends Actor; function F() { GotoState('Busy', '|'); } state Busy { function X() { } Begin: Again: }");
    assert!(l.contains(&"Begin".to_string()) && l.contains(&"Again".to_string()), "{:?}", l);
    let l = one("class T extends Actor; function F() { if (IsInState('|')) { } } state Idle { }");
    assert!(l.contains(&"Idle".to_string()), "{:?}", l);
}

#[test]
fn names_classes_and_corpus() {
    let l = one("class T extends Actor; function F(Actor A) { if (A.IsA('T|')) { } }");
    assert!(l.contains(&"T".to_string()), "{:?}", l);
    let l = one("class T extends Actor; var repnotify Actor Target; simulated event ReplicatedEvent(name VarName) { if (VarName == '|') { } }");
    assert!(l.contains(&"Target".to_string()), "{:?}", l);
    // values other call sites already pass
    let l = labels(
        &[("U", "class U extends Actor; function G() { Glow('Brightness'); Glow('Tint'); } function Glow(name P) { }"), ("T", "class T extends U; function F() { Glow('|'); }")],
        "T",
    );
    assert!(l.contains(&"Brightness".to_string()) && l.contains(&"Tint".to_string()), "{:?}", l);
    let l = one("class T extends Actor; exec function God2() { } function F() { ConsoleCommand(\"|\"); }");
    assert!(l.contains(&"God2".to_string()), "{:?}", l);
}

#[test]
fn values() {
    let l = one("class T extends Actor; function F() { if (Physics == |) { } }");
    assert_eq!(l.first().map(|s| s.as_str()), Some("PHYS_None"), "{:?}", l);
    let l = one("class T extends Actor; function F() { SetPhysics(|); }");
    assert!(l.contains(&"PHYS_Falling".to_string()), "{:?}", l);
    let l = one("class T extends Actor; function F() { switch (Physics) { case |\n } }");
    assert!(l.contains(&"PHYS_Walking".to_string()), "{:?}", l);
    let l = one("class T extends Actor; function Hurt(Actor A) { } function F() { OnHit = |; }");
    assert!(l.contains(&"Hurt".to_string()), "{:?}", l);
}

#[test]
fn declarations() {
    let l = one("class T extends Actor;\nsimulated function |\n");
    assert!(l.contains(&"Touch".to_string()) && l.contains(&"Ready".to_string()), "{:?}", l);
    let l = one("class T extends Actor;\nvar bool bX;\ndefaultproperties\n{\n\t|\n}\n");
    assert!(l.contains(&"bX".to_string()) && l.contains(&"Physics".to_string()), "{:?}", l);
    let l = one("class T extends Actor;\ndefaultproperties\n{\n\tPhysics=|\n}\n");
    assert!(l.contains(&"PHYS_Walking".to_string()), "{:?}", l);
    let l = one("class T extends Actor;\nvar(Combat) int Armor;\nvar(|) int Speed;\n");
    assert!(l.contains(&"Combat".to_string()), "{:?}", l);
}
