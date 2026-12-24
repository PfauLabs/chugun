use std::fmt;
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Setup,
    Key,
    Lookup,
    Deliver,
    Publish,
}

impl Stage {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Key => "key",
            Self::Lookup => "lookup",
            Self::Deliver => "deliver",
            Self::Publish => "publish",
        }
    }
}

#[derive(Debug)]
pub struct Error {
    stage: Stage,
    message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            stage: Stage::Setup,
            message: message.into(),
        }
    }

    #[must_use]
    pub(crate) fn stage(&self) -> Stage {
        self.stage
    }

    #[must_use]
    pub fn at(mut self, stage: Stage) -> Self {
        self.stage = stage;
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.stage.name(), self.message)
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::new(format!("io: {e}"))
    }
}

impl From<chugun_store::StoreError> for Error {
    fn from(e: chugun_store::StoreError) -> Self {
        Self::new(format!("store: {e}"))
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::new(format!("json: {e}"))
    }
}

pub trait Context<T> {
    /// # Errors
    /// Returns the original error prefixed with `what`.
    fn context(self, what: impl fmt::Display) -> Result<T>;
}

impl<T, E: fmt::Display> Context<T> for std::result::Result<T, E> {
    fn context(self, what: impl fmt::Display) -> Result<T> {
        self.map_err(|e| Error::new(format!("{what}: {e}")))
    }
}

pub trait AtStage<T> {
    /// # Errors
    /// Returns the original error, tagged with `stage`.
    fn at(self, stage: Stage) -> Result<T>;
}

impl<T> AtStage<T> for Result<T> {
    fn at(self, stage: Stage) -> Result<T> {
        self.map_err(|e| e.at(stage))
    }
}
