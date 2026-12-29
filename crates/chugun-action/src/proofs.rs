//! Proofs and property checks of the pure parts of the action core. `docs/VERIFICATION.md`
//! lists the properties. `PROPTEST_CASES` sets the case count.

#[cfg(kani)]
mod frame {
    use crate::digest::frame;

    const MAX: usize = 4;

    #[derive(Clone, Copy)]
    struct Field {
        tag: [u8; MAX],
        tag_len: usize,
        value: [u8; MAX],
        value_len: usize,
    }

    impl Field {
        fn any() -> Self {
            let f = Self {
                tag: kani::any(),
                tag_len: kani::any(),
                value: kani::any(),
                value_len: kani::any(),
            };
            kani::assume(f.tag_len <= MAX && f.value_len <= MAX);
            f
        }

        fn same(&self, other: &Self) -> bool {
            self.tag[..self.tag_len] == other.tag[..other.tag_len]
                && self.value[..self.value_len] == other.value[..other.value_len]
        }
    }

    const FRAMED: usize = 16 + 2 * MAX;

    fn encode(f: &Field) -> ([u8; FRAMED], usize) {
        let mut out = [0u8; FRAMED];
        let mut len = 0;
        frame(&f.tag[..f.tag_len], &f.value[..f.value_len], |chunk| {
            out[len..len + chunk.len()].copy_from_slice(chunk);
            len += chunk.len();
        });
        (out, len)
    }

    /// When the framing of one field is a prefix of the framing of another, the fields are
    /// equal. So the framing is a prefix code, and a sequence of framed fields decodes in
    /// one way only. Bound: tags and values of up to four bytes of any value.
    #[kani::proof]
    #[kani::unwind(25)]
    fn framing_is_a_prefix_code() {
        let (a, b) = (Field::any(), Field::any());
        let ((ea, la), (eb, lb)) = (encode(&a), encode(&b));
        let common = la.min(lb);
        if ea[..common] == eb[..common] {
            assert!(a.same(&b));
            assert_eq!(la, lb);
        }
    }
}

#[cfg(test)]
mod reads {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;
    use std::path::{Path, PathBuf};

    use proptest::collection::vec;
    use proptest::prelude::*;

    use crate::digest::{Digest, EnvHasher};
    use crate::record::{Read, Verifier};
    use crate::roots::{RootName, Roots};
    use crate::snapshot::{Answer, DigestCache, reread};

    /// What one path holds. The read path is always `<root>/s<i>/leaf`.
    #[derive(Clone, Debug)]
    enum Kind {
        File(Vec<u8>),
        LinkToFile(Vec<u8>),
        Absent,
        ParentMissing,
        Directory,
        DanglingLink,
        ParentIsFile,
        Unreadable(Vec<u8>),
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Expected {
        Have(Digest),
        Absent,
        Refused,
    }

    impl Kind {
        fn expected(&self) -> Expected {
            match self {
                Self::File(c) | Self::LinkToFile(c) => Expected::Have(Digest::of(c)),
                Self::Absent | Self::ParentMissing => Expected::Absent,
                // Windows gives the same answer for both.
                Self::ParentIsFile if cfg!(windows) => Expected::Absent,
                Self::Directory | Self::DanglingLink | Self::ParentIsFile | Self::Unreadable(_) => {
                    Expected::Refused
                }
            }
        }

        fn build(&self, root: &Path, i: usize) {
            let dir = root.join(format!("s{i}"));
            let target = root.join(format!("t{i}"));
            let _ = fs::remove_dir_all(&dir);
            let _ = fs::remove_file(&dir);
            let _ = fs::remove_file(&target);
            let leaf = dir.join("leaf");
            match self {
                Self::ParentMissing => {}
                Self::ParentIsFile => fs::write(&dir, b"x").unwrap(),
                _ => fs::create_dir(&dir).unwrap(),
            }
            match self {
                Self::File(c) => fs::write(&leaf, c).unwrap(),
                Self::LinkToFile(c) => {
                    fs::write(&target, c).unwrap();
                    symlink(&target, &leaf).unwrap();
                }
                Self::Directory => fs::create_dir(&leaf).unwrap(),
                Self::DanglingLink => symlink(root.join("nowhere"), &leaf).unwrap(),
                Self::Unreadable(c) => {
                    fs::write(&leaf, c).unwrap();
                    close(&leaf);
                }
                Self::Absent | Self::ParentMissing | Self::ParentIsFile => {}
            }
        }
    }

    #[cfg(unix)]
    fn close(file: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(file, fs::Permissions::from_mode(0o000)).unwrap();
    }

