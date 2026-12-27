pub mod allowlist;
pub mod manifest;
pub mod observe;
pub mod package;
pub mod reach;
pub mod scan;
pub mod workspace;

use std::fmt;

/// Why chugun does not accept a proc macro. The text goes to the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    why: String,
    /// Chugun lacks a fact about the macro, which a later compile can supply.
    unknown: bool,
}

impl Refused {
    /// An answer that holds for the macro for good.
    #[must_use]
    pub fn new(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            unknown: false,
        }
    }

    fn unknown(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            unknown: true,
        }
    }

    #[must_use]
    pub fn is_final(&self) -> bool {
        !self.unknown
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Refused {}
