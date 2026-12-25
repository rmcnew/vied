//! JSON-RPC 2.0 over the base protocol of the Language Server Protocol: each message is a
//! `Content-Length` header block followed by a JSON body.
//!
//! A language server is a program from outside vied, so everything read from it is checked
//! before it is kept (design G28): a header line longer than [`MAX_HEADER_LINE`], more than
//! [`MAX_HEADERS`] headers, or a body longer than the connection's limit ends the connection
//! with an error. The body's buffer is allocated only after its length has been checked, so a
//! server cannot make vied allocate memory by announcing a huge message.
//!
//! Message bodies hold file contents, so nothing here logs them, and the `Debug` output of a
//! [`Message`] shows its method and id only.

use std::fmt;
use std::io;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The longest header line read, in bytes, its line break included.
pub const MAX_HEADER_LINE: usize = 1024;

/// The most header lines a message may have.
pub const MAX_HEADERS: usize = 32;

/// The JSON-RPC error code of a request the client cancelled.
pub const REQUEST_CANCELLED: i64 = -32800;

/// The JSON-RPC error code of a method the receiver does not know.
pub const METHOD_NOT_FOUND: i64 = -32601;

/// The JSON-RPC error code of a request with invalid parameters.
pub const INVALID_PARAMS: i64 = -32602;

/// An error of the connection to a language server or an agent.
#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    /// The program's output (a language server's or an agent's) ended in the middle of a
    /// message.
    #[error("the program's output ended in the middle of a message")]
    Truncated,
    /// Reading or writing failed.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// A header line is too long.
    #[error("a header line is longer than {MAX_HEADER_LINE} bytes")]
    HeaderTooLong,
    /// A message has too many headers.
    #[error("a message has more than {MAX_HEADERS} headers")]
    TooManyHeaders,
    /// A header line is not `Name: value`, or `Content-Length` is not a number.
    #[error("invalid header line")]
    InvalidHeader,
    /// A message has no `Content-Length` header.
    #[error("a message has no Content-Length header")]
    MissingLength,
    /// A message is longer than the connection allows.
    #[error("a message of {size} bytes is longer than the limit of {limit} bytes")]
    TooLarge {
        /// The length the message announced.
        size: u64,
        /// The limit.
        limit: usize,
    },
    /// A message of a newline-delimited connection (the Agent Client Protocol) is longer
    /// than the connection allows.
    #[error("a message is longer than the limit of {limit} bytes")]
    LineTooLong {
        /// The limit.
        limit: usize,
    },
    /// The body is not a JSON-RPC message.
    #[error("invalid JSON-RPC message: {reason}")]
    Invalid {
        /// What is wrong.
        reason: String,
    },
}

pub use crate::core::lsp::protocol::RequestId;

fn id_to_json(id: &RequestId) -> Value {
    match id {
        RequestId::Number(n) => json!(n),
        RequestId::String(s) => json!(s),
    }
}

fn id_from_json(value: &Value) -> Option<RequestId> {
    match value {
        Value::Number(n) => n.as_i64().map(RequestId::Number),
        Value::String(s) => Some(RequestId::String(s.clone())),
        _ => None,
    }
}

/// The JSON-RPC code of a message that is not a valid request or response.
pub const INVALID_REQUEST: i64 = -32600;

/// The most characters of an error's data that [`ResponseError::detail`] shows.
const DATA_SHOWN: usize = 200;

/// The error a response carries.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResponseError {
    /// The JSON-RPC error code.
    pub code: i64,
    /// The message.
    pub message: String,
    /// More about the error, if the server says (`data`), where servers often explain a
    /// generic message.
    pub data: Option<Value>,
}

impl ResponseError {
    /// The message, with the error's data after it: as it is if a string, else as JSON,
    /// cut to a bounded length.
    ///
    /// # Examples
    ///
    /// ```
    /// use vied::lsp::jsonrpc::ResponseError;
    ///
    /// let error = ResponseError {
    ///     code: -32603,
    ///     message: "request failed".into(),
    ///     data: Some(serde_json::json!("no such file")),
    /// };
    /// assert_eq!(error.detail(), "request failed: no such file");
    /// ```
    #[must_use]
    pub fn detail(&self) -> String {
        let data = match &self.data {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(text)) => text.trim().to_string(),
            Some(other) => other.to_string(),
        };
        let data: String = if data.chars().count() > DATA_SHOWN {
            data.chars()
                .take(DATA_SHOWN)
                .chain(std::iter::once('…'))
                .collect()
        } else {
            data
        };
        match (self.message.is_empty(), data.is_empty()) {
            (_, true) => self.message.clone(),
            (true, false) => data,
            (false, false) => format!("{}: {data}", self.message),
        }
    }
}

impl fmt::Display for ResponseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.detail(), self.code)
    }
}

