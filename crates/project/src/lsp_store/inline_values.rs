use std::ops::Range;

use anyhow::Result;
use dap::inline_value::{InlineValue, InlineValueLocation, VariableScope};
use gpui::{AppContext as _, Context, Entity, Task};
use language::{Buffer, BufferSnapshot, ToPointUtf16, point_to_lsp, range_from_lsp};
use lsp::{OneOf, request::InlineValueRequest};
use settings::Settings as _;
use text::{Anchor, Bias, Point, ToPoint as _};
use util::ResultExt as _;

use crate::{
    debugger::breakpoint_store::ActiveStackFrame, lsp_command::make_text_document_identifier,
    project_settings::ProjectSettings,
};

use super::LspStore;

impl LspStore {
    pub(crate) fn inline_values(
        &self,
        buffer: &Entity<Buffer>,
        snapshot: &BufferSnapshot,
        frame: &ActiveStackFrame,
        range: Range<Anchor>,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<Vec<InlineValueLocation>>>> {
        let frame_id = i32::try_from(frame.stack_frame_id).ok()?;
        let stopped = frame.position.to_point_utf16(snapshot);
        let (server, path) = self.local_server_for_request::<InlineValueRequest>(
            buffer,
            stopped,
            |capabilities| {
                matches!(
                    capabilities.inline_value_provider,
                    Some(OneOf::Left(true) | OneOf::Right(_))
                )
            },
            cx,
        )?;
        let text_document = make_text_document_identifier(&path).log_err()?;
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