    /// The owner of a file can always read it, so a directory stands in.
    #[cfg(windows)]
    fn close(file: &Path) {
        fs::remove_file(file).unwrap();
        fs::create_dir(file).unwrap();
    }

    fn classify(answer: Answer) -> Expected {
        match answer {
            Answer::Have(d) => Expected::Have(d),
            Answer::Absent => Expected::Absent,
            Answer::Refused(_) => Expected::Refused,
        }
    }

    fn kind() -> impl Strategy<Value = Kind> {
        let content = || vec(0u8..3, 0..3);
        prop_oneof![
            content().prop_map(Kind::File),
            content().prop_map(Kind::LinkToFile),
            Just(Kind::Absent),
            Just(Kind::ParentMissing),
            Just(Kind::Directory),
            Just(Kind::DanglingLink),
            Just(Kind::ParentIsFile),
            content().prop_map(Kind::Unreadable),
        ]
    }

    struct World {
        _dir: tempfile::TempDir,
        root: PathBuf,
        roots: Roots,
        cache: DigestCache,
        env: EnvHasher,
    }

    impl World {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = chugun_store::os::canonical(dir.path()).unwrap();
            let root = base.join("w");
            fs::create_dir(&root).unwrap();
            let roots = Roots::new(&base, vec![(RootName::new("W"), root.clone())]);
            Self {
                cache: DigestCache::new(base.join("digests")),
                env: EnvHasher::open(&base.join("hmac.key")).unwrap(),
                roots,
                root,
                _dir: dir,
            }
        }

        fn leaf(&self, i: usize) -> PathBuf {
            self.root.join(format!("s{i}")).join("leaf")
        }

        fn set(&self, kinds: &[Kind]) {
            for (i, k) in kinds.iter().enumerate() {
                k.build(&self.root, i);
            }
        }

        fn holds(&self, reads: &[Read]) -> bool {
            Verifier {
                roots: &self.roots,
                batch: &mut self.cache.batch("world").unwrap(),
                env_hasher: &self.env,
                derived: &|_| None,
            }
            .holds(reads)
        }
    }

    proptest! {
        /// A file answers with its digest, a missing path with `Absent`, and anything else
        /// with `Refused`. `Refused` never turns into `Absent`.
        #[test]
        fn answers_follow_the_file_system(kinds in vec(kind(), 1..4)) {
            let w = World::new();
            w.set(&kinds);
            for (i, k) in kinds.iter().enumerate() {
                prop_assert_eq!(classify(reread(&w.leaf(i))), k.expected(), "{:?}", k);
                prop_assert_eq!(classify(w.cache.answer(&w.leaf(i))), k.expected(), "{:?}", k);
            }
        }

        /// A record made in one world holds in a second world exactly when every recorded
        /// path gives the same answer there.
        #[test]
        fn a_read_set_holds_only_when_every_answer_is_unchanged(
            pairs in vec((kind(), kind()), 1..4),
        ) {
            let w = World::new();
            let (before, after): (Vec<Kind>, Vec<Kind>) = pairs.into_iter().unzip();
            w.set(&before);
            let mut reads = Vec::new();
            for (i, k) in before.iter().enumerate() {
                let path = w.roots.tokenize_path(&w.leaf(i));
                match k.expected() {
                    Expected::Have(digest) => reads.push(Read::File { path, digest }),
                    Expected::Absent => reads.push(Read::Absent { path }),
                    Expected::Refused => {}
                }
            }
            prop_assert!(w.holds(&reads));
            w.set(&after);
            let unchanged = before.iter().zip(&after).all(|(b, a)| {
                b.expected() == Expected::Refused || b.expected() == a.expected()
            });
            prop_assert_eq!(w.holds(&reads), unchanged);
        }

        /// A path under a root comes back from its token form.
        #[test]
        fn tokenized_paths_resolve_to_themselves(rest in "[a-z ./$]{0,8}") {
            let w = World::new();
            let path = w.root.join(&rest);
            let token = w.roots.tokenize_path(&path);
            prop_assert_eq!(w.roots.resolve(&token), Some(path));
        }
    }
}

#[cfg(test)]
mod retention {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use crate::digest::{ActionKind, Digest, K1, K2};
    use crate::record::{FORMAT_VERSION, Record};
    use crate::retention::superseded;

    fn record(i: usize, group: Option<u8>, created_ns: u64) -> Record {
        Record {
            v: FORMAT_VERSION,
            k1: K1(Digest::of(&i.to_le_bytes())),
            k2: K2(Digest::of(&(i + 1000).to_le_bytes())),
            tool: String::new(),
            kind: ActionKind("test".into()),
            label: i.to_string(),
            reads: Vec::new(),
            outputs: Vec::new(),
            stdout_blob: None,
            stderr_blob: None,
            created_ns,
            group: group.map(|g| g.to_string()),
        }
    }

