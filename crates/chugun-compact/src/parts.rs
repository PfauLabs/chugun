//! Lets equal parts of compressed files share their space on btrfs. The library of a crate before an
//! edit and the one after it are two files, and most of their parts are the same.
//!
//! btrfs compares the bytes itself before it shares them. So a wrong entry in the index, or a
//! program that writes to a file at the same time, costs space and never changes a content.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use chugun_action::digest::Digest;
use chugun_action::files::{present, write_atomic};
use chugun_store::os::{Stat, read_exact_at};
use chugun_store::{Extent, Footprint, extents};

/// btrfs compresses at most this many bytes in one extent.
const PIECE: u64 = 128 << 10;

/// One state of one file: its inode, its size and its change time. The number of the device is not
/// here, because btrfs can get another one at each mount.
type Version = (u64, u64, i128);

/// A compressed extent of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    offset: u64,
    length: u64,
    place: u64,
    /// The most that it takes on the disk.
    stored: u64,
    /// The start of the digest of the plain bytes.
    hash: u64,
}

/// The parts of the files that an earlier run read, so that a run reads only new files.
type Index = HashMap<Version, Vec<Part>>;

fn version_of(stat: &Stat) -> Version {
    (stat.ino, stat.size, stat.changed_ns)
}

fn index_of(store: &Path) -> PathBuf {
    store.join("parts")
}

/// A line that is damaged costs a new read of its file.
fn load(index: &Path) -> io::Result<Index> {
    let bytes = present(fs::read(index))?.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.lines().filter_map(parse).collect())
}

fn parse(line: &str) -> Option<(Version, Vec<Part>)> {
    let mut words = line.split(' ');
    let version = (
        words.next()?.parse().ok()?,
        words.next()?.parse().ok()?,
        words.next()?.parse().ok()?,
    );
    let part = |word: &str| {
        let mut numbers = word.split(':').map(|n| u64::from_str_radix(n, 16).ok());
        Some(Part {
            offset: numbers.next()??,
            length: numbers.next()??,
            place: numbers.next()??,
            stored: numbers.next()??,
            hash: numbers.next()??,
        })
    };
    Some((version, words.map(part).collect::<Option<_>>()?))
}

fn text(index: &Index) -> String {
    let mut out = String::new();
    for ((inode, size, changed), parts) in index {
        let _ = write!(out, "{inode} {size} {changed}");
        for Part {
            offset,
            length,
            place,
            stored,
            hash,
        } in parts
        {
            let _ = write!(out, " {offset:x}:{length:x}:{place:x}:{stored:x}:{hash:x}");
        }
        out.push('\n');
    }
    out
}

/// What the files so far hold.
#[derive(Default)]
struct Seen<'a> {
    /// The part with this place, this offset and this length. After a write into the middle of an extent, its two
    /// ends still have one place.
    known: HashMap<(u64, u64, u64), Part>,
    /// A file with the bytes of each hash.
    holders: HashMap<u64, (&'a Path, Part)>,
    /// The plain bytes that share their space since this run.
    shared: u64,
}

impl<'a> Seen<'a> {
    fn add(&mut self, path: &'a Path, part: Part) {
        let key = (part.place, part.offset, part.length);
        self.known.insert(key, part);
        self.holders.insert(part.hash, (path, part));
    }

    /// Reads the parts that no file before had, and shares the ones that are equal to an older part.
    /// `None` when btrfs did not write the whole file yet.
    fn read(&mut self, path: &'a Path, file: &File, size: u64) -> io::Result<Option<Vec<Part>>> {
        let mut parts = Vec::new();
        let found = extents(file)?;
        if found.iter().any(|extent| extent.place == 0) {
            return Ok(None);
        }
        for extent in found.into_iter().flat_map(pieces) {
            let Extent { offset, place, .. } = extent;
            // The last extent ends after the file, at the end of a block.
            let length = extent.length.min(size.saturating_sub(offset));
            let mut part = match self.known.get(&(place, offset, length)) {
                Some(part) => *part,
                None => Part {
                    offset,
                    length,
                    place,
                    stored: extent.stored,
                    hash: hash_of(file, offset, length)?,
                },
            };
            // Clones of this file still have this place when the file gets another one.
            self.known.insert((place, offset, length), part);
            if let Some((holder, held)) = self.holders.get(&part.hash)
                && held.place != place
                && share((holder, held.offset), (file, offset), length)?
            {
                (part.place, part.stored) = (held.place, held.stored);
                self.shared += length;
            }
            self.add(path, part);
            parts.push(part);
        }
        Ok(Some(parts))
    }
}

