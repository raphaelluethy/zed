use std::ops::Range;

use anyhow::Result;
use dap::inline_value::{InlineValue, InlineValueLocation, VariableScope};
use gpui::{AppContext as _, Context, Entity, Task};
use language::{Buffer, BufferSnapshot, File as _, ToPointUtf16, point_to_lsp, range_from_lsp};
use lsp::{OneOf, request::InlineValueRequest};
use settings::Settings as _;
use text::{Anchor, Bias, Point, ToPoint as _};
use util::ResultExt as _;
use worktree::File;

use crate::{
    debugger::breakpoint_store::ActiveStackFrame, lsp_command::make_text_document_identifier,
    project_settings::ProjectSettings,
};

use super::{LspStore, text_document_capabilities_for_buffer};

impl LspStore {
    pub(crate) fn inline_values(
        &self,
        buffer: &Entity<Buffer>,
        snapshot: &BufferSnapshot,
        frame: &ActiveStackFrame,
        range: Range<Anchor>,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<Vec<InlineValueLocation>>>> {
        let local = self.as_local()?;
        let frame_id = i32::try_from(frame.stack_frame_id).ok()?;
        let opened = local.buffers_opened_in_servers.get(&snapshot.remote_id())?;
        let stopped = frame.position.to_point_utf16(snapshot);
        let scope = snapshot.language_scope_at(stopped);
        let server = buffer.update(cx, |buffer, cx| {
            local
                .language_servers_for_buffer(buffer, cx)
                .find(|(adapter, server)| {
                    opened.contains(&server.server_id())
                        && scope
                            .as_ref()
                            .is_none_or(|scope| scope.language_allowed(&adapter.name))
                        && text_document_capabilities_for_buffer(
                            local,
                            "textDocument/inlineValue",
                            buffer,
                            adapter,
                            server,
                            cx,
                        )
                        .any(|capabilities| {
                            matches!(
                                capabilities.server_capabilities.inline_value_provider,
                                Some(OneOf::Left(true) | OneOf::Right(_))
                            )
                        })
                })
                .map(|(_, server)| server.clone())
        })?;

        let file = File::from_dyn(buffer.read(cx).file())?.as_local()?;
        let text_document = make_text_document_identifier(&file.abs_path(cx)).log_err()?;
        let line_end = Point::new(stopped.row, snapshot.line_len(stopped.row));
        let range = language::range_to_lsp(
            range.start.to_point_utf16(snapshot)..range.end.to_point_utf16(snapshot),
        )
        .log_err()?;
        let params = lsp::InlineValueParams {
            work_done_progress_params: Default::default(),
            text_document,
            range,
            context: lsp::InlineValueContext {
                frame_id,
                stopped_location: lsp::Range::new(
                    point_to_lsp(stopped),
                    point_to_lsp(snapshot.point_to_point_utf16(line_end)),
                ),
            },
        };
        let timeout = ProjectSettings::get_global(cx)
            .global_lsp_settings
            .get_request_timeout();
        let request = server.request::<InlineValueRequest>(params, timeout);
        let snapshot = snapshot.clone();
        Some(cx.background_spawn(async move {
            Ok(request
                .await
                .into_response()?
                .unwrap_or_default()
                .into_iter()
                .filter_map(|value| inline_value_location(value, range, &snapshot))
                .collect())
        }))
    }
}

fn inline_value_location(
    value: lsp::InlineValue,
    requested: lsp::Range,
    snapshot: &BufferSnapshot,
) -> Option<InlineValueLocation> {
    let range = match &value {
        lsp::InlineValue::Text(value) => value.range,
        lsp::InlineValue::VariableLookup(value) => value.range,
        lsp::InlineValue::EvaluatableExpression(value) => value.range,
    };
    if range.start > range.end || range.start < requested.start || range.end > requested.end {
        return None;
    }
    let range = range_from_lsp(range);
    let start = snapshot.clip_point_utf16(range.start, Bias::Left);
    let end = snapshot.clip_point_utf16(range.end, Bias::Right);
    if start != range.start.0 || end != range.end.0 {
        return None;
    }

    let source = || snapshot.text_for_range(start..end).collect::<String>();
    let value = match value {
        lsp::InlineValue::Text(value) => InlineValue::Text(value.text),
        lsp::InlineValue::VariableLookup(value) => InlineValue::Variable {
            name: value.variable_name.unwrap_or_else(source),
            scope: VariableScope::Frame,
            case_sensitive: value.case_sensitive_lookup,
        },
        lsp::InlineValue::EvaluatableExpression(value) => {
            let expression = value.expression.unwrap_or_else(source);
            if expression.trim().is_empty() {
                return None;
            }
            InlineValue::Expression(expression)
        }
    };

    let point = range.end.to_point(snapshot);
    Some(InlineValueLocation {
        value,
        row: point.row,
        column: point.column,
    })
}
