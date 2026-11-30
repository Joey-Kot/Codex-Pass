use serde::{Deserialize, Deserializer};
use serde_json::{Value, value::RawValue};
use std::{error::Error, fmt, mem};

#[derive(Debug)]
pub enum SseError {
    TooLarge,
    Incomplete,
    Protocol(String),
    Terminal { kind: String, data: Value },
}

impl fmt::Display for SseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "upstream SSE stream exceeds aggregation size limit"),
            Self::Incomplete => write!(f, "upstream SSE stream ended before response.completed"),
            Self::Protocol(e) => write!(f, "invalid Responses SSE event: {e}"),
            Self::Terminal { kind, .. } => write!(f, "upstream SSE terminal event: {kind}"),
        }
    }
}

impl Error for SseError {}

#[derive(Debug, Default)]
pub struct Event {
    pub event: String,
    pub id: String,
    pub data: Vec<u8>,
}

impl Event {
    /// A content-bearing increment is observable before completion. A response
    /// envelope, item announcement or final snapshot cannot establish TTFT.
    pub(crate) fn has_output_delta(&self) -> bool {
        #[derive(Deserialize)]
        struct Delta<'a> {
            #[serde(rename = "type")]
            kind: Option<String>,
            #[serde(borrow)]
            delta: Option<&'a RawValue>,
            #[serde(borrow)]
            b64_json: Option<&'a RawValue>,
        }
        let Ok(delta) = serde_json::from_slice::<Delta>(&self.data) else {
            return false;
        };
        let content = match self.kind(delta.kind.as_deref()) {
            "image_generation.partial_image" | "image_edit.partial_image" => delta.b64_json,
            "response.output_text.delta"
            | "response.refusal.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning_summary_text.delta"
            | "response.function_call_arguments.delta"
            | "response.custom_tool_call_input.delta"
            | "response.mcp_call_arguments.delta"
            | "response.code_interpreter_call_code.delta"
            | "response.apply_patch_call_operation_diff.delta"
            | "response.output_audio_transcript.delta" => delta.delta,
            _ => None,
        };
        content.is_some_and(|value| {
            // The raw JSON string can contain escaped text (even just whitespace).
            let raw = value.get().as_bytes();
            raw.starts_with(b"\"") && raw.len() > 2
        })
    }

    /// Observational only. A malformed or oversized event must never interrupt
    /// a transparent stream or prevent tracing later terminal events.
    pub fn terminal(&self) -> Option<(String, Value)> {
        let envelope: Envelope = serde_json::from_slice(&self.data).ok()?;
        let kind = self.kind(envelope.kind.as_deref());
        if !matches!(
            kind,
            "response.completed" | "response.failed" | "response.incomplete" | "error"
        ) {
            return None;
        }
        Some((
            kind.to_owned(),
            serde_json::from_str(envelope.response?.get()).ok()?,
        ))
    }

    pub(crate) fn image_terminal(&self, completed: &str) -> Option<(String, Value)> {
        let envelope: Envelope = serde_json::from_slice(&self.data).ok()?;
        let kind = self.kind(envelope.kind.as_deref());
        if kind != completed && kind != "error" {
            return None;
        }
        let payload: Value = serde_json::from_slice(&self.data).ok()?;
        if kind == completed && payload["b64_json"].as_str().is_none_or(str::is_empty) {
            return None;
        }
        Some((kind.to_owned(), payload))
    }

    fn kind<'a>(&'a self, kind: Option<&'a str>) -> &'a str {
        kind.filter(|s| !s.is_empty()).unwrap_or(&self.event)
    }
}

