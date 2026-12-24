use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::fallback::Fallback;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Hit,
    MissPublished,
    MissUnpublished,
    MissFailed,
    MissError,
    Passthrough,
    Fallback,
    AuditOk,
    AuditFailure,
    SpecRun,
    SpecSkip,
    SpecCancel,
    Collected,
    Compacted,
    Degraded,
    Seeded,
}

impl Event {
    fn name(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::MissPublished => "miss-published",
            Self::MissUnpublished => "miss-unpublished",
            Self::MissFailed => "miss-failed",
            Self::MissError => "miss-error",
            Self::Passthrough => "passthrough",
            Self::Fallback => "fallback",
            Self::AuditOk => "audit-ok",
            Self::AuditFailure => "audit-failure",
            Self::SpecRun => "spec-run",
            Self::SpecSkip => "spec-skip",
            Self::SpecCancel => "spec-cancel",
            Self::Collected => "collected",
            Self::Compacted => "compacted",
            Self::Degraded => "degraded",
            Self::Seeded => "seeded",
        }
    }
}

/// Appends one line per wrapper decision. Logging never fails the build, but an unwritable log prints a warning.
pub struct Log {
    path: Option<PathBuf>,
    store_root: Option<PathBuf>,
}

impl Log {
    #[must_use]
    pub fn new(store_root: Option<&Path>) -> Self {
        let off = std::env::var("CHUGUN_LOG").is_ok_and(|v| v == "off");
        let path = std::env::var_os("CHUGUN_LOG_FILE")
            .map(PathBuf::from)
            .or_else(|| store_root.map(|r| r.join("chugun.log")));
        Self {
            path: path.filter(|_| !off),
            store_root: store_root.map(Path::to_path_buf),
        }
    }

    /// The lines so far. Empty when nothing was logged.
    #[must_use]
    pub fn text(&self) -> String {
        let read = self.path.as_ref().and_then(|path| fs::read(path).ok());
        String::from_utf8_lossy(&read.unwrap_or_default()).into_owned()
    }

    pub fn event(&self, event: Event, label: &str, detail: &dyn fmt::Display) {
        let Some(path) = &self.path else {
            return;
        };
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let detail = detail.to_string().replace('\n', " ");
        let line = format!(
            "{ms} pid={} {} label={label} {detail}\n",
            process::id(),
            event.name()
        );
        if !append(path, &line) {
            warn_unwritable(path);
        }
    }

    /// Logs the fallback and counts its reason. The counter file has one reason per line,
    /// so concurrent processes can append without a lock.
    pub(crate) fn fallback(&self, label: &str, why: &Fallback) {
        let event = if why.is_internal() {
            Event::Fallback
        } else {
            Event::Passthrough
        };
        self.event(event, label, &format_args!("reason={} {why}", why.key()));
        self.count(&why.key());
    }

    /// Counts one reason key in the store. The key names a fallback reason.
    pub fn count(&self, key: &str) {
        if let Some(root) = &self.store_root {
            let dir = root.join("stats");
            let file = dir.join("fallbacks");
            let written = fs::create_dir_all(&dir).is_ok() && append(&file, &format!("{key}\n"));
            if !written {
                warn_unwritable(&file);
            }
        }
    }
}

fn append(path: &Path, line: &str) -> bool {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .is_ok()
}

fn warn_unwritable(path: &Path) {
    eprintln!(
        "chugun: cannot write {}; this decision is not recorded",
        path.display()
    );
}
