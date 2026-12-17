use clippy_utils::diagnostics::span_lint;
use clippy_utils::res::{MaybeDef, MaybeQPath, MaybeResPath};
use rustc_hir::intravisit::{Visitor, walk_expr};
use rustc_hir::{Expr, ExprKind, LangItem, MatchSource, Node, StmtKind};
use rustc_lint::{LateContext, LateLintPass};

use crate::fork_scope::{ForkScope, is_async_command, is_inherent_method_on};

rustc_session::declare_lint! {
    /// ### What it does
    ///
    /// Checks fork subprocess launches for an explicit `kill_on_drop` policy.
    ///
    /// ### Why is this bad?
    ///
    /// Reads can waste work after cancellation, but killing a Git mutation can strand a lock.
    pub FORK_MISSING_KILL_ON_DROP,
    Warn,
    "fork subprocess lacks an explicit drop policy"
}

pub(crate) struct ForkMissingKillOnDrop(pub ForkScope);
rustc_session::impl_lint_pass!(ForkMissingKillOnDrop => [FORK_MISSING_KILL_ON_DROP]);

impl<'tcx> LateLintPass<'tcx> for ForkMissingKillOnDrop {
    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        let (method, receiver) = match expr.kind {
            ExprKind::MethodCall(segment, receiver, _, _)
                if matches!(segment.ident.name.as_str(), "spawn" | "status" | "output") =>
            {
                (
                    cx.typeck_results().type_dependent_def_id(expr.hir_id),
                    receiver,
                )
            }
            ExprKind::Call(callee, [receiver, ..]) => (crate::call_def_id(cx, callee), receiver),
            _ => return,
        };
        let Some(method) = method else { return };
        let launches = match cx.tcx.item_name(method).as_str() {
            "spawn" | "status" | "output" => is_async_command(cx, method),
            // These helpers launch the command with the caller's drop policy.
            "output_bounded" | "output_with_input" | "run_raw_bounded" | "discard_input" => {
                cx.tcx.crate_name(method.krate).as_str() == "git"
                    && is_inherent_method_on(cx, method, "GitBinary")
            }
            _ => false,
        };
        if !launches || !self.0.includes(cx, expr) || !self.missing_kill_on_drop(cx, receiver) {
            return;
        }
        span_lint(
            cx,
            FORK_MISSING_KILL_ON_DROP,
            expr.span,
            "fork subprocess launched without an explicit kill_on_drop(true) or kill_on_drop(false)",
        );
    }
}

impl ForkMissingKillOnDrop {
    fn missing_kill_on_drop<'tcx>(
        &self,
        cx: &LateContext<'tcx>,
        receiver: &'tcx Expr<'tcx>,
    ) -> bool {
        let mut pending = vec![receiver];
        let mut visited = Vec::new();
        while let Some(expr) = pending.pop() {
            let expr = peel_blocks_and_borrows(expr);
            if visited.contains(&expr.hir_id) {
                continue;
            }
            visited.push(expr.hir_id);
            let types = cx.tcx.typeck(expr.hir_id.owner.def_id);
            if types.expr_ty(expr).is_never() {
                continue;
            }
            let (base, setting) = builder_chain(cx, expr);
            if let Some(arg) = setting {
                if !matches!(arg.kind, ExprKind::Lit(_)) {
                    return true;
                }
                continue;
            }
            if base.res_local_id().is_some() {
                pending.extend(previous_value(cx, base));
                continue;
            }

            let types = cx.tcx.typeck(base.hir_id.owner.def_id);
            if types.expr_ty(base).is_never() {
                continue;
            }
            let factory = match base.kind {
                ExprKind::If(_, then_branch, Some(else_branch)) => {
                    pending.extend([then_branch, else_branch]);
                    continue;
                }
                ExprKind::Match(scrutinee, _, MatchSource::TryDesugar(_)) => {
                    if let ExprKind::Call(_, [inner]) = scrutinee.kind {
                        pending.push(inner);
                    } else {
                        return true;
                    }
                    continue;
                }
                ExprKind::Match(_, arms, _) => {
                    pending.extend(arms.iter().map(|arm| arm.body));
                    continue;
                }
                ExprKind::Call(callee, [arg])
                    if is_lang_item_variant(cx, callee.res(types), LangItem::ResultOk)
                        || is_lang_item_variant(cx, callee.res(types), LangItem::OptionSome) =>
                {
                    pending.push(arg);
                    continue;
                }
                ExprKind::Call(callee, [_])
                    if is_lang_item_variant(cx, callee.res(types), LangItem::ResultErr) =>
                {
                    continue;
                }
                ExprKind::Path(_)
                    if is_lang_item_variant(cx, base.res(types), LangItem::OptionNone) =>
                {
                    continue;
                }
                ExprKind::Call(callee, _) => callee.res(types).opt_def_id(),
                ExprKind::MethodCall(..) => types.type_dependent_def_id(base.hir_id),
                _ => return true,
            };
            if let Some(local) = factory.and_then(|id| id.as_local())
                && let Some(body) = cx.tcx.hir_maybe_body_owned_by(local)
                && self.0.includes(cx, body.value)
            {
                pending.push(body.value);
                pending.extend(collect_return_values(body.value));
            } else {
                return true;
            }
        }
        false
    }
}

