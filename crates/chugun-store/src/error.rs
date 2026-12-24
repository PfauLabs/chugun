use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::ContentKey;

#[derive(Debug)]
pub enum StoreError {
    Io {
        op: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    NotFound(ContentKey),
    Corrupt {
        expected: ContentKey,
        actual: ContentKey,
    },
    CloneUnsupported,
}

impl StoreError {
    pub(crate) fn io(op: &'static str, path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            op,
            path: path.into(),
            source,
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { op, path, source } => write!(f, "{op} {}: {source}", path.display()),
            Self::NotFound(key) => write!(f, "object {key} is not in the store"),
            Self::Corrupt { expected, actual } => {
                write!(f, "object {expected} has content hash {actual}")
            }
            Self::CloneUnsupported => f.write_str("file cloning is supported on macOS only"),
        }
    }
}

impl Error for StoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