/// The compressed extents in `found`. btrfs answers with one extent for two of them when the second one
/// is as far from the first on the disk as in the file.
fn pieces(found: Extent) -> impl Iterator<Item = Extent> {
    let count = if found.compressed {
        found.length.div_ceil(PIECE)
    } else {
        0
    };
    (0..count).map(move |n| n * PIECE).map(move |step| Extent {
        place: found.place + step,
        offset: found.offset + step,
        length: PIECE.min(found.length - step),
        compressed: true,
        stored: PIECE.min(found.stored.saturating_sub(step)),
    })
}

fn hash_of(file: &File, offset: u64, length: u64) -> io::Result<u64> {
    let mut bytes = vec![0; usize::try_from(length).map_err(io::Error::other)?];
    read_exact_at(file, &mut bytes, offset)?;
    let digest = Digest::of(&bytes);
    let start = digest.as_bytes().first_chunk();
    Ok(start.map_or(0, |start| u64::from_le_bytes(*start)))
}

/// False also when a build or a collection deleted the holder.
#[cfg(target_os = "linux")]
fn share(holder: (&Path, u64), to: (&File, u64), length: u64) -> io::Result<bool> {
    let Some(from) = present(File::open(holder.0))? else {
        return Ok(false);
    };
    chugun_seccomp::share_range((&from, holder.1), to, length)
}

/// No file has an extent there.
#[cfg(not(target_os = "linux"))]
fn share(_holder: (&Path, u64), _to: (&File, u64), _length: u64) -> io::Result<bool> {
    Err(ErrorKind::Unsupported.into())
}

/// Shares the equal parts of `paths` and returns the plain length of the parts that share their
/// space since this run. A file in `store` keeps what the run read. `failed` gets each file with an error, and
/// the run goes on with the next one.
///
/// # Errors
/// Returns an error when the index cannot be read or written.
pub fn share_equal(
    store: &Path,
    paths: &[PathBuf],
    mut failed: impl FnMut(&Path, io::Error),
) -> io::Result<u64> {
    let index = index_of(store);
    let mut old = load(&index)?;
    let (mut now, mut seen, mut new) = (Index::new(), Seen::default(), Vec::new());
    let mut versions = HashSet::new();
    for path in paths {
        let stat = match present(Stat::of(path)) {
            Ok(Some(stat)) => stat,
            Ok(None) => continue,
            Err(e) => {
                failed(path, e);
                continue;
            }
        };
        let version = version_of(&stat);
        if !versions.insert(version) {
            continue;
        }
        if let Some(parts) = old.remove(&version) {
            for part in &parts {
                seen.add(path, *part);
            }
            now.insert(version, parts);
        } else {
            new.push((path, version));
        }
    }
    for (path, version) in new {
        let parts = File::open(path).and_then(|file| seen.read(path, &file, version.1));
        match parts {
            Ok(parts) => now.extend(parts.map(|parts| (version, parts))),
            // A program made the file shorter since the look at it.
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => {}
            Err(e) => failed(path, e),
        }
    }
    write_atomic(&index, text(&now).as_bytes())?;
    Ok(seen.shared)
}

/// What the files take on the disk. Only a new file tells it: after its parts went to the places of other
/// files, the distances between them say nothing.
#[derive(Debug, Default)]
pub struct Sizes(HashMap<Version, u64>);

impl Sizes {
    /// # Errors
    /// Returns an error when the index of the store cannot be read.
    pub fn of_store(store: &Path) -> io::Result<Self> {
        let index = load(&index_of(store))?;
        let compressed = index.into_iter().filter(|(_, parts)| !parts.is_empty());
        let sizes = compressed.map(|(version, parts)| {
            // A damaged line can hold any number.
            let size = parts.iter().fold(version.1, |size, part| {
                size.saturating_sub(part.length).saturating_add(part.stored)
            });
            (version, size)
        });
        Ok(Self(sizes.collect()))
    }

