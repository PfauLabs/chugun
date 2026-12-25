//! The merged workspace index. Columnar sections of fixed width rows sit in one file, sorted
//! by position, so each query reads a few rows with `pread`. The row tables hold ids of the
//! string table; variable data lives in the string bytes at the end of the file.
//!
//! Layout, all integers little endian: header, string offsets, files, defs, def positions,
//! uses, refs, types, macros, string bytes. The counts in the header give every offset.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::codec::{Codec, DecodeError, Reader, TooLong, count32};
use crate::model::{DefKind, Facts, FileRow, NONE, UseKind, Vis};
use crate::source::Source;
use chugun_store::os;

const MAGIC: [u8; 4] = *b"CRXI";
pub const VERSION: u32 = 1;
const HEADER: usize = 4 + 4 + 8 * 4;
const FILE_ROW: usize = 4 + 32 + 4 + 1;
const DEF_ROW: usize = 4 + 4 + 1 + 1 + 4 + 4 + 4;
const USE_ROW: usize = 4 + 4 + 4 + 4 + 1;
const REF_ROW: usize = 4 + 4;
const TYPE_ROW: usize = 4 + 4 + 4 + 4 + 1 + 4;
const MACRO_ROW: usize = 4 + 4 + 4 + 1 + 4;
const POS_ROW: usize = 4;

#[derive(Debug)]
pub enum IndexError {
    Io(io::Error),
    Corrupt(&'static str),
    TooLong(TooLong),
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "index read failed: {e}"),
            Self::Corrupt(what) => write!(f, "index is corrupt: {what}"),
            Self::TooLong(e) => write!(f, "no index: {e}"),
        }
    }
}

impl std::error::Error for IndexError {}

impl From<io::Error> for IndexError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<TooLong> for IndexError {
    fn from(e: TooLong) -> Self {
        Self::TooLong(e)
    }
}

impl From<DecodeError> for IndexError {
    fn from(_: DecodeError) -> Self {
        Self::Corrupt("row")
    }
}

