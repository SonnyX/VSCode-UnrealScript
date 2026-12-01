//! `uc-crash <file.dmp|file.log> [more]`: print the crash report as markdown (no source links).
fn main() {
    let paths: Vec<std::path::PathBuf> = std::env::args().skip(1).map(Into::into).collect();
    if paths.is_empty() {
        eprintln!("usage: uc-crash <unreal-v*.dmp | Launch.log> [the other one]");
        std::process::exit(2);
    }
    match uc_crash::Report::open(&paths) {
        Ok(r) => print!("{}", r.markdown(&|_, _| None, &|_| String::new())),
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    }
}