/// A JSON-RPC message.
#[derive(Clone, PartialEq)]
pub enum Message {
    /// A request, which the receiver answers.
    Request {
        /// Its id.
        id: RequestId,
        /// The method.
        method: String,
        /// The parameters (`null` when it has none).
        params: Value,
    },
    /// A notification, which the receiver does not answer.
    Notification {
        /// The method.
        method: String,
        /// The parameters (`null` when it has none).
        params: Value,
    },
    /// The answer to a request.
    Response {
        /// The request's id; `None` when the request could not be read.
        id: Option<RequestId>,
        /// The result or the error.
        result: Result<Value, ResponseError>,
    },
}

impl fmt::Debug for Message {
    /// Shows the kind, method, and id only: parameters and results hold file contents.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Message::Request { id, method, .. } => f
                .debug_struct("Request")
                .field("id", id)
                .field("method", method)
                .finish_non_exhaustive(),
            Message::Notification { method, .. } => f
                .debug_struct("Notification")
                .field("method", method)
                .finish_non_exhaustive(),
            Message::Response { id, result } => f
                .debug_struct("Response")
                .field("id", id)
                .field("ok", &result.is_ok())
                .finish_non_exhaustive(),
        }
    }
}

impl Message {
    /// Reads a message from a JSON body.
    ///
    /// # Errors
    ///
    /// Returns [`RpcError::Invalid`] if the body is not JSON, or not a request, a
    /// notification, or a response.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use vied::lsp::jsonrpc::{Message, RequestId};
    ///
    /// let body = br#"{"jsonrpc":"2.0","id":1,"result":null}"#;
    /// let message = Message::parse(body)?;
    /// assert!(matches!(message, Message::Response { id: Some(RequestId::Number(1)), .. }));
    /// # Ok(())
    /// # }
    /// ```
    pub fn parse(body: &[u8]) -> Result<Self, RpcError> {
        let value: Value = serde_json::from_slice(body).map_err(|e| RpcError::Invalid {
            reason: e.to_string(),
        })?;
        let Value::Object(mut object) = value else {
            return Err(RpcError::Invalid {
                reason: "the message is not an object".into(),
            });
        };
        let params = object.remove("params").unwrap_or(Value::Null);
        let id = object.get("id").map(id_from_json);
        if let Some(method) = object.get("method") {
            let Value::String(method) = method else {
                return Err(RpcError::Invalid {
                    reason: "the method is not a string".into(),
                });
            };
            return Ok(match id {
                Some(Some(id)) => Message::Request {
                    id,
                    method: method.clone(),
                    params,
                },
                Some(None) => {
                    return Err(RpcError::Invalid {
                        reason: "the request id is neither a number nor a string".into(),
                    });
                }
                None => Message::Notification {
                    method: method.clone(),
                    params,
                },
            });
        }
        let result = if object.contains_key("error") && object.contains_key("result") {
            // JSON-RPC 2.0: a response has one or the other. Its request fails rather than
            // trusting either.
            Err(ResponseError {
                code: INVALID_REQUEST,
                message: "the server's response has both a result and an error".into(),
                data: None,
            })
        } else if let Some(mut error) = object.remove("error") {
            Err(ResponseError {
                code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                data: error.as_object_mut().and_then(|e| e.remove("data")),
            })
        } else if let Some(result) = object.remove("result") {
            Ok(result)
        } else {
            return Err(RpcError::Invalid {
                reason: "the message has neither a method nor a result".into(),
            });
        };
        Ok(Message::Response {
            id: id.flatten(),
            result,
        })
    }

    /// The message as a JSON object.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("jsonrpc".into(), json!("2.0"));
        match self {
            Message::Request { id, method, params } => {
                object.insert("id".into(), id_to_json(id));
                object.insert("method".into(), json!(method));
                if !params.is_null() {
                    object.insert("params".into(), params.clone());
                }
            }
            Message::Notification { method, params } => {
                object.insert("method".into(), json!(method));
                if !params.is_null() {
                    object.insert("params".into(), params.clone());
                }
            }
            Message::Response { id, result } => {
                object.insert("id".into(), id.as_ref().map_or(Value::Null, id_to_json));
                match result {
                    Ok(value) => {
                        object.insert("result".into(), value.clone());
                    }
                    Err(error) => {
                        let mut value = json!({ "code": error.code, "message": error.message });
                        if let (Some(data), Some(fields)) = (&error.data, value.as_object_mut()) {
                            fields.insert("data".into(), data.clone());
                        }
                        object.insert("error".into(), value);
                    }
                }
            }
        }
        Value::Object(object)
    }

    /// The message with its header block, ready to write.
    #[must_use]
    pub fn frame(&self) -> Vec<u8> {
        let body = self.to_json().to_string();
        let mut framed = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        framed.extend_from_slice(body.as_bytes());
        framed
    }
}

