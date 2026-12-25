use std::path::MAIN_SEPARATOR_STR;

use proptest::prelude::*;

use crate::index::{IndexView, build};
use crate::model::{
    AllocFacts, AllocatorKind, DefKind, DefRow, Facts, FileRow, Header, MacroKind, MacroRow, Names,
    TypeKind, TypeRow, UnitKind, UseKind, UseRow, Vis,
};

const PATH: &str = if cfg!(windows) {
    r"C:\virtual\a.rs"
} else {
    "/virtual/a.rs"
};

struct Builder {
    names: Names,
    facts: Facts,
}

impl Builder {
    fn new() -> Self {
        let facts = Facts {
            header: Header {
                toolchain: "t".into(),
                producer: "p".into(),
                crate_name: "c".into(),
                unit: UnitKind::Lib,
                sections: 1,
                cwd: "/".into(),
                argv: Vec::new(),
            },
            files: vec![FileRow {
                path: PATH.into(),
                digest: [7; 32],
                len: 1000,
                external: false,
            }],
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
        };
        Self {
            names: Names::default(),
            facts,
        }
    }

    fn def(&mut self, key: &str, name: &str, kind: DefKind, lo: u32, hi: u32) {
        let (key, name) = (self.names.intern(key), self.names.intern(name));
        self.facts.defs.push(DefRow {
            key,
            name,
            kind,
            vis: Vis::Public,
            file: 0,
            lo,
            hi,
        });
    }

    fn usage(&mut self, key: &str, kind: UseKind, lo: u32, hi: u32) {
        let key_id = self.names.intern(key);
        let def = if let Some(at) = self.facts.defs.iter().position(|d| d.key == key_id) {
            at
        } else {
            self.def(key, key.rsplit("::").next().unwrap(), DefKind::Other, 0, 0);
            self.facts.defs.last_mut().unwrap().file = crate::model::NONE;
            self.facts.defs.len() - 1
        };
        let def = u32::try_from(def).unwrap();
        self.facts.uses.push(UseRow {
            file: 0,
            lo,
            hi,
            def,
            kind,
        });
    }

    fn typed(&mut self, ty: &str, lo: u32, hi: u32) {
        let ty = self.names.intern(ty);
        self.facts.types.push(TypeRow {
            file: 0,
            lo,
            hi,
            ty,
            kind: TypeKind::Expr,
        });
    }

    fn done(mut self) -> Facts {
        self.facts.names = self.names.into_table().unwrap();
        self.facts
    }
}

fn view(units: &[Facts]) -> IndexView<Vec<u8>> {
    IndexView::open(build(units).unwrap()).expect("a built index opens")
}

#[test]
fn known_answers_and_twin_units_collapse() {
    let mut b = Builder::new();
    b.def("c::Store", "Store", DefKind::Struct, 10, 15);
    b.def("c::Store::open", "open", DefKind::Method, 40, 44);
    b.def("c::x#1", "x", DefKind::Local, 60, 61);
    b.usage("c::Store::open", UseKind::Call, 100, 104);
    b.usage("c::Store", UseKind::Read, 90, 95);
    b.usage("c::x#1", UseKind::Write, 120, 121);
    b.usage("std::vec::Vec", UseKind::Read, 130, 133);
    b.typed("c::Store", 90, 110);
    b.typed("&str", 96, 99);
    b.typed("u32", 120, 125);
    b.facts.macros.push(MacroRow {
        file: 0,
        lo: 200,
        hi: 220,
        kind: MacroKind::Bang,
        suppressed: 3,
    });
    let unit = b.done();
    let index = view(&[unit.clone(), unit]);

    let open = index.def_by_key("c::Store::open").unwrap().unwrap();
    assert_eq!(index.def(open).unwrap().name, "open");
    let refs = index.refs(open).unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!((refs[0].lo, refs[0].kind), (100, UseKind::Call));

    let file = index.file_by_path(PATH).unwrap().unwrap();
    assert_eq!(index.uses_at(file, 102).unwrap().len(), 1);
    assert_eq!(index.uses_at(file, 104).unwrap(), []);
    assert_eq!(index.defs_at(file, 41).unwrap()[0].key, "c::Store::open");
    assert_eq!(index.type_at(file, 97).unwrap().unwrap().ty, "&str");
    assert_eq!(index.type_at(file, 92).unwrap().unwrap().ty, "c::Store");
    assert!(index.type_at(file, 300).unwrap().is_none());
    assert_eq!(index.macro_at(file, 210).unwrap().unwrap().suppressed, 3);
    assert!(index.macro_at(file, 220).unwrap().is_none());

    let names: Vec<String> = index
        .symbols("sto", 10)
        .unwrap()
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(names, ["Store"]);
    assert_eq!(index.symbols("opn", 10).unwrap()[0].name, "open");
    assert_eq!(index.symbols("x", 10).unwrap(), []);
    assert_eq!(index.def_count(), 4);
}

