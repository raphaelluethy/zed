use clippy_utils::diagnostics::span_lint_and_help;
use rustc_hir::{Expr, ExprKind};
use rustc_lint::{LateContext, LateLintPass};

use crate::fork_scope::{ForkScope, is_async_command};

rustc_session::declare_lint! {
    /// ### What it does
    ///
    /// Flags fork code that buffers a whole file, stream or subprocess output.
    ///
    /// ### Why is this bad?
    ///
    /// A repository, filter or HTTP server can supply more data than fits in memory.
    pub FORK_UNBOUNDED_READ,
    Warn,
    "unbounded I/O read in fork code"
}

pub(crate) struct ForkUnboundedRead(pub ForkScope);
rustc_session::impl_lint_pass!(ForkUnboundedRead => [FORK_UNBOUNDED_READ]);

impl<'tcx> LateLintPass<'tcx> for ForkUnboundedRead {
    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        let (function, receiver) = match expr.kind {
            ExprKind::MethodCall(_, receiver, _, _) => (
                cx.typeck_results().type_dependent_def_id(expr.hir_id),
                Some(receiver),
            ),
            ExprKind::Call(callee, arguments) => {
                (crate::call_def_id(cx, callee), arguments.first())
            }
            _ => return,
        };
        let Some(function) = function else { return };
        let name = cx.tcx.item_name(function);
        if !matches!(
            name.as_str(),
            "read"
                | "read_to_string"
                | "read_to_end"
                | "output"
                | "wait_with_output"
                | "collect"
                | "load"
                | "load_bytes"
        ) || !self.0.includes(cx, expr)
        {
            return;
        }

        let path = cx.tcx.def_path_str(function);
        let origin = cx.tcx.crate_name(function.krate);
        let receiver_type = receiver.and_then(|receiver| {
            cx.typeck_results()
                .expr_ty(receiver)
                .peel_refs()
                .ty_adt_def()
        });
        let unbounded = match name.as_str() {
            "load" | "load_bytes" => {
                origin.as_str() == "fs"
                    && cx
                        .tcx
                        .trait_of_assoc(function)
                        .is_some_and(|id| cx.tcx.item_name(id).as_str() == "Fs")
            }
            "output" | "wait_with_output" => {
                is_async_command(cx, function)
                    || (origin.as_str() == "async_process"
                        && receiver_type
                            .is_some_and(|ty| cx.tcx.item_name(ty.did()).as_str() == "Child"))
                    || matches!(
                        path.as_str(),
                        "std::process::Command::output"
                            | "util::command::darwin::Child::output"
                            | "std::process::Child::wait_with_output"
                            | "tokio::process::Child::wait_with_output"
                    )
            }
            "collect" => receiver_type.is_some_and(|ty| {
                cx.tcx.crate_name(ty.did().krate).as_str() == "gpui_http_client"
                    && cx.tcx.item_name(ty.did()).as_str() == "AsyncBody"
            }),
            "read" | "read_to_string"
                if cx.tcx.def_kind(function) == rustc_hir::def::DefKind::Fn
                    && path != "std::io::read_to_string" =>
            {
                origin.as_str() == "async_fs"
                    || matches!(
                        path.as_str(),
                        "std::fs::read"
                            | "std::fs::read_to_string"
                            | "tokio::fs::read"
                            | "tokio::fs::read_to_string"
                            | "async_std::fs::read"
                            | "async_std::fs::read_to_string"
                    )
            }
            "read_to_string" | "read_to_end" => {
                let is_reader = path == "std::io::read_to_string"
                    || cx.tcx.trait_of_assoc(function).is_some_and(|id| {
                        matches!(
                            cx.tcx.crate_name(id.krate).as_str(),
                            "std" | "futures_util" | "futures_lite" | "tokio" | "async_std"
                        ) && matches!(
                            cx.tcx.item_name(id).as_str(),
                            "Read" | "ReadExt" | "AsyncReadExt"
                        )
                    });
                is_reader
                    && !receiver_type.is_some_and(|ty| {
                        cx.tcx.item_name(ty.did()).as_str() == "Take"
                            && matches!(
                                cx.tcx.crate_name(ty.did().krate).as_str(),
                                "std" | "futures_util" | "futures_lite" | "tokio" | "async_std"
                            )
                    })
            }
            _ => false,
        };
        if unbounded {
            span_lint_and_help(
                cx,
                FORK_UNBOUNDED_READ,
                expr.span,
                "unbounded I/O read in fork code",
                None,
                "use GitBinary::output_bounded, read_file_bounded, or a byte-limited reader (take)",
            );
        }
    }
}
