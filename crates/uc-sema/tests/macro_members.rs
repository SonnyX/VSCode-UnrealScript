//! Member access on a macro: `` `Eng.Core.Bind(x)`` resolves through the macro's body.
use std::path::PathBuf;
use uc_sema::resolve::{Role, Sym};
use uc_sema::*;

const OBJECT: &str = "class Object native;\n";
const ENGINE: &str =
    "class Engine extends Object native;\nnative static final function Engine GetEngine();\n";

fn ws(files: &[(&str, &str)]) -> Workspace {
    let mut w = Workspace::new();
    let add = |w: &mut Workspace, path: &str, text: &str| {
        let (fd, _) = uc_sema::index::summarize(PathBuf::from(path), text.into());
        w.upsert(fd, None);
    };
    add(&mut w, "/src/Core/Classes/Object.uc", OBJECT);
    add(&mut w, "/src/Engine/Classes/Engine.uc", ENGINE);
    for (p, t) in files {
        add(&mut w, p, t);
    }
    w.refresh();
    w
}

/// what the identifier at the `n`th occurrence of `needle` in `path` resolves to
fn sym_at(w: &Workspace, path: &str, needle: &str, n: usize) -> Option<(Sym, Role)> {
    let f = w.file_id(std::path::Path::new(path)).unwrap();
    let text = w.file(f).text.clone();
    let off = text.match_indices(needle).nth(n).expect("needle").0 as u32;
    let o = w.occurrence_at(f, off)?;
    Some((o.sym?, o.role))
}

fn func_name(w: &Workspace, s: &Sym) -> String {
    w.sym_name(s)
}

const BIND: &str = "class SockBind extends Object DLLBind(SockDll);\ndllimport final function int c_bind_any(int Sock, optional string Addr);\n";
const GAME_ENGINE: &str = "class MyEngine extends Engine;\nvar SockBind DllCore;\nvar array<int> Socks;\nfunction SockBind GetCore() { return DllCore; }\n";

#[test]
fn member_chain_after_macro() {
    let w = ws(&[
        ("/src/Test/Globals.uci", "`define EngObj MyEngine(class'Engine'.static.GetEngine())\n`define Arg(X) MyEngine(`X)\n`define Nested `EngObj\n"),
        ("/src/Test/Classes/SockBind.uc", BIND),
        ("/src/Test/Classes/MyEngine.uc", GAME_ENGINE),
        (
            "/src/Test/Classes/Link.uc",
            "class Link extends Object;\nvar int m_socket;\nfunction int BindPort() {\n  `log(\"sock\" @ m_socket @ `Arg(class'Engine'.static.GetEngine()).Socks.Length);\n  `EngObj.Socks.Length;\n  `Nested.GetCore().c_bind_any(m_socket);\n  `Arg(class'Engine'.static.GetEngine()).DllCore.c_bind_any(m_socket);\n  return `EngObj.DllCore.c_bind_any(m_socket);\n}\n",
        ),
    ]);
    let p = "/src/Test/Classes/Link.uc";
    // names inside macro arguments are occurrences too
    let (s, _) = sym_at(&w, p, "m_socket", 1).expect("m_socket in a macro argument");
    assert_eq!(func_name(&w, &s), "m_socket");
    let (s, _) = sym_at(&w, p, "GetEngine", 0).expect("call inside a macro argument");
    assert_eq!(func_name(&w, &s), "GetEngine");
    for (needle, n, want) in [
        ("DllCore", 1, "DllCore"),
        ("c_bind_any", 2, "c_bind_any"),
        ("DllCore", 0, "DllCore"),
        ("c_bind_any", 1, "c_bind_any"),
        ("GetCore", 0, "GetCore"),
        ("c_bind_any", 0, "c_bind_any"),
    ] {
        let (s, role) =
            sym_at(&w, p, needle, n).unwrap_or_else(|| panic!("{} #{} unresolved", needle, n));
        assert_eq!(func_name(&w, &s), want);
        assert_eq!(role, Role::Ref);
    }
    assert_eq!(
        sym_at(&w, p, "Length", 0).map(|x| x.0),
        Some(Sym::Builtin("Length"))
    );
    // the DLLBind function is found by references
    let f = w.file_id(std::path::Path::new(p)).unwrap();
    let mut hits = 0;
    w.occurrences(f, None, &mut |o| {
        if let Some(s) = &o.sym {
            if w.sym_name(s) == "c_bind_any" {
                hits += 1;
            }
        }
    });
    assert_eq!(hits, 3);
    // completion after `` `EngObj.DllCore.`` knows the receiver
    let text = w.file(f).text.clone();
    let at = text.find("return `EngObj.DllCore.").unwrap() + "return `EngObj.DllCore.".len();
    let edited = format!("{}Zz{}", &text[..at], &text[at + "c_bind_any".len()..]);
    match w.probe(f, &edited, at as u32) {
        Some(resolve::Probe::Member {
            recv: Some(Ty::Object(c)),
            ..
        }) => assert_eq!(c, "sockbind"),
        other => panic!("{:?}", other),
    }
}