fn peel_blocks_and_borrows<'tcx>(mut expr: &'tcx Expr<'tcx>) -> &'tcx Expr<'tcx> {
    loop {
        let next = expr.peel_borrows();
        if let ExprKind::Block(block, _) = next.kind
            && !block.targeted_by_break
            && let Some(tail) = block.expr
        {
            expr = tail;
            continue;
        }
        if next.hir_id == expr.hir_id {
            return next;
        }
        expr = next;
    }
}

fn is_lang_item_variant(cx: &LateContext<'_>, res: rustc_hir::def::Res, item: LangItem) -> bool {
    res.opt_def_id()
        .is_some_and(|id| clippy_utils::is_lang_item_or_ctor(cx, id, item))
}

fn collect_return_values<'tcx>(body: &'tcx Expr<'tcx>) -> Vec<&'tcx Expr<'tcx>> {
    struct ReturnCollector<'tcx> {
        values: Vec<&'tcx Expr<'tcx>>,
    }

    impl<'tcx> Visitor<'tcx> for ReturnCollector<'tcx> {
        type NestedFilter = rustc_hir::intravisit::nested_filter::None;

        fn visit_expr(&mut self, expr: &'tcx Expr<'tcx>) {
            match expr.kind {
                ExprKind::Ret(Some(value)) => self.values.push(value),
                ExprKind::Closure(..) => return,
                ExprKind::Match(scrutinee, _, MatchSource::TryDesugar(_)) => {
                    self.visit_expr(scrutinee);
                    return;
                }
                _ => {}
            }
            walk_expr(self, expr);
        }
    }

    let mut collector = ReturnCollector { values: Vec::new() };
    collector.visit_expr(body);
    collector.values
}

fn builder_chain<'tcx>(
    cx: &LateContext<'tcx>,
    mut expr: &'tcx Expr<'tcx>,
) -> (&'tcx Expr<'tcx>, Option<&'tcx Expr<'tcx>>) {
    let mut setting = None;
    while let ExprKind::MethodCall(segment, receiver, args, _) = expr.kind
        && let Some(method) = cx
            .tcx
            .typeck(expr.hir_id.owner.def_id)
            .type_dependent_def_id(expr.hir_id)
        && is_async_command(cx, method)
    {
        if setting.is_none()
            && segment.ident.name.as_str() == "kill_on_drop"
            && let [arg] = args
        {
            setting = Some(arg);
        }
        expr = peel_blocks_and_borrows(receiver);
    }
    (expr, setting)
}

fn previous_value<'tcx>(
    cx: &LateContext<'tcx>,
    use_site: &'tcx Expr<'tcx>,
) -> Option<&'tcx Expr<'tcx>> {
    let local = use_site.res_local_id()?;
    for (_, node) in cx.tcx.hir_parent_iter(use_site.hir_id) {
        let Node::Block(block) = node else { continue };
        for statement in block.stmts.iter().rev() {
            if statement.span.hi() > use_site.span.lo() {
                continue;
            }
            match statement.kind {
                StmtKind::Let(binding) if binding.pat.hir_id == local => return binding.init,
                StmtKind::Semi(expr) | StmtKind::Expr(expr) => {
                    if let ExprKind::Assign(target, value, _) = expr.kind
                        && target.res_local_id() == Some(local)
                    {
                        return Some(value);
                    }
                    let (base, setting) = builder_chain(cx, expr);
                    if base.res_local_id() == Some(local) && setting.is_some() {
                        return Some(expr);
                    }
                }
                _ => {}
            }
        }
    }
    // A parameter may already be configured by its caller.
    None
}
