//! The fact tables that `chugun-rx` writes for one rustc call. Nothing here names a rustc
//! type. Rows hold ids of the `names` table, never strings, and spans are byte ranges of
//! a file of the `files` table.

use crate::codec::{Codec, DecodeError, Reader, TooLong, count32, struct_codec};

pub const MAGIC: [u8; 4] = *b"CRXF";
pub const FORMAT: u32 = 1;
pub const NONE: u32 = u32::MAX;

macro_rules! tag_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $value:expr => $text:expr),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name { $($variant = $value),* }

        impl $name {
            #[must_use]
            pub fn text(self) -> &'static str {
                match self { $(Self::$variant => $text),* }
            }
        }

        impl Codec for $name {
            fn put(&self, out: &mut Vec<u8>) -> Result<(), TooLong> {
                out.push(*self as u8);
                Ok(())
            }

            fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                match u8::get(r)? {
                    $($value => Ok(Self::$variant),)*
                    _ => Err(DecodeError::BadTag),
                }
            }
        }
    };
}

tag_enum!(DefKind {
    Mod = 0 => "mod",
    Struct = 1 => "struct",
    Enum = 2 => "enum",
    Union = 3 => "union",
    Trait = 4 => "trait",
    TyAlias = 5 => "type",
    Fn = 6 => "fn",
    Method = 7 => "method",
    Const = 8 => "const",
    Static = 9 => "static",
    Field = 10 => "field",
    Variant = 11 => "variant",
    Impl = 12 => "impl",
    Macro = 13 => "macro",
    Local = 14 => "local",
    TyParam = 15 => "type-param",
    AssocTy = 16 => "assoc-type",
    Other = 17 => "other",
});

tag_enum!(Vis {
    Public = 0 => "pub",
    Restricted = 1 => "pub(restricted)",
    Private = 2 => "private",
});

tag_enum!(UseKind {
    Read = 0 => "read",
    Write = 1 => "write",
    Call = 2 => "call",
    Impl = 3 => "impl",
    Import = 4 => "import",
});

tag_enum!(TypeKind {
    Expr = 0 => "expr",
    Pat = 1 => "pat",
});

tag_enum!(UnitKind {
    Lib = 0 => "lib",
    Bin = 1 => "bin",
    Test = 2 => "test",
    BuildScript = 3 => "build-script",
    ProcMacro = 4 => "proc-macro",
    Other = 5 => "other",
});

tag_enum!(MacroKind {
    Bang = 0 => "bang",
    Derive = 1 => "derive",
    Attr = 2 => "attr",
});

tag_enum!(InstanceKind {
    Fn = 0 => "fn",
    Closure = 1 => "closure",
    DropGlue = 2 => "drop-glue",
    Shim = 3 => "shim",
    Static = 4 => "static",
    Other = 5 => "other",
});

tag_enum!(AbiKind {
    Uninhabited = 0 => "uninhabited",
    Scalar = 1 => "scalar",
    ScalarPair = 2 => "scalar-pair",
    Vector = 3 => "vector",
    Aggregate = 4 => "aggregate",
});

tag_enum!(ExportLevel {
    C = 0 => "c",
    Rust = 1 => "rust",
});

tag_enum!(AllocatorKind {
    None = 0 => "none",
    Global = 1 => "global",
    Default = 2 => "default",
});

