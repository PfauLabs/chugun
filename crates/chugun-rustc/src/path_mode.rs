use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use chugun_action::worktree::target_dir;

use crate::args::{Opt, Unit, UnitKind};

pub const CWD_TOKEN: &str = "/chugun/cwd";
pub const TARGET_TOKEN: &str = "/chugun/target";

/// How the working directory reaches the outputs of one rustc call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathMode {
    /// The wrapper maps the working directory to a fixed token, so the key does not name it.
    Remapped,
    /// The working directory is a key input.
    Pinned,
}

impl PathMode {
    /// Remapping needs a relative input path: an absolute input is a key input anyway.
    /// A user `--remap-path-scope` could exempt the working directory from our prefix.
    /// The default scope is wanted: the metadata of a crate holds its source paths with the
    /// diagnostics scope applied, so a narrower scope would leave the real path in an rmeta.
    #[must_use]
    pub fn choose(opts: &[Opt], input: &Path, cwd: &Path, cargo_home: Option<&Path>) -> Self {
        let user_scope = opts.iter().any(|o| o.flag == "--remap-path-scope");
        let in_cargo_home = cargo_home.is_some_and(|c| cwd.starts_with(c));
        if input.is_relative() && !user_scope && !in_cargo_home {
            Self::Remapped
        } else {
            Self::Pinned
        }
    }

    /// Flags that go before the caller arguments, so a later user flag has precedence.
    /// The target flag comes last among ours: rustc uses the last mapping that matches, and
    /// the target directory often sits inside the working directory.
    #[must_use]
    pub fn flags(self, spellings: &[PathBuf], target: Option<&Path>) -> Vec<OsString> {
        let mut flags: Vec<OsString> = Vec::new();
        if self == Self::Remapped {
            flags.extend(spellings.iter().map(|dir| remap_flag(dir, CWD_TOKEN)));
        }
        flags.extend(target.map(|dir| remap_flag(dir, TARGET_TOKEN)));
        flags
    }

    #[must_use]
    pub fn key_marker(self) -> String {
        match self {
            Self::Remapped => format!("remap/v2 {CWD_TOKEN} {TARGET_TOKEN}"),
            Self::Pinned => format!("pinned/v2 {TARGET_TOKEN}"),
        }
    }
}

/// The remap of a unit with incremental state. `--remap-path-prefix` names the worktree, and
/// rustc drops a state that it made with another value. `-Zremap-cwd-prefix` names only the
/// token. The outputs hold the same paths wherever the target directory is.
pub struct CwdRemap {
    flags: Vec<OsString>,
    marker: String,
}

impl CwdRemap {
    /// Only for a rustc that `Toolchain::shares_incremental_state` accepts. `None` for a unit without
    /// incremental state, and when the call sets an option that the flag or
    /// the state of another worktree does not agree with: a remap of the caller, which has to
    /// win, and `-Z cache-proc-macros`, which keeps what a macro read in the other worktree.
    /// A proc macro has the same flags when it passes through, so it keeps the older remap.
    #[must_use]
    pub fn choose(
        unit: &Unit,
        (cwd, alias): (&Path, Option<&Path>),
        target: &Path,
    ) -> Option<Self> {
        unit.incremental_dir()?;
        let conflict = unit.opts.iter().any(|o| {
            o.flag == "--remap-path-prefix"
                || o.flag == "-Z" && o.value_str().starts_with("cache-proc-macros")
        });
        if conflict || unit.kind == UnitKind::ProcMacro {
            return None;
        }
        let mut flags = vec![OsString::from(format!("-Zremap-cwd-prefix={CWD_TOKEN}"))];
        flags.extend(alias.map(|dir| remap_flag(dir, CWD_TOKEN)));
        let below = |root: &Path| {
            let inside = target.strip_prefix(root).ok()?;
            let plain = inside
                .components()
                .all(|c| matches!(c, Component::Normal(_)));
            plain.then_some(inside)
        };
        // rustc joins the token and the rest of a path in the same way.
        let token_of = |path: PathBuf| path.into_os_string().into_string().ok();
        let from_cwd = below(cwd).and_then(|inside| token_of(Path::new(CWD_TOKEN).join(inside)));
        let shared = target_dir(target)
            .and_then(below)
            .and_then(|inside| token_of(Path::new(CWD_TOKEN).join("target").join(inside)));
        let token = shared.or_else(|| from_cwd.clone())?;
        if from_cwd.as_ref() != Some(&token) {
            flags.push(remap_flag(target, &token));
        }
        let marker = format!("remap-cwd/v1 {CWD_TOKEN} {token}");
        Some(Self { flags, marker })
    }

    #[must_use]
    pub fn flags(&self) -> &[OsString] {
        &self.flags
    }

    /// True when no flag names a path of this worktree.
    #[must_use]
    pub fn is_portable(&self) -> bool {
        self.flags.len() == 1
    }

    #[must_use]
    pub fn key_marker(&self) -> &str {
        &self.marker
    }
}

fn remap_flag(dir: &Path, token: &str) -> OsString {
    let mut flag = OsString::from("--remap-path-prefix=");
    flag.push(dir);
    flag.push("=");
    flag.push(token);
    flag
}
