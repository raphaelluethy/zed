use super::*;

#[derive(Debug)]
pub(crate) struct GetMonikers {
    pub position: PointUtf16,
}

#[async_trait(?Send)]
impl LspCommand for GetMonikers {
    type Response = Vec<lsp::Moniker>;
    type LspRequest = lsp::request::MonikerRequest;
    type ProtoRequest = proto::GetMonikers;

    fn display_name(&self) -> &str {
        "Get symbol IDs"
    }

    fn check_capabilities(&self, capabilities: AdapterServerCapabilities<'_>) -> bool {
        matches!(
            capabilities.server_capabilities.moniker_provider,
            Some(OneOf::Left(true) | OneOf::Right(_))
        )
    }

    fn to_lsp(
        &self,
        path: &Path,
        _: &Buffer,
        _: &Arc<LanguageServer>,
        _: &App,
    ) -> Result<lsp::MonikerParams> {
        Ok(lsp::MonikerParams {
            text_document_position_params: make_lsp_text_document_position(path, self.position)?,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
    }

    async fn response_from_lsp(
        self,
        monikers: Option<Vec<lsp::Moniker>>,
        _: Entity<LspStore>,
        _: Entity<Buffer>,
        _: LanguageServerId,
        _: AsyncApp,
    ) -> Result<Self::Response> {
        Ok(monikers.unwrap_or_default())
    }

    fn to_proto(&self, project_id: u64, buffer: &Buffer) -> proto::GetMonikers {
        proto::GetMonikers {
            project_id,
            buffer_id: buffer.remote_id().into(),
            position: Some(serialize_anchor(&buffer.anchor_before(self.position))),
            version: serialize_version(&buffer.version()),
        }
    }

    async fn from_proto(
        message: proto::GetMonikers,
        _: Entity<LspStore>,
        buffer: Entity<Buffer>,
        mut cx: AsyncApp,
    ) -> Result<Self> {
        let position = message
            .position
            .and_then(deserialize_anchor)
            .context("invalid moniker position")?;
        buffer
            .update(&mut cx, |buffer, _| {
                buffer.wait_for_version(deserialize_version(&message.version))
            })
            .await?;
        Ok(Self {
            position: buffer.read_with(&cx, |buffer, _| position.to_point_utf16(buffer)),
        })
    }

    fn response_to_proto(
        response: Self::Response,
        _: &mut LspStore,
        _: PeerId,
        _: &clock::Global,
        _: &mut App,
    ) -> proto::GetMonikersResponse {
        proto::GetMonikersResponse {
            monikers: response.into_iter().map(moniker_to_proto).collect(),
        }
    }

    async fn response_from_proto(
        self,
        message: proto::GetMonikersResponse,
        _: Entity<LspStore>,
        _: Entity<Buffer>,
        _: AsyncApp,
    ) -> Result<Self::Response> {
        message
            .monikers
            .into_iter()
            .map(moniker_from_proto)
            .collect()
    }

    fn buffer_id_from_proto(message: &proto::GetMonikers) -> Result<BufferId> {
        BufferId::new(message.buffer_id)
    }
}

fn moniker_to_proto(moniker: lsp::Moniker) -> proto::Moniker {
    use proto::moniker::{Kind, UniquenessLevel};

    proto::Moniker {
        scheme: moniker.scheme,
        identifier: moniker.identifier,
        unique: match moniker.unique {
            lsp::UniquenessLevel::Document => UniquenessLevel::Document,
            lsp::UniquenessLevel::Project => UniquenessLevel::Project,
            lsp::UniquenessLevel::Group => UniquenessLevel::Group,
            lsp::UniquenessLevel::Scheme => UniquenessLevel::Scheme,
            lsp::UniquenessLevel::Global => UniquenessLevel::Global,
        }
        .into(),
        kind: moniker.kind.map(|kind| match kind {
            lsp::MonikerKind::Import => Kind::Import.into(),
            lsp::MonikerKind::Export => Kind::Export.into(),
            lsp::MonikerKind::Local => Kind::Local.into(),
        }),
    }
}

fn moniker_from_proto(moniker: proto::Moniker) -> Result<lsp::Moniker> {
    use proto::moniker::{Kind, UniquenessLevel};

    Ok(lsp::Moniker {
        scheme: moniker.scheme,
        identifier: moniker.identifier,
        unique: match UniquenessLevel::try_from(moniker.unique)? {
            UniquenessLevel::Document => lsp::UniquenessLevel::Document,
            UniquenessLevel::Project => lsp::UniquenessLevel::Project,
            UniquenessLevel::Group => lsp::UniquenessLevel::Group,
            UniquenessLevel::Scheme => lsp::UniquenessLevel::Scheme,
            UniquenessLevel::Global => lsp::UniquenessLevel::Global,
        },
        kind: moniker
            .kind
            .map(Kind::try_from)
            .transpose()?
            .map(|kind| match kind {
                Kind::Import => lsp::MonikerKind::Import,
                Kind::Export => lsp::MonikerKind::Export,
                Kind::Local => lsp::MonikerKind::Local,
            }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moniker_provider_support() {
        let request = GetMonikers {
            position: PointUtf16::default(),
        };
        for (provider, expected) in [
            (None, false),
            (Some(OneOf::Left(false)), false),
            (Some(OneOf::Left(true)), true),
            (
                Some(OneOf::Right(lsp::MonikerServerCapabilities::Options(
                    lsp::MonikerOptions {
                        work_done_progress_options: Default::default(),
                    },
                ))),
                true,
            ),
        ] {
            let capabilities = ServerCapabilities {
                moniker_provider: provider,
                ..Default::default()
            };
            assert_eq!(
                request.check_capabilities(AdapterServerCapabilities {
                    server_capabilities: &capabilities,
                    code_action_kinds: None,
                }),
                expected,
            );
        }
    }

    #[test]
    fn moniker_proto_round_trip() -> Result<()> {
        for kind in [
            None,
            Some(lsp::MonikerKind::Import),
            Some(lsp::MonikerKind::Export),
            Some(lsp::MonikerKind::Local),
        ] {
            let moniker = lsp::Moniker {
                scheme: "tsc".into(),
                identifier: "src/module:SomeSymbol".into(),
                unique: lsp::UniquenessLevel::Scheme,
                kind,
            };
            assert_eq!(
                moniker_from_proto(moniker_to_proto(moniker.clone()))?,
                moniker
            );
        }
        Ok(())
    }
}
