use std::collections::BTreeMap;
use std::fmt::Write;

use chugun_facts::model::{AbiKind, Instance, InstanceKind, LayoutRow, Names, instance_flags};
use rustc_abi::BackendRepr;
use rustc_hir::def_id::LOCAL_CRATE;
use rustc_middle::mir::Body;
use rustc_middle::mono::MonoItem;
use rustc_middle::ty::{self, Ty, TyCtxt, TypeVisitableExt, TypingEnv};
use sha2::{Digest, Sha256};

use crate::keys::{def_key, type_text};

struct Collected {
    instances: Vec<(String, Instance)>,
    layouts: BTreeMap<u32, LayoutRow>,
}

fn kind_of(tcx: TyCtxt<'_>, instance: ty::Instance<'_>) -> InstanceKind {
    match instance.def {
        ty::InstanceKind::Item(did) => {
            if tcx.is_closure_like(did) {
                InstanceKind::Closure
            } else {
                InstanceKind::Fn
            }
        }
        ty::InstanceKind::Intrinsic(_) | ty::InstanceKind::Virtual(..) => InstanceKind::Other,
        ty::InstanceKind::Shim(ty::ShimKind::DropGlue(..)) => InstanceKind::DropGlue,
        _ => InstanceKind::Shim,
    }
}

fn body_digests(
    tcx: TyCtxt<'_>,
    instance: ty::Instance<'_>,
    body: &Body<'_>,
) -> ([u8; 32], [u8; 32]) {
    let map = tcx.sess.source_map();
    let mut text = String::new();
    let mut positions = Sha256::new();
    let _ = write!(text, "{}|", type_text_args(instance));
    for decl in &body.local_decls {
        let _ = write!(text, "{}:{:?};", type_text(decl.ty), decl.mutability);
    }
    let mut note = |span: rustc_span::Span| {
        let loc = map.lookup_char_pos(span.lo());
        positions.update(format!("{:?}:{}:{}\n", loc.file.name, loc.line, loc.col.0));
    };
    for (index, block) in body.basic_blocks.iter_enumerated() {
        let _ = write!(text, "bb{}[", index.as_u32());
        for statement in &block.statements {
            let _ = write!(text, "{:?};", statement.kind);
            note(statement.source_info.span);
        }
        let terminator = block.terminator();
        let _ = write!(text, "{:?}]", terminator.kind);
        note(terminator.source_info.span);
    }
    (
        Sha256::digest(text.as_bytes()).into(),
        positions.finalize().into(),
    )
}

fn type_text_args(instance: ty::Instance<'_>) -> String {
    crate::keys::render(|| format!("{instance}"))
}

fn abi_of(layout: &ty::layout::TyAndLayout<'_>) -> AbiKind {
    if layout.is_uninhabited() {
        return AbiKind::Uninhabited;
    }
    match layout.backend_repr {
        BackendRepr::Scalar(_) => AbiKind::Scalar,
        BackendRepr::ScalarPair { .. } => AbiKind::ScalarPair,
        BackendRepr::SimdVector { .. } => AbiKind::Vector,
        _ => AbiKind::Aggregate,
    }
}

fn layout_row<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>, names: &mut Names) -> Option<LayoutRow> {
    if ty.has_param() || ty.has_non_region_infer() || ty.has_escaping_bound_vars() {
        return None;
    }
    let layout = tcx
        .layout_of(TypingEnv::fully_monomorphized().as_query_input(ty))
        .ok()?;
    Some(LayoutRow {
        ty: names.intern(&type_text(ty)),
        size: layout.size.bytes(),
        align: layout.align.abi.bytes(),
        abi: abi_of(&layout),
    })
}

fn collect(tcx: TyCtxt<'_>, names: &mut Names) -> Collected {
    let exported = tcx.reachable_non_generics(LOCAL_CRATE);
    let mut out = Collected {
        instances: Vec::new(),
        layouts: BTreeMap::new(),
    };
    let mut items = Vec::new();
    for unit in tcx.collect_and_partition_mono_items(()).codegen_units {
        items.extend(unit.items().keys().copied());
    }
    for item in items {
        match item {
            MonoItem::Fn(instance) => {
                let did = instance.def_id();
                let symbol = tcx.symbol_name(instance).name.to_string();
                let body = tcx.instance_mir(instance.def);
                let (digest, positions) = body_digests(tcx, instance, body);
                let mut flags = 0;
                if exported.contains_key(&did) {
                    flags |= instance_flags::EXPORTED;
                }
                if did.is_local() && tcx.cross_crate_inlinable(did) {
                    flags |= instance_flags::CROSS_CRATE_INLINABLE;
                }
                let fn_ty = instance.ty(tcx, TypingEnv::fully_monomorphized());
                let abi = match fn_ty.kind() {
                    ty::FnDef(..) | ty::FnPtr(..) => {
                        let sig = tcx.instantiate_bound_regions_with_erased(fn_ty.fn_sig(tcx));
                        for ty in sig.inputs_and_output {
                            if let Some(row) = layout_row(tcx, ty, names) {
                                out.layouts.insert(row.ty, row);
                            }
                        }
                        names.intern(&crate::keys::render(|| sig.to_string()))
                    }
                    _ => chugun_facts::model::NONE,
                };
                let statements = body
                    .basic_blocks
                    .iter()
                    .map(|b| b.statements.len() + 1)
                    .sum::<usize>();
                out.instances.push((
                    symbol.clone(),
                    Instance {
                        def: names.intern(&def_key(tcx, did)),
                        symbol: names.intern(&symbol),
                        kind: kind_of(tcx, instance),
                        flags,
                        abi,
                        body: digest,
                        positions,
                        blocks: u32::try_from(body.basic_blocks.len()).unwrap_or(u32::MAX),
                        statements: u32::try_from(statements).unwrap_or(u32::MAX),
                    },
                ));
            }
            MonoItem::Static(did) => {
                let instance = ty::Instance::mono(tcx, did);
                let symbol = tcx.symbol_name(instance).name.to_string();
                out.instances.push((
                    symbol.clone(),
                    Instance {
                        def: names.intern(&def_key(tcx, did)),
                        symbol: names.intern(&symbol),
                        kind: InstanceKind::Static,
                        flags: 0,
                        abi: chugun_facts::model::NONE,
                        body: [0; 32],
                        positions: [0; 32],
                        blocks: 0,
                        statements: 0,
                    },
                ));
                if let Some(row) = layout_row(tcx, tcx.type_of(did).skip_binder(), names) {
                    out.layouts.insert(row.ty, row);
                }
            }
            MonoItem::GlobalAsm(_) => {}
        }
    }
    out.instances.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub fn build(tcx: TyCtxt<'_>, names: &mut Names) -> (Vec<Instance>, Vec<LayoutRow>) {
    let collected = collect(tcx, names);
    (
        collected.instances.into_iter().map(|(_, i)| i).collect(),
        collected.layouts.into_values().collect(),
    )
}
