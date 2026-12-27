use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use chugun_action::digest::Digest;
use ra_ap_rustc_lexer::{FrontmatterAllowed, LiteralKind, TokenKind, tokenize};

use super::Refused;
use super::package::Package;
use crate::lineage::{Lineage, Sources};

/// Names that a pure macro never writes: items that a glob import of a harmless module brings
/// into scope, foreign code, and the APIs that name an input to rustc. A name matches as a whole
/// identifier in any place.
const DENIED: &[&str] = &[
    "stdin",
    "Stdin",
    "StdinLock",
    "SystemTime",
    "Instant",
    "UNIX_EPOCH",
    "available_parallelism",
    "absolute",
    "asm",
    "global_asm",
    "naked_asm",
    "concat_idents",
    "include",
    "tracked",
    "tracked_path",
    "tracked_env",
];

/// Modules, crates and a type that read the world. A name reaches one only as a step of a path, in a
/// `use`, or in an `extern crate`. In another place, such as after `.` or before `(`, it is a name
/// of the macro crate itself.
const WORLD_MODULES: &[&str] = &[
    "fs",
    "env",
    "process",
    "net",
    "os",
    "arch",
    "backtrace",
    "Backtrace",
    "libc",
];

/// Methods that read the file system or the terminal, or name a source file. A use names one after
/// `::`, or after `.` with arguments. Without them, the name after `.` is a field, and a name with
/// `::` on both sides is a module.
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
    "local_file",
    "source_file",
];

/// Macros of `quote` and `syn` that hold code for the unit that calls the proc macro. The proc macro
/// does not run this code. In `quote_spanned!`, an expression for the span comes before `=>`.
const TEMPLATES: &[&str] = &["quote", "quote_spanned", "parse_quote"];

/// Macros that run when the macro crate builds. The digest of the dylib covers their result.
const BUILD_TIME: &[&str] = &["env", "option_env", "include_str", "include_bytes", "file"];

/// Expressions of one package that a review covers, in each version of it. Any other use of a name
/// that reads the world is new and refuses the macro.
#[derive(Default)]
pub struct Known {
    uses: Vec<Vec<Token>>,
    /// The variables that these expressions read.
    env: Vec<String>,
}

impl Known {
    /// # Errors
    /// Returns the reason when a text is no Rust.
    pub fn new(uses: &[String], env: Vec<String>) -> Result<Self, Refused> {
        let uses = uses
            .iter()
            .map(|text| tokens(text))
            .collect::<Result<_, _>>()
            .map_err(Refused::new)?;
        Ok(Self { uses, env })
    }