    /// The bytes on the disk. A part that several files share counts in each one.
    #[must_use]
    pub fn of(&self, path: &Path, meta: &fs::Metadata) -> u64 {
        let known = || self.0.get(&version_of(&Stat::with(path, meta).ok()?));
        // No system but Linux has an entry.
        let known = if self.0.is_empty() { None } else { known() };
        known
            .copied()
            .unwrap_or_else(|| Footprint::of(path, meta).bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use chugun_action::snapshot::Fingerprint;

    use super::*;
    use crate::press::Stage;

    /// Bytes that zstd makes smaller, and other ones for each `seed`.
    fn bytes(seed: u8) -> Vec<u8> {
        let line = |n: usize| format!("{seed} {}\n", Digest::of(&n.to_le_bytes()).short::<8>());
        let length = usize::try_from(PIECE).unwrap();
        let mut text: String = (0..length / 16).map(line).collect();
        text.truncate(length);
        text.into_bytes()
    }

    struct Case {
        dir: tempfile::TempDir,
    }

    impl Case {
        /// `None` when the file system is no btrfs that compresses.
        fn new() -> Option<Self> {
            let dir = tempfile::tempdir().unwrap();
            let works = crate::can_compress(dir.path()).unwrap();
            (works && cfg!(target_os = "linux")).then_some(Self { dir })
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        /// A compressed file with these parts and a short end.
        fn write(&self, name: &str, seeds: &[u8]) -> PathBuf {
            let path = self.path(name);
            let mut text = seeds.iter().map(|seed| bytes(*seed)).collect::<Vec<_>>();
            text.push(b"end\n".repeat(5000));
            fs::write(&path, text.concat()).unwrap();
            let stage = Stage::new(self.dir.path()).unwrap();
            let copies = stage.press(&[&path]).unwrap();
            let [Ok(Some(copy))] = &copies[..] else {
                panic!("{copies:?}");
            };
            fs::rename(copy, &path).unwrap();
            path
        }

        fn run(&self, paths: &[&PathBuf]) -> u64 {
            let paths: Vec<PathBuf> = paths.iter().copied().cloned().collect();
            let failed = |path: &Path, e| panic!("{}: {e}", path.display());
            share_equal(self.dir.path(), &paths, failed).unwrap()
        }
    }

    fn places(path: &Path) -> Vec<u64> {
        let found = extents(&File::open(path).unwrap()).unwrap();
        found
            .into_iter()
            .flat_map(pieces)
            .map(|extent| extent.place)
            .collect()
    }

    fn places_known(path: &Path) -> bool {
        let found = extents(&File::open(path).unwrap()).unwrap();
        found.iter().all(|extent| extent.place != 0)
    }

    /// The bytes, and the fingerprint with both times.
    fn look(path: &Path) -> (Vec<u8>, Fingerprint) {
        (fs::read(path).unwrap(), Fingerprint::of(path).unwrap())
    }

    #[test]
    fn only_equal_parts_share_their_space_and_no_file_changes() {
        let Some(case) = Case::new() else { return };
        let (a, b) = (case.write("a", &[1, 2, 3]), case.write("b", &[1, 9, 3]));
        let c = case.write("c", &[3, 1]);
        let before = [&a, &b, &c].map(|path| look(path));
        assert_eq!(places(&a).len(), 4);
        let end = 20_000;
        assert_eq!(case.run(&[&a, &b, &c]), 4 * PIECE + 2 * end);
        assert_eq!([&a, &b, &c].map(|path| look(path)), before);
        let ([a1, a2, a3, a4], [b1, b2, b3, b4]) = (&places(&a)[..], &places(&b)[..]) else {
            panic!("the number of parts changed");
        };
        assert_eq!([a1, a3, a4], [b1, b3, b4]);
        assert_ne!(a2, b2);
        assert_eq!(places(&c), [*a3, *a1, *a4]);
        assert_eq!(case.run(&[&a, &b, &c]), 0, "a second run has no work");

        // Only the index of the runs before knows the parts of `a`.
        let d = case.write("d", &[2]);
        assert_eq!(case.run(&[&a, &d]), PIECE + end);
        assert_eq!(places(&d), [*a2, *a4]);
    }

    #[test]
    fn a_wrong_or_damaged_index_changes_no_content() {
        let Some(case) = Case::new() else { return };
        let (a, b) = (case.write("a", &[1]), case.write("b", &[2]));
        case.run(&[&a]);
        let index = fs::read_to_string(case.path("parts")).unwrap();
        // The index says that `a` holds the first part of `b`.
        let name = |path: &Path| {
            let hash = hash_of(&File::open(path).unwrap(), 0, PIECE).unwrap();
            format!(":{hash:x}")
        };
        let wrong = index.replace(&name(&a), &name(&b));
        assert_ne!(wrong, index);
        fs::write(case.path("parts"), wrong).unwrap();
        let before = [&a, &b].map(|path| look(path));
        case.run(&[&a, &b]);
        assert_eq!([&a, &b].map(|path| look(path)), before);
        assert_ne!(places(&a).first(), places(&b).first());

        let damaged: [&[u8]; 6] = [
            b"1 2\n",
            b"x y z\n",
            b"1 2 3 4:5:6:7\n",
            b"1 2 3 4:5:6:7:zz",
            b"\n",
            b"\xff\n",
        ];
        for damaged in damaged {
            let text = String::from_utf8_lossy(damaged);
            assert!(text.lines().all(|line| parse(line).is_none()), "{text}");
            fs::write(case.path("parts"), damaged).unwrap();
            case.run(&[&a, &b]);
            assert_eq!([&a, &b].map(|path| look(path)), before);
        }
    }

    #[test]
    fn the_size_of_the_files_does_not_grow_with_shared_parts() {
        let Some(case) = Case::new() else { return };
        // Each file gets one part that no file before has.
        let files: Vec<PathBuf> = (0..8)
            .map(|n| case.write(&n.to_string(), &[1, 2, 10 + n, 3, 4]))
            .collect();
        let found = |path: &PathBuf| extents(&File::open(path).unwrap()).unwrap();
        let new: Vec<Vec<Extent>> = files.iter().map(found).collect();
        // A shared part has the size that its holder had. No file takes more than the largest one.
        let largest = |n: usize| new.iter().map(|file| file[n].stored).max().unwrap();
        let limit: u64 = (0..new[0].len()).map(largest).sum();
        assert_ne!(case.run(&files.iter().collect::<Vec<_>>()), 0);
        let sizes = Sizes::of_store(case.dir.path()).unwrap();
        let sum = |size: &dyn Fn(&PathBuf, &fs::Metadata) -> u64| -> u64 {
            let sizes = files.iter().map(|f| size(f, &fs::metadata(f).unwrap()));
            sizes.sum()
        };
        let known = sum(&|path, meta| sizes.of(path, meta));
        assert!(known <= limit * 8, "{known} of {}", limit * 8);
        let alone = sum(&|path, meta| Footprint::of(path, meta).bytes);
        assert!(known < alone, "{known} of {alone}");
        let used: BTreeSet<u64> = files.iter().flat_map(|path| places(path)).collect();
        assert_eq!(used.len(), 8 + 4 + 1);
    }

    #[test]
    fn a_file_that_btrfs_did_not_write_yet_waits_for_the_next_run() {
        let Some(case) = Case::new() else { return };
        let a = case.write("a", &[1]);
        let new = case.path("new");
        fs::write(&new, bytes(1)).unwrap();
        if places_known(&new) {
            return;
        }
        case.run(&[&a, &new]);
        let index = load(&case.path("parts")).unwrap();
        assert_eq!(index.len(), 1);
        File::open(&new).unwrap().sync_all().unwrap();
        case.run(&[&a, &new]);
        assert_eq!(load(&case.path("parts")).unwrap().len(), 2);
    }

    #[test]
    fn a_file_that_is_gone_stops_nothing() {
        let Some(case) = Case::new() else { return };
        let (a, b) = (case.write("a", &[1]), case.write("b", &[1]));
        case.run(&[&a]);
        fs::remove_file(&a).unwrap();
        assert_eq!(case.run(&[&a, &b]), 0);
        let c = case.write("c", &[1]);
        assert_ne!(case.run(&[&b, &c]), 0);
        assert_eq!(places(&b), places(&c));
    }

    #[test]
    fn the_index_reads_what_it_wrote() {
        let part = |n: u64| Part {
            offset: n << 17,
            length: n + 1,
            place: u64::MAX - n,
            stored: n,
            hash: n,
        };
        let index = Index::from([
            ((1, 2, 3), vec![part(0), part(1)]),
            ((u64::MAX, 0, -5), Vec::new()),
        ]);
        let back: Index = text(&index).lines().filter_map(parse).collect();
        assert_eq!(back, index);
    }
}
