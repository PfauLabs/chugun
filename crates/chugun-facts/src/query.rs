//! The queries of `chugun q`: they map a position to an offset, read rows from the index, and
//! attach a status. An answer is `Exact` only when each file that it names still holds the
//! bytes that the facts saw.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use chugun_action::snapshot::{self, Answer as Digested};
use serde::Serialize;

use crate::index::{DefEntry, IndexError, IndexView, canonical};
use crate::source::Source;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "PascalCase")]
pub enum Status {
    Exact,
    Partial { reason: String },
    Stale { files: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Site {
    pub path: String,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DefAnswer {
    pub key: String,
    pub name: String,
    pub kind: String,
    pub site: Option<Site>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RefAnswer {
    pub kind: String,
    pub site: Site,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TypeAnswer {
    #[serde(rename = "type")]
    pub ty: String,
    pub pattern: bool,
    pub site: Site,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Answer<T> {
    #[serde(flatten)]
    pub status: Status,
    pub answers: Vec<T>,
}

#[derive(Debug)]
pub enum QueryError {
    BadPosition(String),
    Index(IndexError),
    NotIndexed(String),
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadPosition(t) => write!(f, "bad position `{t}`, expected <file>:<line>:<col>"),
            Self::Index(e) => e.fmt(f),
            Self::NotIndexed(p) => write!(f, "{p} is in no indexed unit"),
        }
    }
}

impl std::error::Error for QueryError {}

impl From<IndexError> for QueryError {
    fn from(e: IndexError) -> Self {
        Self::Index(e)
    }
}

type Result<T> = std::result::Result<T, QueryError>;

/// What the caller knows about the world besides the index.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// Source files that moved since their unit was indexed.
    pub changed: BTreeSet<PathBuf>,
    /// The refresh that ran before the query did not end cleanly.
    pub refresh_failed: bool,
}

pub struct Query<'a, S: Source> {
    pub view: &'a IndexView<S>,
    pub context: &'a Context,
}

struct Lines {
    /// The offset of each line after the first one, which starts at zero.
    later: Vec<u32>,
    text: Option<String>,
}

impl Lines {
    fn read(path: &Path) -> Self {
        let text = fs::read_to_string(path).ok();
        let mut later = Vec::new();
        if let Some(t) = &text {
            for (i, b) in t.bytes().enumerate() {
                if b == b'\n' {
                    later.push(u32::try_from(i + 1).unwrap_or(u32::MAX));
                }
            }
        }
        Self { later, text }
    }

    /// One-based line and one-based column in characters.
    fn position(&self, offset: u32) -> (u32, u32) {
        let Some(text) = &self.text else {
            return (0, offset);
        };
        let above = self.later.iter().take_while(|start| **start <= offset);
        let (line, start) = above
            .zip(2u32..)
            .last()
            .map_or((1, 0), |(start, line)| (line, *start as usize));
        let end = (offset as usize).min(text.len());
        let col = text
            .get(start..end)
            .map_or(end - start, |s| s.chars().count());
        (line, u32::try_from(col + 1).unwrap_or(u32::MAX))
    }

    fn offset(&self, line: u32, col: u32) -> Option<u32> {
        let text = self.text.as_ref().filter(|_| line > 0)?;
        let start = match line.checked_sub(2) {
            Some(later) => *self.later.get(later as usize)? as usize,
            None => 0,
        };
        let rest = text.get(start..)?;
        let line_text = rest.split('\n').next()?;
        let skip = col.checked_sub(1)? as usize;
        let mut chars = line_text.char_indices();
        let at = chars.nth(skip).map_or_else(
            || (skip == line_text.chars().count()).then_some(line_text.len()),
            |(i, _)| Some(i),
        )?;
        u32::try_from(start + at).ok()
    }
}

impl<S: Source> Query<'_, S> {
    fn site(&self, file: u32, lo: u32, hi: u32, files: &mut Vec<PathBuf>) -> Result<Site> {
        let entry = self.view.file(file)?;
        let path = PathBuf::from(&entry.path);
        let lines = Lines::read(&path);
        let (line, col) = lines.position(lo);
        let (end_line, end_col) = lines.position(hi);
        files.push(path);
        Ok(Site {
            path: entry.path,
            line,
            col,
            end_line,
            end_col,
        })
    }

    fn def_answer(&self, def: &DefEntry, files: &mut Vec<PathBuf>) -> Result<DefAnswer> {
        let site = match def.file {
            Some(f) => Some(self.site(f, def.lo, def.hi, files)?),
            None => None,
        };
        Ok(DefAnswer {
            key: def.key.clone(),
            name: def.name.clone(),
            kind: def.kind.text().to_owned(),
            site,
        })
    }

    fn status(&self, touched: &[PathBuf], note: Option<String>) -> Status {
        let stale: BTreeSet<String> = touched
            .iter()
            .filter(|p| self.context.changed.contains(*p))
            .map(|p| p.display().to_string())
            .collect();
        if !stale.is_empty() {
            return Status::Stale {
                files: stale.into_iter().collect(),
            };
        }
        if let Some(reason) = note {
            return Status::Partial { reason };
        }
        if self.context.refresh_failed {
            return Status::Partial {
                reason: "the last refresh failed; a crate may be missing from the index".into(),
            };
        }
        Status::Exact
    }

    /// Turns `file:line:col` into a file id and a byte offset. A file that differs from the
    /// indexed bytes gives `Err(Some(path))`: the position means something else now.
    fn locate(&self, cwd: &Path, position: &str) -> Result<(u32, u32, PathBuf)> {
        let bad = || QueryError::BadPosition(position.to_owned());
        let (rest, col) = position.rsplit_once(':').ok_or_else(bad)?;
        let (path, line) = rest.rsplit_once(':').ok_or_else(bad)?;
        let (line, col): (u32, u32) = (
            line.parse().map_err(|_| bad())?,
            col.parse().map_err(|_| bad())?,
        );
        let abs = canonical(cwd, Path::new(path));
        let file = self
            .view
            .file_by_path(&abs.to_string_lossy())?
            .ok_or_else(|| QueryError::NotIndexed(path.to_owned()))?;
        let entry = self.view.file(file)?;
        let current = snapshot::reread(&abs);
        let same = matches!(current, Digested::Have(d) if d.as_bytes() == &entry.digest);
        let offset = if same || entry.external {
            Lines::read(&abs).offset(line, col).ok_or_else(bad)?
        } else {
            u32::MAX
        };
        Ok((file, offset, abs))
    }

    fn defs_at(&self, file: u32, offset: u32) -> Result<Vec<DefEntry>> {
        let mut ids: Vec<u32> = self
            .view
            .uses_at(file, offset)?
            .iter()
            .map(|u| u.def)
            .collect();
        let mut out = Vec::new();
        for d in self.view.defs_at(file, offset)? {
            ids.push(d.id);
        }
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            out.push(self.view.def(id)?);
        }
        Ok(out)
    }

