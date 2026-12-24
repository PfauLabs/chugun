use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use chugun_action::digest::Digest;
use ra_ap_rustc_lexer::{FrontmatterAllowed, LiteralKind, TokenKind, tokenize};

use super::Refused;
use crate::lineage::{Lineage, Sources};

/// Names that a pure macro never writes: items that a glob import of a harmless module brings
/// into scope, foreign code, and the span APIs that name a source file. A name matches as a
/// whole identifier in any place.
const DENIED: &[&str] = &[
    "stdin",
    "Stdin",
    "StdinLock",
    "SystemTime",
    "Instant",
    "UNIX_EPOCH",
    "available_parallelism",
    "absolute",
    "Backtrace",
    "asm",
    "global_asm",
    "naked_asm",
    "concat_idents",
    "include",
    "local_file",
    "source_file",
    "SourceFile",
    "tracked",
    "tracked_path",
    "tracked_env",
];

/// Modules and crates that read the world. A name reaches one only as a step of a path, in a
/// `use`, or in an `extern crate`. In another place it is a name of the macro crate itself.
const WORLD_MODULES: &[&str] = &[
    "fs",
    "env",
    "process",
    "net",
    "os",
    "arch",
    "backtrace",
    "libc",
];

/// Methods that read the file system or the terminal. A use names one after `::`, or after `.`
/// with arguments. Without them, the name after `.` is a field.
const WORLD_METHODS: &[&str] = &[
    "exists",
    "try_exists",
    "is_file",
    "is_dir",
    "is_symlink",
    "is_terminal",
    "metadata",
    "symlink_metadata",
    "canonicalize",
    "read_dir",
    "read_link",
    "file",
];

/// Macros that run when the macro crate builds. The digest of the dylib covers their result.
const BUILD_TIME: &[&str] = &["env", "option_env", "include_str", "include_bytes", "file"];

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Ident(String),
    Punct(char),
    /// The text of the literal.
    Literal(String),
}

/// The tokens of a Rust source with comments gone and every literal as one token. The lexer is the one of rustc, so no literal can hide a name from the check.
///
/// Where the edition decides how rustc reads the text, the result holds the names of every
/// reading. A raw C string is an error, because before 2021 its content can be code.
fn tokens(src: &str) -> Result<Vec<Token>, String> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(token) = tokenize(rest, FrontmatterAllowed::No).next() {
        let cut = rest.split_at_checked(token.len as usize);
        let (text, after) = cut.ok_or("a token that the lexer does not end")?;
        match token.kind {
            TokenKind::Whitespace
            | TokenKind::LineComment { .. }
            | TokenKind::BlockComment { .. } => {}
            TokenKind::Literal {
                kind: LiteralKind::RawCStr { .. },
                ..
            } => return Err("a raw C string".into()),
            TokenKind::Literal { .. } => out.push(Token::Literal(text.to_owned())),
            TokenKind::GuardedStrPrefix => {
                // One token in the 2024 edition only. Before, the string starts after the mark.
                out.push(Token::Punct('#'));
                rest = rest.strip_prefix('#').ok_or("a guarded string")?;
                continue;
            }
            _ => words(text, &mut out),
        }
        rest = after;
    }
    Ok(out)
}

/// Pushes each word of a token as an identifier and each other character as punctuation. A
/// token such as `r#name` or `'r#name` then gives the name itself.
fn words(text: &str, out: &mut Vec<Token>) {
    let mut word = String::new();
    for c in text.chars() {
        if c == '_' || c.is_alphanumeric() {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            out.push(Token::Ident(std::mem::take(&mut word)));
        }
        out.push(Token::Punct(c));
    }
    if !word.is_empty() {
        out.push(Token::Ident(word));
    }
}

/// A token with the tokens around it.
#[derive(Clone, Copy)]
struct At<'a> {
    token: &'a Token,
    /// The token before the one before.
    second: Option<&'a Token>,
    before: Option<&'a Token>,
    after: &'a [Token],
}

impl At<'_> {
    /// True after `.` or `::`. A range such as `0..n` is no path step.
    fn follows_step(&self) -> bool {
        match (self.second, self.before) {
            (second, Some(Token::Punct('.'))) => second != Some(&Token::Punct('.')),
            (Some(Token::Punct(':')), Some(Token::Punct(':'))) => true,
            _ => false,
        }
    }

    /// True for the bracket that opens an attribute.
    fn follows_attribute_mark(&self) -> bool {
        matches!(
            (self.second, self.before),
            (_, Some(Token::Punct('#'))) | (Some(Token::Punct('#')), Some(Token::Punct('!')))
        )
    }
}