#[test]
fn enum_max_goes_to_the_enum() {
    let w = ws(&[(
        "/src/Test/Classes/E.uc",
        "class E extends Object;\nenum ECol { COL_None, COL_All };\nvar int A[ECol.EnumCount];\nfunction int F() { return COL_MAX; }\n",
    )]);
    let p = "/src/Test/Classes/E.uc";
    let (s, _) = sym_at(&w, p, "COL_MAX", 0).expect("COL_MAX resolves");
    assert_eq!(w.sym_location(&s), None);
    let f = w.file_id(std::path::Path::new(p)).unwrap();
    let (df, sp) = w.definition_location(&s).expect("goes somewhere");
    assert_eq!(df, f);
    assert_eq!(&w.file(f).text[sp.start as usize..sp.end as usize], "ECol");
}

#[test]
fn names_in_define_bodies_and_macro_uses() {
    let w = ws(&[
        ("/src/Test/Globals.uci", "`define EngObj MyEngine(class'Engine'.static.GetEngine())\n`define Nested `EngObj.DllCore\n`define Multi \\\n   MyEngine(class'Engine'.static.GetEngine())\n"),
        ("/src/Test/Classes/SockBind.uc", BIND),
        ("/src/Test/Classes/MyEngine.uc", GAME_ENGINE),
        ("/src/Test/Classes/User.uc", "class User extends Object;\nfunction F() { `EngObj.GetCore(); `{EngObj}.GetCore(); }\n"),
    ]);
    let g = "/src/Test/Globals.uci";
    // GetEngine and MyEngine inside the define resolve where they are written
    let (s, _) = sym_at(&w, g, "GetEngine", 0).expect("GetEngine in a define body");
    assert_eq!(func_name(&w, &s), "GetEngine");
    let (s2, _) = sym_at(&w, g, "GetEngine", 1).expect("GetEngine after a line continuation");
    assert_eq!(s2, s);
    let (c, _) = sym_at(&w, g, "MyEngine", 0).expect("class cast in a define body");
    assert_eq!(func_name(&w, &c), "MyEngine");
    // DllCore after a nested macro in a body
    let (v, _) = sym_at(&w, g, "DllCore", 0).expect("member after a nested macro in a body");
    assert_eq!(func_name(&w, &v), "DllCore");
    // references find the define line
    let gf = w.file_id(std::path::Path::new(g)).unwrap();
    assert_eq!(w.references(&s).iter().filter(|r| r.0 == gf).count(), 2);
    // the macro lists its uses: two in code, one in another macro's body
    let d = w.find_macro(gf, "engobj").unwrap();
    let uses = w.macro_uses(&d);
    assert_eq!(uses.len(), 3, "{:?}", uses);
    for (f, sp) in uses {
        let t = &w.file(f).text[sp.start as usize..sp.end as usize];
        assert!(t.eq_ignore_ascii_case("`EngObj") || t.eq_ignore_ascii_case("`{EngObj}"), "{}", t);
    }
}