/// Which tables a dump holds. The key of the dump includes it.
pub mod sections {
    pub const IDE: u32 = 1;
    pub const IFACE: u32 = 2;
    pub const KIR: u32 = 4;
    pub const ALLOC: u32 = 8;
    pub const DEFAULT: u32 = IDE | IFACE | ALLOC;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub toolchain: String,
    pub producer: String,
    pub crate_name: String,
    pub unit: UnitKind,
    pub sections: u32,
    pub cwd: String,
    pub argv: Vec<String>,
}
struct_codec!(Header {
    toolchain,
    producer,
    crate_name,
    unit,
    sections,
    cwd,
    argv
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRow {
    pub path: String,
    pub digest: [u8; 32],
    pub len: u32,
    /// A file outside the workspace: the sysroot sources and registry crates. The index
    /// never checks its digest.
    pub external: bool,
}
struct_codec!(FileRow {
    path,
    digest,
    len,
    external
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefRow {
    pub key: u32,
    pub name: u32,
    pub kind: DefKind,
    pub vis: Vis,
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
}
struct_codec!(DefRow {
    key,
    name,
    kind,
    vis,
    file,
    lo,
    hi
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UseRow {
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
    /// Index into the `defs` table.
    pub def: u32,
    pub kind: UseKind,
}
struct_codec!(UseRow {
    file,
    lo,
    hi,
    def,
    kind
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeRow {
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
    pub ty: u32,
    pub kind: TypeKind,
}
struct_codec!(TypeRow {
    file,
    lo,
    hi,
    ty,
    kind
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImplRow {
    /// Index into the `defs` table.
    pub def: u32,
    pub trait_ref: u32,
    pub self_ty: u32,
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
}
struct_codec!(ImplRow {
    def,
    trait_ref,
    self_ty,
    file,
    lo,
    hi
});

/// A macro call site. `suppressed` counts the rows of resolutions and types that its
/// expansion produced and that the tables leave out, because their spans are not tokens
/// of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroRow {
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
    pub kind: MacroKind,
    pub suppressed: u32,
}
struct_codec!(MacroRow {
    file,
    lo,
    hi,
    kind,
    suppressed
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IfaceField {
    pub name: u32,
    pub ty: u32,
}
struct_codec!(IfaceField { name, ty });

/// One item of `IfaceV1`. `sig` is the type of a value item or the signature of a function,
/// printed with full paths. A field list holds the shape of a struct, a union or a variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IfaceItem {
    pub key: u32,
    pub kind: DefKind,
    pub vis: Vis,
    pub flags: u8,
    pub generics: u16,
    pub sig: u32,
    pub fields: Vec<IfaceField>,
}
struct_codec!(IfaceItem {
    key,
    kind,
    vis,
    flags,
    generics,
    sig,
    fields
});

pub mod iface_flags {
    pub const MUST_USE: u8 = 1;
    pub const DEPRECATED: u8 = 2;
    pub const NON_EXHAUSTIVE: u8 = 4;
    pub const DOC_HIDDEN: u8 = 8;
}

pub mod instance_flags {
    pub const EXPORTED: u8 = 1;
    pub const CROSS_CRATE_INLINABLE: u8 = 2;
}

/// A monomorphic instance of the KIR dump. The two digests cover the normalized body and
/// the source positions of its statements. The body digest holds no position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    pub def: u32,
    pub symbol: u32,
    pub kind: InstanceKind,
    pub flags: u8,
    pub abi: u32,
    pub body: [u8; 32],
    pub positions: [u8; 32],
    pub blocks: u32,
    pub statements: u32,
}
struct_codec!(Instance {
    def,
    symbol,
    kind,
    flags,
    abi,
    body,
    positions,
    blocks,
    statements
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutRow {
    pub ty: u32,
    pub size: u64,
    pub align: u64,
    pub abi: AbiKind,
}
struct_codec!(LayoutRow {
    ty,
    size,
    align,
    abi
});

/// A symbol that the crate exports: a non-generic item that rustc marks reachable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedRow {
    pub key: u32,
    pub symbol: u32,
    pub level: ExportLevel,
}
struct_codec!(ExportedRow { key, symbol, level });

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllocFacts {
    pub has_global_allocator: bool,
    pub has_alloc_error_handler: bool,
    pub kind: AllocatorKind,
    pub items: Vec<u32>,
}
struct_codec!(AllocFacts {
    has_global_allocator,
    has_alloc_error_handler,
    kind,
    items
});

/// A file that the call read and that is not a source file: an `--extern` crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputRow {
    pub path: String,
    pub digest: [u8; 32],
}
struct_codec!(InputRow { path, digest });

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub header: Header,
    pub files: Vec<FileRow>,
    pub inputs: Vec<InputRow>,
    pub names: Vec<String>,
    pub defs: Vec<DefRow>,
    pub uses: Vec<UseRow>,
    pub types: Vec<TypeRow>,
    pub impls: Vec<ImplRow>,
    pub macros: Vec<MacroRow>,
    pub iface: Vec<IfaceItem>,
    pub instances: Vec<Instance>,
    pub layouts: Vec<LayoutRow>,
    pub exported: Vec<ExportedRow>,
    pub alloc: AllocFacts,
}

impl Codec for Facts {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), TooLong> {
        out.extend_from_slice(&MAGIC);
        FORMAT.put(out)?;
        self.header.put(out)?;
        self.files.put(out)?;
        self.inputs.put(out)?;
        self.names.put(out)?;
        self.defs.put(out)?;
        self.uses.put(out)?;
        self.types.put(out)?;
        self.impls.put(out)?;
        self.macros.put(out)?;
        self.iface.put(out)?;
        self.instances.put(out)?;
        self.layouts.put(out)?;
        self.exported.put(out)?;
        self.alloc.put(out)
    }

    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        if r.take(4)? != MAGIC {
            return Err(DecodeError::BadMagic);
        }
        if u32::get(r)? != FORMAT {
            return Err(DecodeError::BadVersion);
        }
        Ok(Self {
            header: Codec::get(r)?,
            files: Codec::get(r)?,
            inputs: Codec::get(r)?,
            names: Codec::get(r)?,
            defs: Codec::get(r)?,
            uses: Codec::get(r)?,
            types: Codec::get(r)?,
            impls: Codec::get(r)?,
            macros: Codec::get(r)?,
            iface: Codec::get(r)?,
            instances: Codec::get(r)?,
            layouts: Codec::get(r)?,
            exported: Codec::get(r)?,
            alloc: Codec::get(r)?,
        })
    }
}

/// Builds the `names` table with one entry per distinct string.
#[derive(Default)]
pub struct Names {
    table: Vec<String>,
    ids: std::collections::HashMap<String, u32>,
    full: bool,
}

impl Names {
    /// The id of `text`. A full table gives `NONE`, and `into_table` then returns an error.
    pub fn intern(&mut self, text: &str) -> u32 {
        if let Some(id) = self.ids.get(text) {
            return *id;
        }
        let next = count32(self.table.len()).ok().filter(|id| *id != NONE);
        let Some(id) = next else {
            self.full = true;
            return NONE;
        };
        self.table.push(text.to_owned());
        self.ids.insert(text.to_owned(), id);
        id
    }

    /// # Errors
    /// Returns an error when the table had no id for a name.
    pub fn into_table(self) -> Result<Vec<String>, TooLong> {
        if self.full {
            Err(TooLong)
        } else {
            Ok(self.table)
        }
    }
}

impl Facts {
    /// Facts with no row in any section.
    #[must_use]
    pub fn new(header: Header) -> Self {
        Self {
            header,
            files: Vec::new(),
            inputs: Vec::new(),
            names: Vec::new(),
            defs: Vec::new(),
            uses: Vec::new(),
            types: Vec::new(),
            impls: Vec::new(),
            macros: Vec::new(),
            iface: Vec::new(),
            instances: Vec::new(),
            layouts: Vec::new(),
            exported: Vec::new(),
            alloc: AllocFacts {
                has_global_allocator: false,
                has_alloc_error_handler: false,
                kind: AllocatorKind::None,
                items: Vec::new(),
            },
        }
    }

    #[must_use]
    pub fn name(&self, id: u32) -> &str {
        self.names.get(id as usize).map_or("", String::as_str)
    }
}
