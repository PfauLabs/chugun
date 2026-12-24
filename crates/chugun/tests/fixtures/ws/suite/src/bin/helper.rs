use std::net::TcpListener;

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode == "serve" {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        println!("{}", listener.local_addr().unwrap());
        return;
    }
    let outside = std::path::Path::new("/private/var/db/chugun-fixture-absent");
    std::process::exit(i32::from(outside.exists()));
}
