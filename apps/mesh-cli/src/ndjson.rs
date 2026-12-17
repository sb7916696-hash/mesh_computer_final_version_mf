//! Incremental NDJSON decoding for the agent's `/v1/run` stream.
//!
//! The agent streams one JSON object per line, but the transport hands us
//! arbitrary byte chunks: a line can be split across two reads and one read can
//! contain several lines. `NdjsonLines` buffers bytes only until a `\n` shows up
//! and yields complete lines, so nothing larger than one line is ever held.

use serde_json::Value;

/// Decodes newline-delimited output from arbitrary byte chunks.
#[derive(Debug, Default)]
pub struct NdjsonLines {
    buffer: Vec<u8>,
}

impl NdjsonLines {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a chunk and return every line it completed.
    ///
    /// Blank lines are dropped; a trailing `\r` is stripped so CRLF streams
    /// decode the same way.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut lines = Vec::new();
        while let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.buffer.drain(..=position).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let text = String::from_utf8_lossy(&line).trim().to_string();
            if !text.is_empty() {
                lines.push(text);
            }
        }
        lines
    }

    /// The remaining unterminated line, if the stream ended without a final
    /// newline.
    pub fn finish(&mut self) -> Option<String> {
        if self.buffer.is_empty() {
            return None;
        }
        let text = String::from_utf8_lossy(&self.buffer).trim().to_string();
        self.buffer.clear();
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }
}

/// One decoded event from the run stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEvent {
    /// The scheduler decided where the workload runs. `task_id` may be absent.
    Admission {
        task_id: Option<String>,
        decision: Option<String>,
    },
    Stdout(String),
    Stderr(String),
    Finished {
        exit_code: i64,
    },
    Failed {
        message: String,
    },
    /// A well-formed object with an event name this client does not know.
    Unknown,
}

const DECISION_KEYS: &[&str] = &[
    "outcome",
    "decision",
    "action",
    "placement",
    "route",
    "mode",
];
const TASK_ID_KEYS: &[&str] = &["task_id", "taskId", "id"];
const TEXT_KEYS: &[&str] = &["line", "chunk", "data", "text", "message"];
const EXIT_KEYS: &[&str] = &["exit_code", "exitCode", "code"];
const ERROR_KEYS: &[&str] = &["error", "message", "reason", "detail"];

/// Parse a single stream line into an event.
pub fn parse_event(line: &str) -> Result<RunEvent, serde_json::Error> {
    let value: Value = serde_json::from_str(line)?;
    Ok(classify(&value))
}

