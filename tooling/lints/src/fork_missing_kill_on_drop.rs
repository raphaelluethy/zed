use clippy_utils::diagnostics::span_lint;
use clippy_utils::res::{MaybeQPath, MaybeResPath};
use rustc_hir::{Expr, ExprKind, Node, StmtKind};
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
            let expr = expr.peel_blocks().peel_borrows();
            if visited.contains(&expr.hir_id) {
                continue;
            }
            visited.push(expr.hir_id);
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
            let factory = match base.kind {
                ExprKind::If(_, then_branch, Some(else_branch)) => {
                    pending.extend([then_branch, else_branch]);
                    continue;
                }
                ExprKind::Match(_, arms, _) => {
                    pending.extend(arms.iter().map(|arm| arm.body));
                    continue;
                }
                ExprKind::Call(callee, _) => callee.res(types).opt_def_id(),
                ExprKind::MethodCall(..) => types.type_dependent_def_id(base.hir_id),
                _ => continue,
            };
            if let Some(local) = factory.and_then(|id| id.as_local())
                && let Some(body) = cx.tcx.hir_maybe_body_owned_by(local)
                && self.0.includes(cx, body.value)
            {
                pending.push(body.value);
            } else {
                return true;
            }
        }
        false
    }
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
        expr = receiver.peel_borrows();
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
