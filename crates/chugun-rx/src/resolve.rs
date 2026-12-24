//! Resolution sites shared by the table builder and the probe: a span of an identifier
//! and the definition that rustc resolved it to.

use rustc_hir::def::{DefKind, Res};
use rustc_hir::def_id::DefId;
use rustc_hir::{self as hir, ExprKind, HirId, PatKind};
use rustc_middle::ty::{TyCtxt, TypeckResults};
use rustc_span::Span;
use rustc_span::hygiene::{ExpnKind, MacroKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Def(DefId),
    Local(HirId),
}

pub fn res_target(tcx: TyCtxt<'_>, res: Res) -> Option<Target> {
    match res {
        Res::Def(DefKind::Ctor(..), did) => Some(Target::Def(tcx.parent(did))),
        Res::Def(_, did) => Some(Target::Def(did)),
        Res::Local(id) => Some(Target::Local(id)),
        _ => None,
    }
}

pub fn path_sites(tcx: TyCtxt<'_>, path: &hir::Path<'_, Res>) -> Vec<(Span, Target)> {
    path.segments
        .iter()
        .filter_map(|s| Some((s.ident.span, res_target(tcx, s.res)?)))
        .collect()
}

fn use_path_sites(tcx: TyCtxt<'_>, prefix: &hir::UsePath<'_>, stem: bool) -> Vec<(Span, Target)> {
    let mut out = Vec::new();
    let segments = prefix.segments;
    for (i, segment) in segments.iter().enumerate() {
        let last = i + 1 == segments.len();
        let mut found: Vec<Target> = res_target(tcx, segment.res).into_iter().collect();
        if last && found.is_empty() && !stem {
            found = [prefix.res.type_ns, prefix.res.value_ns, prefix.res.macro_ns]
                .into_iter()
                .flatten()
                .filter_map(|r| res_target(tcx, r))
                .collect();
        }
        out.extend(found.into_iter().map(|t| (segment.ident.span, t)));
    }
    out
}

#[cfg(rx_use_tree)]
fn tree_sites(tcx: TyCtxt<'_>, tree: &hir::UseTree<'_>) -> Vec<(Span, Target)> {
    let nested = matches!(tree.kind, hir::UseKind::Nested { .. });
    let mut out = use_path_sites(tcx, tree.prefix, nested);
    if let hir::UseKind::Nested { items } = tree.kind {
        for (item, _, _) in items {
            out.extend(tree_sites(tcx, item));
        }
    }
    out
}

pub fn item_use_sites(tcx: TyCtxt<'_>, kind: &hir::ItemKind<'_>) -> Vec<(Span, Target)> {
    #[cfg(rx_use_tree)]
    if let hir::ItemKind::Use(tree) = kind {
        return tree_sites(tcx, tree);
    }
    #[cfg(not(rx_use_tree))]
    if let hir::ItemKind::Use(path, use_kind) = kind {
        return use_path_sites(tcx, path, matches!(use_kind, hir::UseKind::ListStem));
    }
    let _ = (tcx, kind);
    Vec::new()
}

fn adt_field(
    tcx: TyCtxt<'_>,
    typeck: &TypeckResults<'_>,
    adt_ty: rustc_middle::ty::Ty<'_>,
    variant_res: Option<Res>,
    field: HirId,
) -> Option<Target> {
    let adt = adt_ty.peel_refs().ty_adt_def()?;
    let variant = match variant_res {
        Some(res) => adt.variant_of_res(res),
        None => adt.non_enum_variant(),
    };
    let index = typeck.field_index(field);
    let _ = tcx;
    Some(Target::Def(variant.fields.get(index)?.did))
}

pub fn expr_sites<'tcx>(
    tcx: TyCtxt<'tcx>,
    typeck: &TypeckResults<'tcx>,
    expr: &hir::Expr<'tcx>,
) -> Vec<(Span, Target)> {
    let mut out = Vec::new();
    match &expr.kind {
        ExprKind::MethodCall(segment, ..)
        | ExprKind::Path(hir::QPath::TypeRelative(_, segment)) => {
            if let Some(did) = typeck.type_dependent_def_id(expr.hir_id) {
                out.push((segment.ident.span, Target::Def(did)));
            }
        }
        ExprKind::Field(base, ident) => {
            let ty = typeck.expr_ty_adjusted(base);
            if let Some(target) = adt_field(tcx, typeck, ty, None, expr.hir_id) {
                out.push((ident.span, target));
            }
        }
        ExprKind::Struct(qpath, fields, _) => {
            let res = typeck.qpath_res(qpath, expr.hir_id);
            let ty = typeck.expr_ty(expr);
            for field in *fields {
                if let Some(target) = adt_field(tcx, typeck, ty, Some(res), field.hir_id) {
                    out.push((field.ident.span, target));
                }
            }
        }
        _ => {}
    }
    out
}

pub fn pat_sites<'tcx>(
    tcx: TyCtxt<'tcx>,
    typeck: &TypeckResults<'tcx>,
    pat: &hir::Pat<'tcx>,
) -> Vec<(Span, Target)> {
    let mut out = Vec::new();
    match &pat.kind {
        PatKind::Binding(_, id, ident, _) => out.push((ident.span, Target::Local(*id))),
        PatKind::Struct(qpath, fields, _) => {
            let res = typeck.qpath_res(qpath, pat.hir_id);
            if let Some(ty) = typeck.node_type_opt(pat.hir_id) {
                for field in *fields {
                    if let Some(target) = adt_field(tcx, typeck, ty, Some(res), field.hir_id) {
                        out.push((field.ident.span, target));
                    }
                }
            }
        }
        _ => {}
    }
    out
}

pub fn macro_call_site(span: Span) -> Option<(Span, MacroKind)> {
    let mut kind = None;
    let mut site = span;
    while site.from_expansion() {
        let data = site.ctxt().outer_expn_data();
        if let ExpnKind::Macro(k, _) = data.kind {
            kind = Some(k);
        }
        site = data.call_site;
    }
    kind.map(|k| (site, k))
}

/// A resolution site is an identifier token. Derive output reuses the span of a whole field
/// for its field accesses, and such a span names no token.
pub fn is_ident_span(tcx: TyCtxt<'_>, span: Span) -> bool {
    tcx.sess
        .source_map()
        .span_to_snippet(span)
        .is_ok_and(|text| {
            let text = text.strip_prefix("r#").unwrap_or(&text);
            !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || c == '_')
        })
}
