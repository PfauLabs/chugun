use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use chugun_store::os;
use chugun_store::{ContentKey, ParseKeyError, Store, StoreError, Verify};
use tempfile::TempDir;

fn fixture(verify: Verify) -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("store"), verify).unwrap();
    (dir, store)
}

fn write(dir: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn remove(store: &Store, key: &ContentKey) {
    store.set_aside(key).unwrap();
    store.remove_aside(key).unwrap();
}

fn objects(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(shards) = fs::read_dir(root.join("objects/sha256")) else {
        return found;
    };
    for shard in shards {
        for obj in fs::read_dir(shard.unwrap().path()).unwrap() {
            found.push(obj.unwrap().path());
        }
    }
    found
}

/// Windows has no modes.
fn has_mode(file: &Path, mode: u32) -> bool {
    cfg!(windows) || os::mode_bits(&fs::metadata(file).unwrap()) & 0o777 == mode
}

#[test]
fn publish_names_blob_by_sha256_and_makes_it_read_only() {
    let (dir, store) = fixture(Verify::Full);
    let src = write(&dir, "in", b"hello");
    let key = store.publish(&src).unwrap();
    assert_eq!(
        key.to_string(),
        "sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    let obj = store.object_path(&key);
    assert!(obj.ends_with(
        "objects/sha256/2c/f24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    ));
    assert_eq!(fs::read(&obj).unwrap(), b"hello");
    // On Windows, a file with this attribute cannot be replaced.
    let sealed = fs::metadata(&obj).unwrap().permissions().readonly();
    assert_eq!(sealed, cfg!(unix));
    assert!(has_mode(&obj, 0o444));
    assert!(
        fs::read_dir(dir.path().join("store/staging"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn crash_at_any_publish_step_exposes_no_partial_object() {
    let (dir, store) = fixture(Verify::Full);
    let src = write(&dir, "in", b"payload");
    let root = dir.path().join("store");

    let (_other_dir, other) = fixture(Verify::Full);
    let key = other.publish(&src).unwrap();
    let staged = store.stage(&src).unwrap();
    assert!(!store.contains(&key));
    assert_eq!(objects(&root).len(), 0);
    std::mem::forget(staged);

    let staged = store.stage(&src).unwrap();
    store.commit(&staged).unwrap();
    std::mem::forget(staged);
    assert_eq!(objects(&root).len(), 1);
    assert_eq!(fs::read(store.object_path(&key)).unwrap(), b"payload");

    let out = dir.path().join("out");
    store.materialize(&key, &out).unwrap();
    assert_eq!(fs::read(&out).unwrap(), b"payload");
}

#[test]
fn concurrent_publishers_of_same_bytes_leave_one_object() {
    let (dir, store) = fixture(Verify::Full);
    let store = Arc::new(store);
    let src = write(&dir, "in", &vec![7u8; 1 << 20]);
    let keys: Vec<ContentKey> = (0..8)
        .map(|_| {
            let (store, src) = (Arc::clone(&store), src.clone());
            thread::spawn(move || store.publish(&src).unwrap())
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect();
    assert!(keys.iter().all(|k| *k == keys[0]));
    assert_eq!(objects(&dir.path().join("store")).len(), 1);
}

#[test]
fn rewriting_a_delivered_file_in_place_leaves_the_store_object_unchanged() {
    let (dir, store) = fixture(Verify::Full);
    let key = store.publish(&write(&dir, "in", b"original")).unwrap();
    let out = dir.path().join("out.o");
    store.materialize(&key, &out).unwrap();
    assert!(!fs::metadata(&out).unwrap().permissions().readonly());

    fs::OpenOptions::new().write(true).open(&out).unwrap();
    fs::write(&out, b"rewritten by rustc").unwrap();

    assert_eq!(fs::read(store.object_path(&key)).unwrap(), b"original");
    let again = dir.path().join("again");
    store.materialize(&key, &again).unwrap();
    assert_eq!(fs::read(&again).unwrap(), b"original");
}

#[test]
fn verify_on_read_detects_corruption_and_off_skips_it() {
    let (dir, store) = fixture(Verify::Full);
    let key = store.publish(&write(&dir, "in", b"good bytes")).unwrap();
    let obj = store.object_path(&key);
    os::make_writable(&obj).unwrap();
    fs::write(&obj, b"evil bytes").unwrap();

    let out = dir.path().join("out");
    assert!(matches!(
        store.materialize(&key, &out),
        Err(StoreError::Corrupt { .. })
    ));
    assert!(!out.exists());

    let lax = Store::open(dir.path().join("store"), Verify::Off).unwrap();
    lax.materialize(&key, &out).unwrap();
}

#[test]
fn materialize_of_missing_object_is_not_found() {
    let (dir, store) = fixture(Verify::Full);
    let key = format!("sha256:{}", "ab".repeat(32)).parse().unwrap();
    assert!(matches!(
        store.materialize(&key, &dir.path().join("o")),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn parsing_a_key_with_an_unknown_algorithm_fails() {
    let hex = "0".repeat(64);
    assert_eq!(
        format!("md5:{hex}").parse::<ContentKey>(),
        Err(ParseKeyError::UnknownAlgorithm("md5".to_owned()))
    );
    let key: ContentKey = format!("sha256:{hex}").parse().unwrap();
    assert_eq!(key.to_string(), format!("sha256:{hex}"));
}

#[test]
fn keys_lists_objects_and_remove_deletes_one() {
    let (dir, store) = fixture(Verify::Off);
    let a = store.publish(&write(&dir, "a", b"aaa")).unwrap();
    let b = store.publish(&write(&dir, "b", b"bbb")).unwrap();
    let mut keys = store.keys().unwrap();
    keys.sort();
    let mut want = [a, b];
    want.sort();
    assert_eq!(keys, want);
    remove(&store, &a);
    remove(&store, &a);
    assert_eq!(store.keys().unwrap(), [b]);
}

#[test]
fn clone_into_never_replaces_an_existing_file() {
    let (dir, store) = fixture(Verify::Full);
    let key = store.publish(&write(&dir, "in", b"blob")).unwrap();
    let dest = write(&dir, "dest", b"keep me");
    assert!(store.clone_into(&key, &dest).is_err());
    assert_eq!(fs::read(&dest).unwrap(), b"keep me");
    let fresh = dir.path().join("fresh");
    store.clone_into(&key, &fresh).unwrap();
    assert_eq!(fs::read(&fresh).unwrap(), b"blob");
}

#[test]
fn a_packed_object_gives_the_same_bytes_as_a_plain_one() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("store"), Verify::Full).unwrap();
    let mut noise = 1u32;
    let mut random = || {
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        noise.to_le_bytes()[3]
    };
    let large: Vec<u8> = (0..9 << 20)
        .map(|i| if i % 3 == 0 { random() } else { 7 })
        .collect();
    for bytes in [&b""[..], b"x", &large] {
        let input = write(&dir, "in", bytes);
        let key = store.publish(&input).unwrap();
        let packed = store.pack(&key).unwrap().unwrap();
        assert!(bytes.len() < 1 << 20 || packed.after < packed.before);
        assert!(!store.object_path(&key).exists());
        assert!(store.contains(&key) && store.metadata(&key).is_some());
        assert_eq!(store.keys().unwrap(), [key]);
        assert_eq!(store.read(&key).unwrap(), bytes);
        let out = dir.path().join("out");
        store.materialize(&key, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), bytes);
        assert!(!fs::metadata(&out).unwrap().permissions().readonly());
        assert!(has_mode(&out, 0o644));
        assert!(store.clone_into(&key, &out).is_err(), "nothing is replaced");
        assert_eq!(fs::read(&out).unwrap(), bytes);

        assert_eq!(store.pack(&key).unwrap(), None);
        assert_eq!(store.publish(&input).unwrap(), key);
        assert!(!store.object_path(&key).exists(), "one file is enough");
        assert!(!store.share(&key, &dir.path().join("clone")).unwrap());
        remove(&store, &key);
        assert!(!store.contains(&key) && store.keys().unwrap().is_empty());
        assert!(matches!(store.read(&key), Err(StoreError::NotFound(_))));
        assert!(matches!(
            store.materialize(&key, &out),
            Err(StoreError::NotFound(_))
        ));
    }
    assert_eq!(
        fs::read_dir(dir.path().join("store/staging"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn a_damaged_object_is_not_packed_and_a_damaged_pack_gives_no_file() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("store"), Verify::Off).unwrap();
    let bytes = vec![5u8; 40_000];
    let key = store.publish(&write(&dir, "in", &bytes)).unwrap();
    let plain = store.object_path(&key);
    os::make_writable(&plain).unwrap();
    fs::write(&plain, b"damaged").unwrap();
    assert!(matches!(store.pack(&key), Err(StoreError::Corrupt { .. })));
    assert_eq!(fs::read(&plain).unwrap(), b"damaged");

    fs::write(&plain, &bytes).unwrap();
    store.pack(&key).unwrap().unwrap();
    let objects = dir.path().join("store/objects");
    let below = plain.strip_prefix(objects).unwrap();
    let packed = dir.path().join("store/packed").join(below);
    let good = fs::read(&packed).unwrap();
    os::make_writable(&packed).unwrap();
    let out = dir.path().join("out");
    for cut in 0..good.len() {
        fs::write(&packed, &good[..cut]).unwrap();
        assert!(store.materialize(&key, &out).is_err(), "{cut}");
        assert!(!out.exists() && store.read(&key).is_err(), "{cut}");
    }
    let mut other = good.clone();
    other[good.len() / 2] ^= 1;
    fs::write(&packed, other).unwrap();
    assert!(store.materialize(&key, &out).is_err());
    assert!(!out.exists());
}

#[test]
fn an_object_that_is_aside_is_there_for_readers_and_not_for_a_publish() {
    for packed in [false, true] {
        let (dir, store) = fixture(Verify::Full);
        let input = write(&dir, "in", b"blob");
        let key = store.publish(&input).unwrap();
        if packed {
            store.pack(&key).unwrap().unwrap();
        }
        let out = dir.path().join("out");
        let reads = || {
            store.materialize(&key, &out).unwrap();
            assert!(store.contains(&key));
            assert_eq!(store.read(&key).unwrap(), b"blob");
            assert_eq!(fs::read(&out).unwrap(), b"blob");
        };
        store.set_aside(&key).unwrap();
        reads();
        assert_eq!(store.keys().unwrap(), []);
        assert_eq!(store.keys_aside().unwrap(), [key]);

        store.take_back(&key).unwrap();
        reads();
        assert_eq!(store.keys().unwrap(), [key]);
        assert_eq!(store.keys_aside().unwrap(), []);

        store.set_aside(&key).unwrap();
        store.publish(&input).unwrap();
        assert_eq!(store.keys().unwrap(), [key], "a publish stores it again");
        store.remove_aside(&key).unwrap();
        reads();

        store.set_aside(&key).unwrap();
        store.publish(&input).unwrap();
        store.take_back(&key).unwrap();
        reads();
        assert_eq!(store.keys_aside().unwrap(), []);
        remove(&store, &key);
        assert!(!store.contains(&key));
        assert!(matches!(store.read(&key), Err(StoreError::NotFound(_))));
    }
}

#[test]
fn a_reader_finds_an_object_that_moves_meanwhile() {
    let (dir, store) = fixture(Verify::Full);
    let key = store.publish(&write(&dir, "in", b"blob")).unwrap();
    let out = dir.path().join("out");
    for round in 0..500 {
        thread::scope(|threads| {
            threads.spawn(|| match round % 2 {
                0 => store.set_aside(&key).unwrap(),
                _ => store.take_back(&key).unwrap(),
            });
            assert!(store.contains(&key));
            assert_eq!(store.read(&key).unwrap(), b"blob");
            store.materialize(&key, &out).unwrap();
        });
    }
}