    proptest! {
        /// `superseded` returns exactly the grouped records that are not the newest of their
        /// group by (`created_ns`, `k2`) and that no live root references.
        #[test]
        fn superseded_keeps_the_newest_and_live_records(
            spec in vec((proptest::option::of(0u8..3), 0u64..3, any::<bool>()), 0..8),
        ) {
            let records: Vec<Record> =
                spec.iter().enumerate().map(|(i, (g, t, _))| record(i, *g, *t)).collect();
            let live = |r: &Record| spec[r.label.parse::<usize>().unwrap()].2;
            let gone = superseded(&records, live);
            for r in &records {
                let newest = r.group.is_some() && records.iter().all(|o| {
                    o.group != r.group || (o.created_ns, o.k2) <= (r.created_ns, r.k2)
                });
                let expect_gone = r.group.is_some() && !newest && !live(r);
                prop_assert_eq!(gone.contains(&(r.k1, r.k2)), expect_gone);
            }
            prop_assert_eq!(gone.len(), records.iter().filter(|r| gone.contains(&(r.k1, r.k2))).count());
        }
    }
}

#[cfg(test)]
mod k2 {
    use std::path::Path;

    use proptest::collection::vec;
    use proptest::prelude::*;

    use crate::digest::{Digest, EnvDigest, EnvName};
    use crate::record::{Read, SpecId};
    use crate::roots::{RootName, Roots, TokenPath};

    fn token(rest: &str) -> TokenPath {
        let roots = Roots::new(Path::new("/"), vec![(RootName::new("R"), "/r".into())]);
        roots.tokenize_path(&Path::new("/r").join(rest))
    }

    fn read() -> impl Strategy<Value = Read> {
        let text = || "[a-z\"\\\\$/ ]{0,4}";
        let digest = || any::<u8>().prop_map(|b| Digest::of(&[b]));
        prop_oneof![
            (text(), digest()).prop_map(|(p, digest)| Read::File {
                path: token(&p),
                digest
            }),
            text().prop_map(|p| Read::Absent { path: token(&p) }),
            (text(), proptest::option::of(digest())).prop_map(|(n, d)| Read::Env {
                name: EnvName(n),
                digest: d.map_or(EnvDigest::Unset, EnvDigest::Set),
            }),
            (vec(text(), 0..3), digest()).prop_map(|(names, digest)| Read::Roots {
                names: names.iter().map(|n| RootName::new(n)).collect(),
                digest,
            }),
            (vec(text(), 0..3), vec(text(), 0..3)).prop_map(|(f, d)| Read::Unique {
                files: f.iter().map(|p| token(p)).collect(),
                dirs: d.iter().map(|p| token(p)).collect(),
            }),
            (text(), digest()).prop_map(|(s, digest)| Read::Derived {
                spec: SpecId(s),
                digest
            }),
        ]
    }

    proptest! {
        /// K2 hashes the JSON of the reads. The JSON reads back to the same reads, so two
        /// different read sets never give one K2 preimage.
        #[test]
        fn k2_reads_json_round_trips(reads in vec(read(), 0..4)) {
            let bytes = serde_json::to_vec(&reads).unwrap();
            prop_assert_eq!(serde_json::from_slice::<Vec<Read>>(&bytes).unwrap(), reads);
        }
    }
}

#[cfg(test)]
mod swap {
    use std::fs::{self, File};
    use std::time::{Duration, UNIX_EPOCH};

    use chugun_store::{Store, Verify, os};
    use proptest::prelude::*;

    use crate::digest::hash_file;
    use crate::snapshot::Fingerprint;
    use crate::swap::adopt;

