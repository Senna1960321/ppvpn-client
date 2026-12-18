//! Incremental WHATWG Server-Sent Events (SSE) parser and unread-count stream.

use std::collections::VecDeque;
use std::time::Duration;

use serde::Deserialize;

/// Hard cap on buffered bytes of a single SSE line or unfinished event.
pub const MAX_SSE_FRAME_BYTES: usize = 256 * 1024;

/// Payload of an `event: unread` frame on `GET /api/v1/messages/unread-stream`.
/// Unknown fields are ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct UnreadEvent {
    pub total: u64,
    #[serde(default)]
    pub ticket: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SseFrame {
    /// Any `:` comment frame (e.g. `: ping`).
    Comment,
    /// Complete event frame terminated by a blank line.
    Event { event: String, data: String },
}

#[derive(Debug, PartialEq, Eq)]
pub enum SseParseError {
    FrameTooLarge,
}

/// Returns true when the response `Content-Type` header is `text/event-stream`
/// (ignoring optional parameters such as `; charset=utf-8`).
pub fn is_event_stream(content_type: Option<&str>) -> bool {
    content_type
        .and_then(|raw| raw.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// Bounded incremental SSE line & event parser.
pub struct SseParser {
    max_bytes: usize,
    first_line: bool,
    pending_cr: bool,
    line: Vec<u8>,
    event_type: String,
    data: String,
    has_data: bool,
}

impl SseParser {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            first_line: true,
            pending_cr: false,
            line: Vec::new(),
            event_type: String::new(),
            data: String::new(),
            has_data: false,
        }
    }

    fn buffered_bytes(&self) -> usize {
        self.line
            .len()
            .saturating_add(self.event_type.len())
            .saturating_add(self.data.len())
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseFrame>, SseParseError> {
        let mut frames = Vec::new();
        for &byte in chunk {
            if self.pending_cr {
                self.pending_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\r' => {
                    self.finish_line(&mut frames)?;
                    self.pending_cr = true;
                }
                b'\n' => {
                    self.finish_line(&mut frames)?;
                }
                _ => {
                    self.line.push(byte);
                    if self.buffered_bytes() > self.max_bytes {
                        return Err(SseParseError::FrameTooLarge);
                    }
                }
            }
        }
        Ok(frames)
    }

    fn finish_line(&mut self, frames: &mut Vec<SseFrame>) -> Result<(), SseParseError> {
        let raw = std::mem::take(&mut self.line);
        let mut slice = raw.as_slice();
        if self.first_line {
            self.first_line = false;
            if let Some(stripped) = slice.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                slice = stripped;
            }
        }
        let line = String::from_utf8_lossy(slice);
        if line.is_empty() {
            let event_type = std::mem::take(&mut self.event_type);
            let mut data = std::mem::take(&mut self.data);
            let has_data = std::mem::replace(&mut self.has_data, false);
            if has_data {
                if data.ends_with('\n') {
                    data.pop();
                }
                let event = if event_type.is_empty() {
                    "message".to_string()
                } else {
                    event_type
                };
                frames.push(SseFrame::Event { event, data });
            }
            return Ok(());
        }
        if line.starts_with(':') {
            frames.push(SseFrame::Comment);
            return Ok(());
        }
        let (field, value) = match line.split_once(':') {
            Some((field, rest)) => (field, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (line.as_ref(), ""),
        };
        match field {
            "event" => {
                self.event_type.clear();
                self.event_type.push_str(value);
            }
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
                self.has_data = true;
            }
            _ => {}
        }
        if self.buffered_bytes() > self.max_bytes {
            return Err(SseParseError::FrameTooLarge);
        }
        Ok(())
    }
}

/// One decoded item from an open unread SSE stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreadStreamItem {
    Unread(UnreadEvent),
    Heartbeat,
}

/// Failure while reading an open unread SSE stream.
#[derive(Debug)]
pub enum UnreadStreamError {
    Timeout,
    FrameTooLarge,
    Transport(reqwest::Error),
}