    /// The reviewed expression that starts here and ends where an expression can end.
    fn at(&self, before: Option<&Token>, rest: &[Token]) -> Option<&[Token]> {
        let starts =
            before.is_none_or(|t| matches!(t, Token::Punct('{' | '}' | ']' | ';' | ',' | '>')));
        self.uses.iter().map(Vec::as_slice).find(|known| {
            let after = rest.strip_prefix(*known).map(<[Token]>::first);
            starts
                && matches!(
                    after,
                    Some(None | Some(Token::Punct('{' | '}' | ';' | ',')))
                )
        })
    }
}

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
    /// The token before `second`.
    third: Option<&'a Token>,
    after: &'a [Token],
    /// The token and all after it.
    rest: &'a [Token],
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

    /// True after `::`.
    fn follows_path_step(&self) -> bool {
        self.before == Some(&Token::Punct(':')) && self.follows_step()
    }

    /// True before `::`.
    fn leads_path(&self) -> bool {
        matches!(self.after, [Token::Punct(':'), Token::Punct(':'), ..])
    }

    /// False when the variable after this `$` names a field or a macro.
    fn can_name_a_use(&self) -> bool {
        let field = self.before == Some(&Token::Punct('.'))
            && !matches!(self.after, [_, Token::Punct('(' | ':' | '$'), ..]);
        let of_macro = matches!(self.after, [Token::Ident(_), Token::Punct('!'), ..]);
        let named = matches!(self.after, [Token::Ident(_), ..]);
        !(named && (field || of_macro))
    }

    /// The name of the macro whose arguments this delimiter opens.
    fn invokes(&self) -> Option<&str> {
        match (self.second, self.before) {
            (Some(Token::Ident(_)), Some(Token::Punct('!')))
                if self.third == Some(&Token::Punct('$')) =>
            {
                Some(ANY)
            }
            (Some(Token::Ident(name)), Some(Token::Punct('!'))) => Some(name),
            _ => None,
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
    let (mut third, mut second, mut before) = (None, None, None);
    std::iter::from_fn(move || {
        let (token, after) = rest.split_first()?;
        let at = At {
            token,
            second,
            before,
            third,
            after,
            rest,
        };
        rest = after;
        (third, second, before) = (second, before, Some(token));
        Some(at)
    })
}

/// The `macro_rules` macros of a closure and the names that they get. A macro can turn a harmless
/// name into a use of a world API, when it gets the name from its caller and builds a path with it.
#[derive(Default)]
struct Macros {
    /// Takes a step of a path or a method name from its caller.
    steps: BTreeSet<String>,
    /// Takes the start of a path from its caller.
    starts: BTreeSet<String>,
    /// The macros that a macro calls, and the first name of one that a `use` gives another name.
    calls: BTreeSet<(String, String)>,
    /// A macro and a name of a world module or method in its arguments.
    names: BTreeSet<(String, String)>,
    /// A source imports `std::env`, so the bare name reaches the module.
    imports_env: bool,
}

/// Stands for a macro whose name comes from a variable.
const ANY: &str = "$";

impl Macros {
    fn verdict(&self) -> Option<String> {
        let gets = |name: &str, macros| {
            let mut calls = self.names.iter().filter(|(_, n)| n == name);
            calls.any(|(called, _)| self.reaches(called, macros))
        };
        let step = self
            .names
            .iter()
            .find(|(m, _)| self.reaches(m, &self.steps));
        if let Some((_, name)) = step {
            return Some(format!(
                "`{name}`, and a macro takes a path step from its caller"
            ));
        }
        (self.imports_env && gets("env", &self.starts))
            .then(|| "`env`, and a macro takes the start of a path from its caller".to_owned())
    }

    /// True when a name in the arguments of `called` can come to one of `macros`.
    fn reaches(&self, called: &str, macros: &BTreeSet<String>) -> bool {
        let mut pending = vec![called];
        let mut seen = BTreeSet::new();
        while let Some(name) = pending.pop() {
            // The macro gives its arguments back as tokens. The check reads them where they stand.
            if TEMPLATES.contains(&name) {
                continue;
            }
            if macros.contains(name) || name == ANY && !macros.is_empty() {
                return true;
            }
            if seen.insert(name) {
                let inner = self.calls.iter().filter(|(outer, _)| outer == name);
                pending.extend(inner.map(|(_, inner)| inner.as_str()));
            }
        }
        false
    }
}

/// What the check finds in the sources of a closure.
#[derive(Default)]
struct Findings {
    /// The first construct that a pure macro does not write.
    denied: Option<String>,
    /// The variables that the sources read by a literal name.
    env: BTreeSet<String>,
    macros: Macros,
    /// True for a macro whose expansion is code of the closure. Its templates then count too.
    emits: bool,
}

impl Findings {
    fn verdict(self) -> Result<BTreeSet<String>, String> {
        match self.denied.or_else(|| self.macros.verdict()) {
            Some(found) => Err(found),
            None => Ok(self.env),
        }
    }

    fn scan(&mut self, src: &str, known: Option<&Known>) {
        let toks = match tokens(src) {
            Ok(toks) => toks,
            Err(why) => {
                self.denied.get_or_insert(why);
                return;
            }
        };
        let mut place = Place::default();
        let mut reviewed = 0;
        for at in each(&toks) {
            place.enter(&at);
            self.macros.calls.extend(place.edges(&at));
            if place.in_template() && !self.emits {
                continue;
            }
            if reviewed > 0 {
                reviewed -= 1;
                continue;
            }
            if let Some(known) = known
                && let Some(expression) = known.at(at.before, at.rest)
            {
                self.env.extend(known.env.iter().cloned());
                reviewed = expression.len().saturating_sub(1);
                continue;
            }
            match at.token {
                Token::Ident(word) => self.word(&at, word, &place),
                Token::Punct('$') => self.variable(&at, &place),
                Token::Punct('*') if place.globs_std(&at) => self.deny("a glob import of `std`"),
                // The caller of `$(...)*::name` gives the start of the path.
                Token::Punct('*' | '+' | '?') if at.leads_path() => {
                    self.macros.starts.extend(place.defined());
                }
                _ => {}
            }
        }
    }

    fn variable(&mut self, at: &At<'_>, place: &Place) {
        if at.after.first() == Some(&Token::Punct('{')) {
            self.deny("a metavariable expression");
        }
        if at.follows_step() && at.can_name_a_use() {
            self.macros.steps.extend(place.defined());
        }
        let starts = matches!(
            at.after,
            [Token::Ident(name), Token::Punct(':'), Token::Punct(':'), ..] if name != "crate"
        );
        if starts {
            self.macros.starts.extend(place.defined());
        }
    }

    /// Notes a name that a macro gets.
    fn pass(&mut self, name: &str, place: &Place) {
        let called = place.open.iter().filter_map(|o| o.called.clone());
        self.macros
            .names
            .extend(called.map(|called| (called, name.to_owned())));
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
        // The check knows a glob import of `core` too.
        let renamed = matches!(at.after, [Token::Ident(w), Token::Ident(name), ..] if w == "as" && name != "core");
        if word == "std" && renamed {
            self.deny("another name for `std`");
        }
        if word == "macro" && matches!(at.after, [Token::Ident(_), Token::Punct('(' | '{'), ..]) {
            self.deny("a macro of the second kind");
        }
        if word == "env" && self.is_known_env(at, place) {
            self.pass(word, place);
            return;
        }
        if WORLD_MODULES.contains(&word) {
            let external = matches!(at.before, Some(Token::Ident(w)) if w == "crate");
            let leads = at.leads_path();
            let ends_path = at.follows_path_step() && at.after.first() != Some(&Token::Punct('('));
            if ends_path || leads || external || place.in_use {
                self.deny(quoted());
            }
            self.pass(word, place);
        }
        if WORLD_METHODS.contains(&word) {
            let field = at.before == Some(&Token::Punct('.'))
                && !matches!(at.after, [Token::Punct('(' | ':' | '$'), ..]);
            let module = at.follows_path_step()
                && at.leads_path()
                && !matches!(at.after, [_, _, Token::Punct('<'), ..]);
            if at.follows_step() && !field && !module {
                self.deny(quoted());
            }
            self.pass(word, place);
        }
        if word == "macro_rules"
            && matches!(at.after, [_, Token::Ident(w), ..] if TEMPLATES.contains(&w.as_str()))
        {
            self.deny("its own macro for templates");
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

    /// True for `use std::env` without another name, and for `env::var("NAME")`, whose answer the
    /// record can hold.
    fn is_known_env(&mut self, at: &At<'_>, place: &Place) -> bool {
        if place.in_use {
            let of_std = if at.follows_path_step() {
                place.last == "std"
            } else {
                place.first == "std"
            };
            let ends = matches!(at.after, [Token::Punct(',' | '}' | ';'), ..]);
            self.macros.imports_env |= of_std && ends;
            return of_std && ends;
        }
        let [
            Token::Punct(':'),
            Token::Punct(':'),
            Token::Ident(call),
            Token::Punct('('),
            Token::Literal(name),
            Token::Punct(')'),
            ..,
        ] = at.after
        else {
            return false;
        };
        let name = name.strip_prefix('"').and_then(|n| n.strip_suffix('"'));
        let name = name.filter(|n| n.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric()));
        let reads = matches!(call.as_str(), "var" | "var_os");
        self.env.extend(name.filter(|_| reads).map(str::to_owned));
        reads && name.is_some()
    }
}

/// An open delimiter.
#[derive(Default)]
struct Open {
    inside: Inside,
    /// The macro whose arguments it holds.
    called: Option<String>,
    /// The `macro_rules` macro whose body it holds.
    defined: Option<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Inside {
    #[default]
    Code,
    /// The part of a template before `=>`.
    Span,
    Template,
}

/// Where a token sits: inside an attribute, or inside a `use` declaration.
#[derive(Default)]
struct Place {
    brackets: usize,
    attribute: Option<usize>,
    in_use: bool,
    /// What each open delimiter holds.
    open: Vec<Open>,
    /// The next delimiter opens the body of a `macro_rules` macro.
    defines: bool,
    /// The first name of the `use` declaration, and the last one before this token.
    first: String,
    last: String,
    pending: String,
}

impl Place {
    fn in_template(&self) -> bool {
        self.open
            .last()
            .is_some_and(|o| o.inside == Inside::Template)
    }

    /// The macros whose body holds the token.
    fn defined(&self) -> impl Iterator<Item = String> {
        let names: Vec<_> = self.open.iter().filter_map(|o| o.defined.clone()).collect();
        names.into_iter()
    }

    /// The calls that start at this delimiter, or the other name that a `use` gives.
    fn edges(&self, at: &At<'_>) -> Vec<(String, String)> {
        if let (true, Token::Ident(name), Some(Token::Ident(word)), Some(Token::Ident(of))) =
            (self.in_use, at.token, at.before, at.second)
            && word == "as"
        {
            return vec![(name.clone(), of.clone())];
        }
        let opens = matches!(at.token, Token::Punct('(' | '[' | '{'));
        let called = self
            .open
            .last()
            .filter(|_| opens)
            .and_then(|o| o.called.as_ref());
        let outer = || self.open.iter().filter_map(|o| o.defined.clone());
        called.map_or_else(Vec::new, |inner| {
            outer().map(|o| (o, inner.clone())).collect()
        })
    }

    fn nest(&mut self, at: &At<'_>) {
        match at.token {
            Token::Punct('(' | '[' | '{') => {
                let outer = self.open.last().map_or(Inside::Code, |o| o.inside);
                let called = at.invokes();
                let is_body = std::mem::take(&mut self.defines);
                let defined = match at.before {
                    Some(Token::Ident(name)) if is_body => Some(name.clone()),
                    _ => None,
                };
                let inside = match called {
                    _ if outer == Inside::Template => outer,
                    Some(name) if !TEMPLATES.contains(&name) => Inside::Code,
                    Some(name) if name.ends_with("_spanned") => Inside::Span,
                    Some(_) => Inside::Template,
                    None => Inside::Code,
                };
                self.open.push(Open {
                    inside,
                    called: called.map(str::to_owned),
                    defined,
                });
            }
            Token::Punct(')' | ']' | '}') => {
                self.open.pop();
            }
            Token::Punct('>') if at.before == Some(&Token::Punct('=')) => {
                if let Some(open) = self.open.last_mut()
                    && open.inside == Inside::Span
                {
                    open.inside = Inside::Template;
                }
            }
            Token::Ident(word) if word == "macro_rules" => self.defines = true,
            _ => {}
        }
    }

    /// True for the star of `use std::*` and of `use std::{io, *}`.
    fn globs_std(&self, star: &At<'_>) -> bool {
        let names_std = if star.follows_path_step() {
            &self.last
        } else {
            &self.first
        };
        self.in_use && matches!(names_std.as_str(), "std" | "core")
    }

    fn in_attribute(&self) -> bool {
        self.attribute.is_some()
    }

    fn enter(&mut self, at: &At<'_>) {
        self.nest(at);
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
            Token::Ident(word) if word == "use" => {
                self.in_use = true;
                self.first.clear();
                self.pending.clear();
            }
            Token::Ident(word) if self.in_use => {
                self.last = std::mem::replace(&mut self.pending, word.clone());
                if self.first.is_empty() {
                    self.first.clone_from(word);
                }
                return;
            }
            _ => {}
        }
        if self.in_use {
            self.last.clone_from(&self.pending);
        }
    }
}

pub struct Inputs<'a> {
    pub lineage: &'a Lineage,
    pub cargo_home: Option<&'a Path>,
    /// Reviewed expressions, by the name of the package.
    pub known: &'a BTreeMap<String, Known>,
    /// Packages of macros that build no name of their expansion from parts.
    pub emitters: &'a BTreeSet<String>,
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

/// Names that can lead to the list of all variables on Unix.
const VARIABLES: &[&str] = &[
    "vars",
    "vars_os",
    "environ",
    "__environ",
    "_environ",
    "asm",
    "global_asm",
    "naked_asm",
    "include",
];

/// True unless the sources of the closure of `dylib` name no detail of a file.
#[must_use]
pub fn reads_details(dylib: &Digest, lineage: &Lineage) -> bool {
    closure(dylib, lineage).is_none_or(|linked| {
        linked.any(|at| {
            matches!(at.token, Token::Ident(word) if DETAILS.contains(&word.as_str()))
                && at.follows_step()
        })
    })
}

/// True unless the sources of the closure of `dylib` name nothing that gives all variables. The
/// standard library passes the list to a program that it starts, which is another call.
#[must_use]
pub fn lists_variables(dylib: &Digest, lineage: &Lineage) -> bool {
    closure(dylib, lineage).is_none_or(|linked| linked.has_macros || linked.any(names_variables))
}

fn names_variables(at: &At<'_>) -> bool {
    match at.token {
        Token::Ident(word) if word == "extern" => {
            matches!(at.after, [Token::Literal(_) | Token::Punct('{'), ..])
        }
        Token::Ident(word) => VARIABLES.contains(&word.as_str()),
        _ => false,
    }
}

/// The registry packages that `dylib` links, as `name-version`.
#[must_use]
pub fn packages(
    dylib: &Digest,
    lineage: &Lineage,
    cargo_home: Option<&Path>,
) -> Option<BTreeSet<String>> {
    let linked = closure(dylib, lineage)?;
    let roots = linked.crates.iter().filter_map(|sources| sources.root());
    Some(
        roots
            .filter_map(|r| Package::of_root(r, cargo_home))
            .map(|p| p.id())
            .collect(),
    )
}

/// What a dylib links.
struct Closure {
    crates: Vec<Sources>,
    /// The expansion of another macro is code of one of the crates.
    has_macros: bool,
}

impl Closure {
    /// True when a token of a source passes, or when a source is not the one that rustc read.
    fn any(&self, passes: impl Fn(&At<'_>) -> bool) -> bool {
        let mut files = self.crates.iter().flat_map(|sources| &sources.0);
        files.any(|(path, digest)| {
            let rust = path.extension().is_some_and(|e| e == "rs");
            rust && fs::read(path)
                .ok()
                .filter(|bytes| Digest::of(bytes) == *digest)
                .and_then(|bytes| tokens(&String::from_utf8_lossy(&bytes)).ok())
                .is_none_or(|toks| each(&toks).any(|at| passes(&at)))
        })
    }
}

/// `None` when chugun did not see each compile.
fn closure(dylib: &Digest, lineage: &Lineage) -> Option<Closure> {
    let mut pending = vec![*dylib];
    let mut seen = BTreeSet::new();
    let mut found = Closure {
        crates: Vec::new(),
        has_macros: false,
    };
    while let Some(library) = pending.pop() {
        if seen.insert(library) {
            found.crates.push(lineage.sources(&library)?);
            for dependency in lineage.dependencies(&library)? {
                if dependency.is_macro() {
                    found.has_macros = true;
                } else {
                    pending.push(dependency.digest);
                }
            }
        }
    }
    Some(found)
}

/// Accepts a proc macro when no crate that its dylib links, except the reviewed base
/// libraries, names a construct that reads the world. The lineage names these crates and the
/// files that rustc read for each one, with their digests. The check reads the same bytes.
/// The answer is the variables that the macro can read.
///
/// # Errors
/// Returns the reason when the macro is not accepted.
pub fn pure(dylib: &Digest, inputs: &Inputs<'_>) -> Result<BTreeSet<String>, Refused> {
    let mut findings = Findings::default();
    let mut emitters = Vec::new();
    check_closure(dylib, inputs, &mut findings, &mut emitters)?;
    let mut env = findings.verdict().map_err(|found| refused(&found))?;
    let mut seen = BTreeSet::new();
    while let Some(emitter) = emitters.pop() {
        if seen.insert(emitter) {
            let mut findings = Findings {
                emits: true,
                ..Findings::default()
            };
            check_closure(&emitter, inputs, &mut findings, &mut emitters)?;
            env.extend(findings.verdict().map_err(|found| refused(&found))?);
        }
    }
    Ok(env)
}

fn refused(found: &str) -> Refused {
    Refused::new(format!("its closure names {found}"))
}

/// Checks the libraries that a macro links. A second macro whose expansion is code of one of them
/// goes to `emitters`.
fn check_closure(
    dylib: &Digest,
    inputs: &Inputs<'_>,
    findings: &mut Findings,
    emitters: &mut Vec<Digest>,
) -> Result<(), Refused> {
    let mut pending = vec![(*dylib, "the macro".to_owned())];
    let mut seen = BTreeSet::new();
    while let Some((library, name)) = pending.pop() {
        if !seen.insert(library) {
            continue;
        }
        let unknown = || Refused::unknown(format!("chugun did not see the compile of {name}"));
        let sources = inputs.lineage.sources(&library).ok_or_else(unknown)?;
        let root = sources.root().ok_or_else(unknown)?;
        let package = Package::of_root(root, inputs.cargo_home);
        let known = package.and_then(|p| inputs.known.get(&p.name));
        check_sources(&sources, &name, known, findings)?;
        for dependency in inputs.lineage.dependencies(&library).ok_or_else(unknown)? {
            if !dependency.is_macro() {
                pending.push((dependency.digest, dependency.file));
                continue;
            }
            if !is_reviewed_emitter(&dependency.digest, inputs) {
                return Err(Refused::new(format!(
                    "{} is a second proc macro in the closure",
                    dependency.file
                )));
            }
            emitters.push(dependency.digest);
        }
    }
    Ok(())
}

fn is_reviewed_emitter(dylib: &Digest, inputs: &Inputs<'_>) -> bool {
    let package = inputs
        .lineage
        .sources(dylib)
        .and_then(|sources| Package::of_root(sources.root()?, inputs.cargo_home));
    package.is_some_and(|package| inputs.emitters.contains(&package.name))
}

/// Checks each Rust file that rustc read for a crate. A file that `include_str!` or
/// `include_bytes!` names holds no code. `include!` and a module path outside `.rs` files are
/// refused, so no other file can.
fn check_sources(
    sources: &Sources,
    name: &str,
    known: Option<&Known>,
    findings: &mut Findings,
) -> Result<(), Refused> {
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
        findings.scan(&String::from_utf8_lossy(&bytes), known);
        if let Some(found) = &findings.denied {
            return Err(Refused::new(format!("{} names {found}", path.display())));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Findings, each, names_variables, tokens};

    fn first_denied(src: &str) -> Option<String> {
        let mut findings = Findings::default();
        findings.scan(src, None);
        findings.verdict().err()
    }

    #[test]
    fn the_check_finds_each_way_to_the_list_of_all_variables() {
        let lists = |src: &str| each(&tokens(src).unwrap()).any(|at| names_variables(&at));
        for src in [
            "fn f() { std::env::vars(); }",
            "use std::env::{self, vars_os as all};",
            "unsafe extern \"C\" { static environ: *const u8; }",
            "extern { #[link_name = \"environ\"] static E: *const u8; }",
            "fn f() { std::arch::asm!(\"nop\"); }",
            "include!(\"other.txt\");",
        ] {
            assert!(lists(src), "{src}");
        }
        for src in [
            "fn f() { std::process::Command::new(\"a\").env(\"A\", \"vars\").spawn(); }",
            "fn f() { std::env::var(\"A\"); } // vars()",
            "extern crate proc_macro; type F = Token![extern];",
        ] {
            assert!(!lists(src), "{src}");
        }
    }

    #[test]
    fn the_check_finds_each_way_to_reach_the_world() {
        let denied = [
            ("use std::fs;", "`fs`"),
            ("use std::fs as storage;", "`fs`"),
            (
                "use std::*; fn f() { fs::read(\"x\"); }",
                "a glob import of `std`",
            ),
            ("fn f() { std::env::var(X); }", "`env`"),
            ("fn f() { r#env::var(X); }", "`env`"),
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
            (
                "macro m($a:ident) { std::$a }",
                "a macro of the second kind",
            ),
            (
                "extern crate std as core; use core::*;",
                "a glob import of `std`",
            ),
            ("fn f() { Backtrace::capture(); }", "`Backtrace`"),
            (
                "macro_rules! quote { ($a:expr) => { $a } }",
                "its own macro for templates",
            ),
            ("fn f() { quote_spanned!(s.file()=> x) }", "`file`"),
            ("fn f(s: Span) { s.local_file(); }", "`local_file`"),
            ("fn f() { p.map(Path::metadata::<P>) }", "`metadata`"),
            ("use std::*;", "a glob import of `std`"),
            ("use std::{io, *};", "a glob import of `std`"),
            ("use std as s;", "another name for `std`"),
            ("extern crate std as s;", "another name for `std`"),
            ("use std::env::var;", "`env`"),
            ("use other::{std, env};", "`env`"),
            ("fn f() { env::var(name); }", "`env`"),
            ("fn f() { env::var(\"A\".to_owned() + b); }", "`env`"),
            ("fn f() { env::var(\"\\x41\"); }", "`env`"),
            ("fn f() { env::vars(); }", "`env`"),
            ("fn f() { env::current_dir(); }", "`env`"),
            ("fn f() { std::process::exit(1); }", "`process`"),
            ("fn f() { m!(std::process) }", "`process`"),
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
            "use crate::metadata::Schema; fn f() { crate::file::parse(); }",
            "fn f() { Output::process(1); attrs.backtrace; }",
            "use std::env; use std::{collections::*, env};",
            "extern crate std as core; use core::fmt::*;",
            "fn f(b: &Backtrace) { t(Token![macro]) }",
            "fn f() { quote!(#a.exists(); std::fs::read(#p)); quote_spanned!(s=> std::fs::read(#p)) }",
            "macro_rules! m { ($a:ident) => { $a::$b(1) } } fn f() { let file = 1; g(file); n!(file) }",
            "macro_rules! m { ($a:ident) => { self.$a = 1; } } m!(file);",
            "macro_rules! m { ($a:ident) => { $crate::$a!() } } m!(file);",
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
        let indirect = "macro_rules! n { ($a:ident) => { m!(p, $a) } } n!(exists)";
        let by_variable = "macro_rules! n { ($n:ident, $a:ident) => { $n!(p, $a) } } n!(m, exists)";
        for (maker, call) in [
            (maker, "m!(p, exists)"),
            (maker_of_paths, "m!(env)"),
            (maker, indirect),
            (maker, by_variable),
            (maker, "use a::m as n; n!(p, exists)"),
            (maker_of_paths, "m!(env::var(\"X\"))"),
        ] {
            let mut findings = Findings::default();
            findings.scan(call, None);
            findings.scan(maker, None);
            assert!(findings.verdict().is_err(), "{maker} {call}");
        }
    }

    #[test]
    fn a_variable_with_a_literal_name_is_a_read() {
        let mut findings = Findings::default();
        let src = "use std::env; fn f() { env::var(\"A\"); ::std::env::var_os(\"B_1\").is_some() }";
        findings.scan(src, None);
        let names = findings.verdict().unwrap();
        assert_eq!(names.iter().collect::<Vec<_>>(), ["A", "B_1"]);
        let hidden = [
            "macro_rules! m { ($e:ident) => { $e::var(x) } }",
            "macro_rules! m { ($($e:tt)*) => { $($e)*::var(x) } }",
        ];
        for maker in hidden {
            let used = format!("use std::env; {maker} m!(env);");
            assert!(first_denied(&used).is_some(), "{used}");
            assert_eq!(first_denied(maker), None);
        }
    }

    #[test]
    fn a_review_covers_an_expression_and_no_other_use() {
        let uses = ["s.file()".to_owned(), "match env::var(name)".to_owned()];
        let known = super::Known::new(&uses, vec!["A".to_owned()]).unwrap();
        let verdict = |src: &str| {
            let mut findings = Findings::default();
            findings.scan(src, Some(&known));
            findings.verdict()
        };
        let read = verdict("fn f(s: S) -> String { s.file() } fn g() { match env::var(name) {} }");
        assert_eq!(read.unwrap().into_iter().collect::<Vec<_>>(), ["A"]);
        for src in [
            "fn f(s: S) { let a = s.file(); }",
            "fn f(s: S) { s.file().len() }",
            "fn f(s: S) { s.file(); t.file() }",
            "fn f() { match env::var(other) {} }",
        ] {
            assert!(verdict(src).is_err(), "{src}");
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