    proptest! {
        /// The replacement keeps the bytes, the mode and the modification time to the
        /// nanosecond, its digest is the digest of the blob, and no temporary file stays.
        #[test]
        fn adopt_keeps_bytes_mode_and_mtime(
            bytes in proptest::collection::vec(any::<u8>(), 1..2048),
            exec in any::<bool>(),
            secs in 1_000_000u64..2_000_000_000,
            ticks in 0u32..10_000_000,
        ) {
            // The times of NTFS have this step.
            let nanos = ticks * 100;
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path().join("store"), Verify::Full).unwrap();
            let dest = dir.path().join("out");
            fs::write(&dest, &bytes).unwrap();
            if exec {
                os::allow_execute(&dest).unwrap();
            }
            let mode = os::mode_bits(&fs::metadata(&dest).unwrap());
            let stamp = UNIX_EPOCH + Duration::new(secs, nanos);
            File::options().write(true).open(&dest).unwrap().set_modified(stamp).unwrap();
            let key = store.publish(&dest).unwrap();

            adopt(&store, &key, &dest).unwrap();

            let meta = fs::metadata(&dest).unwrap();
            prop_assert_eq!(fs::read(&dest).unwrap(), bytes);
            prop_assert_eq!(os::mode_bits(&meta), mode);
            prop_assert_eq!(meta.modified().unwrap(), stamp);
            prop_assert_eq!(hash_file(&dest).unwrap().to_hex(), key.to_hex());
            prop_assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn adopt_refuses_a_file_that_differs_from_the_object() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store"), Verify::Full).unwrap();
        let dest = dir.path().join("out");
        fs::write(&dest, b"first").unwrap();
        let key = store.publish(&dest).unwrap();
        fs::write(&dest, b"changed after publish").unwrap();
        assert!(adopt(&store, &key, &dest).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"changed after publish");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn adopt_of_a_packed_object_leaves_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store"), Verify::Full).unwrap();
        let dest = dir.path().join("out");
        fs::write(&dest, b"bytes").unwrap();
        let key = store.publish(&dest).unwrap();
        store.pack(&key).unwrap().unwrap();
        let before = Fingerprint::of(&dest).unwrap();
        adopt(&store, &key, &dest).unwrap();
        assert_eq!(Fingerprint::of(&dest).unwrap(), before);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}

#[cfg(test)]
mod delivery {
    use std::fs::{self, File};
    use std::time::SystemTime;

    use crate::hit::touch;

    /// Cargo writes a stamp after a hit. A delivered file with a later time is new for Cargo.
    #[test]
    fn a_delivered_file_is_never_newer_than_a_file_written_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let (output, stamp) = (dir.path().join("output"), dir.path().join("stamp"));
        File::create(&output)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        let time = |path| fs::metadata(path).unwrap().modified().unwrap();
        for _ in 0..200 {
            touch(&output).unwrap();
            fs::write(&stamp, "written").unwrap();
            assert!(time(&output) <= time(&stamp));
        }
        assert!(time(&output) > SystemTime::UNIX_EPOCH);
    }
}

#[cfg(test)]
mod stamps {
    #[cfg(unix)]
    use std::ffi::OsString;
    use std::fs;
    use std::path::Path;

    use proptest::prelude::*;

    use crate::digest::Digest;
    use crate::snapshot::{Answer, Batch, DigestCache, Fingerprint, Nanos, Stamp};

    // The stamp time is moved forward to reach the trusted case. A file system with a coarse
    // clock, such as ext4, can then give a write the same ctime as the stamp. In real use the
    // racy margin covers that case, so this property runs where timestamps have nanoseconds.
    #[cfg(target_os = "macos")]
    mod nanosecond_clock {
        use std::fs::{self, File};

        use proptest::collection::vec;
        use proptest::prelude::*;

        use crate::digest::Digest;
        use crate::snapshot::{Answer, DigestCache, Fingerprint, Nanos, Snapshot, Stamp};

        const MARGIN_NS: i128 = 3_000_000_000;

