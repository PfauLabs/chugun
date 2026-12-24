use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use chugun_facts::codec::decode;
use chugun_facts::model::{
    AbiKind, AllocatorKind, DefKind, ExportLevel, Facts, MacroKind, TypeKind, UseKind,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn scratch(tag: &str) -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("chugun-rx-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch directory");
    dir
}

fn dump(source: &Path, crate_name: &str, emit: &str, sections: &str) -> Facts {
    let out = scratch(crate_name);
    let status = Command::new(env!("CARGO_BIN_EXE_chugun-rx"))
        .arg(env!("CHUGUN_RX_RUSTC"))
        .args([
            "--crate-name",
            crate_name,
            "--edition",
            "2024",
            "--crate-type",
            "lib",
        ])
        .arg(format!("--emit={emit}"))
        .arg("-o")
        .arg(out.join(format!(
            "lib{crate_name}.{}",
            if emit == "link" { "rlib" } else { "rmeta" }
        )))
        .arg(source)
        .env("CHUGUN_RX_OUT", &out)
        .env("CHUGUN_RX_SECTIONS", sections)
        .status()
        .expect("chugun-rx starts");
    assert!(status.success());
    let file = fs::read_dir(&out)
        .expect("scratch listing")
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "krx"))
        .expect("a facts file");
    decode(&fs::read(file).expect("facts file")).expect("facts decode")
}

fn at(text: &str, needle: &str, nth: usize) -> (u32, u32) {
    let start = text.match_indices(needle).nth(nth).expect("needle").0;
    let lo = u32::try_from(start).expect("small file");
    (lo, lo + u32::try_from(needle.len()).expect("short needle"))
}

fn def_key(f: &Facts, index: u32) -> &str {
    f.name(f.defs[index as usize].key)
}

#[test]
fn ide_tables_hold_the_answers_rustc_gives() {
    let path = fixture("fixture.rs");
    let text = fs::read_to_string(&path).expect("fixture");
    let f = dump(&path, "fx", "metadata", "ide,iface,alloc");
    assert_eq!(f.header.crate_name, "fx");

    let (lo, hi) = at(&text, "bump", 0);
    let def = f
        .defs
        .iter()
        .find(|d| f.name(d.key) == "fx::{impl#0}::bump")
        .expect("bump");
    assert_eq!((def.kind, def.lo, def.hi), (DefKind::Method, lo, hi));

    let (lo, hi) = at(&text, "bump", 1);
    let call = f
        .uses
        .iter()
        .find(|u| (u.lo, u.hi) == (lo, hi))
        .expect("call of bump");
    assert_eq!(def_key(&f, call.def), "fx::{impl#0}::bump");
    assert_eq!(call.kind, UseKind::Call);

    let (lo, hi) = at(&text, "total", 1);
    let write = f
        .uses
        .iter()
        .find(|u| (u.lo, u.hi) == (lo, hi))
        .expect("assignment target");
    assert_eq!(write.kind, UseKind::Write);
    assert!(def_key(&f, write.def).starts_with("fx::run::total#"));

    let (lo, hi) = at(&text, "Named", 1);
    let header = f
        .uses
        .iter()
        .find(|u| (u.lo, u.hi) == (lo, hi))
        .expect("trait of the impl header");
    assert_eq!(header.kind, UseKind::Impl);

    let (lo, hi) = at(&text, "HashMap", 0);
    let import = f
        .uses
        .iter()
        .find(|u| (u.lo, u.hi) == (lo, hi))
        .expect("imported name");
    assert_eq!(import.kind, UseKind::Import);

    let (lo, hi) = at(&text, "counter.bump(2)", 0);
    let ty = f
        .types
        .iter()
        .find(|t| (t.lo, t.hi, t.kind) == (lo, hi, TypeKind::Expr))
        .expect("call expression");
    assert_eq!(f.name(ty.ty), "u32");
    let (lo, hi) = at(&text, "mut map", 0);
    let ty = f
        .types
        .iter()
        .find(|t| (t.lo, t.hi, t.kind) == (lo, hi, TypeKind::Pat))
        .expect("binding pattern");
    assert_eq!(
        f.name(ty.ty),
        "std::collections::hash::map::HashMap<u32, alloc::string::String>"
    );

    let bangs: Vec<_> = f.macros.iter().map(|m| m.kind).collect();
    assert_eq!(bangs, [MacroKind::Bang, MacroKind::Bang]);
    assert!(f.macros.iter().all(|m| m.suppressed > 0));

    assert!(
        f.impls
            .iter()
            .any(|i| { f.name(i.trait_ref) == "fx::Named" && f.name(i.self_ty) == "Counter" })
    );
    let sig = f
        .iface
        .iter()
        .find(|i| f.name(i.key) == "fx::{impl#0}::bump")
        .expect("bump in the interface");
    assert_eq!(f.name(sig.sig), "for<'a> fn(&'a mut Counter, u32) -> u32");
    assert_eq!(f.exported.len(), 0);
}

#[test]
fn codegen_run_adds_exports_and_kir() {
    let path = fixture("fixture.rs");
    let f = dump(&path, "fx", "link", "ide,alloc,kir");
    let entry = f
        .exported
        .iter()
        .find(|e| f.name(e.key) == "fx::exported_entry")
        .expect("exported entry");
    assert_eq!(f.name(entry.symbol), "exported_entry");
    assert_eq!(entry.level, ExportLevel::C);
    let instance = f
        .instances
        .iter()
        .find(|i| f.name(i.symbol) == "exported_entry")
        .expect("instance of the entry");
    assert_eq!(instance.blocks, 1);
    let u32_layout = f
        .layouts
        .iter()
        .find(|l| f.name(l.ty) == "u32")
        .expect("layout of u32");
    assert_eq!(
        (u32_layout.size, u32_layout.align, u32_layout.abi),
        (4, 4, AbiKind::Scalar)
    );
}

#[test]
fn a_moved_body_keeps_its_body_digest_and_changes_its_position_digest() {
    let path = fixture("fixture.rs");
    let text = fs::read_to_string(&path).expect("fixture");
    let shifted = scratch("shifted").join("fixture.rs");
    fs::write(&shifted, format!("\n\n{text}")).expect("shifted copy");
    let digests = |source: &Path| {
        let f = dump(source, "fx", "link", "kir");
        let i = f
            .instances
            .iter()
            .find(|i| f.name(i.symbol) == "exported_entry")
            .expect("instance")
            .clone();
        (i.body, i.positions)
    };
    let (body_a, pos_a) = digests(&path);
    let (body_b, pos_b) = digests(&shifted);
    assert_eq!(body_a, body_b);
    assert_ne!(pos_a, pos_b);
}

#[test]
fn global_allocator_is_a_fact() {
    let f = dump(&fixture("allocator.rs"), "al", "metadata", "alloc");
    assert!(f.alloc.has_global_allocator);
    assert!(!f.alloc.has_alloc_error_handler);
    assert_eq!(f.alloc.kind, AllocatorKind::Global);
    assert_ne!(f.alloc.items.len(), 0);
    let plain = dump(&fixture("fixture.rs"), "fx", "metadata", "alloc");
    assert!(!plain.alloc.has_global_allocator);
    assert_eq!(plain.alloc.kind, AllocatorKind::None);
}
