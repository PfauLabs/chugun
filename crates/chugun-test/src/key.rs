use chugun_action::digest::{Digest, frame};

pub(crate) const PRODUCER: &[u8] = b"chugun-test/2";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Keyed,
    NotKeyed,
    Removed,
}

pub(crate) const NOT_KEYED: &[&[u8]] = &[
    b"NEXTEST_RUN_ID",
    b"NEXTEST_ATTEMPT_ID",
    b"NEXTEST_ATTEMPT",
    b"NEXTEST_TEST_GLOBAL_SLOT",
    b"NEXTEST_TEST_GROUP_SLOT",
    b"NEXTEST_STRESS_CURRENT",
    b"NEXTEST_STRESS_TOTAL",
    b"NEXTEST_WORKSPACE_ROOT",
    b"CHUGUN_AUDIT",
    b"CHUGUN_TEST_AUDIT",
    b"CHUGUN_TEST_RERUN",
    b"CHUGUN_TEST_PUBLISH",
    b"CHUGUN_STORE",
    b"CHUGUN_TRACE",
    b"CHUGUN_TRACE_DIR",
    b"CHUGUN_TEST_ENV_DIGEST",
];

pub(crate) const REMOVED: &[&[u8]] = &[
    b"TERM",
    b"TERM_SESSION_ID",
    b"OLDPWD",
    b"PWD",
    b"SHLVL",
    b"_",
    b"RUST_BACKTRACE",
    b"RUST_LIB_BACKTRACE",
];

const REMOVED_PREFIX: &[u8] = b"SSH_";

#[must_use]
pub(crate) fn classify(name: &[u8]) -> Class {
    if REMOVED.contains(&name) || name.starts_with(REMOVED_PREFIX) {
        Class::Removed
    } else if NOT_KEYED.contains(&name) {
        Class::NotKeyed
    } else {
        Class::Keyed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Literal {
    Absent,
    Dir,
    File([u8; 32]),
    Unreadable,
}

pub(crate) struct TestKey<'a> {
    pub binary: [u8; 32],
    pub test: &'a [u8],
    pub argv: &'a [Vec<u8>],
    pub cwd: &'a [u8],
    pub toolchain: [u8; 32],
    pub profile: [u8; 32],
    pub limits: &'a [u8],
    pub roots: &'a [(Vec<u8>, [u8; 32])],
    pub env: &'a [(Vec<u8>, Vec<u8>)],
    pub images: &'a [[u8; 32]],
    pub literals: &'a [(Vec<u8>, Literal)],
    pub host: &'a [(Vec<u8>, Vec<u8>)],
}

fn emit(out: &mut Vec<u8>, tag: &[u8], value: &[u8]) {
    frame(tag, value, |chunk| out.extend_from_slice(chunk));
}

fn list(items: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for item in items {
        out.extend_from_slice(&(item.len() as u64).to_le_bytes());
        out.extend_from_slice(item);
    }
    out
}

/// Env section of the preimage: the keyed variables only, by name, one field each. The
/// removed and not-keyed classes leave no trace.
#[must_use]
pub(crate) fn env_section(env: &[(&[u8], &[u8])]) -> Vec<u8> {
    section_where(env, |name| classify(name) == Class::Keyed)
}

fn section_where(env: &[(&[u8], &[u8])], keyed: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let mut chosen: Vec<&(&[u8], &[u8])> = env.iter().filter(|(name, _)| keyed(name)).collect();
    chosen.sort_unstable();
    chosen.dedup_by(|a, b| a.0 == b.0);
    let mut out = Vec::new();
    for (name, value) in chosen {
        out.extend_from_slice(&field(name, value));
    }
    out
}

fn field(name: &[u8], value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    frame(name, value, |chunk| out.extend_from_slice(chunk));
    out
}

#[must_use]
pub(crate) fn literal_value(literal: Literal) -> Vec<u8> {
    match literal {
        Literal::Absent => vec![0],
        Literal::Dir => vec![1],
        Literal::File(d) => [&[2][..], &d].concat(),
        Literal::Unreadable => vec![3],
    }
}

fn sorted_set<T: Ord + Clone>(items: &[T]) -> Vec<T> {
    let mut v = items.to_vec();
    v.sort();
    v.dedup();
    v
}

#[must_use]
pub(crate) fn preimage(k: &TestKey<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    emit(&mut out, b"producer", PRODUCER);
    emit(&mut out, b"binary", &k.binary);
    emit(&mut out, b"test", k.test);
    let argv: Vec<&[u8]> = k.argv.iter().map(Vec::as_slice).collect();
    emit(&mut out, b"argv", &list(&argv));
    emit(&mut out, b"cwd", k.cwd);
    emit(&mut out, b"toolchain", &k.toolchain);
    emit(&mut out, b"profile", &k.profile);
    emit(&mut out, b"limits", k.limits);
    for (name, digest) in sorted_set(k.roots) {
        emit(&mut out, b"root", &list(&[&name, &digest]));
    }
    for digest in sorted_set(k.images) {
        emit(&mut out, b"image", &digest);
    }
    for (path, lit) in sorted_set_by_path(k.literals) {
        emit(&mut out, b"literal", &list(&[&path, &literal_value(lit)]));
    }
    for (name, value) in k.host {
        emit(&mut out, b"sysctl", &list(&[name, value]));
    }
    let env: Vec<(&[u8], &[u8])> = k
        .env
        .iter()
        .map(|(n, v)| (n.as_slice(), v.as_slice()))
        .collect();
    emit(&mut out, b"env", &env_section(&env));
    out
}

fn sorted_set_by_path(items: &[(Vec<u8>, Literal)]) -> Vec<(Vec<u8>, Literal)> {
    let mut v = items.to_vec();
    v.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| literal_value(a.1).cmp(&literal_value(b.1)))
    });
    v.dedup();
    v
}