fn classify(value: &Value) -> RunEvent {
    let name = value
        .get("event")
        .or_else(|| value.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();

    match name.as_str() {
        "admission" => RunEvent::Admission {
            task_id: find_string(value, TASK_ID_KEYS),
            decision: find_string(value, DECISION_KEYS),
        },
        "started" => RunEvent::Unknown,
        "stdout" => RunEvent::Stdout(find_text(value).unwrap_or_default()),
        "stderr" => RunEvent::Stderr(find_text(value).unwrap_or_default()),
        "finished" | "exited" => RunEvent::Finished {
            exit_code: find_i64(value, EXIT_KEYS).unwrap_or(0),
        },
        "failed" | "error" => RunEvent::Failed {
            message: find_string(value, ERROR_KEYS)
                .unwrap_or_else(|| "the agent did not say why the workload failed".to_string()),
        },
        _ => RunEvent::Unknown,
    }
}

/// Look a field up at the top level, then inside a nested `admission` object.
fn find<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for key in keys {
        if let Some(found) = value.get(*key) {
            if !found.is_null() {
                return Some(found);
            }
        }
    }
    if let Some(nested) = value.get("admission") {
        for key in keys {
            if let Some(found) = nested.get(*key) {
                if !found.is_null() {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn find_string(value: &Value, keys: &[&str]) -> Option<String> {
    let found = find(value, keys)?;
    if let Some(text) = found.as_str() {
        let text = text.trim();
        return if text.is_empty() {
            None
        } else {
            Some(text.to_string())
        };
    }
    // A decision may arrive as `{"kind":"run_local"}`.
    if found.is_object() {
        for key in ["kind", "outcome", "decision", "name"] {
            if let Some(text) = found.get(key).and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    return Some(text.trim().to_string());
                }
            }
        }
    }
    None
}

fn find_text(value: &Value) -> Option<String> {
    let found = find(value, TEXT_KEYS)?;
    match found {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn find_i64(value: &Value, keys: &[&str]) -> Option<i64> {
    let found = find(value, keys)?;
    if let Some(number) = found.as_i64() {
        return Some(number);
    }
    found.as_str().and_then(|text| text.trim().parse().ok())
}

/// Whether a decision means "the workload ran on this device".
pub fn is_local_decision(decision: &str) -> bool {
    let normalized = decision.trim().to_ascii_lowercase().replace('-', "_");
    matches!(
        normalized.as_str(),
        "run_local" | "local" | "local_run" | "run_on_local"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_lines_are_returned_in_order() {
        let mut decoder = NdjsonLines::new();
        let lines = decoder.push(b"{\"event\":\"stdout\",\"line\":\"a\"}\n{\"event\":\"stdout\",\"line\":\"b\"}\n");
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"a\""));
        assert!(lines[1].contains("\"b\""));
        assert_eq!(decoder.finish(), None);
    }

    #[test]
    fn partial_line_split_across_two_chunks_is_joined() {
        let mut decoder = NdjsonLines::new();
        let first = decoder.push(b"{\"event\":\"stdout\",\"line\":\"hel");
        assert!(first.is_empty(), "no line is complete yet");

        let second = decoder.push(b"lo\"}\n{\"event\":\"stderr\",\"line\":\"warn\"}\n");
        assert_eq!(second.len(), 2);
        let event = parse_event(&second[0]).expect("first line is JSON");
        assert_eq!(event, RunEvent::Stdout("hello".to_string()));
        let event = parse_event(&second[1]).expect("second line is JSON");
        assert_eq!(event, RunEvent::Stderr("warn".to_string()));
    }

    #[test]
    fn unterminated_tail_is_flushed_by_finish() {
        let mut decoder = NdjsonLines::new();
        assert!(decoder.push(b"{\"event\":\"finished\",\"exit_code\":3}").is_empty());
        let tail = decoder.finish().expect("tail is kept");
        assert_eq!(
            parse_event(&tail).expect("tail is JSON"),
            RunEvent::Finished { exit_code: 3 }
        );
        assert_eq!(decoder.finish(), None);
    }

    #[test]
    fn crlf_and_blank_lines_are_tolerated() {
        let mut decoder = NdjsonLines::new();
        let lines = decoder.push(b"\r\n{\"event\":\"stdout\",\"line\":\"x\"}\r\n\r\n");
        assert_eq!(lines, vec!["{\"event\":\"stdout\",\"line\":\"x\"}".to_string()]);
    }

    #[test]
    fn multi_byte_characters_survive_a_chunk_boundary() {
        let mut decoder = NdjsonLines::new();
        let text = "{\"event\":\"stdout\",\"line\":\"héllo\"}\n";
        let bytes = text.as_bytes();
        let split = text.find('é').expect("accent present") + 1;
        assert!(decoder.push(&bytes[..split]).is_empty());
        let lines = decoder.push(&bytes[split..]);
        assert_eq!(
            parse_event(&lines[0]).expect("line is JSON"),
            RunEvent::Stdout("héllo".to_string())
        );
    }

    #[test]
    fn admission_carries_task_id_and_decision() {
        let event = parse_event(
            "{\"event\":\"admission\",\"task_id\":\"task-1\",\"outcome\":\"run_remote\"}",
        )
        .expect("admission is JSON");
        assert_eq!(
            event,
            RunEvent::Admission {
                task_id: Some("task-1".to_string()),
                decision: Some("run_remote".to_string()),
            }
        );
    }

    #[test]
    fn admission_decision_may_be_nested_or_object_shaped() {
        let nested = parse_event(
            "{\"event\":\"admission\",\"admission\":{\"decision\":{\"kind\":\"run_remote\"}}}",
        )
        .expect("nested admission is JSON");
        assert_eq!(
            nested,
            RunEvent::Admission {
                task_id: None,
                decision: Some("run_remote".to_string()),
            }
        );
    }

    #[test]
    fn local_decisions_are_recognised() {
        assert!(is_local_decision("run_local"));
        assert!(is_local_decision("run-local"));
        assert!(is_local_decision(" LOCAL "));
        assert!(!is_local_decision("run_remote"));
    }

    #[test]
    fn failed_event_has_a_fallback_message() {
        let event = parse_event("{\"event\":\"failed\"}").expect("failed is JSON");
        match event {
            RunEvent::Failed { message } => assert!(!message.is_empty()),
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn unknown_events_are_not_errors() {
        assert_eq!(
            parse_event("{\"event\":\"started\"}").expect("started is JSON"),
            RunEvent::Unknown
        );
        assert_eq!(
            parse_event("{\"event\":\"heartbeat\"}").expect("heartbeat is JSON"),
            RunEvent::Unknown
        );
    }

    #[test]
    fn non_json_lines_are_rejected_so_the_caller_can_passthrough() {
        assert!(parse_event("this is not json").is_err());
    }
}
