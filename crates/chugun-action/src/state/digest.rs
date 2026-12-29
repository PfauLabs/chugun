use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::path::Path;
use std::process;

use hmac::digest::{Key, KeyInit};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest as _, Sha256};

use chugun_store::os;

use crate::error::{Error, Result};

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest([u8; 32]);

impl Digest {
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    #[must_use]
    pub fn to_hex(self) -> String {
        chugun_store::hex(&self.0)
    }

    /// The hex of the first `N` bytes, for a name that must be short.
    #[must_use]
    pub fn short<const N: usize>(self) -> String {
        const { assert!(N <= 32, "a digest has 32 bytes") }
        chugun_store::hex(&self.0.into_iter().take(N).collect::<Vec<u8>>())
    }

    /// The directory and the name of a file that the digest names.
    #[must_use]
    pub fn shard(self) -> (String, String) {
        chugun_store::shard(&self.0)
    }

    #[must_use]
    pub fn from_hex(s: &str) -> Option<Self> {
        let digit = |b: &u8| char::from(*b).to_digit(16);
        let (pairs, []) = s.as_bytes().as_chunks::<2>() else {
            return None;
        };
        let bytes: Vec<u8> = pairs
            .iter()
            .map(|[high, low]| u8::try_from(digit(high)? * 16 + digit(low)?).ok())
            .collect::<Option<_>>()?;
        Some(Self(bytes.try_into().ok()?))
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({})", self.to_hex())
    }
}

impl Serialize for Digest {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Digest {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::from_hex(&s).ok_or_else(|| serde::de::Error::custom("bad digest"))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct K1(pub Digest);

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct K2(pub Digest);

impl fmt::Display for K1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for K2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct EnvName(pub String);

impl fmt::Display for EnvName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Tag of an action kind with its schema version, such as `rustc-compile/<producer>`.
/// Every action key starts with it, so kinds never collide.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActionKind(pub String);

/// Length-prefixed field hasher. Every field has a tag, so no two field sequences collide.
pub struct KeyHasher(Sha256);

impl KeyHasher {
    #[must_use]
    pub fn new(domain: &str) -> Self {
        let mut h = Self(Sha256::new());
        h.bytes("domain", domain.as_bytes());
        h
    }

    #[must_use]
    pub fn for_action(kind: &ActionKind) -> Self {
        Self::new(&kind.0)
    }

    pub fn bytes(&mut self, tag: &str, value: &[u8]) {
        frame(tag.as_bytes(), value, |chunk| self.0.update(chunk));
    }

    pub fn str(&mut self, tag: &str, value: &str) {
        self.bytes(tag, value.as_bytes());
    }

    pub fn os(&mut self, tag: &str, value: &OsStr) {
        self.bytes(tag, value.as_encoded_bytes());
    }

    pub fn digest(&mut self, tag: &str, value: &Digest) {
        self.bytes(tag, &value.0);
    }

