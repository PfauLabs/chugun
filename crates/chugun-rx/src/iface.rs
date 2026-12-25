use chugun_facts::model::{DefKind, IfaceField, IfaceItem, NONE, Names, iface_flags};
#[cfg(rx_attr_ir)]
use rustc_attr_ir::find_attr;
use rustc_hir::def_id::DefId;
#[cfg(not(rx_attr_ir))]
use rustc_hir::find_attr;
use rustc_middle::ty::{self, TyCtxt};

use crate::keys::{def_key, kind_of, type_text, vis_of};

fn fields(tcx: TyCtxt<'_>, names: &mut Names, variant: &ty::VariantDef) -> Vec<IfaceField> {
    variant
        .fields
        .iter()
        .map(|f| IfaceField {
            name: names.intern(f.name.as_str()),
            ty: names.intern(&type_text(tcx.type_of(f.did).skip_binder())),
        })
        .collect()
}

fn flags(tcx: TyCtxt<'_>, did: DefId, kind: DefKind) -> u8 {
    let mut out = 0;
    if find_attr!(tcx, did, MustUse { .. }) {
        out |= iface_flags::MUST_USE;
    }
    if tcx.lookup_deprecation(did).is_some() {
        out |= iface_flags::DEPRECATED;
    }
    if matches!(kind, DefKind::Struct | DefKind::Enum | DefKind::Union) {
        let adt = tcx.adt_def(did);
        if adt.is_variant_list_non_exhaustive() {
            out |= iface_flags::NON_EXHAUSTIVE;
        }
    }
    if tcx.is_doc_hidden(did) {
        out |= iface_flags::DOC_HIDDEN;
    }
    out
}

pub fn build(tcx: TyCtxt<'_>, names: &mut Names) -> Vec<IfaceItem> {
    let mut out = Vec::new();
    for local in tcx.hir_crate_items(()).definitions() {
        let did = local.to_def_id();
        let Some(kind) = kind_of(tcx, did) else {
            continue;
        };
        if matches!(kind, DefKind::Local | DefKind::TyParam | DefKind::Other) {
            continue;
        }
        let sig = match kind {
            DefKind::Fn | DefKind::Method => Some(type_text_sig(tcx, did)),
            DefKind::TyAlias
            | DefKind::Const
            | DefKind::Static
            | DefKind::Field
            | DefKind::AssocTy
            | DefKind::Impl => Some(type_text(tcx.type_of(did).skip_binder())),
            _ => None,
        };
        let shape = match kind {
            DefKind::Struct | DefKind::Union => {
                fields(tcx, names, tcx.adt_def(did).non_enum_variant())
            }
            DefKind::Variant => {
                let variant = tcx.adt_def(tcx.parent(did)).variant_with_id(did);
                fields(tcx, names, variant)
            }
            _ => Vec::new(),
        };
        let key = names.intern(&def_key(tcx, did));
        let sig = sig.map_or(NONE, |s| names.intern(&s));
        out.push(IfaceItem {
            key,
            kind,
            vis: vis_of(tcx, did, kind),
            flags: flags(tcx, did, kind),
            generics: match kind {
                DefKind::Struct
                | DefKind::Enum
                | DefKind::Union
                | DefKind::Trait
                | DefKind::TyAlias
                | DefKind::Fn
                | DefKind::Method
                | DefKind::Impl
                | DefKind::AssocTy
                | DefKind::Const => {
                    u16::try_from(tcx.generics_of(did).own_params.len()).unwrap_or(u16::MAX)
                }
                _ => 0,
            },
            sig,
            fields: shape,
        });
    }
    out
}

fn type_text_sig(tcx: TyCtxt<'_>, did: DefId) -> String {
    crate::keys::render(|| tcx.fn_sig(did).skip_binder().to_string())
}
