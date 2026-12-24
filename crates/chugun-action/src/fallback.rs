use std::fmt;

use crate::error::Error;

/// Why the wrapper runs the plain tool. Every fallback has one reason, which the log and
/// the counters record.
#[derive(Debug)]
pub enum Fallback {
    CacheDisabled(Policy),
    Internal(Error),
}

/// A decision of policy. The build is fine, and chugun does not cache this call.
#[derive(Debug)]
pub struct Policy {
    key: String,
    message: String,
}

impl Policy {
    pub fn new(key: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            message: message.into(),
        }
    }
}

impl Fallback {
    /// Stable name for counters.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::CacheDisabled(p) => format!("policy:{}", p.key),
            Self::Internal(e) => format!("internal:{}", e.stage().name()),
        }
    }

    #[must_use]
    pub(crate) fn is_internal(&self) -> bool {
        matches!(self, Self::Internal(_))
    }
}

impl fmt::Display for Fallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CacheDisabled(p) => f.write_str(&p.message),
            Self::Internal(e) => e.fmt(f),
        }
    }
}
