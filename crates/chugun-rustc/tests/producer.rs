use std::fs;
use std::path::Path;

#[path = "../build/identity.rs"]
mod identity;

fn tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in identity::SOURCES {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("// {name}\n")).unwrap();
    }
    dir
}

fn producer(dir: &Path) -> String {
    identity::digest(dir, identity::SOURCES).unwrap()
}

#[test]
fn identity_follows_key_code_and_ignores_other_files() {
    let dir = tree();
    let before = producer(dir.path());
    fs::create_dir_all(dir.path().join("chugun/src")).unwrap();
    fs::write(dir.path().join("chugun/src/main.rs"), "help text\n").unwrap();
    fs::write(
        dir.path().join("chugun-rustc/src/wrapper.rs"),
        "fn main() {}\n",
    )
    .unwrap();
    assert_eq!(producer(dir.path()), before);

    for name in identity::SOURCES {
        let path = dir.path().join(name);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("{text}// edit\n")).unwrap();
        assert_ne!(
            producer(dir.path()),
            before,
            "{name} is not in the identity"
        );
        fs::write(&path, text).unwrap();
    }
}

#[test]
fn every_listed_source_exists_and_the_build_value_matches() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    assert_eq!(producer(crates), env!("CHUGUN_PRODUCER"));
}

#[test]
fn package_digest_follows_version_and_crate_sources() {
    let dir = tree();
    let crate_dir = dir.path().join("chugun-rustc");
    let v1 = identity::package_digest(&crate_dir, "0.1.0").unwrap();
    let v2 = identity::package_digest(&crate_dir, "0.2.0").unwrap();
    assert_ne!(v1, v2);
    assert_eq!(v1.len(), 64);

    let key = crate_dir.join("src/key.rs");
    let text = fs::read_to_string(&key).unwrap();
    fs::write(&key, format!("{text}// edit\n")).unwrap();
    assert_ne!(identity::package_digest(&crate_dir, "0.1.0").unwrap(), v1);
}
