use super::*;

#[derive(Debug)]
pub(crate) struct GetSelectionRanges {
    pub positions: Vec<usize>,
    pub version: Global,
}

fn selection_range_chain(
    buffer: &Buffer,
    position: usize,
    selection: lsp::SelectionRange,
) -> Vec<Range<usize>> {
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

#[async_trait(?Send)]
impl LspCommand for GetSelectionRanges {
    type Response = Vec<Vec<Range<usize>>>;
    type LspRequest = lsp::request::SelectionRangeRequest;
    type ProtoRequest = proto::GetSelectionRanges;

    fn display_name(&self) -> &str {
        "Selection ranges"
    }

    fn check_capabilities(&self, capabilities: AdapterServerCapabilities<'_>) -> bool {
        !matches!(
            capabilities.server_capabilities.selection_range_provider,
            None | Some(lsp::SelectionRangeProviderCapability::Simple(false))
        )
    }

    fn to_lsp(
        &self,
        path: &Path,
        buffer: &Buffer,
        _: &Arc<LanguageServer>,
        _: &App,
    ) -> Result<lsp::SelectionRangeParams> {
        anyhow::ensure!(
            buffer.version() == self.version,
            "Buffer changed before selection range request"
        );
        let positions = self
            .positions
            .iter()
            .map(|&offset| {
                anyhow::ensure!(
                    buffer.clip_offset(offset, Bias::Left) == offset,
                    "Invalid selection offset"
                );
                Ok(point_to_lsp(buffer.offset_to_point_utf16(offset)))
            })
            .collect::<Result<_>>()?;
        Ok(lsp::SelectionRangeParams {
            text_document: make_text_document_identifier(path)?,
            positions,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
    }

    async fn response_from_lsp(
        self,
        message: Option<Vec<lsp::SelectionRange>>,
        _: Entity<LspStore>,
        buffer: Entity<Buffer>,
        _: LanguageServerId,
        cx: AsyncApp,
    ) -> Result<Self::Response> {
        let Some(selections) = message else {
            return Ok(Vec::new());
        };
        Ok(buffer.read_with(&cx, |buffer, _| {
            if buffer.version() != self.version || selections.len() != self.positions.len() {
                return Vec::new();
            }
            self.positions
                .into_iter()
                .zip(selections)
                .map(|(position, selection)| selection_range_chain(buffer, position, selection))
                .collect()
        }))
    }

    fn to_proto(&self, project_id: u64, buffer: &Buffer) -> proto::GetSelectionRanges {
        proto::GetSelectionRanges {
            project_id,
            buffer_id: buffer.remote_id().to_proto(),
            offsets: self.positions.iter().map(|&offset| offset as u64).collect(),
            version: serialize_version(&self.version),
        }
    }

    async fn from_proto(
        message: proto::GetSelectionRanges,
        _: Entity<LspStore>,
        buffer: Entity<Buffer>,
        mut cx: AsyncApp,
    ) -> Result<Self> {
        let version = deserialize_version(&message.version);
        buffer
            .update(&mut cx, |buffer, _| {
                buffer.wait_for_version(version.clone())
            })
            .await?;
        Ok(Self {
            positions: message
                .offsets
                .into_iter()
                .map(usize::try_from)
                .collect::<Result<_, _>>()?,
            version,
        })
    }

    fn response_to_proto(
        response: Self::Response,
        _: &mut LspStore,
        _: PeerId,
        buffer_version: &Global,
        _: &mut App,
    ) -> proto::GetSelectionRangesResponse {
        proto::GetSelectionRangesResponse {
            chains: response
                .into_iter()
                .map(|chain| proto::get_selection_ranges_response::Chain {
                    ranges: chain
                        .into_iter()
                        .map(|range| proto::Range {
                            start: range.start as u64,
                            end: range.end as u64,
                        })
                        .collect(),
                })
                .collect(),
            version: serialize_version(buffer_version),
        }
    }

    async fn response_from_proto(
        self,
        message: proto::GetSelectionRangesResponse,
        _: Entity<LspStore>,
        buffer: Entity<Buffer>,
        cx: AsyncApp,
    ) -> Result<Self::Response> {
        if message.chains.len() != self.positions.len()
            || deserialize_version(&message.version) != self.version
        {
            return Ok(Vec::new());
        }
        buffer.read_with(&cx, |buffer, _| {
            if buffer.version() != self.version {
                return Ok(Vec::new());
            }
            message
                .chains
                .into_iter()
                .zip(self.positions)
                .map(|(chain, position)| {
                    let mut previous = position..position;
                    let mut ranges = Vec::new();
                    for range in chain.ranges {
                        let range = usize::try_from(range.start)?..usize::try_from(range.end)?;
                        if range.start > previous.start
                            || range.end < previous.end
                            || buffer.clip_offset(range.start, Bias::Left) != range.start
                            || buffer.clip_offset(range.end, Bias::Left) != range.end
                        {
                            break;
                        }
                        previous = range.clone();
                        ranges.push(range);
                    }
                    Ok(ranges)
                })
                .collect()
        })
    }

    fn buffer_id_from_proto(message: &proto::GetSelectionRanges) -> Result<BufferId> {
        BufferId::new(message.buffer_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;

    #[gpui::test]
    fn selection_range_chain_validates_utf16_and_parent_containment(cx: &mut gpui::TestAppContext) {
        let buffer = cx.new(|cx| Buffer::local("😀foo", cx));
        let chain = |columns: &[Range<u32>]| {
            let mut parent = None;
            for range in columns.iter().rev() {
                parent = Some(Box::new(lsp::SelectionRange {
                    range: lsp::Range::new(
                        lsp::Position::new(0, range.start),
                        lsp::Position::new(0, range.end),
                    ),
                    parent,
                }));
            }
            buffer.read_with(cx, |buffer, _| {
                selection_range_chain(buffer, 5, *parent.expect("nonempty test chain"))
            })
        };
        assert_eq!(chain(&[3..3, 2..4, 2..4, 0..5]), vec![4..6, 0..7]);
        assert_eq!(chain(&[2..4, 3..5, 0..5]), vec![4..6]);
        assert!(chain(&[1..4]).is_empty());
        assert!(chain(&[2..6]).is_empty());
        assert!(chain(&[4..5]).is_empty());
    }

    #[test]
    fn selection_range_provider_support() {
        let request = GetSelectionRanges {
            positions: vec![0],
            version: Global::new(),
        };
        for (provider, expected) in [
            (None, false),
            (Some(false.into()), false),
            (Some(true.into()), true),
            (Some(lsp::SelectionRangeOptions::default().into()), true),
        ] {
            let capabilities = ServerCapabilities {
                selection_range_provider: provider,
                ..Default::default()
            };
            assert_eq!(
                request.check_capabilities(AdapterServerCapabilities {
                    server_capabilities: &capabilities,
                    code_action_kinds: None,
                }),
                expected
            );
        }
    }
}
