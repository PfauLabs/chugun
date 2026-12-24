use std::collections::HashMap;
use std::path::Path;

use rustc_span::source_map::SourceMap;
use rustc_span::{FileName, Span};

pub struct Files<'a> {
    map: &'a SourceMap,
    index: HashMap<u32, u32>,
    pub paths: Vec<String>,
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
}

pub fn is_external(path: &str, cwd: &Path) -> bool {
    let path = Path::new(path);
    path.is_absolute() && !path.starts_with(cwd)
}
