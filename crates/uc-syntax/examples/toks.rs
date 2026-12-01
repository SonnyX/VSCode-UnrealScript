fn main() {
    let p = std::env::args().nth(1).unwrap();
    let src = uc_syntax::decode(&std::fs::read(p).unwrap());
    let lx = uc_syntax::lexer::lex(&src);
    for t in &lx.tokens { println!("{:?} {:?}", t.kind, &src[t.start as usize..t.end as usize]); }
}