        proptest! {
            /// A stamp trusts the file only while every write leaves a trace in the
            /// fingerprint. A write of the same size that puts back the old mtime still moves
            /// the ctime, so the recheck reads the file again.
            #[test]
            fn a_trusted_stamp_never_hides_a_write(
                bytes in vec(any::<u8>(), 1..64),
                flip in any::<prop::sample::Index>(),
                restore_mtime in any::<bool>(),
            ) {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("input");
                fs::write(&path, &bytes).unwrap();
                let mtime = fs::metadata(&path).unwrap().modified().unwrap();
                let stamp = Stamp::taken_at(&path, Nanos(Nanos::now().0 + MARGIN_NS)).unwrap();
                prop_assert!(stamp.unchanged(&path));

                let mut changed = bytes.clone();
                let i = flip.index(changed.len());
                changed[i] ^= 0xff;
                fs::write(&path, &changed).unwrap();
                if restore_mtime {
                    File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
                }
                prop_assert!(!stamp.unchanged(&path));
            }

            /// A new name keeps the data of a file, seen before the run or not. A write and a
            /// replaced file do not.
            #[test]
            fn only_a_new_name_keeps_the_data(
                bytes in vec(any::<u8>(), 1..64),
                seen in any::<bool>(),
                replace in any::<bool>(),
            ) {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("input");
                fs::write(&path, &bytes).unwrap();
                let mut snapshot = Snapshot::default();
                if seen {
                    snapshot.record(&path);
                }
                let start = Nanos::now();
                let kept = || {
                    let after = Fingerprint::of(&path).unwrap();
                    (snapshot.unchanged(&path, start), snapshot.kept_its_data(&path, after, start))
                };
                fs::hard_link(&path, dir.path().join("name")).unwrap();
                prop_assert_eq!(kept(), (false, true));
                if replace {
                    let other = dir.path().join("other");
                    fs::write(&other, &bytes).unwrap();
                    fs::rename(&other, &path).unwrap();
                } else {
                    fs::write(&path, &bytes).unwrap();
                }
                prop_assert_eq!(kept(), (false, false));
            }

            /// A batch entry answers for a file only while its fingerprint holds. The entry is
            /// trusted and names a wrong digest, so an answer of the real digest after a write
            /// shows that the write moved the fingerprint, even with the old mtime put back.
            #[test]
            fn a_trusted_batch_entry_never_hides_a_write(
                bytes in vec(any::<u8>(), 1..64),
                flip in any::<prop::sample::Index>(),
                restore_mtime in any::<bool>(),
            ) {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("input");
                fs::write(&path, &bytes).unwrap();
                let mtime = fs::metadata(&path).unwrap().modified().unwrap();
                let cache = DigestCache::new(dir.path().join("statcache"));
                let batch_file = dir
                    .path()
                    .join("statcache")
                    .join("batch")
                    .join(Digest::of(b"unit").to_hex());
                fs::create_dir_all(batch_file.parent().unwrap()).unwrap();
                let wrong = Digest::of(b"not the content");
                let fingerprint = Fingerprint::of(&path).unwrap().to_text();
                let recorded = Nanos::now().0 + MARGIN_NS;
                fs::write(
                    &batch_file,
                    format!("{fingerprint}\t{recorded}\t{wrong}\t{}\n", path.display()),
                )
                .unwrap();
                let answer = || cache.batch("unit").unwrap().answer(&path);
                prop_assert_eq!(answer(), Answer::Have(wrong));

                let mut changed = bytes.clone();
                let i = flip.index(changed.len());
                changed[i] ^= 0xff;
                fs::write(&path, &changed).unwrap();
                if restore_mtime {
                    File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
                }
                prop_assert_eq!(answer(), Answer::Have(Digest::of(&changed)));
            }
        }
    }

    proptest! {
        /// Many processes append to a batch file, and one of them can die in a write. The
        /// line that it cut never gives a file the digest of another one.
        #[test]
        fn a_cut_line_of_a_batch_gives_no_wrong_digest(
            cut in any::<prop::sample::Index>(),
            names in any::<bool>(),
        ) {
            let dir = tempfile::tempdir().unwrap();
            let cache = DigestCache::new(dir.path().join("statcache"));
            let batch_file = dir.path().join("statcache/batch").join(Digest::of(b"units").to_hex());
            fs::create_dir_all(batch_file.parent().unwrap()).unwrap();
            let files = ["first", "second"].map(|name| dir.path().join(name));
            let recorded = Nanos::now().0 + 3_000_000_000;
            let content = |path: &Path| path.to_str().unwrap().to_owned();
            for path in &files {
                fs::write(path, content(path)).unwrap();
            }
            let line = |path: &Path, fact: &str| {
                let fingerprint = Fingerprint::of(path).unwrap().to_text();
                format!("{fingerprint}\t{recorded}\t{fact}\t{}\n", path.display())
            };
            let [first, second] = files
                .each_ref()
                .map(|path| line(path, &Digest::of(content(path).as_bytes()).to_hex()));
            let first = if names { line(dir.path(), "first/second/statcache/") } else { first };
            fs::write(&batch_file, [&first[..cut.index(first.len())], &second].concat()).unwrap();
            let mut batch = cache.batch("units").unwrap();
            for path in &files {
                let digest = Digest::of(content(path).as_bytes());
                prop_assert_eq!(batch.answer(path), Answer::Have(digest));
            }
            let mut found = batch.names(dir.path()).unwrap();
            found.sort();
            prop_assert_eq!(found, ["first", "second", "statcache"]);
        }
    }

