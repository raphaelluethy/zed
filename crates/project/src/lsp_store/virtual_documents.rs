use anyhow::{Context as _, Result, anyhow};
use futures::{FutureExt, future::Shared};
use gpui::{Context, Entity, Task, WeakEntity};
use language::{Buffer, Language};
use lsp::{LanguageServer, LanguageServerId, TextDocumentContent, TextDocumentIdentifier, Uri};
use settings::Settings as _;
use std::{path::Path, sync::Arc};
use util::ResultExt as _;

use super::{LocalLspStore, LspStore, ProjectSettings};

pub(super) enum VirtualDocument {
    Loading {
        task: Shared<Task<Result<Entity<Buffer>, Arc<anyhow::Error>>>>,
        refresh_requested: bool,
    },
    Open {
        buffer: WeakEntity<Buffer>,
        refresh: Option<Task<()>>,
    },
}

impl LocalLspStore {
    fn content_provider(
        &self,
        server_id: LanguageServerId,
        uri: &Uri,
    ) -> Option<&Arc<LanguageServer>> {
        let server = self.running_language_server_for_id(server_id)?;
        let registered = self
            .language_server_dynamic_registrations
            .get(&server_id)
            .is_some_and(|registrations| {
                registrations
                    .text_document_content
                    .values()
                    .any(|options| options.matches(uri))
            });
        (registered || server.provides_text_document_content(uri)).then_some(server)
    }
}

impl LspStore {
    pub(super) fn open_virtual_document(
        &mut self,
        server_id: LanguageServerId,
        uri: Uri,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<Buffer>>> {
        let Some(local) = self.as_local_mut() else {
            return Task::ready(Err(anyhow!("expected a local language server")));
        };
        let Some(server) = local.content_provider(server_id, &uri) else {
            return Task::ready(Err(anyhow!(
                "language server {server_id} has no content provider for {} URIs",
                uri.scheme()
            )));
        };
        let key = (server_id, uri);
        match local.virtual_documents.get(&key) {
            Some(VirtualDocument::Open { buffer, .. }) if let Some(buffer) = buffer.upgrade() => {
                return Task::ready(Ok(buffer));
            }
            Some(VirtualDocument::Loading { task, .. }) => {
                let task = task.clone();
                return cx
                    .spawn(async move |_, _| task.await.map_err(|error| anyhow!("{error:#}")));
            }
            _ => {}
        }

        let timeout = ProjectSettings::get_global(cx)
            .global_lsp_settings
            .get_request_timeout();
        let request = server
            .request::<TextDocumentContent>(TextDocumentIdentifier::new(key.1.clone()), timeout);
        let languages = local.languages.clone();
        let task = cx
            .spawn({
                let key = key.clone();
                async move |this, cx| {
                    let response = request.await.into_response();
                    let uri = &key.1;
                    let name = uri
                        .path()
                        .rsplit('/')
                        .find(|part| !part.is_empty())
                        .unwrap_or(uri.scheme())
                        .to_owned();
                    let language = if response.is_ok() {
                        languages
                            .load_language_for_file_path(Path::new(&name))
                            .await
                            .ok()
                    } else {
                        None
                    };
                    this.update(cx, |store, cx| {
                        store.finish_opening_virtual_document(key, name, response, language, cx)
                    })?
                    .map_err(Arc::new)
                }
            })
            .shared();
        local.virtual_documents.insert(
            key,
            VirtualDocument::Loading {
                task: task.clone(),
                refresh_requested: false,
            },
        );
        cx.spawn(async move |_, _| task.await.map_err(|error| anyhow!("{error:#}")))
    }

    fn finish_opening_virtual_document(
        &mut self,
        key: (LanguageServerId, Uri),
        name: String,
        response: Result<lsp::TextDocumentContentResult>,
        language: Option<Arc<Language>>,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Buffer>> {
        let buffer_store = self.buffer_store();
        let local = self.as_local_mut().context("LSP store closed")?;
        let pending = local.virtual_documents.remove(&key);
        let content = response?;
        anyhow::ensure!(
            local.content_provider(key.0, &key.1).is_some(),
            "content provider stopped"
        );
        let buffer = buffer_store.update(cx, |buffer_store, cx| {
            buffer_store.create_local_buffer(&content.text, language, false, cx)
        });
        buffer.update(cx, |buffer, cx| buffer.set_virtual_document_name(name, cx));
        cx.observe_release(&buffer, {
            let key = key.clone();
            let entity_id = buffer.entity_id();
            move |store, _, _| {
                if let Some(local) = store.as_local_mut()
                    && let Some(VirtualDocument::Open { buffer, .. }) =
                        local.virtual_documents.get(&key)
                    && buffer.entity_id() == entity_id
                {
                    local.virtual_documents.remove(&key);
                }
            }
        })
        .detach();
        local.virtual_documents.insert(
            key.clone(),
            VirtualDocument::Open {
                buffer: buffer.downgrade(),
                refresh: None,
            },
        );
        if matches!(
            pending,
            Some(VirtualDocument::Loading {
                refresh_requested: true,
                ..
            })
        ) {
            self.refresh_virtual_document(key.0, key.1, cx);
        }
        Ok(buffer)
    }

    pub(super) fn refresh_virtual_document(
        &mut self,
        server_id: LanguageServerId,
        uri: Uri,
        cx: &mut Context<Self>,
    ) {
        let Some(local) = self.as_local_mut() else {
            return;
        };
        let Some(server) = local.content_provider(server_id, &uri).cloned() else {
            return;
        };
        match local.virtual_documents.get_mut(&(server_id, uri.clone())) {
            None => {}
            Some(VirtualDocument::Loading {
                refresh_requested, ..
            }) => *refresh_requested = true,
            Some(VirtualDocument::Open { buffer, refresh }) => {
                let buffer = buffer.clone();
                let timeout = ProjectSettings::get_global(cx)
                    .global_lsp_settings
                    .get_request_timeout();
                // Replacing the task cancels an older refresh so a late response cannot win.
                *refresh = Some(cx.spawn(async move |store, cx| {
                    let Some(content) = server
                        .request::<TextDocumentContent>(
                            TextDocumentIdentifier::new(uri.clone()),
                            timeout,
                        )
                        .await
                        .into_response()
                        .log_err()
                    else {
                        return;
                    };
                    let Some(buffer) = buffer.upgrade() else {
                        return;
                    };
                    let diff = buffer
                        .read_with(cx, |buffer, cx| buffer.diff(content.text, cx))
                        .await;
                    let Some(store) = store.upgrade() else { return };
                    if store.read_with(cx, |store, _| {
                        store
                            .as_local()
                            .is_some_and(|local| local.content_provider(server_id, &uri).is_some())
                    }) {
                        buffer.update(cx, |buffer, cx| {
                            if let Some(transaction) = buffer.apply_diff(diff, cx) {
                                buffer.forget_transaction(transaction);
                            }
                            buffer.did_reload(buffer.version(), buffer.line_ending(), None, cx);
                        });
                    }
                }));
            }
        }
    }
}
