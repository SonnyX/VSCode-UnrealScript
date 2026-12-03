//! Drive the uc-mcp binary over stdio against a small source tree.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn tree() -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("uc-mcp-test-{}", std::process::id()));
    let files = [
        ("Core/Classes/Object.uc", "class Object native;\nstruct Vector { var float X, Y, Z; };\n"),
        ("Engine/Classes/Actor.uc", "class Actor extends Object native;\nenum EPhysics { PHYS_None, PHYS_Walking };\nvar EPhysics Physics;\nfunction Go() { Physics = PHYS_Walking; }\n"),
        ("Test/Globals.uci", "`define EngObj class'Actor'.static.Find()\n"),
        ("Test/Classes/Thing.uc", "class Thing extends Actor;\nfunction F() { local Vector V; V.X = 1; `EngObj; }\n"),
    ];
    for (p, t) in files {
        let path = root.join(p);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, t).unwrap();
    }
    root
}

struct Server {
    child: std::process::Child,
    out: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl Server {
    fn start(root: &std::path::Path) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_uc-mcp"))
            .arg("--src")
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut s = Server { child, out, id: 0 };
        s.rpc("initialize", json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}));
        s
    }
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let msg = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params});
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", msg).unwrap();
        stdin.flush().unwrap();
        loop {
            let mut line = String::new();
            assert!(self.out.read_line(&mut line).unwrap() > 0, "server closed");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == json!(self.id) {
                return v;
            }
        }
    }
    /// (text, is error)
    fn call(&mut self, tool: &str, args: Value) -> (String, bool) {
        let r = self.rpc("tools/call", json!({"name": tool, "arguments": args}));
        let res = &r["result"];
        let text = res["content"].as_array().map(|c| c.iter().filter_map(|x| x["text"].as_str()).collect::<String>()).unwrap_or_default();
        (text, res["isError"].as_bool().unwrap_or(false))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn macros_enum_values_fields_and_paging() {
    let root = tree();
    let mut s = Server::start(&root);
    let (t, err) = s.call("definition", json!({"symbol": "EngObj"}));
    assert!(!err && t.contains("`define EngObj"), "{}", t);
    let (t, _) = s.call("definition", json!({"symbol": "`EngObj"}));
    assert!(t.contains("Globals.uci"), "{}", t);
    let (t, _) = s.call("find_symbol", json!({"pattern": "engobj"}));
    assert!(t.contains("macro") && t.contains("`EngObj"), "{}", t);
    let (t, err) = s.call("references", json!({"symbol": "`EngObj"}));
    assert!(!err && t.contains("1 uses") && t.contains("Thing.uc"), "{}", t);
    let (t, _) = s.call("search_code", json!({"pattern": "define EngObj"}));
    assert!(t.contains("Globals.uci"), "{}", t);
    let (t, err) = s.call("definition", json!({"symbol": "Actor.PHYS_Walking"}));
    assert!(!err && t.contains("PHYS_Walking"), "{}", t);
    let (t, err) = s.call("references", json!({"symbol": "Actor.PHYS_Walking"}));
    assert!(!err && t.contains("Actor.uc"), "{}", t);
    let (t, err) = s.call("definition", json!({"symbol": "Object.Vector.X"}));
    assert!(!err && t.contains("float X"), "{}", t);
    let (t, err) = s.call("references", json!({"symbol": "Object.Vector.X"}));
    assert!(!err && t.contains("Thing.uc"), "{}", t);
    let (t, err) = s.call("definition", json!({"symbol": "Object.Vector.W"}));
    assert!(err && t.contains("no field W"), "{}", t);
    let (t, _) = s.call("definition", json!({"symbol": "Thing.F", "cursor": 500}));
    assert!(t.contains("nothing at cursor=500"), "{}", t);
    drop(s);
    let _ = std::fs::remove_dir_all(root);
}