    /// The names of a directory answer only until something comes, goes or gets another name. The
    /// entry is trusted and wrong, so the real names after a change show that the change ended it.
    #[cfg(unix)]
    #[test]
    fn a_trusted_list_of_names_never_hides_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let listed = dir.path().join("listed");
        fs::create_dir(&listed).unwrap();
        fs::write(listed.join("one"), "").unwrap();
        let cache = DigestCache::new(dir.path().join("statcache"));
        let batch_file = dir
            .path()
            .join("statcache/batch")
            .join(Digest::of(b"units").to_hex());
        fs::create_dir_all(batch_file.parent().unwrap()).unwrap();
        let names = || {
            let mut names = cache.batch("units").unwrap().names(&listed).unwrap();
            names.sort();
            names
        };
        let after = |change: &dyn Fn()| {
            let before = Fingerprint::of(&listed).unwrap();
            let recorded = Nanos::now().0 + 3_000_000_000;
            let line = format!(
                "{}\t{recorded}\twrong/\t{}\n",
                before.to_text(),
                listed.display()
            );
            fs::write(&batch_file, line).unwrap();
            assert_eq!(names(), ["wrong"]);
            change();
            // Two changes in one tick of the file clock leave the directory with the same times.
            while Fingerprint::of(&listed).is_ok_and(|now| now == before) {
                fs::write(listed.join("tick"), "").unwrap();
                fs::remove_file(listed.join("tick")).unwrap();
            }
            names()
        };
        let (one, two, three) = (listed.join("one"), listed.join("two"), listed.join("three"));
        assert_eq!(after(&|| fs::write(&two, "").unwrap()), ["one", "two"]);
        assert_eq!(
            after(&|| fs::rename(&two, &three).unwrap()),
            ["one", "three"]
        );
        assert_eq!(after(&|| fs::remove_file(&one).unwrap()), ["three"]);
        let gone = after(&|| fs::remove_dir_all(&listed).unwrap());
        assert_eq!(gone, Vec::<OsString>::new());
        fs::write(&listed, "").unwrap();
        assert!(cache.batch("units").unwrap().names(&listed).is_err());
    }

    /// Each delivery gives a library another time, so most lines of an old batch answer for nothing.
    #[test]
    fn a_batch_of_old_lines_keeps_the_last_line_of_each_path() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DigestCache::new(dir.path().join("statcache"));
        let batch_file = dir
            .path()
            .join("statcache/batch")
            .join(Digest::of(b"units").to_hex());
        fs::create_dir_all(batch_file.parent().unwrap()).unwrap();
        let recorded = Nanos::now().0 + 3_000_000_000;
        let known = Digest::of(b"known from the batch only");
        let files = ["one", "two"].map(|name| dir.path().join(name));
        let lines = files.each_ref().map(|path| {
            fs::write(path, "").unwrap();
            let fingerprint = Fingerprint::of(path).unwrap().to_text();
            let line = |fp: &str| format!("{fp}\t{recorded}\t{known}\t{}\n", path.display());
            line("1 1 1 1 1").repeat(100) + &line(&fingerprint)
        });
        fs::write(&batch_file, lines.concat()).unwrap();
        cache.batch("units").unwrap().save();
        assert_eq!(fs::read_to_string(&batch_file).unwrap().lines().count(), 2);
        for path in &files {
            let answer = cache.batch("units").unwrap().answer(path);
            assert_eq!(answer, Answer::Have(known));
        }
    }

    /// A batch for the files of some directories leaves each other file to the cache.
    #[test]
    fn a_batch_of_some_directories_keeps_no_other_file() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DigestCache::new(dir.path().join("statcache"));
        let batch_file = dir
            .path()
            .join("statcache/batch")
            .join(Digest::of(b"units").to_hex());
        let files = ["inside/file", "outside/file"].map(|name| dir.path().join(name));
        for path in &files {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let known = || fs::read_to_string(&batch_file).unwrap_or_default();
        while known().is_empty() {
            let batch = cache.batch("units").unwrap();
            let mut batch = batch.only_below(&[&dir.path().join("inside")]);
            for path in files.iter().rev() {
                assert_eq!(batch.answer(path), Answer::Have(Digest::of(b"")));
            }
            batch.save();
        }
        assert!(known().contains("inside/file") && !known().contains("outside/file"));
    }

    /// The calls of one build append to one file and see the entries of each other.
    #[test]
    fn a_batch_keeps_the_entries_of_each_call() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DigestCache::new(dir.path().join("statcache"));
        let files = ["old", "new"].map(|name| dir.path().join(name));
        for path in &files {
            fs::write(path, path.to_str().unwrap()).unwrap();
        }
        let batch_dir = dir.path().join("statcache/batch");
        let batch_file = batch_dir.join(Digest::of(b"units").to_hex());
        let known = || fs::read_to_string(&batch_file).unwrap_or_default();
        // No cache keeps the digest of a file that is younger than the racy margin. The new file is
        // asked for first, so the old one is past the margin when the new one is.
        let [old, new] = files
            .each_ref()
            .map(|p| Digest::of(p.to_str().unwrap().as_bytes()).to_hex());
        while !known().contains(&new) {
            let [old, new] = files.each_ref().map(|path| (path, cache.batch("units")));
            let batches = [new, old].map(|(path, batch)| {
                let mut batch = batch.unwrap();
                batch.answer(path);
                batch
            });
            batches.into_iter().for_each(Batch::save);
        }
        assert!(known().contains(&old));

        let wrong = Digest::of(b"not the content");
        fs::write(&batch_file, known().replace(&old, &wrong.to_hex())).unwrap();
        let answer = cache.batch("units").unwrap().answer(&files[0]);
        assert_eq!(answer, Answer::Have(wrong), "the saved line answers");
    }

    #[test]
    fn a_fresh_file_is_always_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        fs::write(&path, b"new").unwrap();
        let stamp = Stamp::take(&path).unwrap();
        assert!(!stamp.unchanged(&path));
    }
}

