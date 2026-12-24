use std::ffi::OsString;

/// What a pre-run builds. Each kind is the Cargo command that the agent is likely to run next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Clippy,
    TestBuild,
}

impl Kind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Clippy => "clippy",
            Self::TestBuild => "test-build",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "clippy" => Some(Self::Clippy),
            "test-build" => Some(Self::TestBuild),
            _ => None,
        }
    }

    /// The kinds that follow a finished command, in the order that they run.
    #[must_use]
    pub fn after(command: &str) -> Vec<Self> {
        match command {
            "check" => vec![Self::Clippy, Self::TestBuild],
            "clippy" => vec![Self::TestBuild],
            _ => Vec::new(),
        }
    }
}

/// Flags that a pre-run must not inherit. Each one either moves output, writes sources or
/// the lock file, or is set by the pre-run itself.
const DROPPED_WITH_VALUE: &[&str] = &[
    "--message-format",
    "--target-dir",
    "--jobs",
    "-j",
    "--color",
    "--config",
    "--artifact-dir",
    "--out-dir",
];
const DROPPED: &[&str] = &[
    "--fix",
    "--locked",
    "--frozen",
    "--offline",
    "--allow-dirty",
    "--allow-staged",
    "--allow-no-vcs",
    "--broken-code",
    "--timings",
    "--future-incompat-report",
];

/// The Cargo arguments of a pre-run. The pre-run never writes `Cargo.lock`, never goes to the
/// network and never holds the package cache lock while it waits for a download. It also uses
/// at most two jobs.
#[must_use]
pub fn cargo_args(kind: Kind, user: &[OsString]) -> Vec<OsString> {
    let mut out: Vec<OsString> = match kind {
        Kind::Clippy => vec!["clippy".into()],
        Kind::TestBuild => vec!["test".into(), "--no-run".into()],
    };
    out.extend(["--locked", "--offline", "-j", "2"].map(OsString::from));
    let mut after_separator = false;
    let mut skip_value = false;
    for arg in user {
        let text = arg.to_string_lossy();
        if skip_value {
            skip_value = false;
            continue;
        }
        if after_separator {
            if kind == Kind::Clippy {
                out.push(arg.clone());
            }
            continue;
        }
        if text == "--" {
            after_separator = true;
            if kind == Kind::Clippy {
                out.push(arg.clone());
            }
            continue;
        }
        let name = text.split('=').next().unwrap_or("");
        if DROPPED.contains(&name) || is_short_jobs(&text) {
            continue;
        }
        if DROPPED_WITH_VALUE.contains(&name) {
            skip_value = !text.contains('=');
            continue;
        }
        out.push(arg.clone());
    }
    out
}

fn is_short_jobs(text: &str) -> bool {
    text.strip_prefix("-j")
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}