type Result<T> = std::result::Result<T, IndexError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub digest: [u8; 32],
    pub len: u32,
    pub external: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefEntry {
    pub id: u32,
    pub key: String,
    pub name: String,
    pub kind: DefKind,
    pub vis: Vis,
    pub file: Option<u32>,
    pub lo: u32,
    pub hi: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UseEntry {
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
    pub def: u32,
    pub kind: UseKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeEntry {
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
    pub ty: String,
    pub pattern: bool,
}

struct TypeRow {
    entry: TypeEntry,
    /// The row of the enclosing expression or pattern, or `NONE`.
    parent: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MacroEntry {
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
    pub suppressed: u32,
}

/// Joins `path` to `cwd` and resolves symbolic links when the file exists. Otherwise the
/// result is the lexical normal form.
#[must_use]
pub fn canonical(cwd: &Path, path: &Path) -> PathBuf {
    let joined = cwd.join(path);
    // A file that is gone has only its lexical path.
    os::canonical(&joined).unwrap_or_else(|_| lexical(&joined))
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

struct Strings {
    ids: BTreeMap<String, u32>,
}

impl Strings {
    fn id(&mut self, text: &str) -> Result<u32> {
        let next = count32(self.ids.len())?;
        Ok(*self.ids.entry(text.to_owned()).or_insert(next))
    }
}

struct DefAgg {
    name: String,
    kind: DefKind,
    vis: Vis,
    site: Option<(u32, u32, u32)>,
}

struct Merged {
    files: BTreeMap<String, (FileRow, u32)>,
    defs: BTreeMap<String, DefAgg>,
    uses: BTreeSet<(u32, u32, u32, u32, u8)>,
    types: BTreeMap<(u32, u32, Reverse<u32>), (String, u8)>,
    macros: BTreeMap<(u32, u32, Reverse<u32>), (u32, u32)>,
}

/// The rank of each key.
fn ranks<'a, V>(table: &'a BTreeMap<String, V>) -> Result<BTreeMap<&'a str, u32>> {
    let rank = |(i, key): (usize, &'a String)| Ok((key.as_str(), count32(i)?));
    table.keys().enumerate().map(rank).collect()
}

fn merge(units: &[Facts]) -> Result<Merged> {
    let mut files: BTreeMap<String, (FileRow, u32)> = BTreeMap::new();
    let mut unit_files: Vec<Vec<String>> = Vec::new();
    for unit in units {
        let cwd = Path::new(&unit.header.cwd);
        let mut mapped = Vec::new();
        for file in &unit.files {
            let path = canonical(cwd, Path::new(&file.path))
                .to_string_lossy()
                .into_owned();
            files.entry(path.clone()).or_insert((file.clone(), 0));
            mapped.push(path);
        }
        unit_files.push(mapped);
    }
    let file_ids = ranks(&files)?;
    let file_id = |mapped: &[String], i: u32| {
        let path = mapped.get(i as usize)?;
        file_ids.get(path.as_str()).copied()
    };

    let mut defs: BTreeMap<String, DefAgg> = BTreeMap::new();
    for (unit, mapped) in units.iter().zip(&unit_files) {
        for row in &unit.defs {
            let site = file_id(mapped, row.file).map(|f| (f, row.lo, row.hi));
            let agg = DefAgg {
                name: unit.name(row.name).to_owned(),
                kind: row.kind,
                vis: row.vis,
                site,
            };
            match defs.get_mut(unit.name(row.key)) {
                Some(old) if old.site.is_none() => *old = agg,
                Some(_) => {}
                None => {
                    defs.insert(unit.name(row.key).to_owned(), agg);
                }
            }
        }
    }
    let def_ids = ranks(&defs)?;

    let mut uses = BTreeSet::new();
    let mut types = BTreeMap::new();
    let mut macros = BTreeMap::new();
    for (unit, mapped) in units.iter().zip(&unit_files) {
        let def_id = |i: u32| def_ids.get(unit.name(unit.defs.get(i as usize)?.key));
        for row in &unit.uses {
            if let (Some(f), Some(def)) = (file_id(mapped, row.file), def_id(row.def)) {
                uses.insert((f, row.lo, row.hi, *def, row.kind as u8));
            }
        }
        for row in &unit.types {
            if let Some(f) = file_id(mapped, row.file) {
                types
                    .entry((f, row.lo, Reverse(row.hi)))
                    .or_insert_with(|| (unit.name(row.ty).to_owned(), row.kind as u8));
            }
        }
        for row in &unit.macros {
            if let Some(f) = file_id(mapped, row.file) {
                let slot = macros
                    .entry((f, row.lo, Reverse(row.hi)))
                    .or_insert((row.kind as u32, 0));
                slot.1 = slot.1.max(row.suppressed);
            }
        }
    }
    Ok(Merged {
        files,
        defs,
        uses,
        types,
        macros,
    })
}

struct Sections {
    files: Vec<u8>,
    defs: Vec<u8>,
    positions: Vec<u8>,
    uses: Vec<u8>,
    refs: Vec<u8>,
    types: Vec<u8>,
    macros: Vec<u8>,
}

fn file_rows(merged: &Merged, strings: &mut Strings) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (path, (row, _)) in &merged.files {
        put32(&mut out, strings.id(path)?);
        out.extend_from_slice(&row.digest);
        put32(&mut out, row.len);
        out.push(u8::from(row.external));
    }
    Ok(out)
}

fn def_rows(merged: &Merged, strings: &mut Strings) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut rows = Vec::new();
    let mut positions: Vec<(u32, u32, u32)> = Vec::new();
    for (i, (key, agg)) in merged.defs.iter().enumerate() {
        put32(&mut rows, strings.id(key)?);
        put32(&mut rows, strings.id(&agg.name)?);
        rows.push(agg.kind as u8);
        rows.push(agg.vis as u8);
        let (f, lo, hi) = agg.site.unwrap_or((NONE, 0, 0));
        put32(&mut rows, f);
        put32(&mut rows, lo);
        put32(&mut rows, hi);
        if agg.site.is_some() {
            positions.push((f, lo, count32(i)?));
        }
    }
    positions.sort_unstable();
    let mut order = Vec::new();
    for (_, _, def) in &positions {
        put32(&mut order, *def);
    }
    Ok((rows, order))
}

fn use_rows(merged: &Merged) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut rows = Vec::new();
    let mut by_def: Vec<(u32, u32)> = Vec::new();
    for (i, (f, lo, hi, def, kind)) in merged.uses.iter().enumerate() {
        for v in [*f, *lo, *hi, *def] {
            put32(&mut rows, v);
        }
        rows.push(*kind);
        by_def.push((*def, count32(i)?));
    }
    by_def.sort_unstable();
    let mut refs = Vec::new();
    for (def, at) in &by_def {
        put32(&mut refs, *def);
        put32(&mut refs, *at);
    }
    Ok((rows, refs))
}