#[cfg(all(test, unix))]
mod env_paths {
    use std::ffi::OsStr;
    use std::path::Path;

    use proptest::prelude::*;

    use crate::roots::{RootName, Roots};

    fn roots(target: &str) -> Roots {
        let target_name = RootName::new("TARGET");
        let tmp_name = RootName::new("TEST_TMP");
        let tmp = format!("{target}-tmp");
        Roots::new(
            Path::new("/w"),
            vec![
                (target_name.clone(), target.into()),
                (tmp_name.clone(), tmp.into()),
                (RootName::new("CWD"), "/w".into()),
            ],
        )
        .env_paths(target_name)
        .env_paths(tmp_name)
    }

    proptest! {
        /// A value under a named root hashes the same in every directory of that root, and
        /// a value outside the named roots keeps its real text, so it still tells two builds
        /// apart. The working directory is a root, but not one for environment values.
        #[test]
        fn only_a_path_under_the_target_root_loses_its_location(
            a in "/[a-v]{1,8}/t[a-z]{0,4}",
            b in "/[a-v]{1,8}/u[a-z]{0,4}",
            tail in "[a-z]{1,6}(/[a-z]{1,6}){0,3}",
            other in "[a-z/]{0,20}",
        ) {
            let in_a = format!("{a}/{tail}");
            let in_b = format!("{b}/{tail}");
            prop_assert_eq!(
                roots(&a).env_text(OsStr::new(&in_a)),
                roots(&b).env_text(OsStr::new(&in_b))
            );
            let token = format!("$TARGET/{tail}");
            prop_assert_eq!(roots(&a).env_text(OsStr::new(&in_a)), OsStr::new(&token));
            let tmp_a = format!("{a}-tmp/{tail}");
            let tmp_b = format!("{b}-tmp/{tail}");
            let tmp_token = format!("$TEST_TMP/{tail}");
            prop_assert_eq!(roots(&a).env_text(OsStr::new(&tmp_a)), OsStr::new(&tmp_token));
            prop_assert_eq!(roots(&b).env_text(OsStr::new(&tmp_b)), OsStr::new(&tmp_token));
            let outside = format!("/elsewhere/{other}");
            prop_assert_eq!(roots(&a).env_text(OsStr::new(&outside)), OsStr::new(&outside));
            let in_cwd = format!("/w/{tail}");
            prop_assert_eq!(roots(&a).env_text(OsStr::new(&in_cwd)), OsStr::new(&in_cwd));
            let relative = format!("{}/{tail}", &a[1..]);
            prop_assert_eq!(roots(&a).env_text(OsStr::new(&relative)), OsStr::new(&relative));
        }
    }
}

#[cfg(test)]
mod archive_dates {
    use proptest::prelude::*;

    use crate::digest::{Digest, hash_archive};

    fn archive(members: &[(Vec<u8>, u64)]) -> Vec<u8> {
        let mut out = b"!<arch>\n".to_vec();
        for (i, (data, date)) in members.iter().enumerate() {
            let header = format!(
                "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
                format!("m{i}.o/"),
                date,
                501,
                20,
                100_644,
                data.len()
            );
            out.extend_from_slice(header.as_bytes());
            out.extend_from_slice(data);
            if data.len() % 2 == 1 {
                out.push(b'\n');
            }
        }
        out
    }

    fn digest(bytes: &[u8]) -> Digest {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.a");
        std::fs::write(&path, bytes).unwrap();
        hash_archive(&path).unwrap()
    }

