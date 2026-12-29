//! Whether a unit belongs to a package that Cargo counts as a workspace member.
//!
//! Cargo wraps exactly these units with a workspace wrapper. Members are not only the entries
//! of `members`: a path dependency inside the workspace directory is a member too, unless
//! `exclude` names it. Only Cargo resolves this, so chugun asks `cargo metadata --no-deps`. Each
//! compile of a member needs the answer, so it is kept while no manifest of the workspace changes.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_action::digest::KeyHasher;
use chugun_action::files::write_atomic;
use chugun_action::snapshot::{Fingerprint, Nanos};
use chugun_store::os;
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Eq)]
pub enum Membership {
    Member,
    NotMember,
    /// Cargo could not answer. The caller must not cache.
    Unknown,
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_root: PathBuf,
}

#[derive(Deserialize)]
struct Package {
    manifest_path: PathBuf,
}

/// The manifests that Cargo read to find the members, by the paths that Cargo gives.
#[derive(Serialize, Deserialize)]
struct Workspace {
    root: PathBuf,
    members: Vec<PathBuf>,
}

impl Workspace {
    /// A name for the content of each manifest. `None` when one is gone, or was so new at `asked`
    /// that another change could leave its times as they are.
    ///
    /// A member stays a member while the name holds. Only the root and the path dependencies in
    /// the manifests of other members can end that. A new directory can only add a member.
    fn state(&self, asked: Nanos) -> Option<String> {
        let mut h = KeyHasher::new("workspace-manifests/v1");
        for manifest in [&self.root].into_iter().chain(&self.members) {
            let found = Fingerprint::of(manifest).ok()?;
            if !found.settled_before(asked) {
                return None;
            }
            h.os("manifest", manifest.as_os_str());
            h.bytes("fingerprint", &found.to_bytes());
        }
        Some(h.finish().to_hex())
    }
}

/// Packages of a registry or a git checkout are never members, and need no question to Cargo.
fn is_foreign_source(manifest_dir: &Path, cargo_home: Option<&Path>) -> bool {
    cargo_home.is_some_and(|home| {
        manifest_dir.starts_with(home.join("registry").join("src"))
            || manifest_dir.starts_with(home.join("git").join("checkouts"))
    })
}

/// Whether the package in `manifest_dir` is a member of the workspace in `cwd`. `answers` is the
/// directory for what Cargo said before.
#[must_use]
pub fn of(
    manifest_dir: &Path,
    cwd: &Path,
    cargo_home: Option<&Path>,
    answers: Option<&Path>,
) -> Membership {
    if is_foreign_source(manifest_dir, cargo_home) {
        return Membership::NotMember;
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let question = Question {
        file: answers.and_then(|dir| Some(dir.join(name(&cargo, cwd)?))),
        cargo,
        cwd,
    };
    question.ask(&manifest_dir.join("Cargo.toml"), Nanos::now())
}

/// `None` for a Cargo that is found through `PATH`, which can name another one later.
fn name(cargo: &OsString, cwd: &Path) -> Option<String> {
    let program = Fingerprint::of(Path::new(cargo)).ok()?;
    let mut h = KeyHasher::new("workspace-members/v1");
    h.os("cargo", cargo);
    h.bytes("fingerprint", &program.to_bytes());
    h.os("directory", cwd.as_os_str());
    Some(h.finish().to_hex())
}

struct Question<'a> {
    cargo: OsString,
    cwd: &'a Path,
    /// Where the answer is kept.
    file: Option<PathBuf>,
}

