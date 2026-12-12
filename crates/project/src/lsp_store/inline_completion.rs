use anyhow::Result;
use gpui::{App, AppContext as _, Context, Entity, Task};
use language::{Buffer, PointUtf16};
use lsp::{LanguageServerId, OneOf, request::Request};
use serde::{Deserialize, Serialize};
use settings::Settings as _;

use super::{LanguageServerState, LocalLspStore, LspStore, text_document_capabilities_for_buffer};
use crate::{lsp_command::make_lsp_text_document_position, project_settings::ProjectSettings};

// The pinned lsp-types predates the StringValue form of insertText in LSP 3.18.
pub enum InlineCompletionRequest {}

impl Request for InlineCompletionRequest {
    type Params = lsp::InlineCompletionParams;
    type Result = Option<OneOf<Vec<InlineCompletionItem>, InlineCompletionList>>;
    const METHOD: &'static str = lsp::request::InlineCompletionRequest::METHOD;
}

#[derive(Debug, Serialize, Deserialize)]
pub struct InlineCompletionList {
    pub items: Vec<InlineCompletionItem>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineCompletionItem {
    pub insert_text: OneOf<String, StringValue>,
    pub filter_text: Option<String>,
    pub range: Option<lsp::Range>,
    pub command: Option<lsp::Command>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum StringValue {
    Snippet(String),
}

fn supports_inline_completion(capabilities: &lsp::ServerCapabilities) -> bool {
    matches!(
        capabilities.inline_completion_provider,
        Some(OneOf::Left(true) | OneOf::Right(_))
    )
}

impl LocalLspStore {
    fn supports_inline_completion_for_buffer(
        &self,
        server_id: LanguageServerId,
        buffer: &Buffer,
        cx: &App,
    ) -> bool {
        if self
            .initial_server_capabilities
            .get(&server_id)
            .is_some_and(supports_inline_completion)
        {
            return true;
        }
        // Avoid constructing a selector context on every keystroke for unrelated servers.
        if !self
            .language_server_dynamic_registrations
            .get(&server_id)
            .is_some_and(|registrations| {
                registrations
                    .text_documents
                    .contains_key(InlineCompletionRequest::METHOD)
            })
        {
            return false;
        }
        let Some(LanguageServerState::Running {
            adapter, server, ..
        }) = self.language_servers.get(&server_id)
        else {
            return false;
        };
        text_document_capabilities_for_buffer(
            self,
            InlineCompletionRequest::METHOD,
            buffer,
            adapter,
            server,
            cx,
        )
        .any(|capabilities| supports_inline_completion(capabilities.server_capabilities))
    }
}

impl LspStore {
    pub fn supports_inline_completions(&self, buffer: &Buffer, cx: &App) -> bool {
        let Some(local) = self.as_local() else {
            return false;
        };
        self.language_server_ids_for_opened_buffer(buffer.remote_id())
            .is_some_and(|servers| {
                servers
                    .iter()
                    .any(|id| local.supports_inline_completion_for_buffer(*id, buffer, cx))
            })
    }

    pub fn supports_inline_completion_from(
        &self,
        buffer: &Buffer,
        server_id: LanguageServerId,
        cx: &App,
    ) -> bool {
        self.language_server_ids_for_opened_buffer(buffer.remote_id())
            .is_some_and(|servers| servers.contains(&server_id))
            && self.as_local().is_some_and(|local| {
                local.supports_inline_completion_for_buffer(server_id, buffer, cx)
            })
    }

    pub fn inline_completions(
        &self,
        buffer: &Entity<Buffer>,
        position: PointUtf16,
        trigger_kind: lsp::InlineCompletionTriggerKind,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<(LanguageServerId, Vec<InlineCompletionItem>)>>> {
        let Some(local) = self.as_local() else {
            return Task::ready(Ok(None));
        };
        let scope = buffer.read(cx).snapshot().language_scope_at(position);
        let Some((_, server)) = buffer.update(cx, |buffer, cx| {
            local
                .language_servers_for_buffer(buffer, cx)
                .find(|(adapter, server)| {
                    scope
                        .as_ref()
                        .is_none_or(|scope| scope.language_allowed(&adapter.name))
                        && self.supports_inline_completion_from(buffer, server.server_id(), cx)
                })
        }) else {
            return Task::ready(Ok(None));
        };
        let Some(file) = buffer.read(cx).file().and_then(|file| file.as_local()) else {
            return Task::ready(Ok(None));
        };
        let text_document_position =
            match make_lsp_text_document_position(&file.abs_path(cx), position) {
                Ok(position) => position,
                Err(error) => return Task::ready(Err(error)),
            };
        let server_id = server.server_id();
        let request = server.request::<InlineCompletionRequest>(
            lsp::InlineCompletionParams {
                text_document_position,
                work_done_progress_params: Default::default(),
                context: lsp::InlineCompletionContext {
                    trigger_kind,
                    selected_completion_info: None,
                },
            },
            ProjectSettings::get_global(cx)
                .global_lsp_settings
                .get_request_timeout(),
        );
        cx.background_spawn(async move {
            Ok(request.await.into_response()?.map(|response| {
                let items = match response {
                    OneOf::Left(items) => items,
                    OneOf::Right(list) => list.items,
                };
                (server_id, items)
            }))
        })
    }
}
