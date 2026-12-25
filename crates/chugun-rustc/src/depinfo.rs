use std::ffi::OsString;
use std::path::{Path, PathBuf};

use chugun_action::bytes::{replace_all, split_once};
use chugun_action::roots::Roots;
use chugun_store::os;

const ENV_MARKER: &[u8] = b"\x1eENV\x1e";
const ENV_PREFIX: &[u8] = b"# env-dep:";
const CHECKSUM_PREFIX: &[u8] = b"# checksum:";

#[derive(Debug, PartialEq, Eq)]
pub enum ChecksumFault {
    Algorithm(String),
    Unreadable(PathBuf),
    Mismatch(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
struct Checksum {
    algorithm: String,
    hex: String,
    path: PathBuf,
}

#[derive(Debug)]
pub struct DepInfo {
    files: Vec<PathBuf>,
    checksums: Vec<Checksum>,
    env: Vec<(String, Option<OsString>)>,
    text: Vec<u8>,
}

impl DepInfo {
    #[must_use]
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// Compares each `# checksum:` line with a digest that the caller computes.
    ///
    /// # Errors
    /// Returns the first line whose algorithm is not sha256, whose file cannot be hashed,
    /// or whose digest differs.
    pub fn check_sha256(
        &self,
        hash_hex: impl Fn(&Path) -> Option<String>,
    ) -> Result<(), ChecksumFault> {
        for sum in &self.checksums {
            if sum.algorithm != "sha256" {
                return Err(ChecksumFault::Algorithm(sum.algorithm.clone()));
            }
            match hash_hex(&sum.path) {
                None => return Err(ChecksumFault::Unreadable(sum.path.clone())),
                Some(ours) if ours != sum.hex => {
                    return Err(ChecksumFault::Mismatch(sum.path.clone()));
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    pub fn env_names(&self) -> impl Iterator<Item = &str> {
        self.env.iter().map(|(name, _)| name.as_str())
    }

    #[must_use]
    pub fn parse(text: &[u8]) -> Option<Self> {
        let mut files = None;
        let mut checksums = Vec::new();
        let mut env = Vec::new();
        for line in text.split(|b| *b == b'\n') {
            if let Some(rest) = line.strip_prefix(ENV_PREFIX) {
                env.push(parse_env(rest)?);
            } else if let Some(rest) = line.strip_prefix(CHECKSUM_PREFIX) {
                checksums.push(parse_checksum(rest)?);
            } else if files.is_none() && !line.is_empty() && !line.starts_with(b"#") {
                files = Some(parse_rule(line)?);
            }
        }
        Some(Self {
            files: files?,
            checksums,
            env,
            text: text.to_vec(),
        })
    }

    /// Text with root paths replaced by tokens and env values removed.
    #[must_use]
    pub fn template(&self, roots: &Roots) -> Option<Vec<u8>> {
        if self.text.contains(&b'\x1e') {
            return None;
        }
        let mut out = Vec::with_capacity(self.text.len());
        for (i, line) in self.text.split(|b| *b == b'\n').enumerate() {
            if i > 0 {
                out.push(b'\n');
            }
            if let Some(rest) = line.strip_prefix(ENV_PREFIX) {
                out.extend_from_slice(ENV_PREFIX);
                if let Some((name, _)) = split_once(rest, b"=") {
                    out.extend_from_slice(name);
                    out.push(b'=');
                    out.extend_from_slice(ENV_MARKER);
                } else {
                    out.extend_from_slice(rest);
                }
            } else {
                out.extend_from_slice(&roots.tokenize_bytes(line)?);
            }
        }
        Some(out)
    }
}

/// The text that rustc writes when it does not list the files that `drop` names. A line that
/// this function cannot read stays as it is.
#[must_use]
pub fn without_files(text: &[u8], drop: impl Fn(&Path) -> bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut first = true;
    for line in text.split(|b| *b == b'\n') {
        let Some(kept) = kept_line(line, &drop) else {
            continue;
        };
        if !first {
            out.push(b'\n');
        }
        first = false;
        out.extend_from_slice(&kept);
    }
    out
}

/// The text that rustc writes when it gets the full path of the output directory. It names an
/// output at the start of a dep-info rule and in an artifact notice. A path with a character that
/// one of the two forms escapes stays as it is.
#[must_use]
pub fn with_full_out_dir(text: &[u8], dir: &Path, full: &Path) -> Vec<u8> {
    const NOTICE: &[u8] = b"{\"$message_type\":\"artifact\",\"artifact\":\"";
    let full = full.join("").into_os_string().into_encoded_bytes();
    let dir = dir.join("").into_os_string().into_encoded_bytes();
    let special: &[u8] = if cfg!(windows) { b" \"" } else { b" \\\"" };
    if full
        .iter()
        .any(|b| special.contains(b) || b.is_ascii_control())
    {
        return text.to_vec();
    }
    // JSON doubles each backslash of a path of Windows.
    let [full_text, dir_text] = [&full, &dir].map(|path| replace_all(path, b"\\", b"\\\\"));
    let lines = text.split(|b| *b == b'\n').map(|line| {
        let (before, named, dir, full) = match line.strip_prefix(NOTICE) {
            Some(named) => (NOTICE, named, &dir_text, &full_text),
            None => (&[][..], line, &dir, &full),
        };
        match named.strip_prefix(dir.as_slice()) {
            Some(rest) => [before, full, rest].concat(),
            None => line.to_vec(),
        }
    });
    lines.collect::<Vec<_>>().join(&b'\n')
}

fn kept_line(line: &[u8], drop: &impl Fn(&Path) -> bool) -> Option<Vec<u8>> {
    if let Some(rest) = line.strip_prefix(CHECKSUM_PREFIX) {
        return match parse_checksum(rest) {
            Some(sum) if drop(&sum.path) => None,
            _ => Some(line.to_vec()),
        };
    }
    if line.is_empty() || line.starts_with(b"#") {
        return Some(line.to_vec());
    }
    let Some(at) = memchr::memmem::find(line, b": ") else {
        return match line.strip_suffix(b":") {
            Some(path) if unescape_bytes(path).is_some_and(|path| drop(&path)) => None,
            _ => Some(line.to_vec()),
        };
    };
    let (target, deps) = line.split_at_checked(at + 2)?;
    let tokens = rule_tokens(deps)?;
    if !tokens.iter().any(|(_, path)| drop(path)) {
        return Some(line.to_vec());
    }
    let kept: Vec<&[u8]> = tokens
        .iter()
        .filter(|(_, path)| !drop(path))
        .map(|(raw, _)| *raw)
        .collect();
    let mut out = target.to_vec();
    out.extend_from_slice(&kept.join(&b' '));
    Some(out)
}

/// Each dependency of a rule line, as written and as a path. `None` when the line ends in a
/// lone backslash or has an empty token.
fn rule_tokens(deps: &[u8]) -> Option<Vec<(&[u8], PathBuf)>> {
    if deps.is_empty() {
        return Some(Vec::new());
    }
    if !cfg!(windows) && deps.iter().rev().take_while(|b| **b == b'\\').count() % 2 == 1 {
        return None;
    }
    let mut escaped = false;
    deps.split(|&b| {
        let separates = !escaped && b == b' ';
        // On Windows, a backslash before another one is a part of the path, see `escapes`.
        escaped = (cfg!(windows) || !escaped) && b == b'\\';
        separates
    })
    .map(token)
    .collect()
}

fn token(raw: &[u8]) -> Option<(&[u8], PathBuf)> {
    if raw.is_empty() {
        return None;
    }
    Some((raw, unescape_bytes(raw)?))
}

/// The path that rustc wrote. `None` for bytes that are no path of this system.
fn unescape_bytes(raw: &[u8]) -> Option<PathBuf> {
    let mut out = Vec::with_capacity(raw.len());
    let mut bytes = raw.iter().copied().peekable();
    while let Some(b) = bytes.next() {
        if escapes(b, bytes.peek().copied()) {
            out.extend(bytes.next());
        } else {
            out.push(b);
        }
    }
    os::bytes_to_os(out).map(|path| os::plain(path.into()))
}

/// True when `byte` only keeps `next` from its meaning. rustc writes a backslash before each space
/// and changes nothing else, so on Windows any other backslash is a part of the path.
fn escapes(byte: u8, next: Option<u8>) -> bool {
    byte == b'\\' && (!cfg!(windows) || next == Some(b' '))
}

/// Rebuilds dep-info text from a template for the current roots and environment.
#[must_use]
pub fn expand_template(
    template: &[u8],
    roots: &Roots,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(template.len());
    for (i, line) in template.split(|b| *b == b'\n').enumerate() {
        if i > 0 {
            out.push(b'\n');
        }
        let Some(rest) = line.strip_prefix(ENV_PREFIX) else {
            out.extend_from_slice(&roots.expand_bytes(line)?);
            continue;
        };
        out.extend_from_slice(ENV_PREFIX);
        match rest.strip_suffix(ENV_MARKER) {
            Some(named) => {
                let name = named.strip_suffix(b"=")?;
                out.extend_from_slice(name);
                out.push(b'=');
                let value = env(std::str::from_utf8(name).ok()?)?;
                out.extend_from_slice(&escape_env(value.as_encoded_bytes()));
            }
            None => out.extend_from_slice(rest),
        }
    }
    Some(out)
}

pub(crate) fn escape_env(value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len());
    for &b in value {
        match b {
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\\' => out.extend_from_slice(b"\\\\"),
            _ => out.push(b),
        }
    }
    out
}

pub(crate) fn unescape_env(value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len());
    let mut bytes = value.iter().copied();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        match bytes.next() {
            Some(b'n') => out.push(b'\n'),
            Some(b'r') => out.push(b'\r'),
            Some(other) => out.push(other),
            None => out.push(b'\\'),
        }
    }
    out
}

fn parse_env(rest: &[u8]) -> Option<(String, Option<OsString>)> {
    match split_once(rest, b"=") {
        Some((name, value)) => Some((
            String::from_utf8(name.to_vec()).ok()?,
            Some(os::bytes_to_os(unescape_env(value))?),
        )),
        None => Some((String::from_utf8(rest.to_vec()).ok()?, None)),
    }
}

fn parse_checksum(rest: &[u8]) -> Option<Checksum> {
    let text = std::str::from_utf8(rest).ok()?;
    let (algo_hex, tail) = text.split_once(' ')?;
    let (_len, path) = tail.split_once(' ')?;
    let (algorithm, hex) = algo_hex.split_once('=')?;
    Some(Checksum {
        algorithm: algorithm.to_owned(),
        hex: hex.to_owned(),
        path: unescape_bytes(path.as_bytes())?,
    })
}

fn parse_rule(line: &[u8]) -> Option<Vec<PathBuf>> {
    let (_, listed) = split_once(line, b": ")?;
    let tokens = rule_tokens(listed)?;
    Some(tokens.into_iter().map(|(_, path)| path).collect())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::*;
    use chugun_action::roots::RootName;

    const TEXT: &[u8] = b"/o/x.d: src/lib.rs /my\\ dir/a.rs\n\nsrc/lib.rs:\n\
        # checksum:sha256=ab file_len:3 src/lib.rs\n\
        # env-dep:SECRET=line\\none\\\\\n# env-dep:UNSET_ONE\n";

    #[test]
    fn parses_escaped_paths_and_env_values() {
        let info = DepInfo::parse(TEXT).unwrap();
        assert_eq!(
            info.files(),
            [PathBuf::from("src/lib.rs"), PathBuf::from("/my dir/a.rs")]
        );
        assert_eq!(info.checksums[0].hex, "ab");
        assert_eq!(info.env[0].1.as_deref(), Some(OsStr::new("line\none\\")));
        assert_eq!(info.env[1].1, None);
    }

    #[test]
    fn template_drops_values_and_expands_from_the_current_environment() {
        let roots_at = |cwd: &str, out: &str| {
            Roots::new(
                Path::new(cwd),
                vec![
                    (RootName::new("CWD"), PathBuf::from(cwd)),
                    (RootName::new("OUT"), PathBuf::from(out)),
                ],
            )
        };
        let template = DepInfo::parse(TEXT)
            .unwrap()
            .template(&roots_at("/w", "/o"))
            .unwrap();
        assert!(!String::from_utf8_lossy(&template).contains("line"));
        let env = |name: &str| (name == "SECRET").then(|| OsString::from("line\none\\"));
        let text = expand_template(&template, &roots_at("/w2", "/o2"), &env).unwrap();
        assert_eq!(&text[..10], b"/o2/x.d: s");
        assert!(text.ends_with(b"# env-dep:SECRET=line\\none\\\\\n# env-dep:UNSET_ONE\n"));
    }
}
