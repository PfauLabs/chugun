use std::ffi::OsString;
use std::path::PathBuf;

use chugun_action::digest::{Digest, EnvDigest, EnvName};
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;
use proptest::strategy::LazyJust;

use crate::args::Opt;
use crate::key::{
    ClosureProof, DriverKey, DriverKind, EnvInput, ExternInput, KeyInput, LinkDirInput, LinkKey,
    SearchFile, TargetSpec, fields,
};

/// What K1 must distinguish. The loader override is left out: `check_policy` refuses it before
/// a key exists. An ambiguous target is refused the same way.
#[derive(Debug, PartialEq, Eq, Default)]
struct Normal {
    toolchain: Vec<u8>,
    roots: Vec<u8>,
    sysroot: Vec<u8>,
    path_marker: Vec<u8>,
    proof: (Vec<u8>, Vec<u8>),
    target: (String, Vec<u8>),
    link: Option<(Vec<u8>, Vec<u8>)>,
    driver: Option<(DriverKind, Vec<u8>)>,
    opts: Vec<(Vec<u8>, Vec<u8>)>,
    cfgs: Vec<(Vec<u8>, Vec<u8>)>,
    input: Vec<u8>,
    externs: Vec<Extern>,
    link_dirs: Vec<(Vec<u8>, Vec<u8>)>,
    search_files: Vec<(Vec<u8>, Vec<u8>)>,
    env: Vec<(Vec<u8>, Vec<u8>)>,
    root_source: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq, Default)]
struct Extern {
    prefix: Vec<u8>,
    name: Vec<u8>,
    digest: Option<Vec<u8>>,
    path: Option<Vec<u8>>,
}

fn normalize(input: &KeyInput) -> Normal {
    let d = |d: &Digest| d.as_bytes().to_vec();
    let s = |s: &str| s.as_bytes().to_vec();
    let mut opts = Vec::new();
    let mut cfgs = Vec::new();
    for o in &input.opts {
        // A flag either always takes a value or never does, so no value and an empty one
        // never meet for one flag.
        let value = o
            .value
            .as_deref()
            .unwrap_or_default()
            .as_encoded_bytes()
            .to_vec();
        match o.flag.as_str() {
            "--out-dir" | "-L" | "--extern" => {}
            "--cfg" | "--check-cfg" => cfgs.push((s(&o.flag), value)),
            _ => opts.push((s(&o.flag), value)),
        }
    }
    cfgs.sort();
    Normal {
        toolchain: d(&input.toolchain),
        roots: d(&input.roots),
        sysroot: input.sysroot.as_os_str().as_encoded_bytes().to_vec(),
        path_marker: s(&input.path_marker),
        // Its own names, so that two variants with one name in the key fail the test.
        proof: match input.proof {
            ClosureProof::Argv => (s("argv"), d(&input.allowlist)),
            ClosureProof::Lineage => (s("lineage"), d(&input.allowlist)),
            ClosureProof::DepInfo => (s("dep-info"), d(&input.allowlist)),
        },
        target: match &input.target_spec {
            TargetSpec::Unspecified => ("none".into(), Vec::new()),
            TargetSpec::Builtin(t) | TargetSpec::Ambiguous(t) => ("builtin".into(), s(t)),
            TargetSpec::Json(j) => ("json".into(), d(j)),
        },
        link: input.link.as_ref().map(|l| (d(&l.identity), s(&l.out_dir))),
        driver: input.driver.as_ref().map(|k| (k.kind, d(&k.identity))),
        opts,
        cfgs,
        input: input.input_path.as_encoded_bytes().to_vec(),
        externs: input
            .externs
            .iter()
            .map(|e| Extern {
                prefix: s(&e.prefix),
                name: s(&e.name),
                digest: e.digest.as_ref().map(d),
                path: e.path.as_deref().map(s),
            })
            .collect(),
        link_dirs: input
            .link_dirs
            .iter()
            .map(|l| (s(&l.kind), s(&l.path)))
            .collect(),
        search_files: input
            .search_files
            .iter()
            .map(|f| (f.name.as_encoded_bytes().to_vec(), d(&f.digest)))
            .collect(),
        env: input
            .env
            .iter()
            .map(|e| (s(&e.name.0), s(&e.digest.to_text())))
            .collect(),
        root_source: d(&input.root_source),
    }
}

