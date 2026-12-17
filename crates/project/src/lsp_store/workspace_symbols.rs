use std::ops::Range;
use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, Result, bail, ensure};
use gpui::App;
use language::{PointUtf16, Unclipped, range_from_lsp};
use lsp::{LanguageServerId, OneOf, WorkspaceSymbol};
use rpc::proto;
use settings::Settings as _;
use sha2::{Digest, Sha256};

use crate::{LspStore, Symbol, project_settings::ProjectSettings};

// WorkspaceSymbol also accepts legacy SymbolInformation. Decoding the untagged
// response as Flat first would discard data and retry the entire list on the
// first URI-only location.
pub(super) enum WorkspaceSymbols {}

impl lsp::request::Request for WorkspaceSymbols {
    type Params = lsp::WorkspaceSymbolParams;
    type Result = Option<Vec<WorkspaceSymbol>>;
    const METHOD: &'static str = <lsp::WorkspaceSymbolRequest as lsp::request::Request>::METHOD;
}

type SymbolTextRange = Range<Unclipped<PointUtf16>>;

#[derive(Debug, Clone)]
pub(crate) enum SymbolRange {
    Known(SymbolTextRange),
    Deferred(Arc<DeferredSymbol>),
}

#[derive(Debug)]
pub(crate) struct DeferredSymbol {
    request: ResolveRequest,
    // The preview and confirmation use different clones of the same search result.
    resolved: OnceLock<SymbolTextRange>,
}

#[derive(Debug)]
enum ResolveRequest {
    Local(WorkspaceSymbol),
    Remote(proto::WorkspaceSymbolResolveData),
}

impl SymbolRange {
    fn deferred(request: ResolveRequest) -> Self {
        Self::Deferred(Arc::new(DeferredSymbol {
            request,
            resolved: OnceLock::new(),
        }))
    }

    pub(super) fn from_lsp(symbol: WorkspaceSymbol) -> Self {
        match symbol.location {
            OneOf::Left(location) => Self::Known(range_from_lsp(location.range)),
            OneOf::Right(_) => Self::deferred(ResolveRequest::Local(symbol)),
        }
    }

    pub(crate) fn get(&self) -> Option<SymbolTextRange> {
        match self {
            Self::Known(range) => Some(range.clone()),
            Self::Deferred(symbol) => symbol.resolved.get().cloned(),
        }
    }

    pub(super) fn to_proto_points(&self) -> (Option<proto::PointUtf16>, Option<proto::PointUtf16>) {
        let point = |point: Unclipped<PointUtf16>| proto::PointUtf16 {
            row: point.0.row,
            column: point.0.column,
        };
        self.get()
            .map(|range| (point(range.start), point(range.end)))
            .unzip()
    }

    pub(super) fn from_proto(
        start: Option<proto::PointUtf16>,
        end: Option<proto::PointUtf16>,
        data: Option<proto::WorkspaceSymbolResolveData>,
    ) -> Result<Self> {
        match (start, end, data) {
            (Some(start), Some(end), None) => Ok(Self::Known(
                Unclipped(PointUtf16::new(start.row, start.column))
                    ..Unclipped(PointUtf16::new(end.row, end.column)),
            )),
            (None, None, Some(data)) => Ok(Self::deferred(ResolveRequest::Remote(data))),
            _ => bail!("invalid workspace symbol range"),
        }
    }

    pub(super) fn apply_remote_resolution(
        &self,
        response: proto::OpenBufferForSymbolResponse,
    ) -> Result<()> {
        if let Self::Deferred(symbol) = self
            && symbol.resolved.get().is_none()
        {
            let range = Self::from_proto(response.start, response.end, None)?;
            let range = range.get().context("missing resolved symbol range")?;
            symbol.resolved.get_or_init(|| range);
        }
        Ok(())
    }
}

impl LspStore {
    // A guest may return this opaque payload to the originating language server
    // but must not be able to substitute its own server-specific data.
    fn workspace_symbol_signature(&self, server_id: LanguageServerId, bytes: &[u8]) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"workspaceSymbol/resolve\0")
            .chain_update(server_id.to_proto().to_be_bytes())
            .chain_update(bytes)
            .chain_update(self.nonce.to_be_bytes())
            .finalize()
            .into()
    }

    pub(super) fn workspace_symbol_resolve_data(
        &self,
        symbol: &Symbol,
    ) -> Result<Option<proto::WorkspaceSymbolResolveData>> {
        let SymbolRange::Deferred(deferred) = &symbol.range else {
            return Ok(None);
        };
        if deferred.resolved.get().is_some() {
            return Ok(None);
        }
        Ok(Some(match &deferred.request {
            ResolveRequest::Local(original) => {
                let bytes = serde_json::to_vec(original)?;
                proto::WorkspaceSymbolResolveData {
                    signature: self
                        .workspace_symbol_signature(symbol.source_language_server_id, &bytes)
                        .to_vec(),
                    symbol: bytes,
                }
            }
            ResolveRequest::Remote(data) => data.clone(),
        }))
    }

    pub(super) fn resolve_workspace_symbol(
        &self,
        symbol: &Symbol,
        uri: &lsp::Uri,
        cx: &App,
    ) -> Result<impl Future<Output = Result<()>> + use<>> {
        let server_id = symbol.source_language_server_id;
        let server = self
            .language_server_for_id(server_id)
            .context("workspace symbol server stopped")?;
        ensure!(
            matches!(server.capabilities().workspace_symbol_provider,
                Some(OneOf::Right(options)) if options.resolve_provider == Some(true)),
            "language server does not support workspace symbol resolution"
        );
        let SymbolRange::Deferred(deferred) = &symbol.range else {
            bail!("workspace symbol already has a range");
        };
        let original = match &deferred.request {
            ResolveRequest::Local(original) => original.clone(),
            ResolveRequest::Remote(data) => {
                ensure!(
                    self.workspace_symbol_signature(server_id, &data.symbol)
                        == data.signature.as_slice(),
                    "invalid workspace symbol resolve signature"
                );
                serde_json::from_slice(&data.symbol)?
            }
        };
        let OneOf::Right(location) = &original.location else {
            bail!("expected a workspace symbol without a range");
        };
        let Ok(original_path) = location.uri.to_file_path() else {
            bail!("workspace symbol URI is not a file path");
        };
        ensure!(
            uri.to_file_path().as_ref() == Ok(&original_path),
            "workspace symbol path changed"
        );
        let timeout = ProjectSettings::get_global(cx)
            .global_lsp_settings
            .get_request_timeout();
        let request = server.request::<lsp::WorkspaceSymbolResolve>(original, timeout);
        let deferred = deferred.clone();
        Ok(async move {
            let resolved = request
                .await
                .into_response()
                .context("resolving workspace symbol")?;
            let OneOf::Left(location) = resolved.location else {
                bail!("language server returned a workspace symbol without a range");
            };
            // Servers may encode the same path differently when resolving.
            ensure!(
                location.uri.to_file_path() == Ok(original_path),
                "workspace symbol resolution changed the URI"
            );
            deferred
                .resolved
                .get_or_init(|| range_from_lsp(location.range));
            Ok(())
        })
    }
}