pub(super) fn event_kind<'a>(envelope: &'a Value, event: &'a str) -> &'a str {
    envelope["type"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(event)
}

pub struct SseParser {
    limit: usize,
    line: Vec<u8>,
    event: Event,
    has_data: bool,
    has_field: bool,
    // While discarding through the next blank line we only retain whether the
    // current physical line is blank, regardless of its length.
    discard: bool,
    discard_nonblank: bool,
}

impl SseParser {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            line: Vec::new(),
            event: Event::default(),
            has_data: false,
            has_field: false,
            discard: false,
            discard_nonblank: false,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<Result<Event, SseError>> {
        let mut result = Vec::new();
        for part in chunk.split_inclusive(|&b| b == b'\n') {
            let complete = part.ends_with(b"\n");
            if self.discard {
                self.discard_nonblank |= part.iter().any(|b| !matches!(b, b'\r' | b'\n'));
                if complete {
                    self.discard = self.discard_nonblank;
                    self.discard_nonblank = false;
                }
                continue;
            }
            if self.limit > 0 && self.line.len().saturating_add(part.len()) > self.limit {
                self.discard_event();
                self.discard_nonblank = !complete;
                result.push(Err(SseError::TooLarge));
                continue;
            }
            self.line.extend_from_slice(part);
            if complete {
                self.line.pop();
                self.process_line(&mut result);
            }
        }
        result
    }

    pub fn finish(&mut self) -> Vec<Result<Event, SseError>> {
        let mut result = Vec::new();
        if !self.discard && !self.line.is_empty() {
            self.process_line(&mut result);
        }
        if !self.discard && self.has_field {
            result.push(Ok(self.take_event()));
        }
        result
    }

    fn take_event(&mut self) -> Event {
        self.has_field = false;
        self.has_data = false;
        mem::take(&mut self.event)
    }

    fn discard_event(&mut self) {
        self.line.clear();
        self.take_event();
        self.discard = true;
    }

    fn process_line(&mut self, result: &mut Vec<Result<Event, SseError>>) {
        if self.line.ends_with(b"\r") {
            self.line.pop();
        }
        if self.line.is_empty() {
            if self.has_field {
                result.push(Ok(self.take_event()));
            }
            return;
        }
        let (field, value) = match self.line.iter().position(|&b| b == b':') {
            Some(i) => {
                let value = &self.line[i + 1..];
                (&self.line[..i], value.strip_prefix(b" ").unwrap_or(value))
            }
            None => (self.line.as_slice(), &[][..]),
        };
        match field {
            b"data" => {
                let size = self
                    .event
                    .data
                    .len()
                    .saturating_add(value.len())
                    .saturating_add(usize::from(self.has_data));
                if self.limit > 0 && size > self.limit {
                    self.discard_event();
                    result.push(Err(SseError::TooLarge));
                    return;
                }
                if self.has_data {
                    self.event.data.push(b'\n');
                }
                self.event.data.extend_from_slice(value);
                self.has_data = true;
                self.has_field = true;
            }
            b"event" => {
                self.event.event = String::from_utf8_lossy(value).into_owned();
                self.has_field = true;
            }
            b"id" => {
                if !value.contains(&0) {
                    self.event.id = String::from_utf8_lossy(value).into_owned();
                }
                self.has_field = true;
            }
            _ => {}
        }
        self.line.clear();
    }
}

#[derive(Default)]
pub struct Collector {
    // Stored in the order supplied by response.output_item.done, used only
    // when a later response.completed omits its output or provides []/null.
    items: Vec<Box<RawValue>>,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(borrow, default, deserialize_with = "raw_if_present")]
    response: Option<&'a RawValue>,
    #[serde(borrow, default, deserialize_with = "raw_if_present")]
    item: Option<&'a RawValue>,
}

// A JSON null item is still an item supplied by the upstream. Keep it
// distinguishable from a missing field when reconstructing output.
fn raw_if_present<'de, D: Deserializer<'de>>(de: D) -> Result<Option<&'de RawValue>, D::Error> {
    <&RawValue>::deserialize(de).map(Some)
}

fn known_event(kind: &str) -> bool {
    matches!(
        kind,
        "response.created"
            | "response.in_progress"
            | "response.output_item.added"
            | "response.output_item.done"
            | "response.content_part.done"
            | "response.output_text.delta"
            | "response.completed"
            | "response.failed"
            | "response.incomplete"
            | "error"
    )
}

impl Collector {
    pub fn consume(&mut self, event: &Event) -> Result<Option<Vec<u8>>, SseError> {
        let data = event.data.trim_ascii();
        if data == b"[DONE]" {
            return Err(SseError::Incomplete);
        }
        if data.is_empty() || (!event.event.is_empty() && !known_event(&event.event)) {
            return Ok(None);
        }
        // The Go JSON decoder treated a null envelope like an empty struct.
        if data == b"null" && event.event.is_empty() {
            return Ok(None);
        }
        if !data.starts_with(b"{") && data != b"null" {
            return Err(SseError::Protocol(
                "expected a Responses event object".into(),
            ));
        }
        let envelope: Envelope = serde_json::from_slice(data).map_err(|e| {
            SseError::Protocol(format!(
                "event {:?} contains invalid JSON: {e}",
                event.event
            ))
        })?;
        let kind = envelope
            .kind
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&event.event);
        match kind {
            "response.output_item.done" => {
                if let Some(item) = envelope.item {
                    self.items.push(item.to_owned());
                }
                Ok(None)
            }
            "response.completed" => {
                let response = envelope
                    .response
                    .filter(|r| r.get().starts_with('{'))
                    .ok_or_else(|| {
                        SseError::Protocol(
                            "response.completed does not contain a response object".into(),
                        )
                    })?;
                if !self.items.is_empty() {
                    // RawValue keeps every unknown extension value exactly as
                    // received, including numbers beyond f64 precision.
                    let mut obj: std::collections::BTreeMap<String, &RawValue> =
                        serde_json::from_str(response.get())
                            .map_err(|e| SseError::Protocol(e.to_string()))?;
                    let missing = match obj.get("output") {
                        None => true,
                        Some(output) => {
                            let s = output.get();
                            s == "null"
                                || (s.starts_with('[') && s[1..s.len() - 1].trim().is_empty())
                        }
                    };
                    if missing {
                        let output = serde_json::value::to_raw_value(&self.items)
                            .map_err(|e| SseError::Protocol(e.to_string()))?;
                        obj.insert("output".into(), &output);
                        return serde_json::to_vec(&obj)
                            .map(Some)
                            .map_err(|e| SseError::Protocol(e.to_string()));
                    }
                }
                Ok(Some(response.get().as_bytes().to_vec()))
            }
            "response.failed" | "response.incomplete" | "error" => {
                let data =
                    serde_json::from_slice(data).map_err(|e| SseError::Protocol(e.to_string()))?;
                Err(SseError::Terminal {
                    kind: kind.into(),
                    data,
                })
            }
            _ => Ok(None),
        }
    }
}