fn type_rows(merged: &Merged, strings: &mut Strings) -> Result<Vec<u8>> {
    let mut rows = Vec::new();
    let mut stack: Vec<(u32, u32, u32)> = Vec::new();
    for (i, ((f, lo, Reverse(hi)), (text, kind))) in merged.types.iter().enumerate() {
        while let Some(&(sf, shi, _)) = stack.last() {
            if sf == *f && shi >= *hi {
                break;
            }
            stack.pop();
        }
        let parent = stack.last().map_or(NONE, |s| s.2);
        stack.push((*f, *hi, count32(i)?));
        for v in [*f, *lo, *hi, strings.id(text)?] {
            put32(&mut rows, v);
        }
        rows.push(*kind);
        put32(&mut rows, parent);
    }
    Ok(rows)
}

fn macro_rows(merged: &Merged) -> Vec<u8> {
    let mut rows = Vec::new();
    for ((f, lo, Reverse(hi)), (kind, suppressed)) in &merged.macros {
        for v in [*f, *lo, *hi] {
            put32(&mut rows, v);
        }
        rows.push(u8::try_from(*kind).unwrap_or(0));
        put32(&mut rows, *suppressed);
    }
    rows
}

/// Merges the facts of all units of a workspace into one index. Equal rows of two units,
/// such as a library and its test twin, collapse to one.
///
/// # Errors
/// Returns an error when a table holds 2^32 rows or more.
pub fn build(units: &[Facts]) -> Result<Vec<u8>> {
    let merged = merge(units)?;
    let mut strings = Strings {
        ids: BTreeMap::new(),
    };
    let (def_table, positions) = def_rows(&merged, &mut strings)?;
    let (use_table, refs) = use_rows(&merged)?;
    let sections = Sections {
        files: file_rows(&merged, &mut strings)?,
        defs: def_table,
        positions,
        uses: use_table,
        refs,
        types: type_rows(&merged, &mut strings)?,
        macros: macro_rows(&merged),
    };

    let mut ordered: Vec<(&String, &u32)> = strings.ids.iter().collect();
    ordered.sort_by_key(|(_, id)| **id);
    let mut offsets = Vec::new();
    let mut bytes = Vec::new();
    for (text, _) in &ordered {
        put32(&mut offsets, count32(bytes.len())?);
        bytes.extend_from_slice(text.as_bytes());
    }
    put32(&mut offsets, count32(bytes.len())?);

    let counts = [
        ordered.len(),
        merged.files.len(),
        merged.defs.len(),
        sections.positions.len() / POS_ROW,
        merged.uses.len(),
        sections.refs.len() / REF_ROW,
        merged.types.len(),
        merged.macros.len(),
    ];
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC);
    put32(&mut out, VERSION);
    for c in counts {
        put32(&mut out, count32(c)?);
    }
    for part in [
        &offsets,
        &sections.files,
        &sections.defs,
        &sections.positions,
        &sections.uses,
        &sections.refs,
        &sections.types,
        &sections.macros,
        &bytes,
    ] {
        out.extend_from_slice(part);
    }
    Ok(out)
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

struct Counts {
    strings: u32,
    files: u32,
    defs: u32,
    positions: u32,
    uses: u32,
    refs: u32,
    types: u32,
    macros: u32,
}

struct Bases {
    offsets: u64,
    files: u64,
    defs: u64,
    positions: u64,
    uses: u64,
    refs: u64,
    types: u64,
    macros: u64,
    bytes: u64,
}

pub struct IndexView<S: Source> {
    src: S,
    count: Counts,
    base: Bases,
}

