//! UnrealScript language server (stdio).

use uc_lsp::server;

fn main() {
    if std::env::args().any(|a| a == "--version") {
        println!("uc-lsp {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let (conn, io) = lsp_server::Connection::stdio();
    if let Err(e) = server::run(&conn) {
        eprintln!("uc-lsp: {}", e);
    }
    drop(conn);
    let _ = io.join();
}
