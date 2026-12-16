use std::str;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use collections::HashMap;
use futures::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt as _, SinkExt as _,
    channel::mpsc::{Receiver, Sender, channel},
    io::BufReader,
};
use gpui::{BackgroundExecutor, Task};
use parking_lot::Mutex;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, value::RawValue};

use crate::{
    IoHandler, IoKind, JSON_RPC_VERSION, NotificationOrRequest, PartialResults, RequestId,
    ResponseError, ResponseErrorCode, ResponseHandler, notification,
};

const HEADER_DELIMITER: &[u8; 4] = b"\r\n\r\n";

/// Bounds the number of incoming LSP messages buffered between the background
/// reader and the foreground dispatcher. When the queue is full, the reader
/// stops reading the server's stdout, letting the OS pipe apply backpressure
/// to the server instead of buffering messages in memory without limit while
/// the foreground thread is unresponsive.
pub(crate) const INCOMING_MESSAGE_QUEUE_CAPACITY: usize = 128;

type IncomingRequest = Result<NotificationOrRequest, (Option<RequestId>, ResponseError)>;

#[derive(Deserialize)]
pub(super) struct IncomingMessage<'a> {
    jsonrpc: &'a str,
    pub(super) id: Option<RequestId>,
    #[serde(default, deserialize_with = "present")]
    method: Option<String>,
    params: Option<Value>,
    #[serde(default, borrow, deserialize_with = "present")]
    result: Option<&'a RawValue>,
    #[serde(default, deserialize_with = "present")]
    error: Option<Option<ResponseError>>,
}

// A null result is a valid success. A null error without a result is still a
// malformed response, so we must distinguish both fields from missing ones.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

enum Message<'a> {
    Request(IncomingRequest),
    Response(Option<RequestId>, Result<&'a RawValue, ResponseError>),
}

fn parse_message(message: &str) -> Message<'_> {
    let invalid_request = |id| {
        Message::Request(Err((
            id,
            ResponseError::new(ResponseErrorCode::InvalidRequest, "Invalid request"),
        )))
    };
    let invalid_response = |id| {
        Message::Response(
            id,
            Err(ResponseError::new(
                ResponseErrorCode::InvalidRequest,
                "Invalid JSON-RPC response",
            )),
        )
    };
    let incoming = match serde_json::from_str::<IncomingMessage>(message) {
        Ok(incoming) if message.trim_start().starts_with('{') => incoming,
        _ => {
            // Only reparse malformed messages. We need the original id for errors,
            // and must never send an error response to another response.
            let Ok(value) = serde_json::from_str::<Value>(message) else {
                return Message::Request(Err((
                    None,
                    ResponseError::new(ResponseErrorCode::ParseError, "Invalid JSON"),
                )));
            };
            let id = value
                .get("id")
                .and_then(|id| RequestId::deserialize(id).ok());
            if value.get("method").is_none()
                && (value.get("result").is_some() || value.get("error").is_some())
            {
                return invalid_response(id);
            }
            return invalid_request(id);
        }
    };
    if let Some(method) = incoming.method {
        if incoming.jsonrpc != JSON_RPC_VERSION
            || incoming.error.is_some()
            || incoming.result.is_some()
        {
            return invalid_request(incoming.id);
        }
        return Message::Request(Ok(NotificationOrRequest {
            id: incoming.id,
            method,
            params: incoming.params,
        }));
    }
    match (incoming.jsonrpc, incoming.error, incoming.result) {
        // Some serializers emit a null placeholder for the unused response field.
        (JSON_RPC_VERSION, Some(Some(error)), result)
            if result.is_none_or(|result| result.get() == "null") =>
        {
            Message::Response(incoming.id, Err(error))
        }
        (JSON_RPC_VERSION, None | Some(None), Some(result)) => {
            Message::Response(incoming.id, Ok(result))
        }
        (_, None, None) => invalid_request(incoming.id),
        _ => invalid_response(incoming.id),
    }
}

fn parse_headers(headers: &str) -> Result<(usize, bool)> {
    let mut length = None;
    let mut utf8 = true;
    for line in headers.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("Content-Length") {
            let value = value.trim().parse::<usize>()?;
            anyhow::ensure!(
                length.is_none_or(|previous| previous == value),
                "conflicting LSP message lengths"
            );
            length = Some(value);
        } else if name.eq_ignore_ascii_case("Content-Type") {
            for parameter in value.split(';').skip(1) {
                if let Some((key, value)) = parameter.split_once('=')
                    && key.trim().eq_ignore_ascii_case("charset")
                {
                    let charset = value.trim().trim_matches('"');
                    utf8 &= charset.eq_ignore_ascii_case("utf-8")
                        || charset.eq_ignore_ascii_case("utf8");
                }
            }
        }
    }
    Ok((
        length.with_context(|| format!("invalid LSP message header {headers:?}"))?,
        utf8,
    ))
}

/// Handler for stdout of language server.
pub struct LspStdoutHandler {
    pub(super) loop_handle: Task<Result<()>>,
    pub(super) incoming_messages: Receiver<IncomingRequest>,
}