/// Reads one header line, its line break included, into `line`; returns `false` at the end of
/// the input before any byte of the line.
async fn read_header_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut Vec<u8>,
) -> Result<bool, RpcError> {
    line.clear();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(false)
            } else {
                Err(RpcError::Truncated)
            };
        }
        let (taken, done) = match available.iter().position(|&b| b == b'\n') {
            Some(end) => (end + 1, true),
            None => (available.len(), false),
        };
        if line.len() + taken > MAX_HEADER_LINE {
            return Err(RpcError::HeaderTooLong);
        }
        line.extend_from_slice(available.get(..taken).unwrap_or_default());
        reader.consume(taken);
        if done {
            return Ok(true);
        }
    }
}

/// Reads one message body from `reader`, checking its headers and its length against
/// `limit`. Returns `None` at the end of the input between messages.
///
/// # Errors
///
/// Returns an [`RpcError`] if the input ends inside a message, a header is too long, invalid,
/// or one too many, `Content-Length` is missing, or the body is longer than `limit`.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use vied::lsp::jsonrpc::read_body;
///
/// let mut input: &[u8] = b"Content-Length: 2\r\n\r\n{}";
/// assert_eq!(read_body(&mut input, 1024).await?, Some(b"{}".to_vec()));
/// assert_eq!(read_body(&mut input, 1024).await?, None);
/// # Ok(())
/// # }
/// ```
pub async fn read_body<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> Result<Option<Vec<u8>>, RpcError> {
    let mut line = Vec::new();
    let mut length = None;
    let mut headers = 0;
    loop {
        if !read_header_line(reader, &mut line).await? {
            return if headers == 0 {
                Ok(None)
            } else {
                Err(RpcError::Truncated)
            };
        }
        if line == b"\r\n" || line == b"\n" {
            if headers == 0 {
                // A blank line between messages; some servers write one.
                continue;
            }
            break;
        }
        headers += 1;
        if headers > MAX_HEADERS {
            return Err(RpcError::TooManyHeaders);
        }
        let text = std::str::from_utf8(&line).map_err(|_| RpcError::InvalidHeader)?;
        let (name, value) = text
            .trim_end_matches(['\r', '\n'])
            .split_once(':')
            .ok_or(RpcError::InvalidHeader)?;
        if name.trim().eq_ignore_ascii_case("content-length") {
            let size: u64 = value.trim().parse().map_err(|_| RpcError::InvalidHeader)?;
            length = Some(size);
        }
    }
    let size = length.ok_or(RpcError::MissingLength)?;
    let fits = usize::try_from(size).ok().filter(|&n| n <= limit);
    let Some(size) = fits else {
        return Err(RpcError::TooLarge { size, limit });
    };
    let mut body = vec![0u8; size];
    reader.read_exact(&mut body).await.map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            RpcError::Truncated
        } else {
            RpcError::Io(e)
        }
    })?;
    Ok(Some(body))
}