    #[must_use]
    pub fn finish(self) -> Digest {
        Digest(self.0.finalize().into())
    }
}

/// Writes one field as tag length, tag, value length, value. The lengths make a sequence
/// of fields decode in one way only.
pub fn frame(tag: &[u8], value: &[u8], mut out: impl FnMut(&[u8])) {
    out(&(tag.len() as u64).to_le_bytes());
    out(tag);
    out(&(value.len() as u64).to_le_bytes());
    out(value);
}

/// How much of a file one read of [`hash_file`] takes. With the default of 8 KiB, the reads cost a
/// quarter of the hash.
const CHUNK: usize = 1 << 17;

/// # Errors
/// Returns an error when the file cannot be read.
pub fn hash_file(path: &Path) -> io::Result<Digest> {
    let mut file = BufReader::with_capacity(CHUNK, File::open(path)?);
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    Ok(Digest(hasher.finalize().into()))
}

/// Hashes a file. A Unix `ar` archive hashes with the date field of each member header set
/// to zero. On macOS, `ranlib` writes the time of the run into the date of the symbol table
/// member, so one build script gives another archive in each run. No linker and no rustc
/// reads that field. Any other file, and an archive that does not parse, hashes as its bytes.
///
/// # Errors
/// Returns an error when the file cannot be read.
pub(crate) fn hash_archive(path: &Path) -> io::Result<Digest> {
    let mut bytes = fs::read(path)?;
    if let Some(dates) = member_dates(&bytes) {
        for at in dates {
            if let Some(field) = bytes.get_mut(at..at + AR_DATE_LEN) {
                field.copy_from_slice(AR_ZERO_DATE);
            }
        }
    }
    Ok(Digest::of(&bytes))
}

const AR_MAGIC: &[u8] = b"!<arch>\n";
const AR_HEADER_LEN: usize = 60;
const AR_DATE_AT: usize = 16;
const AR_DATE_LEN: usize = 12;
const AR_ZERO_DATE: &[u8; AR_DATE_LEN] = b"0           ";
const AR_SIZE_AT: usize = 48;
const AR_SIZE_LEN: usize = 10;
const AR_END: &[u8] = b"`\n";

/// The offset of the date field of each member, or `None` when `bytes` is not a complete
/// archive.
fn member_dates(bytes: &[u8]) -> Option<Vec<usize>> {
    let mut at = AR_MAGIC.len();
    if !bytes.starts_with(AR_MAGIC) {
        return None;
    }
    let mut dates = Vec::new();
    while at < bytes.len() {
        let header = bytes.get(at..at.checked_add(AR_HEADER_LEN)?)?;
        if header.get(AR_HEADER_LEN - AR_END.len()..)? != AR_END {
            return None;
        }
        let size = header.get(AR_SIZE_AT..AR_SIZE_AT + AR_SIZE_LEN)?;
        let size: usize = std::str::from_utf8(size).ok()?.trim_end().parse().ok()?;
        dates.push(at + AR_DATE_AT);
        at = at
            .checked_add(AR_HEADER_LEN)?
            .checked_add(size)?
            .checked_add(size % 2)?;
    }
    (at <= bytes.len() + 1).then_some(dates)
}

/// Keyed digest for environment values. Records never hold the values themselves.
pub struct EnvHasher([u8; 32]);

impl EnvHasher {
    /// # Errors
    /// Returns an error when the key file cannot be read or created.
    pub(crate) fn open(path: &Path) -> Result<Self> {
        if let Ok(bytes) = fs::read(path) {
            return Self::from_bytes(&bytes);
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(io::Error::from)?;
        let tmp = path.with_extension(format!("tmp{}", process::id()));
        // Best effort: only a killed process with the same number leaves one.
        let _ = fs::remove_file(&tmp);
        let mut file = os::create_private(&tmp)?;
        file.write_all(&key)?;
        file.sync_all()?;
        let linked = fs::hard_link(&tmp, path);
        // Best effort: a leftover temp file is harmless.
        let _ = fs::remove_file(&tmp);
        match linked {
            Ok(()) => Ok(Self(key)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Self::from_bytes(&fs::read(path)?)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let key: [u8; 32] = bytes
            .try_into()
            .map_err(|_| Error::new("hmac key file has the wrong length"))?;
        Ok(Self(key))
    }

    #[must_use]
    pub fn digest(&self, name: &EnvName, value: Option<&OsStr>) -> EnvDigest {
        let Some(value) = value else {
            return EnvDigest::Unset;
        };
        // HMAC fills a short key with zeros up to one block, so this is the same key.
        let mut block = Key::<Hmac<Sha256>>::default();
        for (to, from) in block.iter_mut().zip(self.0) {
            *to = from;
        }
        let mut mac = <Hmac<Sha256> as KeyInit>::new(&block);
        mac.update(name.0.as_bytes());
        mac.update(&[0]);
        mac.update(value.as_encoded_bytes());
        EnvDigest::Set(Digest(mac.finalize().into_bytes().into()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EnvDigest {
    Unset,
    Set(Digest),
}

impl Serialize for EnvDigest {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Unset => s.serialize_str("UNSET"),
            Self::Set(d) => d.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for EnvDigest {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        if text == "UNSET" {
            return Ok(Self::Unset);
        }
        Digest::from_hex(&text)
            .map(Self::Set)
            .ok_or_else(|| serde::de::Error::custom("bad env digest"))
    }
}

impl EnvDigest {
    #[must_use]
    pub fn to_text(self) -> String {
        match self {
            Self::Unset => "UNSET".to_owned(),
            Self::Set(d) => d.to_hex(),
        }
    }
}
