use uc_syntax::ast::{Item, Stmt};
use uc_syntax::parser::parse;

fn func<'a>(f: &'a uc_syntax::ast::File, name: &str) -> &'a uc_syntax::ast::FuncDecl {
    f.items
        .iter()
        .find_map(|i| match i {
            Item::Function(fd) if fd.name.name == name => Some(fd),
            _ => None,
        })
        .unwrap_or_else(|| panic!("function {} lost", name))
}

#[test]
fn missing_semicolon_keeps_next_statement() {
    let f = parse("class T extends Actor;\nfunction F()\n{\n\tA = 5\n\tA = 6;\n\tB = 7\n}\n");
    assert_eq!(f.errors.len(), 2, "{:?}", f.errors);
    let b = func(&f, "F").body.as_ref().unwrap();
    assert_eq!(b.stmts.len(), 3);
    assert!(b.stmts.iter().all(|s| matches!(s, Stmt::Expr(_))));
}

#[test]
fn unclosed_condition_still_parses_the_block() {
    let f = parse("class T extends Actor;\nfunction F()\n{\n\tif (A == 1\n\t{\n\t\tA = 2;\n\t}\n\tA = 3;\n}\n");
    assert_eq!(f.errors.len(), 1);
    let b = func(&f, "F").body.as_ref().unwrap();
    assert!(
        matches!(&b.stmts[0], Stmt::If { then, .. } if matches!(&**then, Stmt::Block(bl) if bl.stmts.len() == 1))
    );
    assert_eq!(b.stmts.len(), 2);
}

#[test]
fn missing_brace_does_not_swallow_the_next_function() {
    let f = parse("class T extends Actor;\nfunction F()\n{\n\tif (X)\n\t{\n\t\tFoo(1,\n\tX = 2;\n\nfunction G()\n{\n\tBar();\n}\nstate S\n{\n\tfunction H() { A = 1 }\nBegin:\n\tSleep(1.0)\n\tGoto('Begin');\n}\ndefaultproperties\n{\n}\n");
    func(&f, "F");
    assert_eq!(func(&f, "G").body.as_ref().unwrap().stmts.len(), 1);
    let st = f
        .items
        .iter()
        .find_map(|i| {
            if let Item::State(s) = i {
                Some(s)
            } else {
                None
            }
        })
        .expect("state lost");
    assert_eq!(st.functions.len(), 1);
    assert_eq!(st.code.len(), 3);
    assert!(f.items.iter().any(|i| matches!(i, Item::Defaults(_))));
}