fn each(tokens: &[Token]) -> impl Iterator<Item = At<'_>> {
    let mut rest = tokens;
    let (mut second, mut before) = (None, None);
    std::iter::from_fn(move || {
        let (token, after) = rest.split_first()?;
        let at = At {
            token,
            second,
            before,
            after,
        };
        rest = after;
        (second, before) = (before, Some(token));
        Some(at)
    })
}

/// What the check finds in the sources of a closure.
#[derive(Default)]
struct Findings {
    /// The first construct that a pure macro does not write.
    denied: Option<String>,
    /// A name of a world module or method in a harmless place.
    bare: Option<String>,
    /// A `macro_rules` macro takes a step of a path or a method name from its caller. It can turn
    /// a bare name into a use of it.
    path_by_variable: bool,
}

impl Findings {
    fn verdict(self) -> Option<String> {
        self.denied.or_else(|| {
            let bare = self.bare.filter(|_| self.path_by_variable)?;
            Some(format!(
                "{bare}, and a macro takes a path step from its caller"
            ))
        })
    }

    fn scan(&mut self, src: &str) {
        let toks = match tokens(src) {
            Ok(toks) => toks,
            Err(why) => {
                self.denied.get_or_insert(why);
                return;
            }
        };
        let mut place = Place::default();
        for at in each(&toks) {
            place.enter(&at);
            if let Token::Ident(word) = at.token {
                self.word(&at, word, &place);
            } else if *at.token == Token::Punct('$') {
                if at.after.first() == Some(&Token::Punct('{')) {
                    self.deny("a metavariable expression");
                }
                self.path_by_variable |= at.follows_step();
            }
        }
    }

    fn deny(&mut self, what: impl Into<String>) {
        self.denied.get_or_insert(what.into());
    }

    fn word(&mut self, at: &At<'_>, word: &str, place: &Place) {
        let invoked = matches!(
            at.after,
            [Token::Punct('!'), Token::Punct('(' | '[' | '{'), ..]
        );
        if invoked && BUILD_TIME.contains(&word) {
            return;
        }
        let quoted = || format!("`{word}`");
        if DENIED.contains(&word) {
            self.deny(quoted());
        }
        if WORLD_MODULES.contains(&word) {
            let external = matches!(at.before, Some(Token::Ident(w)) if w == "crate");
            let leads = matches!(at.after, [Token::Punct(':'), Token::Punct(':'), ..]);
            if at.follows_step() || leads || external || place.in_use {
                self.deny(quoted());
            }
            self.bare.get_or_insert_with(quoted);
        }
        if WORLD_METHODS.contains(&word) {
            let field = at.before == Some(&Token::Punct('.'))
                && !matches!(at.after, [Token::Punct('(' | ':' | '$'), ..]);
            if at.follows_step() && !field {
                self.deny(quoted());
            }
            self.bare.get_or_insert_with(quoted);
        }
        if word == "extern" && matches!(at.after, [Token::Literal(_) | Token::Punct('{'), ..]) {
            self.deny("a foreign interface");
        }
        if place.in_attribute() && matches!(word, "path" | "link") {
            let names_module = word == "path"
                && matches!(
                    at.after,
                    [Token::Punct('='), Token::Literal(l), ..] if l.ends_with(".rs\"")
                );
            if !names_module {
                self.deny(format!("the attribute `{word}`"));
            }
        }
    }
}

/// Where a token sits: inside an attribute, or inside a `use` declaration.
#[derive(Default)]
struct Place {
    brackets: usize,
    attribute: Option<usize>,
    in_use: bool,
}

impl Place {
    fn in_attribute(&self) -> bool {
        self.attribute.is_some()
    }

    fn enter(&mut self, at: &At<'_>) {
        match at.token {
            Token::Punct('[') => {
                self.brackets += 1;
                if at.follows_attribute_mark() {
                    self.attribute.get_or_insert(self.brackets);
                }
            }
            Token::Punct(']') => {
                if self.attribute == Some(self.brackets) {
                    self.attribute = None;
                }
                self.brackets = self.brackets.saturating_sub(1);
            }
            Token::Punct(';') => self.in_use = false,
            Token::Ident(word) if word == "use" => self.in_use = true,
            _ => {}
        }
    }
}

/// A registry package, by the name of its source directory.
#[must_use]
pub fn registry_package(root: &Path, cargo_home: Option<&Path>) -> Option<String> {
    let base = cargo_home?.join("registry").join("src");
    let mut parts = root.strip_prefix(base).ok()?.components();
    parts.next()?;
    Some(parts.next()?.as_os_str().to_str()?.to_owned())
}

pub struct Inputs<'a> {
    pub lineage: &'a Lineage,
    pub cargo_home: Option<&'a Path>,
    /// Reviewed library versions that the check skips, as `name-version`.
    pub base: &'a BTreeSet<String>,
}