/// Writes a message to `writer` and flushes it.
///
/// # Errors
///
/// Returns [`RpcError::Io`] if the write fails, as when the server has exited.
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Message,
) -> Result<(), RpcError> {
    writer.write_all(&message.frame()).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read_all(mut input: &[u8], limit: usize) -> Vec<Result<Vec<u8>, String>> {
        let mut out = Vec::new();
        loop {
            match read_body(&mut input, limit).await {
                Ok(Some(body)) => out.push(Ok(body)),
                Ok(None) => break,
                Err(e) => {
                    out.push(Err(e.to_string()));
                    break;
                }
            }
        }
        out
    }

    #[tokio::test]
    async fn messages_are_read_one_after_another() {
        let input = b"Content-Length: 2\r\n\r\n{}Content-Type: x\r\ncontent-length:3\r\n\r\n[1]";
        assert_eq!(
            read_all(input, 100).await,
            [Ok(b"{}".to_vec()), Ok(b"[1]".to_vec())]
        );
    }

    #[tokio::test]
    async fn a_body_over_the_limit_ends_the_connection_before_any_allocation() {
        // Review of the spike (plan S5): a server must not make vied allocate what it
        // announces.
        let input = b"Content-Length: 18446744073709551615\r\n\r\n";
        assert_eq!(
            read_all(input, 1 << 20).await,
            [Err(
                "a message of 18446744073709551615 bytes is longer than the limit of 1048576 \
                 bytes"
                    .to_string()
            )]
        );
        let input = b"Content-Length: 11\r\n\r\n{\"a\":12345}";
        assert_eq!(read_all(input, 10).await.len(), 1);
        assert!(read_all(input, 10).await[0].is_err());
        assert!(read_all(input, 11).await[0].is_ok());
    }

    #[tokio::test]
    async fn long_or_many_headers_and_bad_lengths_are_errors() {
        let long = format!("X: {}\r\n\r\n", "a".repeat(MAX_HEADER_LINE));
        assert_eq!(
            read_all(long.as_bytes(), 100).await,
            [Err(RpcError::HeaderTooLong.to_string())]
        );
        let many = "X: 1\r\n".repeat(MAX_HEADERS + 1) + "\r\n";
        assert_eq!(
            read_all(many.as_bytes(), 100).await,
            [Err(RpcError::TooManyHeaders.to_string())]
        );
        for bad in [
            &b"Content-Length: -1\r\n\r\n"[..],
            b"Content-Length: x\r\n\r\n",
            b"no colon\r\n\r\n",
        ] {
            assert_eq!(
                read_all(bad, 100).await,
                [Err(RpcError::InvalidHeader.to_string())]
            );
        }
        assert_eq!(
            read_all(b"X: 1\r\n\r\n", 100).await,
            [Err(RpcError::MissingLength.to_string())]
        );
    }

    #[tokio::test]
    async fn output_that_ends_inside_a_message_is_truncated() {
        for input in [
            &b"Content-Length: 5\r\n\r\n{}"[..],
            b"Content-Length: 5\r\n",
            b"Content-Len",
        ] {
            assert_eq!(
                read_all(input, 100).await,
                [Err(RpcError::Truncated.to_string())]
            );
        }
        assert!(read_all(b"", 100).await.is_empty());
    }

    #[test]
    fn an_errors_data_is_kept_and_shown() {
        let message = Message::parse(
            br#"{"jsonrpc":"2.0","id":4,"error":{"code":-32603,"message":"RequestFailed","data":"no crate for a.rs"}}"#,
        )
        .expect("a response");
        let Message::Response {
            result: Err(error), ..
        } = message
        else {
            panic!("an error response");
        };
        assert_eq!(error.data, Some(json!("no crate for a.rs")));
        assert_eq!(error.detail(), "RequestFailed: no crate for a.rs");
        assert_eq!(
            error.to_string(),
            "RequestFailed: no crate for a.rs (-32603)"
        );
        let long = ResponseError {
            data: Some(json!("x".repeat(500))),
            ..error
        };
        assert!(long.detail().chars().count() < 250, "the data is cut");
    }

    #[test]
    fn a_response_with_both_a_result_and_an_error_fails_its_request() {
        let message = Message::parse(
            br#"{"jsonrpc":"2.0","id":5,"result":{"ok":true},"error":{"code":1,"message":"no"}}"#,
        )
        .expect("a response");
        assert_eq!(
            message,
            Message::Response {
                id: Some(RequestId::Number(5)),
                result: Err(ResponseError {
                    code: INVALID_REQUEST,
                    message: "the server's response has both a result and an error".into(),
                    data: None,
                }),
            }
        );
    }

    #[test]
    fn messages_parse_and_frame_back() {
        let cases = [
            Message::Request {
                id: RequestId::Number(3),
                method: "textDocument/hover".into(),
                params: json!({"x": 1}),
            },
            Message::Request {
                id: RequestId::String("a".into()),
                method: "shutdown".into(),
                params: Value::Null,
            },
            Message::Notification {
                method: "exit".into(),
                params: Value::Null,
            },
            Message::Response {
                id: Some(RequestId::Number(1)),
                result: Ok(json!([1, 2])),
            },
            Message::Response {
                id: Some(RequestId::Number(2)),
                result: Err(ResponseError {
                    code: REQUEST_CANCELLED,
                    message: "cancelled".into(),
                    data: None,
                }),
            },
            Message::Response {
                id: Some(RequestId::Number(3)),
                result: Err(ResponseError {
                    code: -32603,
                    message: "request failed".into(),
                    data: Some(json!({ "file": "a.rs" })),
                }),
            },
            Message::Response {
                id: None,
                result: Ok(Value::Null),
            },
        ];
        for message in cases {
            let framed = message.frame();
            let text = String::from_utf8(framed).expect("UTF-8");
            let (header, body) = text.split_once("\r\n\r\n").expect("a header block");
            assert_eq!(header, format!("Content-Length: {}", body.len()));
            assert_eq!(Message::parse(body.as_bytes()).expect("parses"), message);
        }
    }

    #[test]
    fn invalid_bodies_are_reported() {
        for body in [
            &b"not json"[..],
            b"[1]",
            br#"{"method": 3}"#,
            br#"{"id": 1}"#,
            br#"{"id": [1], "method": "x"}"#,
        ] {
            assert!(
                matches!(Message::parse(body), Err(RpcError::Invalid { .. })),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn debug_output_never_shows_parameters() {
        let message = Message::Notification {
            method: "textDocument/didOpen".into(),
            params: json!({"text": "secret contents"}),
        };
        let shown = format!("{message:?}");
        assert!(shown.contains("didOpen"));
        assert!(!shown.contains("secret"));
    }
}