/// Reads the field sequence back. Each tag names one part of the input, so the decoder
/// needs no lookahead. A tag out of place fails the decode.
fn decode(fields: &[(String, Vec<u8>)]) -> Option<Normal> {
    let mut n = Normal::default();
    let mut it = fields.iter().peekable();
    let mut take = |tag: &str| -> Option<Vec<u8>> {
        let (t, v) = it.next()?;
        (t == tag).then(|| v.clone())
    };
    (take("phase")? == b"k1").then_some(())?;
    n.toolchain = take("toolchain")?;
    n.roots = take("roots")?;
    n.sysroot = take("sysroot")?;
    n.path_marker = take("path-mode")?;
    let rest: Vec<&(String, Vec<u8>)> = it.collect();
    let mut i = 0;
    let tag = |i: usize| rest.get(i).map(|(t, _)| t.as_str());
    let val = |i: usize| rest[i].1.clone();
    if (tag(i)?, tag(i + 1)?) != ("closure-proof", "allowlist") {
        return None;
    }
    n.proof = (val(i), val(i + 1));
    i += 2;
    n.target = match tag(i)? {
        "target" if val(i).is_empty() => ("none".into(), Vec::new()),
        "target-builtin" => ("builtin".into(), val(i)),
        "target-json" => ("json".into(), val(i)),
        _ => return None,
    };
    i += 1;
    if tag(i) == Some("unit-kind") {
        let flags = (tag(i + 1)?, tag(i + 2)?, tag(i + 3)?);
        if val(i) != b"executable"
            || flags != ("link-identity", "link-out-dir", "link-flags")
            || val(i + 3) != b"oso-prefix/target-root/v2"
        {
            return None;
        }
        n.link = Some((val(i + 1), val(i + 2)));
        i += 4;
    }
    if tag(i) == Some("driver") {
        let kind = match (val(i).as_slice(), tag(i + 1)?) {
            (b"clippy", "clippy-identity") => DriverKind::Clippy,
            (b"workspace", "workspace-identity") => DriverKind::Workspace,
            _ => return None,
        };
        n.driver = Some((kind, val(i + 1)));
        i += 2;
    }
    while tag(i) == Some("flag") {
        (tag(i + 1)? == "value").then_some(())?;
        n.opts.push((val(i), val(i + 1)));
        i += 2;
    }
    while tag(i) == Some("cfg-flag") {
        (tag(i + 1)? == "cfg").then_some(())?;
        n.cfgs.push((val(i), val(i + 1)));
        i += 2;
    }
    (tag(i)? == "input").then_some(())?;
    n.input = val(i);
    i += 1;
    while tag(i) == Some("extern-prefix") {
        (tag(i + 1)? == "extern").then_some(())?;
        let mut e = Extern {
            prefix: val(i),
            name: val(i + 1),
            ..Extern::default()
        };
        i += 2;
        if tag(i) == Some("extern-digest") {
            e.digest = Some(val(i));
            i += 1;
        }
        if tag(i) == Some("extern-path") {
            e.path = Some(val(i));
            i += 1;
        }
        n.externs.push(e);
    }
    let mut pairs = |first: &str, second: &str, out: &mut Vec<(Vec<u8>, Vec<u8>)>| {
        while tag(i) == Some(first) {
            (tag(i + 1)? == second).then_some(())?;
            out.push((val(i), val(i + 1)));
            i += 2;
        }
        Some(())
    };
    pairs("link-dir-kind", "link-dir", &mut n.link_dirs)?;
    pairs("search-file", "search-digest", &mut n.search_files)?;
    pairs("env-name", "env-digest", &mut n.env)?;
    (tag(i)? == "root-source").then_some(())?;
    n.root_source = val(i);
    (i + 1 == rest.len()).then_some(n)
}

