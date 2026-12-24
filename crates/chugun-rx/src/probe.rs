use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::Path;

use rustc_hir::intravisit::{self, Visitor};
use rustc_hir::{self as hir, HirId};
use rustc_middle::hir::nested_filter;
use rustc_middle::ty::{TyCtxt, TypeckResults};
use rustc_span::Span;

use crate::files::Files;
use crate::keys::{def_key, local_key, type_text};
use crate::resolve::{
    Target, expr_sites, is_ident_span, item_use_sites, macro_call_site, pat_sites, path_sites,
};

struct Point {
    label: String,
    pos: u32,
    def: Option<(u32, String)>,
    ty: Option<(u32, String)>,
    in_macro: bool,
}

fn contains(span: Span, pos: u32) -> Option<u32> {
    if span.is_dummy() || span.from_expansion() {
        return None;
    }
    (span.lo().0 <= pos && pos < span.hi().0).then(|| span.hi().0 - span.lo().0)
}

struct Probe<'tcx> {
    tcx: TyCtxt<'tcx>,
    typeck: Option<&'tcx TypeckResults<'tcx>>,
    points: Vec<Point>,
}

impl<'tcx> Probe<'tcx> {
    fn site(&mut self, span: Span, target: Target) {
        let tcx = self.tcx;
        if !span.from_expansion() && !is_ident_span(tcx, span) {
            return;
        }
        for p in &mut self.points {
            let Some(len) = contains(span, p.pos) else {
                continue;
            };
            if p.def.as_ref().is_none_or(|(l, _)| len <= *l) {
                let key = match target {
                    Target::Def(d) => def_key(tcx, d),
                    Target::Local(h) => local_key(tcx, h),
                };
                p.def = Some((len, key));
            }
        }
    }

    fn define(&mut self, local: rustc_hir::def_id::LocalDefId) {
        if let Some(span) = self.tcx.def_ident_span(local) {
            self.site(span, Target::Def(local.to_def_id()));
        }
    }

    fn typed(&mut self, span: Span, ty: Option<rustc_middle::ty::Ty<'tcx>>) {
        for p in &mut self.points {
            if let Some(len) = contains(span, p.pos)
                && let Some(ty) = ty
                && p.ty.as_ref().is_none_or(|(l, _)| len <= *l)
            {
                p.ty = Some((len, type_text(ty)));
            }
        }
    }

    fn expansion(&mut self, span: Span) {
        if let Some((site, _)) = macro_call_site(span) {
            for p in &mut self.points {
                if contains(site, p.pos).is_some() {
                    p.in_macro = true;
                }
            }
        }
    }
}

impl<'tcx> Visitor<'tcx> for Probe<'tcx> {
    type NestedFilter = nested_filter::All;

    fn maybe_tcx(&mut self) -> TyCtxt<'tcx> {
        self.tcx
    }

    fn visit_nested_body(&mut self, id: hir::BodyId) {
        let previous = self.typeck.replace(self.tcx.typeck_body(id));
        let body = self.tcx.hir_body(id);
        self.visit_body(body);
        self.typeck = previous;
    }

    fn visit_item(&mut self, item: &'tcx hir::Item<'tcx>) {
        let tcx = self.tcx;
        for (span, target) in item_use_sites(tcx, &item.kind) {
            self.site(span, target);
        }
        intravisit::walk_item(self, item);
    }

    fn visit_field_def(&mut self, field: &'tcx hir::FieldDef<'tcx>) {
        self.define(field.def_id);
        intravisit::walk_field_def(self, field);
    }

    fn visit_variant(&mut self, variant: &'tcx hir::Variant<'tcx>) {
        self.define(variant.def_id);
        intravisit::walk_variant(self, variant);
    }

    fn visit_generic_param(&mut self, param: &'tcx hir::GenericParam<'tcx>) {
        self.define(param.def_id);
        intravisit::walk_generic_param(self, param);
    }

    fn visit_path(&mut self, path: &hir::Path<'tcx>, _id: HirId) {
        let tcx = self.tcx;
        for (span, target) in path_sites(tcx, path) {
            self.site(span, target);
        }
        intravisit::walk_path(self, path);
    }

    fn visit_expr(&mut self, expr: &'tcx hir::Expr<'tcx>) {
        let tcx = self.tcx;
        self.expansion(expr.span);
        if let Some(typeck) = self.typeck {
            self.typed(expr.span, typeck.expr_ty_opt(expr));
            for (span, target) in expr_sites(tcx, typeck, expr) {
                self.site(span, target);
            }
        }
        intravisit::walk_expr(self, expr);
    }

    fn visit_pat(&mut self, pat: &'tcx hir::Pat<'tcx>) {
        let tcx = self.tcx;
        self.expansion(pat.span);
        if let Some(typeck) = self.typeck {
            self.typed(pat.span, typeck.node_type_opt(pat.hir_id));
            for (span, target) in pat_sites(tcx, typeck, pat) {
                self.site(span, target);
            }
        }
        intravisit::walk_pat(self, pat);
    }
}

fn byte_offset(text: &str, line: usize, col: usize) -> Option<usize> {
    let above = line.checked_sub(1)?;
    let start: usize = text.split_inclusive('\n').take(above).map(str::len).sum();
    let rest = text.get(start..)?;
    let within = rest
        .char_indices()
        .nth(col.checked_sub(1)?)
        .map_or(rest.len(), |(i, _)| i);
    Some(start + within)
}

pub fn run(tcx: TyCtxt<'_>, input: &Path, output: &Path) -> std::io::Result<()> {
    let spec = fs::read_to_string(input)?;
    let map = tcx.sess.source_map();
    let mut points = Vec::new();
    for line in spec.lines().filter(|l| !l.is_empty()) {
        let mut parts = line.rsplitn(3, ':');
        let col = parts.next().and_then(|c| c.parse::<usize>().ok());
        let row = parts.next().and_then(|c| c.parse::<usize>().ok());
        let path = parts.next();
        let (Some(col), Some(row), Some(path)) = (col, row, path) else {
            continue;
        };
        let found = map
            .files()
            .iter()
            .find(|f| Files::path_of(f).is_some_and(|p| p == path))
            .cloned();
        let Some(file) = found else { continue };
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let Some(offset) = byte_offset(&text, row, col) else {
            continue;
        };
        points.push(Point {
            label: line.to_owned(),
            pos: file.start_pos.0 + u32::try_from(offset).unwrap_or(u32::MAX),
            def: None,
            ty: None,
            in_macro: false,
        });
    }
    let mut probe = Probe {
        tcx,
        typeck: None,
        points,
    };
    for local in tcx.hir_crate_items(()).definitions() {
        if let Some(span) = tcx.def_ident_span(local) {
            probe.site(span, Target::Def(local.to_def_id()));
        }
    }
    tcx.hir_walk_toplevel_module(&mut probe);
    let mut out = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(output)?;
    let mut text = String::new();
    for p in &probe.points {
        let _ = writeln!(
            text,
            "{}\t{}\t{}\tmacro={}",
            p.label,
            p.def.as_ref().map_or("-", |(_, k)| k),
            p.ty.as_ref().map_or("-", |(_, t)| t),
            u8::from(p.in_macro)
        );
    }
    out.write_all(text.as_bytes())?;
    Ok(())
}
