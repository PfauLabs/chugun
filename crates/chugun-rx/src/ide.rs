use std::mem;

use chugun_facts::codec::TooLong;
use chugun_facts::model::{
    DefKind, DefRow, Facts, ImplRow, MacroKind, MacroRow, NONE, Names, TypeKind, TypeRow, UseKind,
    UseRow, Vis,
};
use rustc_hir::intravisit::{self, Visitor};
use rustc_hir::{self as hir, ExprKind, HirId, ItemKind, PatKind};
use rustc_middle::hir::nested_filter;
use rustc_middle::ty::{TyCtxt, TypeckResults};
use rustc_span::Span;
use rustc_span::hygiene::MacroKind as RMacro;

use crate::files::Files;
use crate::keys::{def_key, kind_of, local_key, type_text, vis_of};
use crate::resolve::{
    Target, expr_sites, is_ident_span, item_use_sites, macro_call_site, pat_sites, path_sites,
};
use crate::table::Table;

pub struct Ide<'tcx, 'f> {
    tcx: TyCtxt<'tcx>,
    typeck: Option<&'tcx TypeckResults<'tcx>>,
    pub files: &'f mut Files<'tcx>,
    pub names: &'f mut Names,
    defs: Table<Target, DefRow>,
    uses: Vec<UseRow>,
    types: Table<(u32, u32, u32), TypeRow>,
    impls: Vec<ImplRow>,
    macros: Table<(u32, u32, u32), MacroRow>,
    ctx: UseKind,
    impl_header: Option<HirId>,
}

impl<'tcx, 'f> Ide<'tcx, 'f> {
    pub fn new(tcx: TyCtxt<'tcx>, files: &'f mut Files<'tcx>, names: &'f mut Names) -> Self {
        Self {
            tcx,
            typeck: None,
            files,
            names,
            defs: Table::new(),
            uses: Vec::new(),
            types: Table::new(),
            impls: Vec::new(),
            macros: Table::new(),
            ctx: UseKind::Read,
            impl_header: None,
        }
    }

    pub fn run(&mut self) {
        let tcx = self.tcx;
        for local in tcx.hir_crate_items(()).definitions() {
            self.ensure(Target::Def(local.to_def_id()));
        }
        tcx.hir_walk_toplevel_module(self);
    }

    /// Moves the rows into `facts`.
    ///
    /// # Errors
    /// Returns an error when a table has too many rows.
    pub fn finish(self, facts: &mut Facts) -> Result<(), TooLong> {
        facts.defs = self.defs.into_rows()?;
        facts.uses = self.uses;
        facts.types = self.types.into_rows()?;
        facts.impls = self.impls;
        facts.macros = self.macros.into_rows()?;
        Ok(())
    }

    fn def(&mut self, target: Target) -> (u32, &mut DefRow) {
        let tcx = self.tcx;
        self.defs
            .row(target, || describe(tcx, target, self.files, self.names))
    }

    fn ensure(&mut self, target: Target) -> u32 {
        let (row, _) = self.def(target);
        row
    }

    fn set_span(&mut self, target: Target, span: Span) {
        let loc = self.files.loc(span);
        let (_, row) = self.def(target);
        if let Some(loc) = loc {
            row.file = loc.file;
            row.lo = loc.lo;
            row.hi = loc.hi;
        }
    }

    fn note_macro(&mut self, span: Span) {
        let Some((site, kind)) = macro_call_site(span) else {
            return;
        };
        let Some(loc) = self.files.loc(site) else {
            return;
        };
        let kind = match kind {
            RMacro::Bang => MacroKind::Bang,
            RMacro::Attr => MacroKind::Attr,
            RMacro::Derive => MacroKind::Derive,
        };
        let new = MacroRow {
            file: loc.file,
            lo: loc.lo,
            hi: loc.hi,
            kind,
            suppressed: 0,
        };
        let (_, row) = self.macros.row((loc.file, loc.lo, loc.hi), || new);
        row.suppressed += 1;
    }

    fn record_use(&mut self, span: Span, target: Target, kind: UseKind) {
        if !span.from_expansion() && !is_ident_span(self.tcx, span) {
            return;
        }
        let Some(loc) = self.files.loc(span) else {
            self.note_macro(span);
            return;
        };
        let def = self.ensure(target);
        self.uses.push(UseRow {
            file: loc.file,
            lo: loc.lo,
            hi: loc.hi,
            def,
            kind,
        });
    }

    fn record_type(&mut self, span: Span, ty: Option<rustc_middle::ty::Ty<'tcx>>, kind: TypeKind) {
        let Some(loc) = self.files.loc(span) else {
            self.note_macro(span);
            return;
        };
        let Some(ty) = ty else { return };
        let new = || TypeRow {
            file: loc.file,
            lo: loc.lo,
            hi: loc.hi,
            ty: NONE,
            kind,
        };
        let (_, row) = self.types.row((loc.file, loc.lo, loc.hi), new);
        row.ty = self.names.intern(&type_text(ty));
        row.kind = kind;
    }

    fn trait_name(&mut self, item: &hir::Item<'tcx>) -> u32 {
        let tcx = self.tcx;
        let did = item.owner_id.def_id.to_def_id();
        match tcx.impl_opt_trait_ref(did) {
            Some(r) => {
                let text = def_key(tcx, r.skip_binder().def_id);
                self.names.intern(&text)
            }
            None => NONE,
        }
    }
}

