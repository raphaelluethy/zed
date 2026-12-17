use std::any::Any;

use anyhow::{Result, anyhow};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{
    GotoDefinitionParams, NotificationOrRequest, ProgressToken, ReferenceParams, RequestId,
    WorkspaceSymbolParams,
    notification::{Notification as _, Progress},
    request::{self, Request as _},
};

const TOKEN_PREFIX: &str = "zed/partial/";
const MAX_PARTIAL_RESULT_BYTES: usize = 16 * 1024 * 1024;
const MAX_PARTIAL_RESULT_ITEMS: usize = 100_000;

pub(super) struct PartialResults {
    received_bytes: usize,
    items: Result<Vec<Value>>,
}

impl PartialResults {
    pub(super) fn register<T: request::Request>(id: i32, params: &mut T::Params) -> Option<Self> {
        // Only these methods stream arrays that can be decoded as a single result.
        // The project uses its own workspace/symbol request to preserve resolve data.
        let params = params as &mut dyn Any;
        let (partial, work_done) = match T::METHOD {
            request::WorkspaceSymbolRequest::METHOD => {
                let params = params.downcast_mut::<WorkspaceSymbolParams>()?;
                (
                    &mut params.partial_result_params,
                    &params.work_done_progress_params,
                )
            }
            request::References::METHOD => {
                let params = params.downcast_mut::<ReferenceParams>()?;
                (
                    &mut params.partial_result_params,
                    &params.work_done_progress_params,
                )
            }
            request::GotoDeclaration::METHOD
            | request::GotoDefinition::METHOD
            | request::GotoImplementation::METHOD
            | request::GotoTypeDefinition::METHOD => {
                let params = params.downcast_mut::<GotoDefinitionParams>()?;
                (
                    &mut params.partial_result_params,
                    &params.work_done_progress_params,
                )
            }
            _ => return None,
        };
        let token = ProgressToken::String(format!("{TOKEN_PREFIX}{id}"));
        if partial.partial_result_token.is_some()
            || work_done.work_done_token.as_ref() == Some(&token)
        {
            return None;
        }
        partial.partial_result_token = Some(token);
        Some(Self {
            received_bytes: 0,
            items: Ok(Vec::new()),
        })
    }

    /// Returns the request a `$/progress` message streams results for, with its items
    /// unless the chunk is malformed. Callers consume both kinds.
    pub(super) fn chunk(
        message: &mut NotificationOrRequest,
    ) -> Option<(RequestId, Option<Vec<Value>>)> {
        if message.id.is_some() || message.method != Progress::METHOD {
            return None;
        }
        let params = message.params.as_mut()?;
        let suffix = params.get("token")?.as_str()?.strip_prefix(TOKEN_PREFIX)?;
        let id = suffix.parse::<i32>().ok()?;
        if suffix != id.to_string() {
            return None;
        }
        let items = params
            .get_mut("value")
            .and_then(Value::as_array_mut)
            .map(std::mem::take);
        Some((RequestId::Int(id), items))
    }

    pub(super) fn append(&mut self, items: Vec<Value>, message_bytes: usize) {
        let Ok(all_items) = &mut self.items else {
            return;
        };
        // Count the wire bytes as well as items because opaque symbol data can be large.
        self.received_bytes = self.received_bytes.saturating_add(message_bytes);
        if self.received_bytes > MAX_PARTIAL_RESULT_BYTES
            || items.len() > MAX_PARTIAL_RESULT_ITEMS - all_items.len()
        {
            self.items = Err(anyhow!("LSP partial result limit exceeded"));
            return;
        }
        all_items.extend(items);
    }

