use chugun_facts::model::{AllocFacts, AllocatorKind, ExportLevel, ExportedRow, Names};
use rustc_ast::expand::allocator::AllocatorKind as RKind;
use rustc_hir::def_id::LOCAL_CRATE;
use rustc_middle::middle::exported_symbols::SymbolExportLevel;
use rustc_middle::ty::{Instance, TyCtxt};

use crate::keys::def_key;

pub fn facts(tcx: TyCtxt<'_>, names: &mut Names) -> AllocFacts {
    let global = tcx.has_global_allocator(LOCAL_CRATE);
    let kind = match tcx.allocator_kind(()) {
        None if global => AllocatorKind::Global,
        None => AllocatorKind::None,
        Some(RKind::Default) => AllocatorKind::Default,
        Some(_) => AllocatorKind::Global,
    };
    let shims = [
        "__rust_alloc",
        "__rust_dealloc",
        "__rust_realloc",
        "__rust_alloc_zeroed",
    ];
    let mut items: Vec<u32> = tcx
        .hir_crate_items(())
        .definitions()
        .filter(|d| {
            tcx.opt_item_name(d.to_def_id())
                .is_some_and(|n| shims.contains(&n.as_str()))
        })
        .map(|d| names.intern(&def_key(tcx, d.to_def_id())))
        .collect();
    items.sort_unstable();
    AllocFacts {
        has_global_allocator: global,
        has_alloc_error_handler: tcx.has_alloc_error_handler(LOCAL_CRATE),
        kind,
        items,
    }
}

pub fn exported(tcx: TyCtxt<'_>, names: &mut Names) -> Vec<ExportedRow> {
    tcx.reachable_non_generics(LOCAL_CRATE)
        .items()
        .map(|(did, info)| {
            let symbol = tcx.symbol_name(Instance::mono(tcx, *did)).name.to_string();
            let c = info.level == SymbolExportLevel::C;
            (def_key(tcx, *did), symbol, u8::from(c))
        })
        .into_sorted_stable_ord()
        .into_iter()
        .map(|(key, symbol, c)| ExportedRow {
            key: names.intern(&key),
            symbol: names.intern(&symbol),
            level: if c == 1 {
                ExportLevel::C
            } else {
                ExportLevel::Rust
            },
        })
        .collect()
}