    /// # Errors
    /// Returns an error for a malformed position, an unindexed file or an unreadable index.
    pub fn def(&self, cwd: &Path, position: &str) -> Result<Answer<DefAnswer>> {
        let (file, offset, abs) = self.locate(cwd, position)?;
        if offset == u32::MAX {
            return Ok(Self::moved(&abs));
        }
        let defs = self.defs_at(file, offset)?;
        let mut files = vec![abs];
        let answers = defs
            .iter()
            .map(|d| self.def_answer(d, &mut files))
            .collect::<Result<Vec<_>>>()?;
        let note = self.macro_note(file, offset, answers.is_empty())?;
        Ok(Answer {
            status: self.status(&files, note),
            answers,
        })
    }

    fn moved<T>(abs: &Path) -> Answer<T> {
        Answer {
            status: Status::Stale {
                files: vec![abs.display().to_string()],
            },
            answers: Vec::new(),
        }
    }

    fn macro_note(&self, file: u32, offset: u32, empty: bool) -> Result<Option<String>> {
        if !empty {
            return Ok(None);
        }
        Ok(self.view.macro_at(file, offset)?.map(|m| {
            format!(
                "inside a macro call whose expansion has {} unmapped rows",
                m.suppressed
            )
        }))
    }

    /// # Errors
    /// Returns an error for a malformed position, an unindexed file or an unreadable index.
    pub fn refs(&self, cwd: &Path, position: &str) -> Result<Answer<RefAnswer>> {
        let (file, offset, abs) = self.locate(cwd, position)?;
        if offset == u32::MAX {
            return Ok(Self::moved(&abs));
        }
        let defs = self.defs_at(file, offset)?;
        let mut files = vec![abs];
        let mut answers = Vec::new();
        for def in &defs {
            if let Some(f) = def.file {
                answers.push(RefAnswer {
                    kind: "def".into(),
                    site: self.site(f, def.lo, def.hi, &mut files)?,
                });
            }
            for u in self.view.refs(def.id)? {
                answers.push(RefAnswer {
                    kind: u.kind.text().to_owned(),
                    site: self.site(u.file, u.lo, u.hi, &mut files)?,
                });
            }
        }
        answers.sort_by(|a, b| {
            (&a.site.path, a.site.line, a.site.col).cmp(&(&b.site.path, b.site.line, b.site.col))
        });
        answers.dedup();
        let note = self.macro_note(file, offset, defs.is_empty())?;
        Ok(Answer {
            status: self.status(&files, note),
            answers,
        })
    }

    /// # Errors
    /// Returns an error for a malformed position, an unindexed file or an unreadable index.
    pub fn type_at(&self, cwd: &Path, position: &str) -> Result<Answer<TypeAnswer>> {
        let (file, offset, abs) = self.locate(cwd, position)?;
        if offset == u32::MAX {
            return Ok(Self::moved(&abs));
        }
        let mut files = vec![abs];
        let found = self.view.type_at(file, offset)?;
        let note = self.macro_note(file, offset, found.is_none())?;
        let answers = match found {
            Some(t) => vec![TypeAnswer {
                site: self.site(t.file, t.lo, t.hi, &mut files)?,
                ty: t.ty,
                pattern: t.pattern,
            }],
            None => Vec::new(),
        };
        Ok(Answer {
            status: self.status(&files, note),
            answers,
        })
    }

    /// # Errors
    /// Returns an error when the index cannot be read.
    pub fn symbols(&self, query: &str, limit: usize) -> Result<Answer<DefAnswer>> {
        let defs = self.view.symbols(query, limit)?;
        let mut files = Vec::new();
        let answers = defs
            .iter()
            .map(|d| self.def_answer(d, &mut files))
            .collect::<Result<Vec<_>>>()?;
        Ok(Answer {
            status: self.status(&files, None),
            answers,
        })
    }
}

impl Site {
    #[must_use]
    pub fn human(&self) -> String {
        format!("{}:{}:{}", self.path, self.line, self.col)
    }
}