/// Names of the facts about a file beyond its content, its kind and its size.
const DETAILS: &[&str] = &[
    "accessed",
    "atime",
    "atime_nsec",
    "created",
    "ctime",
    "ctime_nsec",
    "mode",
    "modified",
    "mtime",
    "mtime_nsec",
    "permissions",
    "readonly",
];

/// True unless the sources of the closure of `dylib` name no detail of a file.
#[must_use]
pub fn reads_details(dylib: &Digest, lineage: &Lineage) -> bool {
    let Some(crates) = closure(dylib, lineage) else {
        return true;
    };
    crates
        .iter()
        .flat_map(|sources| &sources.0)
        .any(|(path, digest)| {
            let rust = path.extension().is_some_and(|e| e == "rs");
            rust && fs::read(path)
                .ok()
                .filter(|bytes| Digest::of(bytes) == *digest)
                .and_then(|bytes| tokens(&String::from_utf8_lossy(&bytes)).ok())
                .is_none_or(|toks| {
                    each(&toks).any(|at| {
                        matches!(at.token, Token::Ident(word) if DETAILS.contains(&word.as_str()))
                            && at.follows_step()
                    })
                })
        })
}

/// The registry packages that `dylib` links, as `name-version`.
#[must_use]
pub fn packages(
    dylib: &Digest,
    lineage: &Lineage,
    cargo_home: Option<&Path>,
) -> Option<BTreeSet<String>> {
    let crates = closure(dylib, lineage)?;
    let roots = crates.iter().filter_map(|sources| sources.root());
    Some(
        roots
            .filter_map(|r| registry_package(r, cargo_home))
            .collect(),
    )
}

/// The sources of each crate that `dylib` links. `None` when chugun did not see each compile.
fn closure(dylib: &Digest, lineage: &Lineage) -> Option<Vec<Sources>> {
    let mut pending = vec![*dylib];
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    while let Some(library) = pending.pop() {
        if seen.insert(library) {
            found.push(lineage.sources(&library)?);
            let dependencies = lineage.dependencies(&library)?;
            pending.extend(
                dependencies
                    .iter()
                    .filter(|d| !d.is_macro())
                    .map(|d| d.digest),
            );
        }
    }
    Some(found)
}

/// Accepts a proc macro when no crate that its dylib links, except the reviewed base
/// libraries, names a construct that reads the world. The lineage names these crates and the
/// files that rustc read for each one, with their digests. The check reads the same bytes.
///
/// # Errors
/// Returns the reason when the macro is not accepted.
pub fn pure(dylib: &Digest, inputs: &Inputs<'_>) -> Result<(), Refused> {
    let mut findings = Findings::default();
    let mut pending = vec![(*dylib, "the macro".to_owned())];
    let mut seen = BTreeSet::new();
    while let Some((library, name)) = pending.pop() {
        if !seen.insert(library) {
            continue;
        }
        let unknown = || Refused::unknown(format!("chugun did not see the compile of {name}"));
        let sources = inputs.lineage.sources(&library).ok_or_else(unknown)?;
        let root = sources.root().ok_or_else(unknown)?;
        let package = registry_package(root, inputs.cargo_home);
        if package.is_none_or(|p| !inputs.base.contains(&p)) {
            check_sources(&sources, &name, &mut findings)?;
        }
        for dependency in inputs.lineage.dependencies(&library).ok_or_else(unknown)? {
            if dependency.is_macro() {
                return Err(Refused::new(format!(
                    "{} is a second proc macro in the closure",
                    dependency.file
                )));
            }
            pending.push((dependency.digest, dependency.file));
        }
    }
    findings.verdict().map_or(Ok(()), |found| {
        Err(Refused::new(format!("its closure names {found}")))
    })
}

