use rustc_hir::Expr;
use rustc_hir::def_id::{DefId, LOCAL_CRATE};
use rustc_lint::{LateContext, LintContext};
use std::collections::BTreeMap;

pub(crate) struct ForkScope {
    crates: Vec<String>,
    prefixes: Vec<String>,
    paths: Vec<String>,
}

impl ForkScope {
    pub(crate) fn new() -> Self {
        let mut config: BTreeMap<String, Vec<String>> = dylint_linting::config_or_default("fork");
        Self {
            crates: config.remove("fork_crates").unwrap_or_default(),
            prefixes: config.remove("fork_file_prefixes").unwrap_or_default(),
            paths: config.remove("fork_paths").unwrap_or_default(),
        }
    }

    pub(crate) fn includes(&self, cx: &LateContext<'_>, expr: &Expr<'_>) -> bool {
        if expr.span.from_expansion() {
            return false;
        }
        let Some(path) = cx
            .sess()
            .source_map()
            .span_to_filename(expr.span)
            .into_local_path()
        else {
            return false;
        };
        // A checkout under a directory named fork_* must not opt in upstream files.
        let relative = cx
            .sess()
            .opts
            .working_dir
            .local_path()
            .and_then(|root| path.strip_prefix(root).ok())
            .unwrap_or(&path);
        let crate_name = cx.tcx.crate_name(LOCAL_CRATE);
        (self.crates.iter().any(|name| name == crate_name.as_str())
            || relative
                .iter()
                .filter_map(|part| part.to_str())
                .any(|name| self.prefixes.iter().any(|prefix| name.starts_with(prefix)))
            || self.paths.iter().any(|file| path.ends_with(file)))
            && !clippy_utils::is_in_test(cx.tcx, expr.hir_id)
    }
}

pub(crate) fn is_async_command(cx: &LateContext<'_>, method: DefId) -> bool {
    // smol re-exports async_process; the path printed by rustc depends on imports.
    matches!(
        cx.tcx.crate_name(method.krate).as_str(),
        "async_process" | "tokio" | "util"
    ) && is_inherent_method_on(cx, method, "Command")
}

pub(crate) fn is_inherent_method_on(cx: &LateContext<'_>, method: DefId, name: &str) -> bool {
    let Some(implementation) = cx.tcx.inherent_impl_of_assoc(method) else {
        return false;
    };
    let ty = cx.tcx.type_of(implementation).skip_binder();
    ty.ty_adt_def()
        .is_some_and(|ty| cx.tcx.item_name(ty.did()).as_str() == name)
}