fn text() -> impl Strategy<Value = String> {
    "[a-c:=/ -]{0,4}"
}

fn digest() -> impl Strategy<Value = Digest> {
    any::<u8>().prop_map(|b| Digest::of(&[b]))
}

fn opt() -> impl Strategy<Value = Opt> {
    let flag = prop_oneof![
        Just("--cfg".to_owned()),
        Just("--check-cfg".to_owned()),
        Just("--out-dir".to_owned()),
        Just("-L".to_owned()),
        Just("--extern".to_owned()),
        Just("-C".to_owned()),
        Just("--test".to_owned()),
        text(),
    ];
    (flag, option::of(text())).prop_map(|(flag, value)| Opt {
        flag,
        value: value.map(OsString::from),
    })
}

fn key_input() -> impl Strategy<Value = KeyInput> {
    let head = (
        digest(),
        text(),
        text(),
        (
            prop_oneof![
                Just(ClosureProof::Argv),
                Just(ClosureProof::Lineage),
                Just(ClosureProof::DepInfo),
            ],
            digest(),
        ),
        prop_oneof![
            LazyJust::new(|| TargetSpec::Unspecified),
            text().prop_map(TargetSpec::Builtin),
            digest().prop_map(TargetSpec::Json),
        ],
        option::of((digest(), text())),
        vec(opt(), 0..4),
        text(),
    );
    let tail = (
        vec(
            (text(), text(), option::of(digest()), option::of(text())),
            0..3,
        ),
        vec((text(), text()), 0..3),
        vec((text(), digest()), 0..3),
        vec((text(), option::of(digest())), 0..3),
        digest(),
        digest(),
        option::of((
            prop_oneof![Just(DriverKind::Clippy), Just(DriverKind::Workspace)],
            digest(),
        )),
    );
    (head, tail).prop_map(
        |(
            (toolchain, sysroot, path_marker, (proof, allowlist), target_spec, link, opts, input),
            (externs, link_dirs, search_files, env, roots, root_source, driver),
        )| KeyInput {
            toolchain,
            sysroot: PathBuf::from(sysroot),
            target_spec,
            roots,
            path_marker,
            proof,
            allowlist,
            opts,
            input_path: OsString::from(input),
            externs: externs
                .into_iter()
                .map(|(prefix, name, digest, path)| ExternInput {
                    prefix,
                    name,
                    digest,
                    path,
                })
                .collect(),
            link_dirs: link_dirs
                .into_iter()
                .map(|(kind, path)| LinkDirInput { kind, path })
                .collect(),
            search_files: search_files
                .into_iter()
                .map(|(name, digest)| SearchFile {
                    name: OsString::from(name),
                    digest,
                })
                .collect(),
            env: env
                .into_iter()
                .map(|(name, digest)| EnvInput {
                    name: EnvName(name),
                    digest: digest.map_or(EnvDigest::Unset, EnvDigest::Set),
                })
                .collect(),
            root_source,
            loader_override: None,
            link: link.map(|(identity, out_dir)| LinkKey { identity, out_dir }),
            driver: driver.map(|(kind, identity)| DriverKey { kind, identity }),
        },
    )
}

fn preimage(input: &KeyInput) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    fields(input, &mut |tag, value| {
        out.push((tag.to_owned(), value.to_vec()));
    });
    out
}

proptest! {
    /// The field sequence decodes back to the normalized input, so two inputs that differ
    /// after normalization never give the same preimage. `digest::frame` makes the bytes
    /// of a field sequence decode in one way only (a Kani proof in chugun-action).
    #[test]
    fn k1_preimage_decodes_to_the_normalized_input(input in key_input()) {
        prop_assert_eq!(decode(&preimage(&input)), Some(normalize(&input)));
    }
}
