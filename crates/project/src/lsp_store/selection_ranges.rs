use super::{LspStore, should_log_lsp_response_error, text_document_capabilities_for_buffer};
use crate::{lsp_command::make_text_document_identifier, project_settings::ProjectSettings};
use anyhow::Result;
use gpui::{Context, Entity, Task};
use language::{Bias, Buffer, point_from_lsp, point_to_lsp};
use lsp::request::{Request as _, SelectionRangeRequest};
use settings::Settings as _;
use std::ops::Range;
use util::{ConnectionResult, ResultExt as _};

type SelectionRangeChain = Vec<Range<usize>>;

impl LspStore {
    pub fn selection_ranges(
        &self,
        buffer: &Entity<Buffer>,
        offsets: Vec<usize>,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<Vec<SelectionRangeChain>>>> {
        if offsets.is_empty() {
            return None;
        }
        let local = self.as_local()?;
        let opened = local
            .buffers_opened_in_servers
            .get(&buffer.read(cx).remote_id())?;
        let server = buffer.update(cx, |buffer, cx| {
            local
                .language_servers_for_buffer(buffer, cx)
                .filter(|(_, server)| opened.contains(&server.server_id()))
                .find(|(adapter, server)| {
                    text_document_capabilities_for_buffer(
                        local,
                        SelectionRangeRequest::METHOD,
                        buffer,
                        adapter,
                        server,
                        cx,
                    )
                    .any(|capabilities| {
                        !matches!(
                            capabilities.server_capabilities.selection_range_provider,
                            None | Some(lsp::SelectionRangeProviderCapability::Simple(false))
                        )
                    })
                })
                .map(|(_, server)| server.clone())
        })?;

        let document = buffer.read(cx);
        let file = document.file()?.as_local()?;
        let text_document = make_text_document_identifier(&file.abs_path(cx)).log_err()?;
        let positions = offsets
            .iter()
            .map(|&offset| {
                (document.clip_offset(offset, Bias::Left) == offset)
                    .then(|| point_to_lsp(document.offset_to_point_utf16(offset)))
            })
            .collect::<Option<_>>()?;
        let version = document.version();
        let timeout = ProjectSettings::get_global(cx)
            .global_lsp_settings
            .get_request_timeout();
        let buffer = buffer.clone();
        Some(cx.spawn(async move |_, cx| {
            if buffer.read_with(cx, |buffer, _| buffer.version() != version) {
                return Ok(Vec::new());
            }
            let params = lsp::SelectionRangeParams {
                text_document,
                positions,
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            };
            let selections = match server
                .request::<SelectionRangeRequest>(params, timeout)
                .await
            {
                ConnectionResult::Result(Ok(Some(selections))) => selections,
                ConnectionResult::Result(Err(error)) if should_log_lsp_response_error(&error) => {
                    return Err(error);
                }
                _ => return Ok(Vec::new()),
            };
            Ok(buffer.read_with(cx, |buffer, _| {
                if buffer.version() != version || selections.len() != offsets.len() {
                    return Vec::new();
                }
                offsets
                    .into_iter()
                    .zip(selections)
                    .map(|(offset, selection)| selection_range_chain(buffer, offset, selection))
                    .collect()
            }))
        }))
    }
}

fn selection_range_chain(
    buffer: &Buffer,
    position: usize,
    selection: lsp::SelectionRange,
) -> SelectionRangeChain {
    let mut chain = Vec::new();
    let mut previous = position..position;
    let mut next = Some(selection);
    while let Some(selection) = next {
        let start = point_from_lsp(selection.range.start);
        let end = point_from_lsp(selection.range.end);
        if buffer.clip_point_utf16(start, Bias::Left) != start.0
            || buffer.clip_point_utf16(end, Bias::Left) != end.0
        {
            break;
        }
        let range = buffer.point_utf16_to_offset(start.0)..buffer.point_utf16_to_offset(end.0);
        if range.start > previous.start || range.end < previous.end {
            break;
        }
        if range != previous {
            previous = range.clone();
            chain.push(range);
        }
        next = selection.parent.map(|parent| *parent);
    }
    chain
}