/// Checks each Rust file that rustc read for a crate. A file that `include_str!` or
/// `include_bytes!` names holds no code. `include!` and a module path outside `.rs` files are
/// refused, so no other file can.
fn check_sources(sources: &Sources, name: &str, findings: &mut Findings) -> Result<(), Refused> {
    for (path, digest) in &sources.0 {
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let bytes = fs::read(path)
            .map_err(|e| Refused::unknown(format!("read {}: {e}", path.display())))?;
        if Digest::of(&bytes) != *digest {
            return Err(Refused::unknown(format!(
                "{} changed after the compile of {name}",
                path.display()
            )));
        }
        findings.scan(&String::from_utf8_lossy(&bytes));
        if let Some(found) = &findings.denied {
            return Err(Refused::new(format!("{} names {found}", path.display())));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Findings;

    fn first_denied(src: &str) -> Option<String> {
        let mut findings = Findings::default();
        findings.scan(src);
        findings.verdict()
    }

    #[test]
    fn the_check_finds_each_way_to_reach_the_world() {
        let denied = [
            ("use std::fs;", "`fs`"),
            ("use std::fs as storage;", "`fs`"),
            ("use std::*; fn f() { fs::read(\"x\"); }", "`fs`"),
            ("fn f() { std::env::var(\"X\"); }", "`env`"),
            ("fn f() { r#env::var(\"X\"); }", "`env`"),
            ("fn f() -> bool { p.exists() }", "`exists`"),
            ("fn f() { SystemTime::now(); }", "`SystemTime`"),
            ("fn f() { std::path::absolute(\"x\"); }", "`absolute`"),
            (
                "fn f() { std::io::stdout().is_terminal(); }",
                "`is_terminal`",
            ),
            ("extern \"C\" { fn getenv(); }", "a foreign interface"),
            ("extern { fn getenv(); }", "a foreign interface"),
            ("#[path = \"x.txt\"] mod m;", "the attribute `path`"),
            ("#[path = $p] mod m;", "the attribute `path`"),
            (
                "#[cfg_attr(unix, path = \"x.inc\")] mod m;",
                "the attribute `path`",
            ),
            ("include!(\"gen.rs\");", "`include`"),
            (
                "macro_rules! m { ($a:ident) => { ${concat($a, s)} } }",
                "a metavariable expression",
            ),
            ("fn f(s: Span) { s.file(); }", "`file`"),
            ("use std::{io, env as e};", "`env`"),
            ("extern crate libc as c;", "`libc`"),
            ("fn f(p: &Path) { Path::metadata(p); }", "`metadata`"),
            ("fn f(p: &Path) { q.map(Path::exists) }", "`exists`"),
            ("macro_rules! m { ($a:tt) => { p.exists $a } }", "`exists`"),
            ("fn f(s: Span) { s.local_file(); }", "`local_file`"),
        ];
        for (src, want) in denied {
            assert_eq!(first_denied(src).as_deref(), Some(want), "{src}");
        }
        let allowed = [
            "#[path = \"x.rs\"] mod m;",
            "#[cfg_attr(unix, path = \"x.rs\")] mod m;",
            "#![doc = include_str!(\"../README.md\")]",
            "const V: &str = env!(\"CARGO_PKG_VERSION\");",
            "extern crate proc_macro;",
            "let FatPtr { metadata, .. } = p; let env = 1; f(env, 0..file);",
            "fn f(s: S) -> u8 { s.metadata + s.file }",
            "mod env; fn process(os: u8) -> u8 { os }",
            "// std::fs::read\nfn f() {}",
            "/* std::env /* nested */ */ fn f() {}",
            "const S: &str = \"std::fs::read\";",
            "const S: &str = r#\"std::fs \"quoted\" \"#;",
            "fn f<'a>(x: &'a str) -> char { 'f' }",
            "fn f() { let path = 1; let file = 2; }",
            "#[derive(Debug)] struct S { path: u8 }",
        ];
        for src in allowed {
            assert_eq!(first_denied(src), None, "{src}");
        }
    }

    #[test]
    fn a_macro_that_builds_a_path_from_its_arguments_makes_a_bare_name_count() {
        let maker = "macro_rules! m { ($p:ident, $m:ident) => { $p.$m() } }";
        let maker_of_paths = "macro_rules! m { ($m:ident) => { std::$m::var(\"X\") } }";
        assert_eq!(first_denied(maker), None);
        for (maker, call) in [(maker, "m!(p, exists)"), (maker_of_paths, "m!(env)")] {
            let mut findings = Findings::default();
            findings.scan(call);
            findings.scan(maker);
            assert!(findings.verdict().is_some(), "{maker} {call}");
        }
    }

    #[test]
    fn no_literal_hides_code() {
        for src in [
            r#"match c { '\''|'"' => { std::fs::read("x"); } _ => {} }"#,
            r#"match c { b'\''|b'"' => { std::fs::read("x"); } _ => {} }"#,
            r#"f('\\', '"', std::fs::read("x"))"#,
            r#"m!("a"r#"b"); std::fs::read("x");"#,
            r#"m!('a'r#"b"); std::fs::read("x");"#,
            r#"m!('r#"b"); std::fs::read("x");"#,
            r##"m!(#"b"#); std::fs::read("x");"##,
            r"m!('r#fs::read);",
            "/* /* */ \" */ std::fs::read(1);",
        ] {
            assert_eq!(first_denied(src).as_deref(), Some("`fs`"), "{src}");
        }
        let by_edition = r##"m!(cr#"a"fs"#);"##;
        assert_eq!(first_denied(by_edition).as_deref(), Some("a raw C string"));
    }
}