    pub(super) fn finish<T: DeserializeOwned>(self, response: &str) -> Result<T> {
        // LSP requires an empty final response after streaming. Some servers
        // repeat the whole result instead, so never append a nonempty response.
        if self.received_bytes > 0
            && (response == "null"
                || response
                    .strip_prefix('[')
                    .and_then(|contents| contents.strip_suffix(']'))
                    .is_some_and(|contents| contents.trim().is_empty()))
        {
            Ok(serde_json::from_value(Value::Array(self.items?))?)
        } else {
            Ok(serde_json::from_str(response)?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GotoDefinitionResponse, Range};
    use serde_json::json;

    #[test]
    fn partial_results_preserve_caller_tokens_and_skip_other_methods() {
        let mut params = WorkspaceSymbolParams::default();
        let token = ProgressToken::Number(7);
        params.partial_result_params.partial_result_token = Some(token.clone());
        assert!(
            PartialResults::register::<request::WorkspaceSymbolRequest>(0, &mut params).is_none()
        );
        assert_eq!(
            params.partial_result_params.partial_result_token,
            Some(token)
        );

        let mut same_token = WorkspaceSymbolParams::default();
        same_token.work_done_progress_params.work_done_token =
            Some(ProgressToken::String(format!("{TOKEN_PREFIX}2")));
        assert!(
            PartialResults::register::<request::WorkspaceSymbolRequest>(2, &mut same_token)
                .is_none()
        );
        assert!(
            same_token
                .partial_result_params
                .partial_result_token
                .is_none()
        );

        let mut diagnostics = crate::WorkspaceDiagnosticParams {
            identifier: None,
            previous_result_ids: Vec::new(),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        assert!(
            PartialResults::register::<request::WorkspaceDiagnosticRequest>(1, &mut diagnostics)
                .is_none()
        );
        assert!(
            diagnostics
                .partial_result_params
                .partial_result_token
                .is_none()
        );
    }

    #[test]
    fn partial_results_reject_overflow_without_returning_a_prefix() {
        for sizes in [
            [MAX_PARTIAL_RESULT_BYTES + 1, 1],
            [1, MAX_PARTIAL_RESULT_BYTES],
        ] {
            let mut results = PartialResults::register::<request::WorkspaceSymbolRequest>(
                0,
                &mut WorkspaceSymbolParams::default(),
            )
            .expect("symbol request");
            for size in sizes {
                results.append(vec![json!("item")], size);
            }
            assert!(results.finish::<Value>("null").is_err());
        }
    }

    #[test]
    fn partial_results_use_the_final_response_when_complete() {
        let results = || {
            PartialResults::register::<request::WorkspaceSymbolRequest>(
                0,
                &mut WorkspaceSymbolParams::default(),
            )
            .expect("symbol request")
        };
        assert_eq!(
            results().finish::<Value>("null").expect("no results"),
            Value::Null
        );
        let mut repeated = results();
        repeated.append(vec![json!({"name": "Car"})], 100);
        assert_eq!(
            repeated
                .finish::<Value>(r#"[{"name":"Car"},{"name":"Bus"}]"#)
                .expect("complete response"),
            json!([{"name": "Car"}, {"name": "Bus"}]),
        );
    }

    #[test]
    fn partial_results_consume_non_array_chunks() {
        let mut message = NotificationOrRequest {
            id: None,
            method: Progress::METHOD.into(),
            params: Some(json!({"token": "zed/partial/3", "value": null})),
        };
        assert_eq!(
            PartialResults::chunk(&mut message),
            Some((RequestId::Int(3), None))
        );
    }

    #[test]
    fn partial_results_preserve_navigation_variants() {
        let range = Range::default();
        let location = json!({"uri":"file:///one", "range":range});
        let link =
            json!({"targetUri":"file:///two", "targetRange":range, "targetSelectionRange":range});
        let results = || PartialResults {
            received_bytes: 0,
            items: Ok(Vec::new()),
        };

        let mut links = results();
        links.append(vec![link.clone()], 100);
        assert!(
            matches!(links.finish::<GotoDefinitionResponse>("[ ]"), Ok(GotoDefinitionResponse::Link(links)) if links.len() == 1)
        );

        let mut mixed = results();
        mixed.append(vec![link], 100);
        mixed.append(vec![location], 100);
        assert!(mixed.finish::<GotoDefinitionResponse>("null").is_err());
    }
}
