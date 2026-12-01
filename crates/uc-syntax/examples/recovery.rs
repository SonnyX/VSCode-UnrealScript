//! Parse one file and show its errors and what survived: functions with their statement lines.
use uc_syntax::ast::Item;
fn main() {
    let p = std::env::args().nth(1).unwrap();
    let src = uc_syntax::decode(&std::fs::read(&p).unwrap());
    let f = uc_syntax::parser::parse(&src);
    let line = |o: u32| src[..o as usize].matches('\n').count() + 1;
    for e in &f.errors {
        println!("error line {}: {}", line(e.span.start), e.msg);
    }
    for it in &f.items {
        match it {
            Item::Function(fd) => {
                let n = fd
                    .body
                    .as_ref()
                    .map(|b| {
                        b.stmts
                            .iter()
                            .map(|s| line(s.span().start).to_string())
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                println!("function {} stmts at lines [{}]", fd.name.name, n);
            }
            Item::Defaults(_) => println!("defaultproperties"),
            Item::State(s) => println!(
                "state {} functions {} code {}",
                s.name.name,
                s.functions.len(),
                s.code.len()
            ),
            Item::Var(v) => println!("var {}", v.names[0].name.name),
            _ => {}
        }
    }
}
