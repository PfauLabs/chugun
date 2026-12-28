//! What the tools of Apple answer about themselves. Each question starts a program, and each link
//! asks the same five, so the answers are kept while nothing changes that they depend on.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use chugun_action::digest::{EnvDigest, EnvHasher, EnvName, KeyHasher};
use chugun_action::files::write_atomic;
use chugun_action::services::Services;
use chugun_action::snapshot::{Fingerprint, Nanos};

/// `xcode-select` keeps its choice here.
const SELECTED: &str = "/var/db/xcode_select_link";

/// `/usr/bin` holds only programs of the system, which find the ones of Xcode. An update of the
/// system changes the other file.
const SYSTEM: [&str; 2] = [
    "/usr/bin",
    "/System/Library/CoreServices/SystemVersion.plist",
];

/// What an update of Xcode or of its command line tools changes below the developer directory:
/// the version files, and the directories where the tools look for programs and for an SDK.
const PARTS: [&str; 7] = [
    "",
    "../version.plist",
    "../Info.plist",
    "usr/bin",
    "SDKs",
    "Toolchains/XcodeDefault.xctoolchain/usr/bin",
    "Platforms/MacOSX.platform/Developer/SDKs",
];

/// Variables that Cargo sets for one unit, and the one that the system hides from its programs.
const OF_ONE_UNIT: [&str; 3] = ["CARGO", "OUT_DIR", "DYLD_FALLBACK_LIBRARY_PATH"];

/// The answers of the programs of one developer directory. Without a directory, or for another
/// program, each question starts the program.
#[derive(Default)]
pub(super) struct Answers(Option<Kept>);

struct Kept {
    developer: PathBuf,
    /// The name of the state in which the answers hold.
    state: String,
    dir: PathBuf,
}

impl Answers {
    pub fn open(services: &Services) -> Self {
        Self(developer_directory().and_then(|developer| {
            let variables = std::env::vars_os();
            let state = state(&developer, variables, &services.env_hasher, Nanos::now())?;
            let dir = services.root.join("answers");
            Some(Kept {
                developer,
                state,
                dir,
            })
        }))
    }

    /// The answer that `ask` gives, or gave before.
    pub fn keep(
        &self,
        program: &Path,
        args: &[&str],
        ask: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        let Some(kept) = self.0.as_ref().filter(|kept| kept.covers(program)) else {
            return ask();
        };
        let mut h = KeyHasher::new("xcode-question/v1");
        h.str("state", &kept.state);
        h.os("program", program.as_os_str());
        for arg in args {
            h.str("argument", arg);
        }
        let file = kept.dir.join(h.finish().to_hex());
        if let Ok(answer) = fs::read_to_string(&file) {
            return Some(answer);
        }
        let answer = ask()?;
        // Best effort: without the file the next link asks again.
        let _ = write_atomic(&file, answer.as_bytes());
        Some(answer)
    }
}

impl Kept {
    fn covers(&self, program: &Path) -> bool {
        program.starts_with(&self.developer) || program.parent() == Some(Path::new("/usr/bin"))
    }
}

fn developer_directory() -> Option<PathBuf> {
    let named = std::env::var_os("DEVELOPER_DIR").map(PathBuf::from);
    named
        .or_else(|| fs::read_link(SELECTED).ok())
        .filter(|dir| {
            // `DEVELOPER_DIR` can also name the application, whose parts are elsewhere.
            let is_known = dir.ends_with("Contents/Developer") || dir.ends_with("CommandLineTools");
            is_known && dir.is_absolute() && dir.is_dir()
        })
}

/// A name for everything that an answer depends on. `None` while one of the files is so new that
/// another change could leave its times as they are.
fn state(
    developer: &Path,
    variables: impl Iterator<Item = (OsString, OsString)>,
    hasher: &EnvHasher,
    now: Nanos,
) -> Option<String> {
    let mut h = KeyHasher::new("xcode-answers/v1");
    h.os("developer", developer.as_os_str());
    let parts = PARTS.iter().map(|part| developer.join(part));
    for path in SYSTEM.iter().map(PathBuf::from).chain(parts) {
        h.os("path", path.as_os_str());
        let Ok(found) = Fingerprint::of(&path) else {
            h.str("fingerprint", "absent");
            continue;
        };
        if !found.settled_before(now) {
            return None;
        }
        h.bytes("fingerprint", &found.to_bytes());
    }
    let mut variables: Vec<_> = variables
        .filter(|(name, _)| {
            let name = name.as_encoded_bytes();
            !OF_ONE_UNIT
                .iter()
                .any(|own| name.starts_with(own.as_bytes()))
        })
        .collect();
    variables.sort();
    for (name, value) in variables {
        let known = EnvName(name.to_string_lossy().into_owned());
        h.os("variable", &name);
        if let EnvDigest::Set(value) = hasher.digest(&known, Some(&value)) {
            h.digest("value", &value);
        }
    }
    Some(h.finish().to_hex())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use chugun_action::services::Services;
    use chugun_action::snapshot::{Fingerprint, Nanos};

    use super::state;

    /// Each change that can make another tool or SDK answer gives the answers another name.
    #[test]
    fn an_update_of_xcode_forgets_the_answers() {
        let dir = tempfile::tempdir().unwrap();
        let developer = dir.path().join("Developer");
        let sdks = developer.join("Platforms/MacOSX.platform/Developer/SDKs");
        let bin = developer.join("Toolchains/XcodeDefault.xctoolchain/usr/bin");
        for part in [&sdks, &bin] {
            fs::create_dir_all(part).unwrap();
        }
        fs::write(dir.path().join("version.plist"), "1").unwrap();
        let hasher = Services::at(dir.path().join("store")).unwrap().env_hasher;
        let later = Nanos(Nanos::now().0 + 60_000_000_000);
        let name = |variables: &[(&str, &str)]| {
            let variables = variables.iter().map(|(n, v)| (n.into(), v.into()));
            state(&developer, variables, &hasher, later).unwrap()
        };
        let first = name(&[]);
        assert_eq!(
            first,
            name(&[("CARGO_PKG_NAME", "app"), ("OUT_DIR", "/out")])
        );
        assert_ne!(first, name(&[("TOOLCHAINS", "swift")]));

        let mut seen = vec![first];
        let mut changed = |what: &str| {
            let now = name(&[]);
            assert!(!seen.contains(&now), "{what}");
            seen.push(now);
        };
        // Two changes in one tick of the file system leave the directory with the same time.
        let add = |dir: &Path, name: &str| {
            let before = Fingerprint::of(dir).unwrap();
            let mut names = (0..).map(|n| dir.join(format!("{name}{n}")));
            while Fingerprint::of(dir).unwrap() == before {
                fs::create_dir(names.next().unwrap()).unwrap();
            }
        };
        add(&sdks, "MacOSX");
        changed("another SDK");
        add(&bin, "ld");
        changed("another program");
        fs::write(dir.path().join("version.plist"), "22").unwrap();
        changed("another version");
        let young = state(&developer, std::iter::empty(), &hasher, Nanos::now());
        assert_eq!(young, None, "a directory that just changed");
    }
}