#[must_use]
pub(crate) fn key(k: &TestKey<'_>) -> Digest {
    Digest::of(&preimage(k))
}

#[cfg(kani)]
mod proofs {
    use super::*;

    const MAX: usize = 3;

    fn bytes() -> ([u8; MAX], usize) {
        let b: [u8; MAX] = kani::any();
        let n: usize = kani::any();
        kani::assume(n <= MAX);
        (b, n)
    }

    fn encode(name: &[u8], value: &[u8]) -> ([u8; 16 + 2 * MAX], usize) {
        let mut out = [0u8; 16 + 2 * MAX];
        let mut len = 0;
        frame(name, value, |chunk| {
            out[len..len + chunk.len()].copy_from_slice(chunk);
            len += chunk.len();
        });
        (out, len)
    }

    /// Two env fields encode to the same bytes only when name and value are equal. Bound:
    /// names and values of up to three bytes of any value.
    #[kani::proof]
    #[kani::unwind(25)]
    fn an_env_field_determines_its_name_and_value() {
        let (n1, l1) = bytes();
        let (n2, l2) = bytes();
        let (v1, m1) = bytes();
        let (v2, m2) = bytes();
        let (a, la) = encode(&n1[..l1], &v1[..m1]);
        let (b, lb) = encode(&n2[..l2], &v2[..m2]);
        if la == lb && a[..la] == b[..lb] {
            assert!(n1[..l1] == n2[..l2] && v1[..m1] == v2[..m2]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_name_has_one_class_and_unkeyed_names_leave_no_trace() {
        for name in NOT_KEYED {
            assert!(!REMOVED.contains(name));
            assert_eq!(classify(name), Class::NotKeyed);
            let with = env_section(&[(b"A", b"1"), (name, b"x")]);
            assert_eq!(with, env_section(&[(b"A", b"1")]));
        }
        for name in REMOVED {
            assert_eq!(classify(name), Class::Removed);
        }
        assert_eq!(classify(b"SSH_AUTH_SOCK"), Class::Removed);
        assert_eq!(classify(b"PATH"), Class::Keyed);
        assert_eq!(classify(b"SSHX"), Class::Keyed);
    }

    proptest::proptest! {
        #[test]
        fn the_section_ignores_unkeyed_names_order_and_repeats(
            keyed in proptest::collection::vec(("[A-Z]{1,4}", "[a-z]{0,4}"), 0..5),
            unkeyed in proptest::collection::vec(0..NOT_KEYED.len() + REMOVED.len(), 0..4),
            value in "[a-z]{0,4}",
        ) {
            let names: Vec<&[u8]> = NOT_KEYED.iter().chain(REMOVED).copied().collect();
            let base: Vec<(&[u8], &[u8])> =
                keyed.iter().map(|(n, v)| (n.as_bytes(), v.as_bytes())).collect();
            let mut more = base.clone();
            for i in &unkeyed {
                more.push((names[*i], value.as_bytes()));
            }
            more.reverse();
            proptest::prop_assert_eq!(env_section(&base), env_section(&more));
        }

        #[test]
        fn a_keyed_entry_with_a_new_name_changes_the_section(
            name in "[A-Z]{1,4}",
            value in "[a-z]{0,4}",
        ) {
            proptest::prop_assume!(classify(name.as_bytes()) == Class::Keyed);
            proptest::prop_assume!(name != "KEEP");
            let base = env_section(&[(b"KEEP", b"1")]);
            let more = env_section(&[(b"KEEP", b"1"), (name.as_bytes(), value.as_bytes())]);
            proptest::prop_assert_ne!(base, more);
        }
    }

    #[test]
    fn a_changed_sysctl_value_moves_the_key() {
        let key_of = |host: &[(Vec<u8>, Vec<u8>)]| {
            key(&TestKey {
                binary: [0; 32],
                test: b"t",
                argv: &[],
                cwd: b"/",
                toolchain: [0; 32],
                profile: [0; 32],
                limits: b"",
                roots: &[],
                env: &[],
                images: &[],
                literals: &[],
                host,
            })
        };
        let a = [(b"hw.ncpu".to_vec(), b"8".to_vec())];
        let b = [(b"hw.ncpu".to_vec(), b"16".to_vec())];
        assert_ne!(key_of(&a), key_of(&b));
        assert_eq!(key_of(&a), key_of(&a));
    }
}