impl std::fmt::Display for UnreadStreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("unread stream read timeout"),
            Self::FrameTooLarge => f.write_str("unread stream frame exceeded size limit"),
            Self::Transport(error) => write!(
                f,
                "unread stream transport error: {}",
                crate::api::error_chain(error)
            ),
        }
    }
}

/// Active `GET /api/v1/messages/unread-stream` SSE response stream.
pub struct UnreadStream {
    response: reqwest::Response,
    parser: SseParser,
    pending: VecDeque<UnreadStreamItem>,
}

impl UnreadStream {
    pub(crate) fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            parser: SseParser::new(MAX_SSE_FRAME_BYTES),
            pending: VecDeque::new(),
        }
    }

    /// Reads the next unread event or heartbeat comment within `timeout`.
    /// Returns `Ok(None)` on clean EOF.
    pub async fn next_item(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<UnreadStreamItem>, UnreadStreamError> {
        if let Some(item) = self.pending.pop_front() {
            return Ok(Some(item));
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let chunk = tokio::time::timeout_at(deadline, self.response.chunk())
                .await
                .map_err(|_| UnreadStreamError::Timeout)?
                .map_err(UnreadStreamError::Transport)?;
            let Some(bytes) = chunk else {
                return Ok(None);
            };
            if bytes.is_empty() {
                continue;
            }
            let frames = self
                .parser
                .feed(&bytes)
                .map_err(|SseParseError::FrameTooLarge| UnreadStreamError::FrameTooLarge)?;
            for frame in frames {
                match frame {
                    SseFrame::Comment => {
                        self.pending.push_back(UnreadStreamItem::Heartbeat);
                    }
                    SseFrame::Event { event, data } if event == "unread" => {
                        match serde_json::from_str::<UnreadEvent>(&data) {
                            Ok(unread) => {
                                self.pending.push_back(UnreadStreamItem::Unread(unread));
                            }
                            Err(error) => {
                                tracing::warn!("unread stream: malformed unread payload: {error}");
                            }
                        }
                    }
                    SseFrame::Event { .. } => {}
                }
            }
            if let Some(item) = self.pending.pop_front() {
                return Ok(Some(item));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_handles_bom_crlf_comments_and_split_chunks() {
        let mut parser = SseParser::new(MAX_SSE_FRAME_BYTES);
        let first = b"\xEF\xBB\xBF: ping\r\nevent: unread\r\ndata: {\"total\": 5, ";
        let second = b"\"ticket\": 2, \"extra\": true}\r\n\r\n: keepalive\n";

        let mut frames = parser.feed(first).unwrap();
        assert_eq!(frames, vec![SseFrame::Comment]);

        frames = parser.feed(second).unwrap();
        assert_eq!(
            frames,
            vec![
                SseFrame::Event {
                    event: "unread".into(),
                    data: "{\"total\": 5, \"ticket\": 2, \"extra\": true}".into(),
                },
                SseFrame::Comment,
            ]
        );
        if let SseFrame::Event { data, .. } = &frames[0] {
            let parsed: UnreadEvent = serde_json::from_str(data).unwrap();
            assert_eq!(
                parsed,
                UnreadEvent {
                    total: 5,
                    ticket: 2
                }
            );
        }
    }

    #[test]
    fn parser_enforces_frame_size_limit() {
        let mut parser = SseParser::new(32);
        let err = parser
            .feed(b"data: 0123456789012345678901234567890123456789\n")
            .unwrap_err();
        assert_eq!(err, SseParseError::FrameTooLarge);
    }

    #[test]
    fn content_type_matching_ignores_parameters() {
        assert!(is_event_stream(Some("text/event-stream")));
        assert!(is_event_stream(Some("Text/Event-Stream; charset=utf-8")));
        assert!(!is_event_stream(Some("application/json")));
        assert!(!is_event_stream(None));
    }
}
