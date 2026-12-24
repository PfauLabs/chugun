use std::process::Command;

fn chugun(arg: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_chugun"))
        .arg(arg)
        .output()
        .expect("run chugun")
}

#[test]
fn version_prints_package_version() {
    let out = chugun("--version");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("chugun {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unknown_command_fails() {
    assert_eq!(chugun("bogus").status.code(), Some(2));
}