impl<S: Source> IndexView<S> {
    /// # Errors
    /// Returns an error when the header is not an index header or the sections do not fit.
    pub fn open(src: S) -> Result<Self> {
        let mut head = [0u8; HEADER];
        src.read_at(0, &mut head)?;
        let mut r = Reader::new(&head);
        if r.take(MAGIC.len())? != MAGIC {
            return Err(IndexError::Corrupt("magic"));
        }
        if u32::get(&mut r)? != VERSION {
            return Err(IndexError::Corrupt("version"));
        }
        let count = Counts {
            strings: u32::get(&mut r)?,
            files: u32::get(&mut r)?,
            defs: u32::get(&mut r)?,
            positions: u32::get(&mut r)?,
            uses: u32::get(&mut r)?,
            refs: u32::get(&mut r)?,
            types: u32::get(&mut r)?,
            macros: u32::get(&mut r)?,
        };
        let offsets = HEADER as u64;
        let files = offsets + 4 * (u64::from(count.strings) + 1);
        let defs = files + FILE_ROW as u64 * u64::from(count.files);
        let positions = defs + DEF_ROW as u64 * u64::from(count.defs);
        let uses = positions + POS_ROW as u64 * u64::from(count.positions);
        let refs = uses + USE_ROW as u64 * u64::from(count.uses);
        let types = refs + REF_ROW as u64 * u64::from(count.refs);
        let macros = types + TYPE_ROW as u64 * u64::from(count.types);
        let bytes = macros + MACRO_ROW as u64 * u64::from(count.macros);
        if bytes > src.len()? {
            return Err(IndexError::Corrupt("length"));
        }
        let base = Bases {
            offsets,
            files,
            defs,
            positions,
            uses,
            refs,
            types,
            macros,
            bytes,
        };
        let view = Self { src, count, base };
        let end = view.str_offset(view.count.strings)?;
        if view.base.bytes + u64::from(end) != view.src.len()? {
            return Err(IndexError::Corrupt("length"));
        }
        Ok(view)
    }

    fn row<const N: usize>(&self, base: u64, width: usize, i: u32) -> Result<[u8; N]> {
        let mut buf = [0u8; N];
        self.src
            .read_at(base + width as u64 * u64::from(i), &mut buf)?;
        Ok(buf)
    }