fn describe(tcx: TyCtxt<'_>, target: Target, files: &mut Files<'_>, names: &mut Names) -> DefRow {
    let (key, name, kind, vis, span) = match target {
        Target::Def(did) => {
            let kind = kind_of(tcx, did).unwrap_or(DefKind::Other);
            let name = tcx
                .opt_item_name(did)
                .map_or_else(|| tcx.crate_name(did.krate).to_string(), |n| n.to_string());
            (
                def_key(tcx, did),
                name,
                kind,
                vis_of(tcx, did, kind),
                tcx.def_ident_span(did).filter(|s| is_ident_span(tcx, *s)),
            )
        }
        Target::Local(id) => (
            local_key(tcx, id),
            tcx.hir_name(id).to_string(),
            DefKind::Local,
            Vis::Private,
            None,
        ),
    };
    let loc = span.and_then(|s| files.loc(s));
    DefRow {
        key: names.intern(&key),
        name: names.intern(&name),
        kind,
        vis,
        file: loc.as_ref().map_or(NONE, |l| l.file),
        lo: loc.as_ref().map_or(0, |l| l.lo),
        hi: loc.as_ref().map_or(0, |l| l.hi),
    }
}

impl<'tcx> Visitor<'tcx> for Ide<'tcx, '_> {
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
            self.record_use(span, target, UseKind::Import);
        }
        if matches!(item.kind, ItemKind::Use(..)) {
            return;
        }
        if let ItemKind::Impl(imp) = &item.kind {
            self.impl_header = imp.of_trait.map(|h| h.trait_ref.hir_ref_id);
            let did = item.owner_id.def_id.to_def_id();
            let def = self.ensure(Target::Def(did));
            let trait_ref = self.trait_name(item);
            let self_ty = type_text(tcx.type_of(did).skip_binder());
            let self_ty = self.names.intern(&self_ty);
            if let Some(loc) = self.files.loc(tcx.def_span(did)) {
                self.impls.push(ImplRow {
                    def,
                    trait_ref,
                    self_ty,
                    file: loc.file,
                    lo: loc.lo,
                    hi: loc.hi,
                });
            }
        }
        intravisit::walk_item(self, item);
    }

    fn visit_field_def(&mut self, field: &'tcx hir::FieldDef<'tcx>) {
        self.ensure(Target::Def(field.def_id.to_def_id()));
        intravisit::walk_field_def(self, field);
    }

    fn visit_variant(&mut self, variant: &'tcx hir::Variant<'tcx>) {
        self.ensure(Target::Def(variant.def_id.to_def_id()));
        intravisit::walk_variant(self, variant);
    }

    fn visit_generic_param(&mut self, param: &'tcx hir::GenericParam<'tcx>) {
        self.ensure(Target::Def(param.def_id.to_def_id()));
        intravisit::walk_generic_param(self, param);
    }

    fn visit_path(&mut self, path: &hir::Path<'tcx>, id: HirId) {
        let tcx = self.tcx;
        let mut last = mem::replace(&mut self.ctx, UseKind::Read);
        if self.impl_header == Some(id) {
            last = UseKind::Impl;
        }
        let count = path.segments.len();
        for (i, (span, target)) in path_sites(tcx, path).into_iter().enumerate() {
            let kind = if i + 1 == count { last } else { UseKind::Read };
            self.record_use(span, target, kind);
        }
        intravisit::walk_path(self, path);
    }

    fn visit_expr(&mut self, expr: &'tcx hir::Expr<'tcx>) {
        let tcx = self.tcx;
        let ctx = mem::replace(&mut self.ctx, UseKind::Read);
        if let Some(typeck) = self.typeck {
            self.record_type(expr.span, typeck.expr_ty_opt(expr), TypeKind::Expr);
            for (span, target) in expr_sites(tcx, typeck, expr) {
                let kind = match &expr.kind {
                    ExprKind::MethodCall(..) => UseKind::Call,
                    _ => ctx,
                };
                self.record_use(span, target, kind);
            }
        }
        match &expr.kind {
            ExprKind::Call(callee, args) => {
                self.ctx = UseKind::Call;
                self.visit_expr(callee);
                for arg in *args {
                    self.visit_expr(arg);
                }
            }
            ExprKind::Assign(lhs, rhs, _) | ExprKind::AssignOp(_, lhs, rhs) => {
                self.ctx = UseKind::Write;
                self.visit_expr(lhs);
                self.visit_expr(rhs);
            }
            ExprKind::Path(hir::QPath::Resolved(None, _)) => {
                self.ctx = ctx;
                intravisit::walk_expr(self, expr);
            }
            _ => intravisit::walk_expr(self, expr),
        }
        self.ctx = UseKind::Read;
    }

    fn visit_pat(&mut self, pat: &'tcx hir::Pat<'tcx>) {
        let tcx = self.tcx;
        if let Some(typeck) = self.typeck {
            self.record_type(pat.span, typeck.node_type_opt(pat.hir_id), TypeKind::Pat);
            for (span, target) in pat_sites(tcx, typeck, pat) {
                let binding = matches!(pat.kind, PatKind::Binding(..));
                let (_, row) = self.def(target);
                if binding && row.file == NONE {
                    self.set_span(target, span);
                } else {
                    self.record_use(span, target, UseKind::Read);
                }
            }
        }
        intravisit::walk_pat(self, pat);
    }
}