async fn read_headers<Stdout>(reader: &mut BufReader<Stdout>, buffer: &mut Vec<u8>) -> Result<()>
where
    Stdout: AsyncRead + Unpin + Send + 'static,
{
    loop {
        if buffer.ends_with(HEADER_DELIMITER) {
            return Ok(());
        }

        if reader.read_until(b'\n', buffer).await? == 0 {
            anyhow::bail!("cannot read LSP message headers");
        }
    }
}

impl LspStdoutHandler {
    pub fn new<Input>(
        stdout: Input,
        response_handlers: Arc<Mutex<Option<HashMap<RequestId, ResponseHandler>>>>,
        io_handlers: Arc<Mutex<HashMap<i32, IoHandler>>>,
        cx: BackgroundExecutor,
    ) -> Self
    where
        Input: AsyncRead + Unpin + Send + 'static,
    {
        let (tx, notifications_channel) = channel(INCOMING_MESSAGE_QUEUE_CAPACITY);
        let loop_handle = cx.spawn(Self::handler(stdout, tx, response_handlers, io_handlers));
        Self {
            loop_handle,
            incoming_messages: notifications_channel,
        }
    }

    async fn handler<Input>(
        stdout: Input,
        mut notifications_sender: Sender<IncomingRequest>,
        response_handlers: Arc<Mutex<Option<HashMap<RequestId, ResponseHandler>>>>,
        io_handlers: Arc<Mutex<HashMap<i32, IoHandler>>>,
    ) -> anyhow::Result<()>
    where
        Input: AsyncRead + Unpin + Send + 'static,
    {
        let mut stdout = BufReader::new(stdout);

        let mut buffer = Vec::new();

        loop {
            buffer.clear();

            read_headers(&mut stdout, &mut buffer).await?;

            let headers = std::str::from_utf8(&buffer)?;

            let (message_len, utf8) = parse_headers(headers)?;
            buffer.clear();
            buffer.try_reserve(message_len)?;
            buffer.resize(message_len, 0);
            stdout.read_exact(&mut buffer).await?;

            let Some(message) = str::from_utf8(&buffer).ok().filter(|_| utf8) else {
                notifications_sender
                    .send(Err((
                        None,
                        ResponseError::new(
                            ResponseErrorCode::ParseError,
                            "LSP requires UTF-8 encoded messages",
                        ),
                    )))
                    .await?;
                continue;
            };
            let parsed = parse_message(message);
            // Raw RPC logs can be forwarded to other project participants. Keep
            // server telemetry out of those logs and the unhandled-message log.
            if let Message::Request(Ok(request)) = &parsed
                && request.id.is_none()
                && request.method
                    == <notification::TelemetryEvent as notification::Notification>::METHOD
            {
                continue;
            }
            log::trace!("incoming message: {message}");
            for handler in io_handlers.lock().values_mut() {
                handler(IoKind::StdOut, message);
            }

            match parsed {
                Message::Request(mut request) => {
                    // Responses bypass the foreground queue, so collect chunks here
                    // before the final response can remove their request handler.
                    if let Ok(message) = &mut request
                        && let Some((id, items)) = PartialResults::chunk(message)
                    {
                        // Malformed chunks are consumed without counting as results.
                        if let Some(items) = items
                            && let Some(partial_results) = response_handlers
                                .lock()
                                .as_mut()
                                .and_then(|handlers| handlers.get_mut(&id))
                                .and_then(|handler| handler.partial_results.as_mut())
                        {
                            partial_results.append(items, message_len);
                        }
                        continue;
                    }
                    notifications_sender.send(request).await?;
                }
                Message::Response(Some(id), response) => {
                    let handler = response_handlers
                        .lock()
                        .as_mut()
                        .and_then(|handlers| handlers.remove(&id));
                    if let Some(handler) = handler {
                        (handler.respond)(
                            response.map(|result| result.get().to_owned()),
                            handler.partial_results,
                        )
                        .await;
                    }
                }
                Message::Response(None, _) => {
                    log::warn!("received JSON-RPC response without a request id")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{AsyncWriteExt as _, StreamExt as _};
    use gpui::TestAppContext;

    #[gpui::test]
    async fn test_backpressure_when_messages_are_not_consumed(cx: &mut TestAppContext) {
        let total_messages = INCOMING_MESSAGE_QUEUE_CAPACITY * 4;
        let (mut writer, reader) = async_pipe::pipe();
        let mut handler = LspStdoutHandler::new(
            reader,
            Arc::new(Mutex::new(Some(HashMap::default()))),
            Arc::new(Mutex::new(HashMap::default())),
            cx.background_executor.clone(),
        );

        cx.background_executor
            .spawn(async move {
                let payload = r#"{"jsonrpc":"2.0","method":"test/notification","params":{}}"#;
                let message = format!("Content-Length: {}\r\n\r\n{}", payload.len(), payload);
                for _ in 0..total_messages {
                    writer.write_all(message.as_bytes()).await.unwrap();
                }
            })
            .detach();

        cx.run_until_parked();
        let mut received = 0;
        while handler.incoming_messages.try_recv().is_ok() {
            received += 1;
        }
        assert!(
            received < total_messages,
            "the reader buffered all {total_messages} messages while the consumer was wedged"
        );
        assert!(
            received <= INCOMING_MESSAGE_QUEUE_CAPACITY + 2,
            "expected at most {} buffered messages, got {received}",
            INCOMING_MESSAGE_QUEUE_CAPACITY + 2
        );

        while received < total_messages {
            assert!(
                handler.incoming_messages.next().await.is_some(),
                "the message stream ended after {received} of {total_messages} messages"
            );
            received += 1;
        }
    }

    #[test]
    fn test_parse_headers() {
        for charset in ["UTF-8", "utf8", "\"Utf-8\""] {
            let header = format!(
                "content-type: application/vscode-jsonrpc; Charset = {charset}\r\nCONTENT-LENGTH:   15\r\n\r\n"
            );
            assert_eq!(parse_headers(&header).expect("valid headers"), (15, true));
        }
        assert_eq!(parse_headers("Content-Length: 13\r\nContent-Type: application/vscode-jsonrpc;charset=utf-16\r\n\r\n").expect("valid headers"), (13, false));
        assert!(parse_headers("Content-Length: 0\r\nContent-Length: 3\r\n\r\n").is_err());
        assert!(parse_headers("X-Content-Length: 1\r\n\r\n").is_err());
    }

    #[test]
    fn test_json_rpc_null_notification_id() {
        assert!(matches!(
            parse_message(r#"{"jsonrpc":"2.0","id":null,"method":"test/notification","params":{}}"#),
            Message::Request(Ok(NotificationOrRequest { id: None, method, .. }))
                if method == "test/notification"
        ));
    }

    #[test]
    fn test_json_rpc_response_validation() {
        for message in [
            r#"{"jsonrpc":"2.0","id":0,"result":null}"#,
            r#"{"jsonrpc":"2.0","id":0,"result":null,"error":null}"#,
        ] {
            assert!(matches!(
                parse_message(message),
                Message::Response(Some(RequestId::Int(0)), Ok(value)) if value.get() == "null"
            ));
        }
        assert!(matches!(
            parse_message(r#"{"jsonrpc":"2.0","id":0,"result":42,"error":null}"#),
            Message::Response(Some(RequestId::Int(0)), Ok(value)) if value.get() == "42"
        ));
        assert!(matches!(
            parse_message(r#"{"jsonrpc":"2.0","id":0,"result":null,"error":{"code":-32603,"message":"error","data":42}}"#),
            Message::Response(Some(RequestId::Int(0)), Err(error))
                if error.code == ResponseErrorCode::InternalError
                    && error.message == "error"
                    && error.data == Some(Value::from(42))
        ));
        for message in [
            r#"{"jsonrpc":"2.0","id":0,"result":42,"error":{"code":-32603,"message":"error"}}"#,
            r#"{"jsonrpc":"2.0","id":0,"result":42,"error":false}"#,
            r#"{"jsonrpc":"2.0","id":0,"error":false}"#,
            r#"{"jsonrpc":"2.0","id":0,"error":null}"#,
            r#"{"jsonrpc":"1.0","id":0,"result":42}"#,
        ] {
            assert!(matches!(
                parse_message(message),
                Message::Response(Some(RequestId::Int(0)), Err(error))
                    if error.code == ResponseErrorCode::InvalidRequest
            ));
        }
        assert!(matches!(
            parse_message(
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}"#
            ),
            Message::Response(None, Err(error)) if error.code == ResponseErrorCode::ParseError
        ));
    }

    #[gpui::test]
    async fn test_read_headers() {
        let mut buf = Vec::new();
        let mut reader = BufReader::new(b"Content-Length: 123\r\n\r\n" as &[u8]);
        read_headers(&mut reader, &mut buf).await.unwrap();
        assert_eq!(buf, b"Content-Length: 123\r\n\r\n");

        let mut buf = Vec::new();
        let mut reader = BufReader::new(b"Content-Type: application/vscode-jsonrpc\r\nContent-Length: 1235\r\n\r\n{\"somecontent\":123}" as &[u8]);
        read_headers(&mut reader, &mut buf).await.unwrap();
        assert_eq!(
            buf,
            b"Content-Type: application/vscode-jsonrpc\r\nContent-Length: 1235\r\n\r\n"
        );

        let mut buf = Vec::new();
        let mut reader = BufReader::new(b"Content-Length: 1235\r\nContent-Type: application/vscode-jsonrpc\r\n\r\n{\"somecontent\":true}" as &[u8]);
        read_headers(&mut reader, &mut buf).await.unwrap();
        assert_eq!(
            buf,
            b"Content-Length: 1235\r\nContent-Type: application/vscode-jsonrpc\r\n\r\n"
        );
    }
}