    fn str_offset(&self, i: u32) -> Result<u32> {
        let mut buf = [0u8; 4];
        self.src
            .read_at(self.base.offsets + 4 * u64::from(i), &mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    /// # Errors
    /// Returns an error when the string id is out of range or the bytes are not UTF-8.
    pub fn string(&self, id: u32) -> Result<String> {
        if id >= self.count.strings {
            return Err(IndexError::Corrupt("string id"));
        }
        let (a, b) = (self.str_offset(id)?, self.str_offset(id + 1)?);
        if a > b || self.base.bytes + u64::from(b) > self.src.len()? {
            return Err(IndexError::Corrupt("offsets"));
        }
        let mut buf = vec![0u8; (b - a) as usize];
        self.src.read_at(self.base.bytes + u64::from(a), &mut buf)?;
        String::from_utf8(buf).map_err(|_| IndexError::Corrupt("utf-8"))
    }

    #[must_use]
    pub fn file_count(&self) -> u32 {
        self.count.files
    }

    #[must_use]
    pub fn def_count(&self) -> u32 {
        self.count.defs
    }

    /// # Errors
    /// Returns an error when the row cannot be read.
    pub fn file(&self, i: u32) -> Result<FileEntry> {
        if i >= self.count.files {
            return Err(IndexError::Corrupt("file id"));
        }
        let row: [u8; FILE_ROW] = self.row(self.base.files, FILE_ROW, i)?;
        let mut r = Reader::new(&row);
        Ok(FileEntry {
            path: self.string(u32::get(&mut r)?)?,
            digest: <[u8; 32]>::get(&mut r)?,
            len: u32::get(&mut r)?,
            external: bool::get(&mut r)?,
        })
    }

    /// # Errors
    /// Returns an error when a row cannot be read.
    pub fn file_by_path(&self, path: &str) -> Result<Option<u32>> {
        let at = Self::lower_bound(self.count.files, |i| {
            let r: [u8; 4] = self.row(self.base.files, FILE_ROW, i)?;
            Ok(self.string(u32::from_le_bytes(r))?.as_str() < path)
        })?;
        Ok((at < self.count.files && self.file(at)?.path == path).then_some(at))
    }

    /// First index below `n` for which `less` is false, given that `less` is true for a
    /// prefix of the indexes.
    fn lower_bound(n: u32, mut less: impl FnMut(u32) -> Result<bool>) -> Result<u32> {
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if less(mid)? {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }

    /// # Errors
    /// Returns an error when the row cannot be read.
    pub fn def(&self, id: u32) -> Result<DefEntry> {
        if id >= self.count.defs {
            return Err(IndexError::Corrupt("def id"));
        }
        let row: [u8; DEF_ROW] = self.row(self.base.defs, DEF_ROW, id)?;
        let mut r = Reader::new(&row);
        Ok(DefEntry {
            id,
            key: self.string(u32::get(&mut r)?)?,
            name: self.string(u32::get(&mut r)?)?,
            kind: DefKind::get(&mut r)?,
            vis: Vis::get(&mut r)?,
            file: Some(u32::get(&mut r)?).filter(|file| *file != NONE),
            lo: u32::get(&mut r)?,
            hi: u32::get(&mut r)?,
        })
    }

    /// # Errors
    /// Returns an error when a row cannot be read.
    pub fn def_by_key(&self, key: &str) -> Result<Option<u32>> {
        let at = Self::lower_bound(self.count.defs, |i| {
            let r: [u8; 4] = self.row(self.base.defs, DEF_ROW, i)?;
            Ok(self.string(u32::from_le_bytes(r))?.as_str() < key)
        })?;
        Ok((at < self.count.defs && self.def(at)?.key == key).then_some(at))
    }

    /// Definitions whose name token holds `offset`.
    ///
    /// # Errors
    /// Returns an error when a row cannot be read.
    pub fn defs_at(&self, file: u32, offset: u32) -> Result<Vec<DefEntry>> {
        let end = Self::lower_bound(self.count.positions, |i| {
            let at: [u8; 4] = self.row(self.base.positions, POS_ROW, i)?;
            let d = self.def(u32::from_le_bytes(at))?;
            Ok(d.file.is_some_and(|f| (f, d.lo) <= (file, offset)))
        })?;
        let mut found = Vec::new();
        let mut at = end;
        let mut anchor = None;
        while at > 0 {
            at -= 1;
            let id: [u8; 4] = self.row(self.base.positions, POS_ROW, at)?;
            let d = self.def(u32::from_le_bytes(id))?;
            if d.file != Some(file) || anchor.is_some_and(|a| a != d.lo) {
                break;
            }
            anchor = Some(d.lo);
            if d.lo <= offset && offset < d.hi {
                found.push(d);
            }
        }
        Ok(found)
    }

    fn use_row(&self, i: u32) -> Result<UseEntry> {
        let row: [u8; USE_ROW] = self.row(self.base.uses, USE_ROW, i)?;
        let mut r = Reader::new(&row);
        Ok(UseEntry {
            file: u32::get(&mut r)?,
            lo: u32::get(&mut r)?,
            hi: u32::get(&mut r)?,
            def: u32::get(&mut r)?,
            kind: UseKind::get(&mut r)?,
        })
    }

    /// Resolutions whose token holds `offset`.
    ///
    /// # Errors
    /// Returns an error when a row cannot be read.
    pub fn uses_at(&self, file: u32, offset: u32) -> Result<Vec<UseEntry>> {
        let end = Self::lower_bound(self.count.uses, |i| {
            let u = self.use_row(i)?;
            Ok((u.file, u.lo) <= (file, offset))
        })?;
        let mut found = Vec::new();
        let mut at = end;
        let mut anchor = None;
        while at > 0 {
            at -= 1;
            let u = self.use_row(at)?;
            if u.file != file || anchor.is_some_and(|a| a != u.lo) {
                break;
            }
            anchor = Some(u.lo);
            if u.lo <= offset && offset < u.hi {
                found.push(u);
            }
        }
        found.reverse();
        Ok(found)
    }

    /// Every resolution of the definition `def`, in position order.
    ///
    /// # Errors
    /// Returns an error when a row cannot be read.
    pub fn refs(&self, def: u32) -> Result<Vec<UseEntry>> {
        let ref_row = |i: u32| -> Result<(u32, u32)> {
            let row: [u8; REF_ROW] = self.row(self.base.refs, REF_ROW, i)?;
            let mut r = Reader::new(&row);
            Ok((u32::get(&mut r)?, u32::get(&mut r)?))
        };
        let mut at = Self::lower_bound(self.count.refs, |i| Ok(ref_row(i)?.0 < def))?;
        let mut found = Vec::new();
        while at < self.count.refs {
            let (d, use_at) = ref_row(at)?;
            if d != def {
                break;
            }
            found.push(self.use_row(use_at)?);
            at += 1;
        }
        found.sort_by_key(|u| (u.file, u.lo, u.hi));
        Ok(found)
    }

    fn type_row(&self, i: u32) -> Result<TypeRow> {
        let row: [u8; TYPE_ROW] = self.row(self.base.types, TYPE_ROW, i)?;
        let mut r = Reader::new(&row);
        let entry = TypeEntry {
            file: u32::get(&mut r)?,
            lo: u32::get(&mut r)?,
            hi: u32::get(&mut r)?,
            ty: self.string(u32::get(&mut r)?)?,
            pattern: u8::get(&mut r)? == 1,
        };
        Ok(TypeRow {
            entry,
            parent: u32::get(&mut r)?,
        })
    }

    fn type_span(&self, i: u32) -> Result<(u32, u32, u32)> {
        let row: [u8; 12] = self.row(self.base.types, TYPE_ROW, i)?;
        let mut r = Reader::new(&row);
        Ok((u32::get(&mut r)?, u32::get(&mut r)?, u32::get(&mut r)?))
    }

    /// The innermost expression or pattern whose span holds `offset`.
    ///
    /// # Errors
    /// Returns an error when a row cannot be read.
    pub fn type_at(&self, file: u32, offset: u32) -> Result<Option<TypeEntry>> {
        let end = Self::lower_bound(self.count.types, |i| {
            let (f, lo, _) = self.type_span(i)?;
            Ok((f, lo) <= (file, offset))
        })?;
        let mut at = end.checked_sub(1);
        while let Some(i) = at {
            let (f, lo, hi) = self.type_span(i)?;
            if f != file {
                return Ok(None);
            }
            if lo <= offset && offset < hi {
                return Ok(Some(self.type_row(i)?.entry));
            }
            let parent = self.type_row(i)?.parent;
            at = (parent != NONE).then_some(parent);
        }
        Ok(None)
    }

    /// A macro call site of `file` that holds `offset`; the outermost one.
    ///
    /// # Errors
    /// Returns an error when a row cannot be read.
    pub fn macro_at(&self, file: u32, offset: u32) -> Result<Option<MacroEntry>> {
        let row = |i: u32| -> Result<MacroEntry> {
            let row: [u8; MACRO_ROW] = self.row(self.base.macros, MACRO_ROW, i)?;
            let mut r = Reader::new(&row);
            let (file, lo, hi) = (u32::get(&mut r)?, u32::get(&mut r)?, u32::get(&mut r)?);
            let _kind = u8::get(&mut r)?;
            Ok(MacroEntry {
                file,
                lo,
                hi,
                suppressed: u32::get(&mut r)?,
            })
        };
        let mut at = Self::lower_bound(self.count.macros, |i| Ok(row(i)?.file < file))?;
        while at < self.count.macros {
            let m = row(at)?;
            if m.file != file || m.lo > offset {
                break;
            }
            if offset < m.hi {
                return Ok(Some(m));
            }
            at += 1;
        }
        Ok(None)
    }

    /// Named definitions that match `query`, best first. A match is an equal name, a
    /// prefix, a substring or a subsequence, compared without case.
    ///
    /// # Errors
    /// Returns an error when a row cannot be read.
    pub fn symbols(&self, query: &str, limit: usize) -> Result<Vec<DefEntry>> {
        let needle = query.to_lowercase();
        let mut hits: Vec<(u8, usize, String, u32)> = Vec::new();
        for id in 0..self.count.defs {
            let row: [u8; 10] = self.row(self.base.defs, DEF_ROW, id)?;
            let mut r = Reader::new(&row);
            let (_key, name) = (u32::get(&mut r)?, u32::get(&mut r)?);
            if matches!(
                DefKind::get(&mut r)?,
                DefKind::Local | DefKind::TyParam | DefKind::Impl | DefKind::Other
            ) {
                continue;
            }
            let name = self.string(name)?;
            let lower = name.to_lowercase();
            if let Some(score) = rank(&lower, &needle) {
                hits.push((score, name.len(), name, id));
            }
        }
        hits.sort();
        hits.truncate(limit);
        hits.into_iter().map(|(.., id)| self.def(id)).collect()
    }
}

fn rank(name: &str, needle: &str) -> Option<u8> {
    if name == needle {
        Some(0)
    } else if name.starts_with(needle) {
        Some(1)
    } else if name.contains(needle) {
        Some(2)
    } else {
        let mut rest = name.chars();
        needle.chars().all(|c| rest.any(|n| n == c)).then_some(3)
    }
}