#[test]
fn a_damaged_index_is_refused() {
    let mut b = Builder::new();
    b.def("c::A", "A", DefKind::Struct, 1, 2);
    let bytes = build(&[b.done()]).unwrap();
    for cut in [0, 3, 12, bytes.len() - 1] {
        assert!(IndexView::open(bytes[..cut].to_vec()).is_err());
    }
    let mut bad = bytes.clone();
    bad[0] ^= 1;
    assert!(IndexView::open(bad).is_err());
}

fn nested_spans(bits: &[bool]) -> Vec<(u32, u32)> {
    let mut spans = Vec::new();
    let mut open: Vec<(usize, usize)> = Vec::new();
    for (pos, bit) in bits.iter().enumerate() {
        if *bit || open.is_empty() {
            open.push((pos, spans.len()));
            spans.push((u32::try_from(pos).unwrap(), 0));
        } else if let Some((_, at)) = open.pop() {
            spans[at].1 = u32::try_from(pos).unwrap();
        }
    }
    let end = bits.len();
    while let Some((_, at)) = open.pop() {
        spans[at].1 = u32::try_from(end).unwrap();
    }
    spans
}

proptest! {
    #[test]
    fn type_at_is_the_smallest_span_that_holds_the_offset(
        bits in proptest::collection::vec(any::<bool>(), 1..60),
        offsets in proptest::collection::vec(0u32..70, 1..20),
    ) {
        let spans = nested_spans(&bits);
        let mut b = Builder::new();
        for (i, (lo, hi)) in spans.iter().enumerate() {
            b.typed(&format!("t{i}"), *lo, *hi);
        }
        let index = view(&[b.done()]);
        let file = index.file_by_path(PATH).unwrap().unwrap();
        for offset in offsets {
            let want = spans
                .iter()
                .enumerate()
                .filter(|(_, (lo, hi))| *lo <= offset && offset < *hi)
                .min_by_key(|(_, (lo, hi))| hi - lo)
                .map(|(i, _)| format!("t{i}"));
            let got = index.type_at(file, offset).unwrap().map(|t| t.ty);
            prop_assert_eq!(got, want);
        }
    }

    #[test]
    fn refs_and_uses_match_a_scan(
        rows in proptest::collection::vec((0u32..6, 0u8..5), 0..30),
        offset in 0u32..130,
    ) {
        let mut b = Builder::new();
        let kinds = [UseKind::Read, UseKind::Write, UseKind::Call, UseKind::Impl, UseKind::Import];
        let mut want = std::collections::BTreeSet::new();
        for (i, (def, kind)) in rows.iter().enumerate() {
            let lo = u32::try_from(i).unwrap() * 4;
            b.usage(&format!("c::d{def}"), kinds[*kind as usize], lo, lo + 3);
            want.insert((format!("c::d{def}"), lo, kinds[*kind as usize]));
        }
        let index = view(&[b.done()]);
        let file = index.file_by_path(PATH).unwrap().unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for id in 0..index.def_count() {
            let key = index.def(id).unwrap().key;
            for u in index.refs(id).unwrap() {
                seen.insert((key.clone(), u.lo, u.kind));
            }
        }
        prop_assert_eq!(seen, want.clone());
        let at: Vec<_> = index.uses_at(file, offset).unwrap();
        let expect: Vec<_> = want.iter().filter(|(_, lo, _)| *lo <= offset && offset < lo + 3).collect();
        prop_assert_eq!(at.len(), expect.len());
    }
}

#[test]
fn files_are_found_when_component_order_differs_from_byte_order() {
    let unit = |path: &str| {
        let mut b = Builder::new();
        b.facts.files[0].path = path.into();
        b.def("c::A", "A", DefKind::Struct, 1, 2);
        b.done()
    };
    let root = if cfg!(windows) { "C:" } else { "" };
    let paths = ["/v/a/x.rs", "/v/a-b/x.rs", "/v/a.rs"];
    let paths = paths.map(|path| format!("{root}{path}").replace('/', MAIN_SEPARATOR_STR));
    let index = view(&paths.each_ref().map(|path| unit(path)));
    for path in &paths {
        assert!(index.file_by_path(path).unwrap().is_some(), "{path}");
    }
}
