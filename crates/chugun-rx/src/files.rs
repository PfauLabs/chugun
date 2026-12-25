use std::collections::HashMap;
use std::fs;
use std::path::Path;

use chugun_facts::model::FileRow;
use rustc_span::source_map::SourceMap;
use rustc_span::{FileName, Span};

pub struct Files<'a> {
    map: &'a SourceMap,
    index: HashMap<u32, u32>,
    paths: Vec<String>,
}

pub struct Loc {
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
}

impl<'a> Files<'a> {
    pub fn new(map: &'a SourceMap) -> Self {
        Self {
            map,
            index: HashMap::new(),
            paths: Vec::new(),
        }
    }

    pub fn path_of(file: &rustc_span::SourceFile) -> Option<String> {
        match &file.name {
            FileName::Real(real) => Some(real.local_path()?.display().to_string()),
            _ => None,
        }
    }

    pub fn loc(&mut self, span: Span) -> Option<Loc> {
        if span.is_dummy() || span.from_expansion() {
            return None;
        }
        let lo = self.map.lookup_byte_offset(span.lo());
        let hi = self.map.lookup_byte_offset(span.hi());
        if lo.sf.start_pos != hi.sf.start_pos {
            return None;
        }
        let path = Self::path_of(&lo.sf)?;
        let next = u32::try_from(self.paths.len()).ok()?;
        let file = *self.index.entry(lo.sf.start_pos.0).or_insert_with(|| next);
        if file == next {
            self.paths.push(path);
        }
        Some(Loc {
            file,
            lo: lo.pos.0,
            hi: hi.pos.0,
        })
    }

    /// A row for each file that a location named, in the order of their numbers.
    pub fn into_rows(self, cwd: &Path) -> Vec<FileRow> {
        let row = |path: String| {
            let bytes = fs::read(&path).ok();
            FileRow {
                digest: bytes.as_deref().map_or([0; 32], crate::sha),
                len: bytes
                    .as_ref()
                    .map_or(0, |b| u32::try_from(b.len()).unwrap_or(u32::MAX)),
                external: bytes.is_none() || is_external(&path, cwd),
                path,
            }
        };
        self.paths.into_iter().map(row).collect()
    }
}

fn is_external(path: &str, cwd: &Path) -> bool {
    let path = Path::new(path);
    path.is_absolute() && !path.starts_with(cwd)
}