    proptest! {
        /// Two archives that differ only in the dates of their members hash the same. Any
        /// change of a member's bytes, name or size, or of a file that is no archive, still
        /// changes the digest.
        #[test]
        fn only_the_member_dates_are_ignored(
            data in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..40), 1..4),
            dates in prop::collection::vec(0u64..2_000_000_000, 4),
            flip in any::<prop::sample::Index>(),
            bit in 0u8..8,
        ) {
            let with = |shift: usize| -> Vec<(Vec<u8>, u64)> {
                data.iter().cloned().zip(dates.iter().cycle().skip(shift).copied()).collect()
            };
            let a = archive(&with(0));
            prop_assert_eq!(digest(&a), digest(&archive(&with(1))));
            let total: usize = data.iter().map(Vec::len).sum();
            prop_assume!(total > 0);
            let mut changed = data.clone();
            let mut n = flip.index(total);
            for member in &mut changed {
                if n < member.len() {
                    member[n] ^= 1 << bit;
                    break;
                }
                n -= member.len();
            }
            let other: Vec<_> = changed.into_iter().zip(dates.iter().copied()).collect();
            prop_assert_ne!(digest(&a), digest(&archive(&other)));
            let mut broken = a.clone();
            broken.truncate(a.len() - 2);
            prop_assert_eq!(digest(&broken), Digest::of(&broken));
        }
    }
}

#[cfg(test)]
mod opaque {
    use std::fs;
    use std::time::{Duration, SystemTime};

    use chugun_store::ContentKey;
    use proptest::collection::vec;
    use proptest::prelude::*;

    use crate::digest::{ActionKind, Digest, K1, K2};
    use crate::record::{ActionCache, FORMAT_VERSION, Record};

    proptest! {
        /// A file in the record directory that is not a record holds every content key that
        /// its text names, whatever bytes surround the key.
        #[test]
        fn a_file_that_is_not_a_record_names_every_key_in_its_text(
            parts in vec((vec(any::<u8>(), 0..12), any::<[u8; 32]>()), 1..5),
        ) {
            let dir = tempfile::tempdir().unwrap();
            let cache = ActionCache::new(dir.path().to_path_buf());
            let hex = K1(Digest::of(b"opaque")).0.to_hex();
            let k1_dir = dir.path().join(&hex[..2]).join(&hex[2..]);
            fs::create_dir_all(&k1_dir).unwrap();
            let mut text = Vec::new();
            let mut keys = Vec::new();
            for (junk, digest) in &parts {
                let hex = Digest::of(digest).to_hex();
                let key: ContentKey = format!("sha256:{hex}").parse().unwrap();
                text.extend_from_slice(junk);
                text.push(b'"');
                text.extend_from_slice(key.to_string().as_bytes());
                keys.push(key);
            }
            fs::write(k1_dir.join("x.json"), &text).unwrap();
            let scan = cache.scan();
            prop_assert_eq!(scan.opaque.len(), 1);
            prop_assert_eq!(scan.opaque[0].k1, Some(K1(Digest::of(b"opaque"))));
            for key in &keys {
                prop_assert!(scan.opaque[0].blobs.contains(key));
            }
        }
    }

    #[test]
    fn a_touch_moves_the_stamp_of_a_record() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ActionCache::new(dir.path().to_path_buf());
        let record = Record {
            v: FORMAT_VERSION,
            k1: K1(Digest::of(b"k1")),
            k2: K2(Digest::of(b"k2")),
            tool: String::new(),
            kind: ActionKind("test".into()),
            label: String::new(),
            reads: Vec::new(),
            outputs: Vec::new(),
            stdout_blob: None,
            stderr_blob: None,
            created_ns: 0,
            group: None,
        };
        cache.publish(&record).unwrap();
        let hex = record.k1.0.to_hex();
        let file = dir
            .path()
            .join(&hex[..2])
            .join(&hex[2..])
            .join(format!("{}.json", record.k2));
        let old = SystemTime::now() - Duration::from_hours(1);
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        cache.touch(&record);
        assert!(cache.scan().stamps[&record.k2] > old + Duration::from_mins(30));
    }
}

/// The key block of `EnvHasher` gives the HMAC of the 32-byte key file.
#[cfg(test)]
#[test]
fn an_env_digest_is_the_hmac_of_the_key_file() {
    use hmac::{Hmac, Mac};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("hmac.key");
    let hasher = crate::digest::EnvHasher::open(&file).unwrap();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&std::fs::read(&file).unwrap()).unwrap();
    mac.update(b"NAME\0value");
    let expected: [u8; 32] = mac.finalize().into_bytes().into();
    let name = crate::digest::EnvName("NAME".into());
    let crate::digest::EnvDigest::Set(got) = hasher.digest(&name, Some("value".as_ref())) else {
        panic!("a set variable has a digest");
    };
    assert_eq!(got.as_bytes(), &expected);
}