impl Question<'_> {
    fn ask(&self, manifest: &Path, now: Nanos) -> Membership {
        if self.was_member(manifest, now).unwrap_or(false) {
            return Membership::Member;
        }
        let Some(metadata) = self.run() else {
            return Membership::Unknown;
        };
        let Ok(wanted) = os::canonical(manifest) else {
            return Membership::Unknown;
        };
        let is_root = metadata.workspace_root == self.cwd;
        let workspace = Workspace {
            root: metadata.workspace_root.join("Cargo.toml"),
            members: metadata
                .packages
                .into_iter()
                .map(|p| p.manifest_path)
                .collect(),
        };
        if is_root {
            self.keep(&workspace, now);
        }
        let mut members = workspace.members.iter();
        if members.any(|m| os::canonical(m).is_ok_and(|m| m == wanted)) {
            Membership::Member
        } else {
            Membership::NotMember
        }
    }

    fn was_member(&self, manifest: &Path, now: Nanos) -> Option<bool> {
        let text = fs::read(self.file.as_ref()?).ok()?;
        let (state, workspace): (String, Workspace) = serde_json::from_slice(&text).ok()?;
        Some(workspace.members.iter().any(|m| m == manifest) && workspace.state(now)? == state)
    }

    fn keep(&self, workspace: &Workspace, asked: Nanos) {
        if let Some(file) = &self.file
            && let Some(state) = workspace.state(asked)
            && let Ok(text) = serde_json::to_vec(&(state, workspace))
        {
            // Best effort: without the file the next compile asks Cargo again.
            let _ = write_atomic(file, &text);
        }
    }

    fn run(&self) -> Option<Metadata> {
        let output = Command::new(&self.cargo)
            .args([
                "metadata",
                "--no-deps",
                "--offline",
                "--format-version",
                "1",
            ])
            .arg("--manifest-path")
            .arg(self.cwd.join("Cargo.toml"))
            .current_dir(self.cwd)
            .env("RUSTC_WRAPPER", "")
            .env("CARGO_BUILD_RUSTC_WRAPPER", "")
            .env_remove("RUSTC_WORKSPACE_WRAPPER")
            .env_remove("CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER")
            .output()
            .ok()?;
        serde_json::from_slice(&output.stdout).ok()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::path::Path;

    use chugun_action::snapshot::Nanos;
    use chugun_store::os;

    use super::{Membership, Question};

    /// Cargo is asked again after each change that can end the membership of a package, and a
    /// manifest that just changed keeps no answer.
    #[test]
    fn a_kept_answer_ends_with_a_change_of_a_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let root = os::canonical(dir.path()).unwrap();
        let write = |file: &str, text: &str| {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let package = |name: &str, dependencies: &str| {
            let text = format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{dependencies}"
            );
            write(&format!("{name}/Cargo.toml"), &text);
            write(&format!("{name}/src/lib.rs"), "");
        };
        let dependency = "[dependencies]\nused = { path = \"../used\" }\n";
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"user\"]\nresolver = \"3\"\n",
        );
        package("user", dependency);
        package("used", "");
        write("cargo", "#!/bin/sh\necho x >> asked\nexec cargo \"$@\"\n");
        os::allow_execute(&root.join("cargo")).unwrap();

        let question = Question {
            cargo: root.join("cargo").into(),
            cwd: &root,
            file: Some(root.join("answers/one")),
        };
        let asked = || fs::read_to_string(root.join("asked")).map_or(0, |t| t.lines().count());
        let later = || Nanos(Nanos::now().0 + 60_000_000_000);
        let ask = |now: Nanos, manifest: &Path| (question.ask(manifest, now), asked());
        let used = root.join("used/Cargo.toml");
        assert_eq!(ask(Nanos::now(), &used), (Membership::Member, 1));
        assert_eq!(ask(later(), &used), (Membership::Member, 2), "too new");
        assert_eq!(ask(later(), &used), (Membership::Member, 2));
        assert_eq!(
            ask(later(), &root.join("user/Cargo.toml")),
            (Membership::Member, 2)
        );

        package("user", "");
        assert_eq!(ask(later(), &used), (Membership::NotMember, 3));
        package("user", dependency);
        assert_eq!(ask(later(), &used), (Membership::Member, 4));
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"user\"]\nexclude = [\"used\"]\nresolver = \"3\"\n",
        );
        assert_eq!(ask(later(), &used), (Membership::NotMember, 5));
        assert_eq!(
            ask(later(), &used),
            (Membership::NotMember, 6),
            "no answer is kept"
        );
    }
}
