fn main() {
    let p = std::env::args().nth(1).unwrap();
    let src = uc_syntax::decode(&std::fs::read(p).unwrap());
    let f = uc_syntax::parser::parse(&src);
    let li = uc_syntax::lexer::LineIndex::new(&src);
    for it in &f.items {
        match it {
            uc_syntax::ast::Item::Function(x) => println!("{} {}", li.pos(&src, x.span.start).0 + 1, x.name.name),
            uc_syntax::ast::Item::State(s) => {
                for x in &s.functions {
                    println!("{} {}.{}", li.pos(&src, x.span.start).0 + 1, s.name.name, x.name.name)
                }
            }
            _ => {}
        }
    }
}
