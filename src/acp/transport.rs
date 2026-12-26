//! The framing of the Agent Client Protocol: one JSON-RPC message per line, on the agent's
//! standard input and output.
//!
//! An agent is a program from outside guru, so a line longer than the connection's limit ends
//! the connection with an error (design G28) instead of being kept; the line is read into a
//! buffer that never grows past the limit.

use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use crate::lsp::jsonrpc::{Message, RpcError};

/// Reads one line, its line break removed, checking its length against `limit`. Blank lines
/// are skipped. Returns `None` at the end of the input between lines.
///
/// # Errors
///
/// Returns [`RpcError::LineTooLong`] if a line is longer than `limit`,
/// [`RpcError::Truncated`] if the input ends inside a line, and [`RpcError::Io`] if reading
/// fails.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::acp::transport::read_line;
///
/// let mut input: &[u8] = b"{}\n\n{\"a\":1}\r\n";
/// assert_eq!(read_line(&mut input, 64).await?, Some(b"{}".to_vec()));
/// assert_eq!(read_line(&mut input, 64).await?, Some(b"{\"a\":1}".to_vec()));
/// assert_eq!(read_line(&mut input, 64).await?, None);
/// # Ok(())
/// # }
/// ```
pub async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> Result<Option<Vec<u8>>, RpcError> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if line.iter().all(u8::is_ascii_whitespace) {
                Ok(None)
            } else {
                Err(RpcError::Truncated)
            };
        }
        let (taken, done) = match available.iter().position(|&b| b == b'\n') {
            Some(end) => (end + 1, true),
            None => (available.len(), false),
        };
        // The line break, and a carriage return before it, do not count.
        let content = if done { taken - 1 } else { taken };
        if line.len() + content > limit.saturating_add(1) {
            return Err(RpcError::LineTooLong { limit });
        }
        line.extend_from_slice(available.get(..content).unwrap_or_default());
        reader.consume(taken);
        if done {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > limit {
                return Err(RpcError::LineTooLong { limit });
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                line.clear();
                continue;
            }
            return Ok(Some(line));
        }
    }
}

/// A message as a line, ready to write. JSON escapes the line breaks inside strings, so the
/// line has none but its last.
///
/// # Examples
///
/// ```
/// use serde_json::Value;
/// use guru::acp::transport::frame;
/// use guru::lsp::jsonrpc::Message;
///
/// let message = Message::Notification {
///     method: "session/cancel".into(),
///     params: serde_json::json!({ "sessionId": "a\nb" }),
/// };
/// let line = frame(&message);
/// assert_eq!(line.iter().filter(|&&b| b == b'\n').count(), 1);
/// assert!(line.ends_with(b"\n"));
/// ```
#[must_use]
pub fn frame(message: &Message) -> Vec<u8> {
    let mut line = message.to_json().to_string().into_bytes();
    line.push(b'\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read_all(mut input: &[u8], limit: usize) -> Vec<Result<Vec<u8>, String>> {
        let mut out = Vec::new();
        loop {
            match read_line(&mut input, limit).await {
                Ok(Some(line)) => out.push(Ok(line)),
                Ok(None) => return out,
                Err(e) => {
                    out.push(Err(e.to_string()));
                    return out;
                }
            }
        }
    }

    #[tokio::test]
    async fn a_line_at_the_limit_is_read_and_a_longer_one_ends_the_connection() {
        assert_eq!(read_all(b"abcd\n", 4).await, [Ok(b"abcd".to_vec())]);
        assert_eq!(read_all(b"abcd\r\n", 4).await, [Ok(b"abcd".to_vec())]);
        assert_eq!(
            read_all(b"abcde\nnext\n", 4).await,
            [Err(
                "a message is longer than the limit of 4 bytes".to_string()
            )]
        );
    }

    #[tokio::test]
    async fn a_long_line_without_a_break_fails_before_it_is_kept() {
        let input = vec![b'x'; 1 << 20];
        let read = read_all(&input, 1024).await;
        assert_eq!(read.len(), 1);
        assert!(read[0].is_err());
    }

    #[tokio::test]
    async fn input_ending_inside_a_line_is_truncated() {
        let read = read_all(b"{}\n{\"x\"", 64).await;
        assert_eq!(read[0], Ok(b"{}".to_vec()));
        assert!(read[1].as_ref().is_err_and(|e| e.contains("ended")));
    }
}
