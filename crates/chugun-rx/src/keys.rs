use rustc_hir::HirId;
use rustc_hir::def::DefKind as RDef;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{self, TyCtxt};
use rustc_span::def_id::LocalDefId;

use chugun_facts::model::{DefKind, Vis};

pub fn def_key(tcx: TyCtxt<'_>, did: DefId) -> String {
    let krate = tcx.crate_name(did.krate);
    format!("{krate}{}", tcx.def_path(did).to_string_no_crate_verbose())
}

pub fn local_key(tcx: TyCtxt<'_>, id: HirId) -> String {
    let owner = def_key(tcx, id.owner.def_id.to_def_id());
    format!("{owner}::{}#{}", tcx.hir_name(id), id.local_id.as_u32())
}

#[cfg(rx_const_struct)]
fn is_const(kind: RDef) -> bool {
    matches!(kind, RDef::Const { .. } | RDef::AssocConst { .. })
}

#[cfg(not(rx_const_struct))]
fn is_const(kind: RDef) -> bool {
    matches!(kind, RDef::Const | RDef::AssocConst)
}

pub fn kind_of(tcx: TyCtxt<'_>, did: DefId) -> Option<DefKind> {
    Some(match tcx.def_kind(did) {
        RDef::Mod => DefKind::Mod,
        RDef::Struct => DefKind::Struct,
        RDef::Enum => DefKind::Enum,
        RDef::Union => DefKind::Union,
        RDef::Trait => DefKind::Trait,
        RDef::TyAlias => DefKind::TyAlias,
        RDef::Fn => DefKind::Fn,
        RDef::AssocFn => DefKind::Method,
        k if is_const(k) => DefKind::Const,
        RDef::Static { .. } => DefKind::Static,
        RDef::Field => DefKind::Field,
        RDef::Variant => DefKind::Variant,
        RDef::Impl { .. } => DefKind::Impl,
        RDef::Macro(_) => DefKind::Macro,
        RDef::TyParam => DefKind::TyParam,
        RDef::AssocTy => DefKind::AssocTy,
        RDef::Closure
        | RDef::AnonConst
        | RDef::SyntheticCoroutineBody
        | RDef::GlobalAsm
        | RDef::ExternCrate
        | RDef::Use
        | RDef::LifetimeParam => return None,
        _ => DefKind::Other,
    })
}

pub fn vis_of(tcx: TyCtxt<'_>, did: DefId, kind: DefKind) -> Vis {
    use DefKind as K;
    if !matches!(
        kind,
        K::Mod
            | K::Struct
            | K::Enum
            | K::Union
            | K::Trait
            | K::TyAlias
            | K::Fn
            | K::Method
            | K::Const
            | K::Static
            | K::Field
            | K::Variant
            | K::AssocTy
    ) {
        return Vis::Private;
    }
    match tcx.visibility(did) {
        ty::Visibility::Public => Vis::Public,
        ty::Visibility::Restricted(module) => {
            let local: Option<LocalDefId> = did.as_local();
            match local {
                Some(l) if tcx.parent_module_from_def_id(l).to_def_id() == module.into() => {
                    Vis::Private
                }
                _ => Vis::Restricted,
            }
        }
    }
}

/// Prints with the definition path of each item. Trimmed and visible paths depend on the
/// other crates in scope, so the same type would print in two ways in two units.
pub fn render(print: impl FnOnce() -> String) -> String {
    rustc_middle::ty::print::with_no_trimmed_paths!(
        rustc_middle::ty::print::with_no_visible_paths!(print())
    )
}

pub fn type_text(ty: ty::Ty<'_>) -> String {
    render(|| ty.to_string())
}
