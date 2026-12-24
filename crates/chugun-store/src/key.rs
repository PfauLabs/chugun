use std::fmt;
use std::str::FromStr;

use sha2::digest::Output;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Algorithm {
    Sha256,
}

impl Algorithm {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
        }
    }
}

impl FromStr for Algorithm {
    type Err = ParseKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "sha256" => Ok(Self::Sha256),
            _ => Err(ParseKeyError::UnknownAlgorithm(s.to_owned())),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContentKey {
    algorithm: Algorithm,
    digest: [u8; 32],
}

impl ContentKey {
    pub(crate) fn from_sha256(hasher: Sha256) -> Self {
        let digest: Output<Sha256> = hasher.finalize();
        Self {
            algorithm: Algorithm::Sha256,
            digest: digest.into(),
        }
    }

    #[must_use]
    pub(crate) fn algorithm(&self) -> Algorithm {
        self.algorithm
    }

    #[must_use]
    pub fn to_hex(&self) -> String {
        hex(&self.digest)
    }

    /// The directory and the file name of the digest in a store that spreads its files over
    /// one directory per first byte. Together they are the hex text.
    #[must_use]
    pub(crate) fn shard(&self) -> (String, String) {
        shard(&self.digest)
    }
}

#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use fmt::Write;
    let text = String::with_capacity(2 * bytes.len());
    bytes.iter().fold(text, |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The hex of the first byte, and the hex of the others.
#[must_use]
pub fn shard(digest: &[u8; 32]) -> (String, String) {
    let [first, rest @ ..] = digest;
    (hex(&[*first]), hex(rest))
}

impl fmt::Display for ContentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.algorithm.name(), self.to_hex())
    }
}

impl fmt::Debug for ContentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentKey({self})")
    }
}

impl FromStr for ContentKey {
    type Err = ParseKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (name, hex) = s.split_once(':').ok_or(ParseKeyError::MissingAlgorithm)?;
        let algorithm: Algorithm = name.parse()?;
        let bytes = hex.as_bytes();
        if bytes.len() != 64 || !bytes.iter().all(u8::is_ascii_hexdigit) {
            return Err(ParseKeyError::InvalidDigest);
        }
        let (pairs, _) = bytes.as_chunks::<2>();
        let mut digest = [0; 32];
        for (out, pair) in digest.iter_mut().zip(pairs) {
            let pair = std::str::from_utf8(pair).map_err(|_| ParseKeyError::InvalidDigest)?;
            *out = u8::from_str_radix(pair, 16).map_err(|_| ParseKeyError::InvalidDigest)?;
        }
        Ok(Self { algorithm, digest })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseKeyError {
    MissingAlgorithm,
    UnknownAlgorithm(String),
    InvalidDigest,
}

impl fmt::Display for ParseKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingAlgorithm => f.write_str("content key must start with an algorithm tag"),
            Self::UnknownAlgorithm(name) => write!(f, "unknown hash algorithm `{name}`"),
            Self::InvalidDigest => f.write_str("content key digest must be 64 hex digits"),
        }
    }
}

impl std::error::Error for ParseKeyError {}
