//! SSE encode/decode for the v1 dialects.

mod chat;
mod complete;
mod converse;

pub(crate) use complete::responses_has_visible_output;
#[cfg(any(feature = "proxy", feature = "client"))]
pub(crate) use converse::complete_exception_detail;
pub(crate) use converse::converse_has_completion;
#[cfg(feature = "client")]
pub(crate) use responses::responses_terminal_keeps_output;
mod encoder;
mod eventstream;
mod gemini;
mod messages;
mod responses;
mod sse;
mod usage;

use serde_json::Value;
use wiremux_auth::{ResolvedProfile, StreamUnknownPolicy, Wire};

use crate::ir::IrStreamEvent;
use crate::map::MapError;

/// Max parallel tool-call index. Hostile values must not force an allocation.
pub const MAX_TOOL_CALL_INDEX: u32 = 128;
/// Max Anthropic `content_block` index. Same cap as [`MAX_TOOL_CALL_INDEX`].
pub const MAX_CONTENT_BLOCK_INDEX: u32 = 128;

/// One SSE frame (`event:` + `data:`). Chat Completions omits `event:`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawSse {
    /// SSE `event:` field, if present.
    pub event: Option<String>,
    /// SSE `data:` payload (JSON or `[DONE]`).
    pub data: String,
}

impl RawSse {
    /// Parse a document of SSE frames. Comments and blank lines are skipped.
    /// A line or data payload over the SSE cap is an error, not an empty list.
    pub fn parse_all(text: &str) -> Result<Vec<Self>, String> {
        let mut reader = sse::SseFrameReader::new();
        let mut out = reader.feed(text.as_bytes())?;
        if let Some(last) = reader.finish()? {
            out.push(last);
        }
        Ok(out)
    }
}

pub use complete::{
    decode_response, decode_response_with_loss, encode_response, encode_response_with_model,
};
pub use encoder::StreamEncoder;
#[cfg(feature = "proxy")]
pub(crate) use eventstream::unwrap_event_payload;
pub use eventstream::{
    EventStreamReader, MAX_EVENTSTREAM_PENDING,
    encode_exception_message as encode_eventstream_exception,
    encode_message as encode_eventstream_message,
};
pub(crate) use gemini::gemini_call_id;
pub use sse::{MAX_SSE_PENDING, SseFrameReader};

/// Incremental frames from SSE or AWS Event Stream.
pub enum UpstreamFrames {
    /// `text/event-stream`.
    Sse(SseFrameReader),
    /// `application/vnd.amazon.eventstream`.
    Event(EventStreamReader),
}

impl UpstreamFrames {
    /// Event Stream for Converse; SSE otherwise.
    #[must_use]
    pub fn for_wire(wire: Wire) -> Self {
        if matches!(wire, Wire::Converse) {
            Self::Event(EventStreamReader::new())
        } else {
            Self::Sse(SseFrameReader::new())
        }
    }

    /// Append bytes and emit complete frames.
    ///
    /// The optional string is a terminal Event Stream exception after
    /// any frames already parsed from the same chunk.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(Vec<RawSse>, Option<String>), String> {
        match self {
            Self::Sse(r) => r.feed(bytes).map(|frames| (frames, None)),
            Self::Event(r) => r.feed(bytes),
        }
    }

    /// SSE has an unfinished frame. Event Stream does not use this hold.
    #[cfg(feature = "proxy")]
    pub fn has_open_frame(&self) -> bool {
        match self {
            Self::Sse(reader) => reader.has_open_frame(),
            Self::Event(_) => false,
        }
    }

    /// Unfinished SSE bytes. Empty for Event Stream.
    #[cfg(feature = "proxy")]
    pub fn pending_wire_bytes(&self) -> Vec<u8> {
        match self {
            Self::Sse(reader) => reader.pending_wire_bytes(),
            Self::Event(_) => Vec::new(),
        }
    }

    /// Trailing SSE frame, if any.
    pub fn drain(&mut self) -> Option<RawSse> {
        match self {
            Self::Sse(r) => r.drain(),
            Self::Event(r) => r.drain(),
        }
    }

    /// EOF. SSE may emit one last frame. Event Stream fails if bytes remain.
    #[cfg(any(feature = "client", feature = "proxy"))]
    pub fn finish(&mut self) -> Result<Option<RawSse>, String> {
        match self {
            Self::Sse(r) => r.finish(),
            Self::Event(r) => r.finish(),
        }
    }
}

/// Decode one SSE frame. `None` is a recognized no-op (ping, or an empty
/// Chat delta with no `error`).
///
/// A Chat chunk with no text, refusal, tool call, audio, or reasoning,
/// and an `error` object or string, is [`MapError::Invalid`]. The detail
/// is the vendor code and message (`server_error: overloaded`). `code`
/// wins over `type`. `id`, `created`, and `finish_reason` do not count
/// as visible. On an allowlisted Chat chunk, an empty `error` object,
/// or an object whose only type is `error`, is `vendor error` from this
/// function and from [`decode_stream_events`]. `usage`, `service_tier`,
/// `system_fingerprint`, `metadata`, and `moderation` do not hide it.
/// An unknown event name stays on `stream_unknown_policy`. Locked by
/// `chat_stream_empty_error_object_is_vendor_error`.
///
/// A Responses gateway `error` with no event name is the same
/// [`MapError::Invalid`] (`server_error: model catalog unavailable`,
/// or `503`). `{"type":"response.queued"}` stays a no-op.
/// `response.output_text.done`, `response.completed`, and
/// `response.failed` are [`MapError::Invalid`] when the error has no
/// leaf. Text, a refusal, audio bytes, non-empty `encrypted_content`,
/// reasoning text, or a hosted item with a payload besides `type`
/// stays `Ok`. An empty message, empty `output_text`, empty audio
/// item, or type-only hosted item does not. A Converse body with no visible
/// `output` block or `stopReason` is [`MapError::Invalid`] for an
/// OpenAI `error`. Empty text, an empty `toolUse`, and an empty
/// `image` are not blocks. A named tool, text, or media bytes still
/// win. `__type` and `message` stay `Type: message`.
///
/// Unknown names follow `profile.dialect.stream_unknown_policy`. A
/// tool-bearing frame is never `Ok(None)`.
///
/// Chat Completions returns one event for a single text, audio, finish,
/// or usage field. Content together with `finish_reason` or `usage`,
/// two media parts, two `tool_calls`, or one call that includes an id
/// or a name plus `arguments`, is [`MapError::Invalid`] and names
/// [`decode_stream_events`]. That function keeps every call and its
/// argument text. A later chunk that is only
/// `{"index":0,"function":{"arguments":"..."}}` stays
/// [`IrStreamEvent::ToolCallArgDelta`].
///
/// An id-only Gemini `functionCall` with no args is
/// [`IrStreamEvent::OpenToolCall`]. The same part with args is
/// [`MapError::Invalid`] and names [`decode_stream_events`]. A Messages
/// `message_delta` with both a `stop_reason` string and a non-empty
/// `stop_sequence` is [`MapError::Invalid`] and names
/// [`decode_stream_events`].
pub fn decode_stream_event(
    wire: Wire,
    raw: &RawSse,
    profile: &ResolvedProfile,
) -> Result<Option<IrStreamEvent>, MapError> {
    if raw.event.is_none() && raw.data.trim().is_empty() {
        return Ok(None);
    }

    let name = frame_event_name(wire, raw);
    if !profile.dialect.stream_events.iter().any(|ev| ev == &name) {
        return unknown_event(wire, profile, &name, &raw.data);
    }

    if name == "[DONE]" || raw.data.trim() == "[DONE]" {
        return Ok(Some(IrStreamEvent::Done));
    }

    let value: Value = serde_json::from_str(&raw.data)?;
    match wire {
        Wire::ChatCompletions => chat::decode(&value),
        Wire::Messages => messages::decode(&name, &value),
        Wire::Responses => responses::decode(&name, &value),
        Wire::Gemini => gemini::decode(&value),
        Wire::Converse => converse::decode(&value),
        _ => Err(MapError::Invalid(format!(
            "unsupported wire `{}`",
            wire.as_str()
        ))),
    }
}

/// Gemini function-call sequence for one upstream stream.
///
/// [`decode_stream_events`] starts a fresh decoder, so its ids begin at 0
/// on every call. No process-global counter. This decoder also remembers
/// each call id. A later chunk with an empty name and that same id stays
/// on the open call.
#[derive(Debug, Default)]
pub struct StreamDecoder {
    gemini: GeminiCallCursor,
}

impl StreamDecoder {
    /// Sequence starts at 0.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decode one frame. Gemini call ids advance across calls on `self`.
    pub fn decode(
        &mut self,
        wire: Wire,
        raw: &RawSse,
        profile: &ResolvedProfile,
    ) -> Result<Vec<IrStreamEvent>, MapError> {
        decode_with_gemini_cursor(wire, raw, profile, &mut self.gemini)
    }
}

/// Open Gemini calls for one stream. `ids[index]` is the id emitted for
/// that slot. `names[index]` is the function name recorded when that slot
/// opened. Empty slots are indexes this cursor has not opened.
#[derive(Debug, Default)]
struct GeminiCallCursor {
    seq: usize,
    ids: Vec<String>,
    names: Vec<String>,
}

impl GeminiCallCursor {
    fn from_seq(seq: usize) -> Self {
        Self {
            seq,
            ids: Vec::new(),
            names: Vec::new(),
        }
    }

    /// Missing name, no id: the last open slot. Missing name and an id
    /// already opened: that slot. A real name is a new call.
    fn continuation_index(&self, fc: &Value, name: &str) -> Option<u32> {
        if !gemini::gemini_name_missing(name) {
            return None;
        }
        if let Some(id) = gemini::gemini_real_call_id(fc) {
            let trimmed = id.trim();
            let pos = self
                .ids
                .iter()
                .rposition(|open| !open.is_empty() && open.trim() == trimmed)?;
            return u32::try_from(pos).ok();
        }
        Some(u32::try_from(self.seq.saturating_sub(1)).unwrap_or(0))
    }

    fn open_call(&mut self, index: u32, id: String, name: String) {
        let Some(index) = usize::try_from(index).ok() else {
            return;
        };
        if self.ids.len() <= index {
            self.ids.resize(index + 1, String::new());
        }
        if self.names.len() <= index {
            self.names.resize(index + 1, String::new());
        }
        self.ids[index] = id;
        if !name.trim().is_empty() {
            self.names[index] = name;
        }
    }

    /// The count API builds this cursor with [`Self::from_seq`], so `ids`
    /// is empty even when `seq` is already above zero.
    fn count_forgot_ids(&self) -> bool {
        self.seq > 0 && self.ids.iter().all(|id| id.is_empty())
    }
}

/// Decode one SSE frame into every IR event it carries.
///
/// Chat Completions can put content, `finish_reason`, and `usage` on
/// one chunk. A Messages `message_delta` can carry a stop reason and
/// `usage`. Singular decode keeps one of those. A `message_delta` with
/// both a `stop_reason` string and a non-empty `stop_sequence` is
/// [`MapError::Invalid`] from [`decode_stream_event`]. This function
/// still returns both events. Empty vec is a recognized no-op when the
/// chunk has no `error`.
///
/// A Chat `error` on a chunk with no visible delta is
/// [`MapError::Invalid`], not an empty vec. `id` and `created` do not
/// hide that error. On an allowlisted Chat chunk, an empty `error`
/// object is that error too. [`decode_stream_event`] returns the same
/// error. `metadata` and `moderation` do not hide it. Locked by
/// `chat_stream_empty_error_object_is_vendor_error`. Visible text, a
/// refusal, or a tool call stays `Ok`.
/// An event name that is not in `stream_events` still follows
/// `stream_unknown_policy`.
///
/// A Responses gateway `error` with no event name, and
/// `response.output_text.done` or `response.completed` that is only
/// that error, is [`MapError::Invalid`] rather than an empty vec.
/// A Converse OpenAI `error` with no `output` or `stopReason` is too.
/// A status frame stays `Ok`. Done text, a completed frame, and a
/// failed frame stay `Ok` only when a leaf is present. Converse
/// `output` or `stopReason` stays `Ok` when that leaf is present.
///
/// Gemini function-call ids start at 0. A later argument chunk with an
/// empty name uses that same sequence, so this function reports index 0.
/// Use [`StreamDecoder`], or pass the sequence to
/// [`decode_stream_events_seq`], to keep that chunk on the open call.
pub fn decode_stream_events(
    wire: Wire,
    raw: &RawSse,
    profile: &ResolvedProfile,
) -> Result<Vec<IrStreamEvent>, MapError> {
    let mut seq = 0usize;
    decode_stream_events_seq(wire, raw, profile, &mut seq)
}

/// Decode one SSE frame, continuing a Gemini call count.
///
/// `call_seq` is how many Gemini function calls this stream has already
/// opened. [`decode_stream_events`] passes 0. A later argument chunk with
/// an empty name and no call id uses that count for its index. The count
/// advances when this frame opens another call.
///
/// A chunk that repeats an open call id stays on that call only through
/// [`StreamDecoder`]. When the count is already above zero and the chunk
/// has an empty name plus a call id, this function returns
/// [`MapError::Invalid`] instead of opening a call with a blank name.
pub fn decode_stream_events_seq(
    wire: Wire,
    raw: &RawSse,
    profile: &ResolvedProfile,
    call_seq: &mut usize,
) -> Result<Vec<IrStreamEvent>, MapError> {
    let mut cursor = GeminiCallCursor::from_seq(*call_seq);
    let result = decode_with_gemini_cursor(wire, raw, profile, &mut cursor);
    *call_seq = cursor.seq;
    result
}

/// The SSE name was in `stream_events`, or singular decode asked for
/// the plural tool path. An unknown-event `HardError` or `Unknown`
/// frame must keep `stream_unknown_policy`.
fn chat_named_frame(first: &Result<Option<IrStreamEvent>, MapError>) -> bool {
    match first {
        Ok(Some(IrStreamEvent::Unknown { .. })) => false,
        Ok(_) => true,
        Err(MapError::Invalid(detail)) if detail.contains("decode_stream_events") => true,
        Err(_) => false,
    }
}

fn decode_with_gemini_cursor(
    wire: Wire,
    raw: &RawSse,
    profile: &ResolvedProfile,
    cursor: &mut GeminiCallCursor,
) -> Result<Vec<IrStreamEvent>, MapError> {
    let mut first = decode_stream_event(wire, raw, profile);
    if matches!(wire, Wire::ChatCompletions)
        && let Ok(value) = serde_json::from_str::<Value>(&raw.data)
    {
        // decode_all runs on every Chat JSON body, including a name that
        // stream_unknown_policy already refused. Do not replace that policy
        // with the vendor error.
        let events = match chat::decode_all(&value) {
            Ok(events) => events,
            Err(err) if chat_named_frame(&first) => return Err(err),
            Err(_) => Vec::new(),
        };
        // Singular refuses a frame that would drop arguments or a second
        // call. The plural decode above already kept them.
        let singular_limit = matches!(
            &first,
            Err(MapError::Invalid(detail)) if detail.contains("decode_stream_events")
        );
        if !events.is_empty() && (first.is_ok() || singular_limit) {
            // decode_all already expanded every tool call. Re-expanding a
            // leading Protocol entry and then appending the tail duplicates
            // a later custom or function call and drops the unknown entry.
            let lone_protocol = matches!(events.as_slice(), [IrStreamEvent::Protocol { .. }]);
            if !lone_protocol {
                return Ok(events);
            }
            if let Some(expanded) = expand_complete_tool_call(wire, &events[0], raw)? {
                return Ok(expanded);
            }
        }
    }
    if matches!(wire, Wire::Responses)
        && let Ok(value) = serde_json::from_str::<Value>(&raw.data)
    {
        let name = frame_event_name(wire, raw);
        let singular_limit = matches!(
            &first,
            Err(MapError::Invalid(detail)) if detail.contains("decode_stream_events")
        );
        if let Some(events) = responses::decode_terminal_events(&name, &value)
            && first.is_ok()
        {
            return Ok(events);
        }
        let events = responses::decode_all(&name, &value)?;
        if !events.is_empty() && (first.is_ok() || singular_limit) {
            return Ok(events);
        }
    }
    if matches!(wire, Wire::Messages)
        && let Err(MapError::Invalid(detail)) = &first
        && detail == messages::MESSAGE_DELTA_BOTH_STOPS
        && let Ok(value) = serde_json::from_str::<Value>(&raw.data)
        && frame_event_name(wire, raw) == "message_delta"
        && messages::message_delta_has_both_stop_fields(&value)
        && let Some(reason) = messages::message_delta_stop_reason(&value)
    {
        first = Ok(Some(IrStreamEvent::FinishReason {
            reason: messages::map_stop_reason(reason).to_string(),
            vendor: None,
        }));
    }
    // Fan-out runs even when singular decode found nothing. A response id
    // with no candidate used to be dropped because Ok(None) returned first.
    let singular_limit = matches!(
        &first,
        Err(MapError::Invalid(detail)) if detail.contains("decode_stream_events")
    );
    if matches!(wire, Wire::Gemini)
        && (first.is_ok() || singular_limit)
        && let Ok(value) = serde_json::from_str::<Value>(&raw.data)
        && let Some(events) = fan_out_gemini_parts(&value, cursor)?
    {
        return Ok(events);
    }
    let first = first?;
    if matches!(wire, Wire::Converse)
        && let Ok(value) = serde_json::from_str::<Value>(&raw.data)
    {
        let events = converse::decode_metadata_events(&value);
        if events.len() >= 2 {
            return Ok(events);
        }
    }
    let Some(first) = first else {
        return Ok(Vec::new());
    };
    if let Some(expanded) = expand_complete_tool_call(wire, &first, raw)? {
        return Ok(expanded);
    }
    if matches!(wire, Wire::Messages)
        && let Ok(value) = serde_json::from_str::<Value>(&raw.data)
    {
        let name = frame_event_name(wire, raw);
        let usage = match name.as_str() {
            "message_start" => value.pointer("/message/usage"),
            "message_delta" => value.get("usage"),
            _ => None,
        }
        .filter(|v| v.is_object());
        let mut out = Vec::new();
        if name == "message_start"
            && matches!(first, IrStreamEvent::Usage { .. })
            && let Some(id) = value
                .pointer("/message/id")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
        {
            out.push(IrStreamEvent::Protocol {
                item_type: "messages_id".into(),
                payload: serde_json::json!(id),
            });
        }
        if let Some(usage) = usage
            && let Some(tier) = messages::service_tier_from_usage(usage)
        {
            out.push(IrStreamEvent::ServiceTier { tier });
        }
        if name == "message_delta"
            && let Some(text) = messages::stop_details_explanation(&value)
            && !matches!(first, IrStreamEvent::RefusalDelta { .. })
        {
            out.push(IrStreamEvent::RefusalDelta { text });
        }
        let finish_delta =
            name == "message_delta" && matches!(first, IrStreamEvent::FinishReason { .. });
        // Usage still rides on a stop-sequence frame that has no stop reason.
        let add_delta_usage = finish_delta
            || (name == "message_delta" && matches!(first, IrStreamEvent::StopSequence { .. }));
        // A message_delta attaches container, context, and diagnostics
        // whenever those objects are present, including when the first
        // event is StopSequence or Diagnostics. An object that is already
        // first is not pushed again. message_start still attaches its
        // container only beside usage or a finish reason.
        if name == "message_start"
            && matches!(
                first,
                IrStreamEvent::Usage { .. } | IrStreamEvent::FinishReason { .. }
            )
            && let Some(container) = value
                .pointer("/message/container")
                .filter(|container| container.is_object())
        {
            out.push(IrStreamEvent::Container {
                value: container.clone(),
            });
        }
        if name == "message_delta"
            && !matches!(first, IrStreamEvent::Container { .. })
            && let Some(event) = messages::message_delta_container(&value)
        {
            out.push(event);
        }
        if finish_delta
            && let Some(text) = value
                .pointer("/delta/stop_sequence")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
        {
            out.push(IrStreamEvent::StopSequence {
                text: text.to_string(),
            });
        }
        if name == "message_delta"
            && !matches!(first, IrStreamEvent::ContextManagement { .. })
            && let Some(managed) = messages::message_delta_context(&value)
        {
            out.push(managed);
        }
        if name == "message_delta"
            && !matches!(first, IrStreamEvent::Diagnostics { .. })
            && let Some(diagnostics) = messages::message_delta_diagnostics(&value)
        {
            out.push(diagnostics);
        }
        out.push(first);
        if let Some(usage) = usage {
            out.extend(usage::messages_web_search_events(usage));
            out.extend(usage::messages_cache_creation_events(usage));
        }
        if add_delta_usage && let Some(usage) = usage {
            out.push(usage::from_anthropic(usage));
        }
        return Ok(out);
    }
    Ok(vec![first])
}

/// Walk every Gemini part. First-part-wins in `decode` would drop a later
/// `functionCall` after thought or text.
fn gemini_value_has_function_call(value: &Value) -> bool {
    value
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts.iter().any(|p| {
                p.get("functionCall")
                    .is_some_and(crate::completion::gemini_function_call_visible)
            })
        })
}

fn fan_out_gemini_parts(
    value: &Value,
    cursor: &mut GeminiCallCursor,
) -> Result<Option<Vec<IrStreamEvent>>, MapError> {
    let seq_at_entry = cursor.seq;
    let mut out = Vec::new();
    if let Some(id) = value
        .get("responseId")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
    {
        out.push(IrStreamEvent::Protocol {
            item_type: "gemini_response_id".into(),
            payload: serde_json::json!(id),
        });
    }
    if let Some(parts) = value
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
    {
        for part in parts {
            out.extend(gemini_part_events(part, cursor)?);
        }
    }
    if let Some(chunks) = value
        .pointer("/candidates/0/groundingMetadata/groundingChunks")
        .and_then(Value::as_array)
    {
        let supports = value
            .pointer("/candidates/0/groundingMetadata/groundingSupports")
            .and_then(Value::as_array);
        for (idx, chunk) in chunks.iter().enumerate() {
            if let Some(mut annotation) = gemini::annotation_from_grounding_chunk(chunk) {
                if let Some(supports) = supports {
                    gemini::apply_grounding_support(&mut annotation, idx, supports);
                }
                out.push(IrStreamEvent::AnnotationAdded { annotation });
            }
        }
    }
    if let Some(candidate) = value
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
    {
        for annotation in gemini::citation_annotations(candidate) {
            out.push(IrStreamEvent::AnnotationAdded { annotation });
        }
    }
    if let Some(metadata) = value
        .pointer("/candidates/0/urlContextMetadata")
        .filter(|metadata| {
            metadata
                .get("urlMetadata")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        })
    {
        out.push(IrStreamEvent::Protocol {
            item_type: "gemini_url_context".into(),
            payload: metadata.clone(),
        });
    }
    if let Some(metadata) = value
        .pointer("/candidates/0/citationMetadata")
        .filter(|metadata| {
            let sources = metadata
                .get("citationSources")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty());
            let citations = metadata
                .get("citations")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty());
            sources || citations
        })
    {
        out.push(IrStreamEvent::Protocol {
            item_type: "gemini_citation_metadata".into(),
            payload: metadata.clone(),
        });
    }
    if let Some(attrs) = value
        .pointer("/candidates/0/groundingAttributions")
        .and_then(Value::as_array)
    {
        for attr in attrs {
            if let Some(annotation) = gemini::annotation_from_grounding_chunk(attr) {
                out.push(IrStreamEvent::AnnotationAdded { annotation });
            }
        }
    }
    if let Some(ev) = gemini::search_entry_from_value(value) {
        out.push(ev);
    }
    if let Some(ev) = gemini::web_search_queries_from_value(value) {
        out.push(ev);
    }
    if let Some(content) = value
        .pointer("/candidates/0/logprobsResult")
        .and_then(gemini::logprobs_from_result)
    {
        out.push(IrStreamEvent::Logprobs {
            content,
            refusal: None,
        });
    }
    if let Some(text) = value
        .pointer("/candidates/0/finishMessage")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.push(IrStreamEvent::RefusalDelta {
            text: text.to_string(),
        });
    }
    if let Some(ratings) = value
        .pointer("/candidates/0/safetyRatings")
        .filter(|ratings| ratings.as_array().is_some_and(|items| !items.is_empty()))
    {
        out.push(IrStreamEvent::Protocol {
            item_type: "gemini_safety_ratings".into(),
            payload: ratings.clone(),
        });
    }
    if let Some(ratings) = value
        .pointer("/promptFeedback/safetyRatings")
        .filter(|ratings| ratings.as_array().is_some_and(|items| !items.is_empty()))
    {
        out.push(IrStreamEvent::Protocol {
            item_type: "gemini_prompt_safety".into(),
            payload: ratings.clone(),
        });
    }
    if let Some(message) = value
        .pointer("/promptFeedback/blockReasonMessage")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        out.push(IrStreamEvent::Protocol {
            item_type: "gemini_block_reason_message".into(),
            payload: Value::from(message),
        });
    }
    // blockReason is enough. blockReasonMessage is optional, and a
    // responseId plus usage would otherwise hide the block from the
    // singular decoder.
    if value
        .pointer("/candidates/0/finishReason")
        .and_then(Value::as_str)
        .is_none_or(|reason| reason.is_empty())
        && let Some(reason) = value
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
    {
        out.push(IrStreamEvent::FinishReason {
            reason: gemini::map_block(reason),
            vendor: Some(reason.to_string()),
        });
    }
    if let Some(score) = value
        .pointer("/candidates/0/avgLogprobs")
        .and_then(Value::as_f64)
        .filter(|score| score.is_finite())
    {
        out.push(IrStreamEvent::Protocol {
            item_type: "gemini_avg_logprobs".into(),
            payload: Value::from(score),
        });
    }
    if let Some(count) = value
        .pointer("/candidates/0/tokenCount")
        .and_then(Value::as_u64)
        .filter(|count| *count > 0)
        .and_then(|count| u32::try_from(count).ok())
    {
        out.push(IrStreamEvent::Protocol {
            item_type: "gemini_candidate_tokens".into(),
            payload: Value::from(count),
        });
    }
    if let Some(reason) = value
        .pointer("/candidates/0/finishReason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.push(IrStreamEvent::FinishReason {
            reason: gemini::map_finish(reason, gemini_value_has_function_call(value)),
            vendor: Some(reason.to_string()),
        });
    }
    if let Some(ev) = gemini::service_tier_from_chunk(value) {
        out.push(ev);
    }
    out.extend(usage::gemini_traffic_type_events(value));
    out.extend(usage::gemini_tool_use_prompt_events(value));
    out.extend(usage::gemini_modality_detail_events(value));
    if let Some(ev) = gemini::usage_from_chunk(value) {
        out.push(ev);
    }
    if out.is_empty() {
        cursor.seq = seq_at_entry;
        return Ok(None);
    }
    Ok(Some(out))
}

/// Why a client or proxy rejects a stream that produced frames and then ended.
#[cfg(any(feature = "client", feature = "proxy"))]
pub(crate) const INCOMPLETE_STREAM_MESSAGE: &str = "upstream stream ended before a terminal event";

/// Upstream frame that ends a stream. An empty body is not terminal.
///
/// Maps-only hosts call this on each SSE frame. EOF after content is a
/// failure unless one frame was terminal. [`StreamEncoder::finish`] is
/// for a stream the caller already knows completed.
pub fn frame_is_terminal(wire: Wire, raw: &RawSse, _profile: &ResolvedProfile) -> bool {
    match wire {
        Wire::ChatCompletions => chat_frame_is_terminal(raw),
        Wire::Messages => messages_frame_is_terminal(raw),
        Wire::Responses => responses_frame_is_terminal(raw),
        Wire::Gemini => gemini_frame_is_terminal(raw),
        Wire::Converse => converse_frame_is_terminal(raw),
        _ => false,
    }
}

/// True when any frame is terminal. An empty slice is not.
#[must_use]
pub fn stream_has_terminal(wire: Wire, frames: &[RawSse], profile: &ResolvedProfile) -> bool {
    frames
        .iter()
        .any(|raw| frame_is_terminal(wire, raw, profile))
}

fn chat_frame_is_terminal(raw: &RawSse) -> bool {
    if raw.event.as_deref() == Some("[DONE]") || raw.data.trim() == "[DONE]" {
        return true;
    }
    let Ok(value) = serde_json::from_str::<Value>(&raw.data) else {
        return false;
    };
    value
        .pointer("/choices")
        .and_then(Value::as_array)
        .is_some_and(|choices| {
            choices.iter().any(|choice| {
                choice
                    .get("finish_reason")
                    .and_then(Value::as_str)
                    .is_some_and(|reason| !reason.is_empty())
            })
        })
}

fn messages_frame_is_terminal(raw: &RawSse) -> bool {
    let name = frame_event_name(Wire::Messages, raw);
    if name == "message_stop" {
        return true;
    }
    if name != "message_delta" {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(&raw.data) else {
        return false;
    };
    value
        .pointer("/delta/stop_reason")
        .and_then(Value::as_str)
        .is_some_and(|reason| !reason.is_empty())
}

fn converse_frame_is_terminal(raw: &RawSse) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(&raw.data) else {
        return false;
    };
    // messageStop is the only Converse stream frame that becomes FinishReason.
    value
        .pointer("/messageStop/stopReason")
        .and_then(Value::as_str)
        .is_some()
}

fn responses_frame_is_terminal(raw: &RawSse) -> bool {
    matches!(
        frame_event_name(Wire::Responses, raw).as_str(),
        "response.completed" | "response.incomplete" | "response.failed"
    )
}

fn gemini_frame_is_terminal(raw: &RawSse) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(&raw.data) else {
        return false;
    };
    if value
        .pointer("/candidates/0/finishReason")
        .and_then(Value::as_str)
        .is_some_and(|reason| !reason.is_empty())
    {
        return true;
    }
    // A blocked prompt finishes without a candidate finishReason.
    value
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
        .is_some_and(|reason| !reason.is_empty())
}

fn gemini_part_events(
    part: &Value,
    cursor: &mut GeminiCallCursor,
) -> Result<Vec<IrStreamEvent>, MapError> {
    let mut out = Vec::new();
    if part.get("thought").and_then(Value::as_bool) == Some(true)
        && let Some(text) = part
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        out.push(IrStreamEvent::ReasoningDelta {
            text: text.to_string(),
        });
    }
    if let Some(sig) = part
        .get("thoughtSignature")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && part.get("functionCall").is_none()
    {
        out.push(IrStreamEvent::ReasoningSignature {
            signature: sig.to_string(),
        });
    }
    if let Some(fc) = part.get("functionCall") {
        let name = str_field(fc, "name").unwrap_or_default();
        let thought_signature = part
            .get("thoughtSignature")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let visible = crate::completion::gemini_function_call_visible(fc);
        // A missing name is an argument delta on the open call, not a
        // new call. No call id uses the sequence. The same id as an
        // open call uses that call. A thoughtSignature on that part
        // stays on the open call. A chunk that still has a function
        // name starts a new call.
        if let Some(mut index) = cursor.continuation_index(fc, &name)
            && (visible || thought_signature.is_some())
        {
            if gemini::gemini_real_call_id(fc).is_none()
                && let Some(written) = gemini::written_part_index(part)?
            {
                index = written;
            }
            let slot = usize::try_from(index).unwrap_or(0);
            let open_name = cursor.names.get(slot).cloned().unwrap_or_default();
            let open_id = cursor.ids.get(slot).cloned().unwrap_or_default();
            if !open_name.is_empty() || !open_id.is_empty() {
                out.push(IrStreamEvent::OpenToolCall {
                    name: open_name,
                    id: open_id,
                    index,
                });
            }
            if let Some(signature) = thought_signature {
                out.push(IrStreamEvent::ToolCallSignature { signature, index });
            }
            if let Some(args) = gemini::gemini_nonempty_args(fc) {
                out.push(IrStreamEvent::ToolCallArgDelta {
                    delta: args.to_string(),
                    index,
                });
            }
        } else if visible {
            if cursor.count_forgot_ids()
                && gemini::gemini_name_missing(&name)
                && gemini::gemini_real_call_id(fc).is_some()
            {
                return Err(MapError::Invalid(
                    "a chunk that repeats an open call id stays on that call only through StreamDecoder"
                        .into(),
                ));
            }
            let seq = cursor.seq;
            cursor.seq += 1;
            let id = gemini::gemini_call_id(fc, &name, seq)?;
            let index = u32::try_from(seq).unwrap_or(0);
            cursor.open_call(index, id.clone(), name.clone());
            out.push(IrStreamEvent::ToolCallStart {
                id,
                name,
                thought_signature,
                index,
            });
            if let Some(args) = gemini::gemini_nonempty_args(fc) {
                out.push(IrStreamEvent::ToolCallArgDelta {
                    delta: args.to_string(),
                    index,
                });
            }
        }
    } else if crate::completion::gemini_side_part_visible(part) {
        out.push(IrStreamEvent::Protocol {
            item_type: "gemini_code_part".into(),
            payload: part.clone(),
        });
    } else if let Some(ev) = gemini::inline_data_event(part) {
        out.push(ev);
    } else if part.get("thought").and_then(Value::as_bool) != Some(true)
        && let Some(text) = part
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        out.push(IrStreamEvent::TextDelta {
            text: text.to_string(),
        });
    }
    Ok(out)
}

fn expand_complete_tool_call(
    wire: Wire,
    first: &IrStreamEvent,
    raw: &RawSse,
) -> Result<Option<Vec<IrStreamEvent>>, MapError> {
    let Ok(value) = serde_json::from_str::<Value>(&raw.data) else {
        return Ok(None);
    };
    match wire {
        Wire::ChatCompletions => expand_chat_tool_call(first, &value),
        Wire::Gemini => expand_gemini_function_call(first, &value),
        Wire::Responses => Ok(expand_responses_function_call(first, &value)),
        Wire::Messages | Wire::Converse => Ok(None),
        _ => Ok(None),
    }
}

fn expand_chat_tool_call(
    first: &IrStreamEvent,
    value: &Value,
) -> Result<Option<Vec<IrStreamEvent>>, MapError> {
    let IrStreamEvent::Protocol { .. } = first else {
        return Ok(None);
    };
    let Some(tool_calls) = value
        .pointer("/choices/0/delta/tool_calls")
        .and_then(Value::as_array)
    else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for call in tool_calls {
        let expanded = chat::expand_tool_call(call, value)?;
        if expanded
            .iter()
            .all(|ev| matches!(ev, IrStreamEvent::Protocol { .. }))
        {
            continue;
        }
        out.extend(
            expanded
                .into_iter()
                .filter(|ev| !matches!(ev, IrStreamEvent::Protocol { .. })),
        );
    }
    if out.is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

fn expand_gemini_function_call(
    first: &IrStreamEvent,
    value: &Value,
) -> Result<Option<Vec<IrStreamEvent>>, MapError> {
    let Some(parts) = value
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
    else {
        return Ok(None);
    };
    let Some(part) = parts.iter().find(|p| p.get("functionCall").is_some()) else {
        return Ok(None);
    };
    let Some(fc) = part.get("functionCall") else {
        return Ok(None);
    };
    let name = str_field(fc, "name").unwrap_or_default();
    let thought_signature = part
        .get("thoughtSignature")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let Some(args) = gemini::gemini_nonempty_args(fc) else {
        return Ok(None);
    };
    if gemini::gemini_name_missing(&name) && gemini::gemini_real_call_id(fc).is_none() {
        let mut events = Vec::new();
        if let Some(signature) = thought_signature {
            events.push(IrStreamEvent::ToolCallSignature {
                signature,
                index: 0,
            });
        }
        events.push(IrStreamEvent::ToolCallArgDelta {
            delta: args.to_string(),
            index: 0,
        });
        return Ok(Some(events));
    }
    match first {
        IrStreamEvent::Protocol { .. } | IrStreamEvent::ToolCallStart { .. } => {}
        _ => return Ok(None),
    }
    let id = gemini::gemini_call_id(fc, &name, 0)?;
    Ok(Some(vec![
        IrStreamEvent::ToolCallStart {
            id,
            name,
            thought_signature,
            index: 0,
        },
        IrStreamEvent::ToolCallArgDelta {
            delta: args.to_string(),
            index: 0,
        },
    ]))
}

fn expand_responses_function_call(
    first: &IrStreamEvent,
    value: &Value,
) -> Option<Vec<IrStreamEvent>> {
    let IrStreamEvent::ToolCallStart {
        id,
        name,
        thought_signature,
        index,
    } = first
    else {
        return None;
    };
    let args = value
        .pointer("/item/arguments")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    Some(vec![
        IrStreamEvent::ToolCallStart {
            id: id.clone(),
            name: name.clone(),
            thought_signature: thought_signature.clone(),
            index: *index,
        },
        IrStreamEvent::ToolCallArgDelta {
            delta: args.to_string(),
            index: *index,
        },
    ])
}

/// Merge Chat tool-call starts that arrive as id-only then name-only.
///
/// Function and custom calls use the same hold on separate slots, so
/// a mixed index does not release either call early. A custom start
/// is not released until its name arrives, same as a function start.
/// Pending starts are keyed by index and kind so interleaved parallel
/// calls do not overwrite each other. Argument deltas stay on that index
/// until the id and the name have both arrived, including deltas that
/// arrive before any start. After the start is emitted, later deltas
/// for that index pass through.
#[derive(Debug, Default)]
pub struct ToolCallAssembler {
    pending: std::collections::BTreeMap<(u32, bool), PendingToolStart>,
    /// Index and kind whose start was already emitted. Later argument
    /// deltas for that pair must not wait for another start.
    started: std::collections::BTreeSet<(u32, bool)>,
}

#[derive(Debug)]
struct PendingToolStart {
    id: String,
    name: String,
    thought_signature: Option<String>,
    index: u32,
    args: Vec<String>,
    custom: bool,
}

impl ToolCallAssembler {
    /// Empty assembler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one event. Incomplete starts are held until the name or id arrives.
    ///
    /// A completion id, or any other non-terminal event, does not release
    /// a held start. [`IrStreamEvent::FinishReason`] and [`IrStreamEvent::Done`] do.
    pub fn push(&mut self, ev: IrStreamEvent) -> Vec<IrStreamEvent> {
        match ev {
            IrStreamEvent::ToolCallStart {
                id,
                name,
                thought_signature,
                index,
            } => self.push_start(id, name, thought_signature, index, false),
            IrStreamEvent::CustomToolCallStart { id, name, index } => {
                self.push_start(id, name, None, index, true)
            }
            IrStreamEvent::ToolCallArgDelta { delta, index } => {
                self.push_delta(delta, index, false)
            }
            IrStreamEvent::ToolCallSignature { signature, index } => {
                self.push_signature(signature, index)
            }
            IrStreamEvent::CustomToolCallInputDelta { delta, index } => {
                self.push_delta(delta, index, true)
            }
            other => {
                // Every Chat chunk carries `id` before the tool fields.
                // Flushing on that protocol event would emit the held
                // start before the name arrives. Finish still releases
                // a start the name never completed.
                let mut out = if matches!(
                    other,
                    IrStreamEvent::FinishReason { .. } | IrStreamEvent::Done
                ) {
                    self.flush()
                } else {
                    Vec::new()
                };
                out.push(other);
                out
            }
        }
    }

    /// Emit held starts at end of stream.
    pub fn flush(&mut self) -> Vec<IrStreamEvent> {
        let pending = std::mem::take(&mut self.pending);
        let mut out = Vec::new();
        for (_, pending) in pending {
            out.extend(self.emit_pending(pending));
        }
        out
    }

    fn push_delta(&mut self, delta: String, index: u32, custom: bool) -> Vec<IrStreamEvent> {
        let key = (index, custom);
        if let Some(pending) = self.pending.get_mut(&key) {
            pending.args.push(delta);
            return Vec::new();
        }
        if self.started.contains(&key) {
            return vec![if custom {
                IrStreamEvent::CustomToolCallInputDelta { delta, index }
            } else {
                IrStreamEvent::ToolCallArgDelta { delta, index }
            }];
        }
        // No start yet. Hold the fragment so a later start can lead it.
        // `flush` still releases it if the name never comes.
        self.pending.insert(
            key,
            PendingToolStart {
                id: String::new(),
                name: String::new(),
                thought_signature: None,
                index,
                args: vec![delta],
                custom,
            },
        );
        Vec::new()
    }

    fn push_signature(&mut self, signature: String, index: u32) -> Vec<IrStreamEvent> {
        let key = (index, false);
        if let Some(pending) = self.pending.get_mut(&key) {
            if pending.thought_signature.is_none() {
                pending.thought_signature = Some(signature);
            }
            return Vec::new();
        }
        if self.started.contains(&key) {
            return vec![IrStreamEvent::ToolCallSignature { signature, index }];
        }
        self.pending.insert(
            key,
            PendingToolStart {
                id: String::new(),
                name: String::new(),
                thought_signature: Some(signature),
                index,
                args: Vec::new(),
                custom: false,
            },
        );
        Vec::new()
    }

    fn emit_pending(&mut self, pending: PendingToolStart) -> Vec<IrStreamEvent> {
        if !pending.id.is_empty() || !pending.name.is_empty() {
            self.started.insert((pending.index, pending.custom));
        }
        pending.into_events()
    }

    fn push_start(
        &mut self,
        id: String,
        name: String,
        thought_signature: Option<String>,
        index: u32,
        custom: bool,
    ) -> Vec<IrStreamEvent> {
        // A later chunk can repeat the id after the call already started.
        // That is the same call. A new pending start would flush as a
        // second tool with an empty name.
        let key = (index, custom);
        if self.started.contains(&key) {
            return Vec::new();
        }
        let (id, name, thought_signature, args) = if let Some(prev) = self.pending.remove(&key) {
            (
                if id.is_empty() { prev.id } else { id },
                if name.is_empty() { prev.name } else { name },
                thought_signature.or(prev.thought_signature),
                prev.args,
            )
        } else {
            (id, name, thought_signature, Vec::new())
        };
        let pending = PendingToolStart {
            id,
            name,
            thought_signature,
            index,
            args,
            custom,
        };
        if pending.id.is_empty() || pending.name.is_empty() {
            self.pending.insert(key, pending);
            Vec::new()
        } else {
            self.started.insert(key);
            pending.into_events()
        }
    }
}

impl PendingToolStart {
    fn into_events(self) -> Vec<IrStreamEvent> {
        let mut out = Vec::new();
        // Arguments that never received an id or a name are still the
        // call's fragments. An empty start would look like a second call.
        if !self.id.is_empty() || !self.name.is_empty() {
            if self.custom {
                out.push(IrStreamEvent::CustomToolCallStart {
                    id: self.id,
                    name: self.name,
                    index: self.index,
                });
            } else {
                out.push(IrStreamEvent::ToolCallStart {
                    id: self.id,
                    name: self.name,
                    thought_signature: self.thought_signature,
                    index: self.index,
                });
            }
        } else if let Some(signature) = self.thought_signature {
            out.push(IrStreamEvent::ToolCallSignature {
                signature,
                index: self.index,
            });
        }
        for delta in self.args {
            if self.custom {
                out.push(IrStreamEvent::CustomToolCallInputDelta {
                    delta,
                    index: self.index,
                });
            } else {
                out.push(IrStreamEvent::ToolCallArgDelta {
                    delta,
                    index: self.index,
                });
            }
        }
        out
    }
}

/// Whether this IR event has a slot on `wire` SSE.
///
/// Protocol names are dialect-specific (`chunk` is Chat and Gemini), so
/// a Chat Protocol must not re-emit on Gemini. A Messages protocol frame
/// is a same-wire event, such as a document citation, and stays on Messages.
#[cfg(feature = "proxy")]
#[must_use]
pub(crate) fn event_has_slot(wire: Wire, ev: &IrStreamEvent) -> bool {
    match ev {
        IrStreamEvent::Protocol { item_type, payload } => {
            (wire == Wire::Messages
                && (messages_protocol_reemits(item_type)
                    || item_type == "messages_id"
                    || item_type == "messages_web_search_requests"
                    || item_type == "messages_web_fetch_requests"
                    || item_type == "messages_cache_creation"
                    || item_type == "messages_citation"))
                || (wire == Wire::Responses
                    && (item_type == "responses_id"
                        || item_type == "responses_previous_id"
                        || item_type == "responses_message_id"
                        || item_type == "responses_message_status"
                        || item_type == "responses_message_phase"
                        || item_type == "responses_message_agent"
                        || item_type == "responses_reasoning_id"
                        || item_type == "responses_reasoning_status"
                        || item_type == "responses_reasoning_content"
                        || item_type == "responses_tool_status"
                        || item_type == "responses_tool_namespace"
                        || item_type == "responses_tool_created_by"
                        || item_type == "responses_tool_caller"
                        || item_type == "responses_tool_item_id"
                        || responses_output_item(item_type, payload)))
                || (wire == Wire::ChatCompletions
                    && matches!(
                        item_type.as_str(),
                        "system_fingerprint"
                            | "chat_completion_id"
                            | "chat_audio_id"
                            | "chat_audio_expires"
                            | "chat_accepted_prediction_tokens"
                            | "chat_rejected_prediction_tokens"
                    ))
                || (wire == Wire::Gemini
                    && matches!(
                        item_type.as_str(),
                        "gemini_response_id"
                            | "gemini_safety_ratings"
                            | "gemini_url_context"
                            | "gemini_citation_metadata"
                            | "gemini_code_part"
                            | "gemini_prompt_safety"
                            | "gemini_block_reason_message"
                            | "gemini_traffic_type"
                            | "gemini_tool_use_prompt_tokens"
                            | "gemini_avg_logprobs"
                            | "gemini_candidate_tokens"
                            | "gemini_prompt_token_details"
                            | "gemini_candidate_token_details"
                    ))
                || (wire == Wire::Converse
                    && matches!(
                        item_type.as_str(),
                        "additionalModelResponseFields"
                            | "metrics"
                            | "trace"
                            | "performanceConfig"
                            | "converse_frame"
                            | "converse_citation"
                            | "converse_redacted_content"
                    ))
        }
        IrStreamEvent::Unknown { .. } => matches!(wire, Wire::Messages | Wire::Responses),
        IrStreamEvent::ToolCallSignature { .. }
        | IrStreamEvent::OpenToolCall { .. }
        | IrStreamEvent::WebSearchQueries { .. } => wire == Wire::Gemini,
        _ => true,
    }
}

#[cfg(feature = "proxy")]
fn messages_protocol_reemits(item_type: &str) -> bool {
    matches!(
        item_type,
        "message_start"
            | "content_block_start"
            | "content_block_delta"
            | "content_block_stop"
            | "message_delta"
            | "message_stop"
            | "ping"
    )
}

/// Encode one IR event into the target dialect's SSE shape.
///
/// An event the destination wire cannot represent returns
/// [`MapError::Invalid`]. Chat `StopSequence`, Messages `SearchEntryPoint`,
/// Converse `SearchEntryPoint`, and Gemini `Created` are that error.
/// The function does not report it by encoding an empty `choices` list,
/// an empty `message_delta`, `{}`, or an empty `candidates` list.
pub fn encode_stream_event(wire: Wire, ev: &IrStreamEvent) -> Result<RawSse, MapError> {
    match ev {
        IrStreamEvent::Unknown { event, raw } => Ok(encode_named(event, raw)),
        IrStreamEvent::Protocol { item_type, payload } => {
            if wire == Wire::Responses && responses_output_item(item_type, payload) {
                return Ok(responses_output_item_frame(payload));
            }
            if wire == Wire::ChatCompletions
                && matches!(
                    item_type.as_str(),
                    "system_fingerprint" | "chat_audio_id" | "chat_audio_expires"
                )
            {
                return chat::encode(ev);
            }
            if wire == Wire::Converse && item_type == "converse_frame" {
                return Ok(RawSse {
                    event: None,
                    data: payload.to_string(),
                });
            }
            if wire == Wire::Converse && item_type == "converse_citation" {
                return Ok(RawSse {
                    event: None,
                    data: serde_json::json!({
                        "contentBlockDelta": {
                            "contentBlockIndex": 0,
                            "delta": { "citation": payload }
                        }
                    })
                    .to_string(),
                });
            }
            Ok(encode_named(item_type, payload))
        }
        other => match wire {
            Wire::ChatCompletions => chat::encode(other),
            Wire::Messages => messages::encode(other),
            Wire::Responses => responses::encode(other),
            Wire::Gemini => gemini::encode(other),
            Wire::Converse => {
                let value = converse::encode(other)?;
                Ok(RawSse {
                    event: None,
                    data: value.to_string(),
                })
            }
            _ => Err(MapError::Invalid(format!(
                "unsupported wire `{}`",
                wire.as_str()
            ))),
        },
    }
}

pub(super) fn stream_cannot_encode(wire: &str, ev: &IrStreamEvent) -> MapError {
    MapError::Invalid(format!("{wire} stream cannot encode {ev:?}"))
}

fn responses_output_item(item_type: &str, payload: &Value) -> bool {
    if item_type == "chunk" || item_type == "output_image" {
        return false;
    }
    // SSE names (`content_block_start`, `response.output_item.done`) also
    // have payload.type equal to the event name. Those are not output items.
    if item_type.contains('.') || messages_stream_event(item_type) {
        return false;
    }
    if messages_content_block_type(item_type) {
        return false;
    }
    payload.get("type").and_then(Value::as_str) == Some(item_type)
}

fn messages_stream_event(item_type: &str) -> bool {
    matches!(
        item_type,
        "message_start"
            | "content_block_start"
            | "content_block_delta"
            | "content_block_stop"
            | "message_delta"
            | "message_stop"
            | "ping"
    )
}

/// Messages content blocks stored as Protocol. Not Responses output items.
fn messages_content_block_type(item_type: &str) -> bool {
    matches!(
        item_type,
        "redacted_thinking"
            | "server_tool_use"
            | "web_search_tool_result"
            | "web_fetch_tool_result"
            | "code_execution_tool_result"
            | "mcp_tool_use"
            | "mcp_tool_result"
            | "bash_code_execution_tool_result"
            | "text_editor_code_execution_tool_result"
            | "search_result"
            | "document"
            | "container_upload"
            | "tool_result"
            | "thinking"
            | "image"
    )
}

/// Responses output items that must not be pasted into another wire's body.
pub(super) fn responses_hosted_item_type(item_type: &str) -> bool {
    item_type.ends_with("_call")
        || item_type.ends_with("_call_output")
        || matches!(
            item_type,
            "reasoning"
                | "mcp_list_tools"
                | "mcp_approval_request"
                | "mcp_approval_response"
                | "item_reference"
                | "program"
                | "compaction"
        )
}

#[cfg(feature = "client")]
pub(crate) fn responses_failure_object(value: &Value) -> Option<&Value> {
    responses::failure_object(value)
}

fn responses_output_item_frame(payload: &Value) -> RawSse {
    let index = payload
        .get("output_index")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut item = payload.clone();
    if let Some(obj) = item.as_object_mut() {
        obj.remove("output_index");
    }
    RawSse {
        event: Some("response.output_item.done".into()),
        data: serde_json::json!({
            "type": "response.output_item.done",
            "output_index": index,
            "item": item
        })
        .to_string(),
    }
}

fn encode_named(name: &str, raw: &Value) -> RawSse {
    let data = match raw {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    RawSse {
        event: sse_event_field(name),
        data,
    }
}

fn sse_event_field(name: &str) -> Option<String> {
    match name {
        "" | "chunk" | "[DONE]" => None,
        other => Some(other.to_string()),
    }
}

pub(crate) fn frame_event_name(wire: Wire, raw: &RawSse) -> String {
    if let Some(ev) = raw.event.as_deref().filter(|s| !s.is_empty()) {
        return ev.to_string();
    }
    let trimmed = raw.data.trim();
    if trimmed == "[DONE]" {
        return "[DONE]".into();
    }
    if matches!(wire, Wire::ChatCompletions | Wire::Gemini) {
        return "chunk".into();
    }
    if matches!(wire, Wire::Converse) {
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            for name in [
                "contentBlockDelta",
                "contentBlockStart",
                "contentBlockStop",
                "messageStop",
                "metadata",
                "messageStart",
            ] {
                if value.get(name).is_some() {
                    return name.to_string();
                }
            }
        }
        return "contentBlockDelta".into();
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed)
        && let Some(ty) = value.get("type").and_then(Value::as_str)
    {
        return ty.to_string();
    }
    "chunk".into()
}

fn unknown_event(
    wire: Wire,
    profile: &ResolvedProfile,
    name: &str,
    data: &str,
) -> Result<Option<IrStreamEvent>, MapError> {
    // A missing `type` is named `chunk`, which is not a Responses event.
    // A bare `error` matches unary decode. A `response.*` status frame
    // has no gateway detail and stays a no-op.
    if wire == Wire::Responses
        && !responses_unknown_carries_payload(data)
        && let Some(detail) = responses_bare_error(data)
    {
        return Err(MapError::Invalid(detail));
    }
    match profile.dialect.stream_unknown_policy {
        StreamUnknownPolicy::HardError => {
            // A Responses status frame repeats ids. Skip it. A nonempty
            // delta, arguments, code, command, text, or image is the only
            // copy of that content, so it still fails.
            if wire == Wire::Responses && !responses_unknown_carries_payload(data) {
                return Ok(None);
            }
            Err(MapError::HardError {
                path: name.to_string(),
                detail: format!(
                    "unknown stream event `{name}` (stream_unknown_policy = hard-error|passthrough, or add `{name}` to stream_events)"
                ),
            })
        }
        StreamUnknownPolicy::Passthrough => {
            let raw =
                serde_json::from_str(data).unwrap_or_else(|_| Value::String(data.to_string()));
            Ok(Some(IrStreamEvent::Unknown {
                event: name.to_string(),
                raw,
            }))
        }
    }
}

/// Top-level payload only. `response.queued` nests a full Response
/// under `response`; walking that object would treat the snapshot as
/// new text.
fn responses_unknown_carries_payload(data: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return true;
    };
    let Some(obj) = value.as_object() else {
        return value.as_str().is_some_and(|text| !text.trim().is_empty());
    };
    const KEYS: &[&str] = &[
        "delta",
        "arguments",
        "code",
        "command",
        "text",
        "input",
        "refusal",
        "partial_image_b64",
        "output",
    ];
    KEYS.iter()
        .any(|key| obj.get(*key).is_some_and(responses_payload_value_present))
}

fn responses_bare_error(data: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(data).ok()?;
    if let Some(detail) = complete::responses_gateway_error(&value) {
        return Some(detail);
    }
    // `status` or `object: response` hides the gateway check. A frame
    // with no text or output is still the vendor error.
    if let Some(text) = crate::completion::json_string_error(&value) {
        return Some(text.to_string());
    }
    if let Some(detail) = value
        .get("error")
        .filter(|err| err.is_object())
        .and_then(crate::completion::error_object_detail)
    {
        return Some(detail);
    }
    responses::failure_detail(&value)
}

fn responses_payload_value_present(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(items) => items.iter().any(responses_payload_value_present),
        Value::Object(map) => map.values().any(responses_payload_value_present),
        _ => false,
    }
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_string)
}

/// Chat-shaped SSE `data` that is only an `error` object.
///
/// A choice with text, a refusal, audio bytes, or a real tool call stays
/// a chunk even if `error` is also set. An empty `image_url`, an empty
/// `input_audio`, and `tool_calls: [{}]` are not that payload.
#[cfg(any(feature = "client", feature = "proxy"))]
pub(crate) fn sse_wrapped_error_message(data: &str) -> Option<String> {
    let value: Value = serde_json::from_str(data).ok()?;
    // Empty choices and an empty delta are not a chunk. A top-level
    // delta still counts when that delta has visible text.
    if crate::completion::json_has_completion(&value) || crate::completion::choice_visible(&value) {
        return None;
    }
    if let Some(text) = value
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        return Some(text.to_string());
    }
    // Responses `event: error` is a flat object. Other wires nest `error`.
    let error = if let Some(error) = value.get("error").filter(|v| v.is_object()) {
        error
    } else if value.get("type").and_then(Value::as_str) == Some("error") {
        &value
    } else {
        return None;
    };
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty());
    let code = ["type", "code", "status"].iter().find_map(|key| {
        let text = error
            .get(*key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())?;
        if *key == "type" && text == "error" {
            return None;
        }
        Some(text.to_string())
    });
    match (code, message) {
        (Some(code), Some(message)) => Some(format!("{code}: {message}")),
        (None, Some(message)) => Some(message.to_string()),
        (Some(_code), None) => Some(data.to_string()),
        (None, None)
            if ["code", "type", "status"]
                .iter()
                .any(|key| error.get(*key).is_some_and(Value::is_number)) =>
        {
            Some(data.to_string())
        }
        (None, None) => Some(crate::completion::bare_object_detail(error)),
    }
}

/// String, object, or array. Objects and arrays become compact JSON.
/// Empty string is absent. Anything else is an error, not a silent drop.
fn json_text_field(value: &Value, key: &str) -> Result<Option<String>, MapError> {
    match value.get(key) {
        None => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(text @ (Value::Object(_) | Value::Array(_))) => Ok(Some(text.to_string())),
        Some(_) => Err(MapError::Invalid(format!(
            "{key} must be a string, object, or array"
        ))),
    }
}

fn u32_field(value: &Value, key: &str) -> Option<u32> {
    value.get(key)?.as_u64().and_then(|n| u32::try_from(n).ok())
}

/// Reject a present index above the cap. Absence is allowed.
///
/// Compare only; never resize a buffer to `index`.
fn check_index(value: &Value, key: &str, cap: u32, kind: &str) -> Result<(), MapError> {
    let Some(raw) = value.get(key) else {
        return Ok(());
    };
    let Some(n) = raw.as_u64() else {
        return Err(MapError::Invalid(format!(
            "{kind} index must be an unsigned integer"
        )));
    };
    if n > u64::from(cap) {
        return Err(MapError::Invalid(format!(
            "{kind} index {n} exceeds cap ({cap})"
        )));
    }
    Ok(())
}

fn protocol(name: &str, value: &Value) -> IrStreamEvent {
    IrStreamEvent::Protocol {
        item_type: name.to_string(),
        payload: value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_all_splits_frames_and_skips_comments() {
        let frames = RawSse::parse_all(
            ": keep-alive\n\nevent: ping\ndata: {\"type\":\"ping\"}\n\ndata: [DONE]\n\n",
        )
        .expect("parse short SSE document");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].event.as_deref(), Some("ping"));
        assert_eq!(frames[0].data, r#"{"type":"ping"}"#);
        assert_eq!(frames[1].event, None);
        assert_eq!(frames[1].data, "[DONE]");
    }

    #[test]
    fn parse_all_errors_when_line_exceeds_sse_cap() {
        let frames = RawSse::parse_all("data: hi\n\n").expect("parse one SSE frame");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, "hi");

        let oversized = "a".repeat(MAX_SSE_PENDING + 1);
        let err = RawSse::parse_all(&oversized).expect_err("oversized SSE line");
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn parse_all_errors_when_joined_data_exceeds_sse_cap() {
        let half = "a".repeat(MAX_SSE_PENDING / 2);
        let doc = format!("data: {half}\ndata: {half}\n\n");
        let err = RawSse::parse_all(&doc).expect_err("joined data over the cap");
        assert!(err.contains("SSE data exceeds"), "{err}");
    }

    fn profile() -> ResolvedProfile {
        wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "chat-completions"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("profile")
    }

    fn frame(event: Option<&str>, data: &str) -> RawSse {
        RawSse {
            event: event.map(str::to_string),
            data: data.to_string(),
        }
    }

    fn responses_profile() -> ResolvedProfile {
        wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "responses"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("responses profile")
    }

    fn converse_profile() -> ResolvedProfile {
        wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "converse"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("converse profile")
    }

    fn assert_invalid(err: MapError, detail: &str) {
        match err {
            MapError::Invalid(got) => assert_eq!(got, detail),
            other => panic!("expected Invalid({detail}), got {other}"),
        }
    }

    fn assert_stream_invalid(wire: Wire, raw: &RawSse, profile: &ResolvedProfile, detail: &str) {
        assert_invalid(
            decode_stream_events(wire, raw, profile).expect_err("decode_stream_events"),
            detail,
        );
        assert_invalid(
            decode_stream_event(wire, raw, profile).expect_err("decode_stream_event"),
            detail,
        );
    }

    #[test]
    fn blank_tool_id_fails_response_and_stream_decode() {
        let chat = profile();
        let messages = wiremux_auth::parse_profile_str(
            "schema_version = 1\nid = \"t\"\nwire = \"messages\"\nbase_url = \"http://127.0.0.1\"\n",
        )
        .expect("messages");
        let gemini = wiremux_auth::parse_profile_str(
            "schema_version = 1\nid = \"t\"\nwire = \"gemini\"\nbase_url = \"http://127.0.0.1\"\n",
        )
        .expect("gemini");
        let responses = responses_profile();
        let converse = converse_profile();

        assert_stream_invalid(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"  ","type":"function","function":{"name":"read_file","arguments":""}}]}}]}"#,
            ),
            &chat,
            "tool call id is empty",
        );
        assert_stream_invalid(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"","type":"function","function":{"name":"read_file"}}]}}]}"#,
            ),
            &chat,
            "tool call id is empty",
        );
        let named_later = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"type":"function","function":{"name":"lookup"}}]}}]}"#,
            ),
            &chat,
        )
        .expect("omitted id still joins a later name");
        assert!(
            named_later.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, name, .. } if id.is_empty() && name == "lookup"
            )),
            "{named_later:?}"
        );

        assert_stream_invalid(
            Wire::Messages,
            &frame(
                Some("content_block_start"),
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"  ","name":"read_file","input":{}}}"#,
            ),
            &messages,
            "tool_use id is empty",
        );
        assert_stream_invalid(
            Wire::Responses,
            &frame(
                Some("response.output_item.added"),
                r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":" ","name":"read_file","arguments":""}}"#,
            ),
            &responses,
            "function_call call_id is empty",
        );
        assert_stream_invalid(
            Wire::Converse,
            &frame(
                None,
                r#"{"contentBlockStart":{"start":{"toolUse":{"toolUseId":"  ","name":"read_file"}}}}"#,
            ),
            &converse,
            "toolUse toolUseId is empty",
        );
        assert_stream_invalid(
            Wire::Gemini,
            &frame(
                None,
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"id":"  ","name":"read_file","args":{}}}]}}]}"#,
            ),
            &gemini,
            "functionCall id is empty",
        );
        let synthesized = decode_stream_events(
            Wire::Gemini,
            &frame(
                None,
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{}}}]}}]}"#,
            ),
            &gemini,
        )
        .expect("omitted gemini id");
        assert!(
            synthesized.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, .. } if id == "read_file#0"
            )),
            "{synthesized:?}"
        );

        assert_invalid(
            decode_response(
                Wire::ChatCompletions,
                br#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"","type":"function","function":{"name":"read_file","arguments":"{}"}}]}}]}"#,
                &chat,
            )
            .expect_err("chat complete"),
            "tool call id is empty",
        );
        assert_invalid(
            decode_response(
                Wire::Messages,
                br#"{"content":[{"type":"tool_use","id":"  ","name":"read_file","input":{}}]}"#,
                &messages,
            )
            .expect_err("messages complete"),
            "tool_use id is empty",
        );
        assert_invalid(
            decode_response(
                Wire::Responses,
                br#"{"output":[{"type":"function_call","call_id":" ","name":"read_file","arguments":"{}"}]}"#,
                &responses,
            )
            .expect_err("responses complete"),
            "function_call call_id is empty",
        );
        assert_invalid(
            decode_response(
                Wire::Converse,
                br#"{"output":{"message":{"content":[{"toolUse":{"toolUseId":"  ","name":"read_file","input":{}}}]}}}"#,
                &converse,
            )
            .expect_err("converse complete"),
            "toolUse toolUseId is empty",
        );
        assert_invalid(
            decode_response(
                Wire::Gemini,
                br#"{"candidates":[{"content":{"parts":[{"functionCall":{"id":"","name":"read_file","args":{}}}]}}]}"#,
                &gemini,
            )
            .expect_err("gemini complete"),
            "functionCall id is empty",
        );
    }

    #[test]
    fn chat_tool_stream_without_done_is_not_terminal() {
        let profile = profile();
        let frames = [frame(
            None,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"a","arguments":""}}]}}]}"#,
        )];
        assert!(!stream_has_terminal(Wire::ChatCompletions, &[], &profile));
        assert!(!frame_is_terminal(
            Wire::ChatCompletions,
            &frames[0],
            &profile
        ));
        assert!(!stream_has_terminal(
            Wire::ChatCompletions,
            &frames,
            &profile
        ));
        let done = frame(None, "[DONE]");
        assert!(frame_is_terminal(Wire::ChatCompletions, &done, &profile));
        assert!(stream_has_terminal(
            Wire::ChatCompletions,
            &[frames[0].clone(), done],
            &profile
        ));
    }

    #[test]
    fn messages_content_block_stop_is_not_terminal() {
        let profile = profile();
        let stop_block = frame(
            Some("content_block_stop"),
            r#"{"type":"content_block_stop","index":0}"#,
        );
        assert!(!frame_is_terminal(Wire::Messages, &stop_block, &profile));
        let message_stop = frame(Some("message_stop"), r#"{"type":"message_stop"}"#);
        assert!(frame_is_terminal(Wire::Messages, &message_stop, &profile));
    }

    #[test]
    fn wrapped_complete_json_with_finish_reason_is_terminal() {
        let profile = profile();
        let body = frame(
            None,
            r#"{"choices":[{"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}"#,
        );
        assert!(frame_is_terminal(Wire::ChatCompletions, &body, &profile));
    }

    #[test]
    fn gemini_visible_text_keeps_thought_signature() {
        let part = serde_json::json!({
            "text": "answer",
            "thoughtSignature": "sig"
        });
        let mut cursor = GeminiCallCursor::default();
        let events = gemini_part_events(&part, &mut cursor).expect("parts");
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::TextDelta { text } if text == "answer")),
            "{events:?}"
        );
        assert!(
            events.iter().any(
                |ev| matches!(ev, IrStreamEvent::ReasoningSignature { signature } if signature == "sig")
            ),
            "{events:?}"
        );
    }

    #[test]
    fn chat_empty_delta_with_error_is_invalid() {
        let profile = profile();
        let empty = frame(
            None,
            r#"{"choices":[{"index":0,"delta":{}}],"error":{"message":"overloaded","type":"server_error"}}"#,
        );
        let err = decode_stream_events(Wire::ChatCompletions, &empty, &profile)
            .expect_err("empty delta plus error");
        assert_eq!(err.to_string(), "server_error: overloaded");
        let singular = decode_stream_event(Wire::ChatCompletions, &empty, &profile)
            .expect_err("singular decode hides the same error");
        assert_eq!(singular.to_string(), "server_error: overloaded");

        let with_id = frame(
            None,
            r#"{"id":"chatcmpl-1","created":1,"choices":[{"index":0,"delta":{}}],"error":{"message":"overloaded","type":"server_error"}}"#,
        );
        let err = decode_stream_events(Wire::ChatCompletions, &with_id, &profile)
            .expect_err("id and created must not hide the error");
        assert_eq!(err.to_string(), "server_error: overloaded");

        let blank = frame(
            None,
            r#"{"choices":[{"index":0,"delta":{"content":""}}],"error":{"message":"overloaded","type":"server_error"}}"#,
        );
        let err = decode_stream_events(Wire::ChatCompletions, &blank, &profile)
            .expect_err("empty content is not a completion");
        assert_eq!(err.to_string(), "server_error: overloaded");

        let stopped = frame(
            None,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"error":{"message":"overloaded","type":"server_error"}}"#,
        );
        let err = decode_stream_events(Wire::ChatCompletions, &stopped, &profile)
            .expect_err("finish_reason is not visible text");
        assert_eq!(err.to_string(), "server_error: overloaded");

        let err = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"index":0,"delta":{}}],"error":"overloaded"}"#,
            ),
            &profile,
        )
        .expect_err("string error");
        assert_eq!(err.to_string(), "overloaded");

        let err = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"index":0,"delta":{}}],"error":{"code":"model_not_found","type":"invalid_request_error","message":"no such model"}}"#,
            ),
            &profile,
        )
        .expect_err("code wins over type");
        assert_eq!(err.to_string(), "model_not_found: no such model");

        let text = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"index":0,"delta":{"content":"Hi"}}],"error":{"message":"overloaded","type":"server_error"}}"#,
            ),
            &profile,
        )
        .expect("visible text stays");
        assert!(
            text.iter()
                .any(|ev| matches!(ev, IrStreamEvent::TextDelta { text } if text == "Hi")),
            "{text:?}"
        );

        let refusal = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"index":0,"delta":{"refusal":"no"}}],"error":{"message":"overloaded"}}"#,
            ),
            &profile,
        )
        .expect("refusal stays");
        assert!(
            refusal
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::RefusalDelta { text } if text == "no")),
            "{refusal:?}"
        );

        let calls = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"lookup","arguments":""}}]}}],"error":{"message":"overloaded"}}"#,
            ),
            &profile,
        )
        .expect("tool call stays");
        assert!(
            calls.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, name, .. } if id == "call_1" && name == "lookup"
            )),
            "{calls:?}"
        );

        let quiet = decode_stream_events(
            Wire::ChatCompletions,
            &frame(None, r#"{"choices":[{"index":0,"delta":{}}]}"#),
            &profile,
        )
        .expect("empty delta without an error is a no-op");
        assert!(quiet.is_empty(), "{quiet:?}");
    }

    fn assert_both_display(
        wire: Wire,
        event: Option<&str>,
        body: &str,
        profile: &ResolvedProfile,
        display: &str,
    ) {
        let raw = frame(event, body);
        let plural = decode_stream_events(wire, &raw, profile).expect_err(body);
        let singular = decode_stream_event(wire, &raw, profile).expect_err(body);
        assert_eq!(plural.to_string(), display, "plural {event:?} {body}");
        assert_eq!(singular.to_string(), display, "singular {event:?} {body}");
        assert!(
            matches!(plural, MapError::Invalid(_)) || matches!(plural, MapError::HardError { .. }),
            "{plural}"
        );
    }

    #[test]
    fn chat_stream_empty_error_object_is_vendor_error() {
        let chat = profile();
        let responses = responses_profile();
        let gemini = gemini_profile();
        let converse = converse_profile();

        let chat_shells = [
            r#"{"error":{}}"#,
            r#"{"error":{"type":"error"}}"#,
            r#"{"id":"chatcmpl","created":1,"error":{}}"#,
            r#"{"choices":[],"error":{}}"#,
            r#"{"choices":[{"index":0,"delta":{}}],"error":{}}"#,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"error":{}}"#,
            r#"{"usage":{"prompt_tokens":1,"completion_tokens":0,"total_tokens":1},"error":{}}"#,
            r#"{"service_tier":"default","error":{}}"#,
            r#"{"system_fingerprint":"fp_1","error":{}}"#,
            r#"{"metadata":{"a":"b"},"error":{}}"#,
            r#"{"moderation":{"input":{"flagged":false}},"error":{}}"#,
            r#"{"id":"chatcmpl","created":1,"service_tier":"default","system_fingerprint":"fp_1","error":{"type":"error"}}"#,
            r#"{"choices":[{"delta":{"content":""}}],"error":{}}"#,
            r#"{"choices":[{"message":{"content":[{"type":"image_url"}]}}],"error":{}}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{}]}}],"error":{}}"#,
            r#"{"type":"error","error":{}}"#,
        ];
        for body in chat_shells {
            assert_both_display(Wire::ChatCompletions, None, body, &chat, "vendor error");
            let err =
                decode_response(Wire::ChatCompletions, body.as_bytes(), &chat).expect_err(body);
            assert_eq!(err.to_string(), "vendor error", "{body}");
        }

        assert_both_display(
            Wire::ChatCompletions,
            None,
            r#"{"error":{"message":"overloaded","type":"server_error"}}"#,
            &chat,
            "server_error: overloaded",
        );
        assert_both_display(
            Wire::ChatCompletions,
            None,
            r#"{"error":{"code":503}}"#,
            &chat,
            "503",
        );
        assert_both_display(
            Wire::ChatCompletions,
            None,
            r#"{"error":{"type":"server_error"}}"#,
            &chat,
            "server_error",
        );
        assert_both_display(
            Wire::ChatCompletions,
            None,
            r#"{"error":{"code":"model_not_found"}}"#,
            &chat,
            "model_not_found",
        );

        let text = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"delta":{"content":"Hi"}}],"error":{}}"#,
            ),
            &chat,
        )
        .expect("visible text stays");
        assert!(
            text.iter()
                .any(|ev| matches!(ev, IrStreamEvent::TextDelta { text } if text == "Hi")),
            "{text:?}"
        );
        let calls = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"lookup","arguments":""}}]}}],"error":{}}"#,
            ),
            &chat,
        )
        .expect("tool call stays");
        assert!(
            calls.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, name, .. } if id == "call_1" && name == "lookup"
            )),
            "{calls:?}"
        );
        let audio = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"delta":{"audio":{"data":"AAA"}}}],"error":{}}"#,
            ),
            &chat,
        )
        .expect("audio stays");
        assert!(
            audio
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::AudioDelta { data, .. } if data == "AAA")),
            "{audio:?}"
        );
        decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"message":{"role":"assistant","content":"Hi"}}],"error":{}}"#,
            ),
            &chat,
        )
        .expect("a message leaf is not a vendor error");
        decode_stream_events(
            Wire::ChatCompletions,
            &frame(None, r#"{"type":"error"}"#),
            &chat,
        )
        .expect("a type name with no error object is not a Chat error");

        let unknown = decode_stream_events(
            Wire::ChatCompletions,
            &frame(Some("error"), r#"{"error":{}}"#),
            &chat,
        )
        .expect_err("unknown event name stays on stream policy");
        assert!(
            matches!(unknown, MapError::HardError { ref path, .. } if path == "error"),
            "{unknown}"
        );

        let chat_events = [
            None,
            Some("response.created"),
            Some("response.completed"),
            Some("response.failed"),
            Some("error"),
        ];
        for event in chat_events {
            for body in [r#"{"error":{}}"#, r#"{"error":{"type":"error"}}"#] {
                assert_both_display(Wire::Responses, event, body, &responses, "vendor error");
            }
        }
        let failed = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.failed"),
                r#"{"type":"response.failed","response":{"status":"failed","error":{}}}"#,
            ),
            &responses,
        )
        .expect("empty failed status stays a finish");
        assert!(
            failed.iter().any(
                |ev| matches!(ev, IrStreamEvent::FinishReason { reason, .. } if reason == "failed")
            ),
            "{failed:?}"
        );
        let failed_one = decode_stream_event(
            Wire::Responses,
            &frame(
                Some("response.failed"),
                r#"{"type":"response.failed","response":{"status":"failed","error":{}}}"#,
            ),
            &responses,
        )
        .expect("singular finish")
        .expect("finish event");
        assert!(
            matches!(failed_one, IrStreamEvent::FinishReason { ref reason, .. } if reason == "failed"),
            "{failed_one:?}"
        );

        let text_leaf =
            decode_response(Wire::Responses, br#"{"text":"Hi","error":{}}"#, &responses)
                .expect("text leaf stays");
        assert!(
            text_leaf.iter().any(|ev| matches!(ev, IrStreamEvent::Done)),
            "{text_leaf:?}"
        );
        let completed_all = decode_stream_events(
            Wire::Responses,
            &frame(Some("response.completed"), r#"{"text":"Hi","error":{}}"#),
            &responses,
        )
        .expect("completed text");
        assert!(
            completed_all
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::Done)),
            "{completed_all:?}"
        );
        let completed = decode_stream_event(
            Wire::Responses,
            &frame(Some("response.completed"), r#"{"text":"Hi","error":{}}"#),
            &responses,
        )
        .expect("singular completed");
        assert!(
            matches!(completed, Some(IrStreamEvent::Done)),
            "{completed:?}"
        );
        let frameless = decode_stream_events(
            Wire::Responses,
            &frame(None, r#"{"text":"Hi","error":{}}"#),
            &responses,
        )
        .expect_err("frameless text is an unknown chunk");
        assert!(
            matches!(frameless, MapError::HardError { .. }),
            "{frameless}"
        );

        let shell = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.completed"),
                r#"{"error":{},"response":{"output":[{"type":"message","content":[{"type":"output_text","text":"Hi"}]}]}}"#,
            ),
            &responses,
        )
        .expect("output shell");
        assert_eq!(shell.len(), 1, "{shell:?}");
        assert!(matches!(shell[0], IrStreamEvent::Done), "{shell:?}");
        let shell_one = decode_stream_event(
            Wire::Responses,
            &frame(
                Some("response.completed"),
                r#"{"error":{},"response":{"output":[{"type":"message","content":[{"type":"output_text","text":"Hi"}]}]}}"#,
            ),
            &responses,
        )
        .expect("singular output shell")
        .expect("done");
        assert!(matches!(shell_one, IrStreamEvent::Done), "{shell_one:?}");
        let shell_failed = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.failed"),
                r#"{"error":{},"response":{"output":[{"type":"message","content":[{"type":"output_text","text":"Hi"}]}]}}"#,
            ),
            &responses,
        )
        .expect("failed output shell");
        assert!(
            shell_failed.iter().any(
                |ev| matches!(ev, IrStreamEvent::FinishReason { reason, .. } if reason == "failed")
            ),
            "{shell_failed:?}"
        );
        let spliced = decode_response(
            Wire::Responses,
            br#"{"error":{},"response":{"output":[{"type":"message","content":[{"type":"output_text","text":"Hi"}]}]}}"#,
            &responses,
        )
        .expect("complete splices the text");
        let hi = spliced
            .iter()
            .position(|ev| matches!(ev, IrStreamEvent::TextDelta { text } if text == "Hi"));
        let done = spliced
            .iter()
            .position(|ev| matches!(ev, IrStreamEvent::Done));
        assert!(hi.is_some() && done.is_some() && hi < done, "{spliced:?}");

        let shadowed = decode_response(
            Wire::Responses,
            br#"{"status":"failed","error":{},"last_error":{"message":"please wait"},"output":[]}"#,
            &responses,
        )
        .expect_err("last_error still wins on decode");
        assert_eq!(shadowed.to_string(), "please wait");
        let last_only = decode_stream_events(
            Wire::Responses,
            &frame(
                None,
                r#"{"status":"failed","last_error":{"code":"rate_limit_exceeded","message":"please wait"}}"#,
            ),
            &responses,
        )
        .expect("last_error only is not a stream error");
        assert!(last_only.is_empty(), "{last_only:?}");
        let last_done = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.completed"),
                r#"{"status":"failed","last_error":{"code":"rate_limit_exceeded","message":"please wait"}}"#,
            ),
            &responses,
        )
        .expect("completed last_error");
        assert!(
            last_done.iter().any(|ev| matches!(ev, IrStreamEvent::Done)),
            "{last_done:?}"
        );
        let last_failed = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.failed"),
                r#"{"status":"failed","last_error":{"code":"rate_limit_exceeded","message":"please wait"}}"#,
            ),
            &responses,
        )
        .expect("failed last_error");
        assert!(
            last_failed.iter().any(
                |ev| matches!(ev, IrStreamEvent::FinishReason { reason, .. } if reason == "failed")
            ),
            "{last_failed:?}"
        );
        let last_created = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.created"),
                r#"{"status":"failed","last_error":{"code":"rate_limit_exceeded","message":"please wait"}}"#,
            ),
            &responses,
        )
        .expect("created last_error");
        assert!(
            last_created.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Protocol { item_type, .. } if item_type == "response.created"
            )),
            "{last_created:?}"
        );
        let last_complete = decode_response(
            Wire::Responses,
            br#"{"status":"failed","last_error":{"code":"rate_limit_exceeded","message":"please wait"}}"#,
            &responses,
        )
        .expect_err("complete reads last_error");
        assert_eq!(
            last_complete.to_string(),
            "rate_limit_exceeded: please wait"
        );

        let nested_status = decode_stream_events(
            Wire::Responses,
            &frame(None, r#"{"status":"completed","response":{"error":{}}}"#),
            &responses,
        )
        .expect("frameless status stays empty");
        assert!(nested_status.is_empty(), "{nested_status:?}");
        for event in ["response.created", "response.completed", "response.failed"] {
            assert_both_display(
                Wire::Responses,
                Some(event),
                r#"{"status":"completed","response":{"error":{}}}"#,
                &responses,
                "vendor error",
            );
        }
        let nested_done = decode_response(
            Wire::Responses,
            br#"{"status":"completed","response":{"error":{}}}"#,
            &responses,
        )
        .expect("wrapped status stays done");
        assert!(
            nested_done
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::Done)),
            "{nested_done:?}"
        );

        let nested_message = r#"{"id":"resp_1","object":"response","error":{},"response":{"error":{"message":"overloaded"}}}"#;
        assert_both_display(
            Wire::Responses,
            None,
            nested_message,
            &responses,
            "overloaded",
        );
        for event in ["response.created", "response.completed", "response.failed"] {
            assert_both_display(
                Wire::Responses,
                Some(event),
                nested_message,
                &responses,
                "overloaded",
            );
        }
        assert_both_display(
            Wire::Responses,
            Some("error"),
            nested_message,
            &responses,
            "vendor error",
        );
        let nested_id = decode_response(Wire::Responses, nested_message.as_bytes(), &responses)
            .expect("id replaces done");
        assert!(
            nested_id.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Protocol { item_type, payload }
                    if item_type == "responses_id" && payload.as_str() == Some("resp_1")
            )),
            "{nested_id:?}"
        );

        for body in [r#"{"error":{}}"#, r#"{"responseId":"r1","error":{}}"#] {
            let raw = frame(None, body);
            for err in [
                decode_stream_events(Wire::Gemini, &raw, &gemini).expect_err(body),
                decode_stream_event(Wire::Gemini, &raw, &gemini).expect_err(body),
                decode_response(Wire::Gemini, body.as_bytes(), &gemini).expect_err(body),
            ] {
                assert_eq!(
                    err.to_string(),
                    "hard-error at error: vendor error",
                    "{body}"
                );
                assert!(
                    matches!(err, MapError::HardError { ref path, .. } if path == "error"),
                    "{err}"
                );
            }
        }
        let gemini_text = decode_stream_events(
            Wire::Gemini,
            &frame(
                None,
                r#"{"candidates":[{"content":{"parts":[{"text":"Hi"}]}}],"error":{}}"#,
            ),
            &gemini,
        )
        .expect("gemini text stays");
        assert!(
            gemini_text
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::TextDelta { text } if text == "Hi")),
            "{gemini_text:?}"
        );

        assert_both_display(
            Wire::Converse,
            None,
            r#"{"error":{}}"#,
            &converse,
            "vendor error",
        );
        let stopped = decode_response(
            Wire::Converse,
            br#"{"stopReason":"end_turn","error":{}}"#,
            &converse,
        )
        .expect("stopReason stays");
        assert!(
            stopped.iter().any(
                |ev| matches!(ev, IrStreamEvent::FinishReason { reason, .. } if reason == "stop")
            ),
            "{stopped:?}"
        );
        decode_stream_events(
            Wire::Converse,
            &frame(None, r#"{"stopReason":"end_turn","error":{}}"#),
            &converse,
        )
        .expect("converse stream frame stays");

        #[cfg(any(feature = "client", feature = "proxy"))]
        {
            assert_eq!(
                sse_wrapped_error_message(r#"{"error":{}}"#).as_deref(),
                Some("vendor error")
            );
            assert_eq!(
                sse_wrapped_error_message(r#"{"error":{"type":"error"}}"#).as_deref(),
                Some("vendor error")
            );
            assert_eq!(
                sse_wrapped_error_message(r#"{"type":"error"}"#).as_deref(),
                Some("vendor error")
            );
            let numeric = r#"{"error":{"code":503}}"#;
            assert_eq!(sse_wrapped_error_message(numeric).as_deref(), Some(numeric));
            let typed = r#"{"error":{"type":"server_error"}}"#;
            assert_eq!(sse_wrapped_error_message(typed).as_deref(), Some(typed));
            let coded = r#"{"error":{"code":"server_error"}}"#;
            assert_eq!(sse_wrapped_error_message(coded).as_deref(), Some(coded));
            assert!(
                sse_wrapped_error_message(r#"{"choices":[{"delta":{"content":"Hi"}}],"error":{}}"#)
                    .is_none()
            );
        }
    }

    #[test]
    fn chat_empty_media_or_tool_shell_does_not_hide_the_error() {
        let profile = profile();
        let shells = [
            r#"{"choices":[{"message":{"role":"assistant","content":[{"type":"image_url"}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"choices":[{"message":{"role":"assistant","content":[{"type":"input_audio"}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{}]}}],"error":{"message":"backend failed"}}"#,
        ];
        for body in shells {
            let err = decode_stream_events(Wire::ChatCompletions, &frame(None, body), &profile)
                .expect_err(body);
            assert!(err.to_string().contains("backend failed"), "{body}: {err}");
        }

        let image = decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"delta":{"content":[{"type":"image_url","image_url":{"url":"https://example.com/a.png"}}]}}],"error":{"message":"backend failed"}}"#,
            ),
            &profile,
        )
        .expect("image url stays a completion");
        assert!(
            image.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Protocol { item_type, .. } if item_type == "image_url"
            )),
            "{image:?}"
        );

        decode_stream_events(
            Wire::ChatCompletions,
            &frame(
                None,
                r#"{"choices":[{"delta":{"content":[{"type":"input_audio","input_audio":{"data":"AAA","format":"wav"}}]}}],"error":{"message":"backend failed"}}"#,
            ),
            &profile,
        )
        .expect("audio data stays a completion");
    }

    #[test]
    fn gemini_empty_part_shell_does_not_hide_the_error() {
        let profile = wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "g"
wire = "gemini"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("gemini profile");
        let shells = [
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{}}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"candidates":[{"content":{"parts":[{"inlineData":{}}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png"}}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"candidates":[{"content":{"parts":[{"fileData":{}}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"candidates":[{"content":{"parts":[{"fileData":{"mimeType":"text/plain"}}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"candidates":[{"content":{"parts":[{"executableCode":{}}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"candidates":[{"content":{"parts":[{"codeExecutionResult":{}}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"candidates":[{"content":{"parts":[{"functionResponse":{}}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"candidates":[{"content":{"parts":[{"toolCall":{}}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"candidates":[{"content":{"parts":[{"toolResponse":{}}]}}],"error":{"message":"backend failed"}}"#,
        ];
        for body in shells {
            let err =
                decode_stream_events(Wire::Gemini, &frame(None, body), &profile).expect_err(body);
            assert!(err.to_string().contains("backend failed"), "{body}: {err}");
            let err = decode_response(Wire::Gemini, body.as_bytes(), &profile).expect_err(body);
            assert!(err.to_string().contains("backend failed"), "{body}: {err}");
            #[cfg(any(feature = "client", feature = "proxy"))]
            assert_eq!(
                sse_wrapped_error_message(body).as_deref(),
                Some("backend failed"),
                "{body}"
            );
        }

        let quiet = decode_stream_events(
            Wire::Gemini,
            &frame(
                None,
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{}}]}}]}"#,
            ),
            &profile,
        )
        .expect("empty functionCall is a no-op");
        assert!(
            quiet
                .iter()
                .all(|ev| !matches!(ev, IrStreamEvent::ToolCallStart { .. })),
            "{quiet:?}"
        );

        let kept = decode_stream_events(
            Wire::Gemini,
            &frame(
                None,
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"ping","args":{}}}]}}],"error":{"message":"backend failed"}}"#,
            ),
            &profile,
        )
        .expect("named function call stays");
        assert!(
            kept.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { name, .. } if name == "ping"
            )),
            "{kept:?}"
        );
    }

    #[test]
    fn gemini_arg_chunk_without_a_name_stays_on_the_open_call() {
        let profile = wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "g"
wire = "gemini"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("gemini profile");
        let start = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"ping","args":{}}}]}}]}"#,
        );
        let args = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"","args":{"q":"x"}}}]}}]}"#,
        );
        let mut decoder = StreamDecoder::new();
        let mut assembler = ToolCallAssembler::new();
        let mut out = Vec::new();
        for raw in [&start, &args] {
            let events = decoder.decode(Wire::Gemini, raw, &profile).expect("frame");
            for ev in events {
                out.extend(assembler.push(ev));
            }
        }
        out.extend(assembler.flush());
        let starts: Vec<_> = out
            .iter()
            .filter(|ev| matches!(ev, IrStreamEvent::ToolCallStart { .. }))
            .collect();
        assert_eq!(starts.len(), 1, "{out:?}");
        assert!(
            matches!(
                starts[0],
                IrStreamEvent::ToolCallStart { name, index: 0, .. } if name == "ping"
            ),
            "{out:?}"
        );
        assert!(
            out.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallArgDelta { delta, index: 0 } if delta.contains("\"q\"")
            )),
            "{out:?}"
        );
    }

    fn gemini_profile() -> ResolvedProfile {
        wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "g"
wire = "gemini"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("gemini profile")
    }

    fn signature_on(ev: &IrStreamEvent, index: u32) -> Option<&str> {
        match ev {
            IrStreamEvent::ToolCallSignature {
                signature,
                index: slot,
            } if *slot == index => Some(signature.as_str()),
            IrStreamEvent::ToolCallStart {
                thought_signature,
                index: slot,
                ..
            } if *slot == index => thought_signature.as_deref(),
            _ => None,
        }
    }

    #[test]
    fn decode_stream_events_nameless_args_match_the_open_call() {
        let profile = gemini_profile();
        let opened = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"ping","args":{}}},{"functionCall":{"name":"pong","args":{}}}]}}]}"#,
        );
        let args = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"","args":{"q":"x"}}}]}}]}"#,
        );
        let mut decoder = StreamDecoder::new();
        let first = decoder
            .decode(Wire::Gemini, &opened, &profile)
            .expect("two starts");
        assert_eq!(
            first
                .iter()
                .filter(|ev| matches!(ev, IrStreamEvent::ToolCallStart { .. }))
                .count(),
            2,
            "{first:?}"
        );
        let mut seq = 2usize;
        let events =
            decode_stream_events_seq(Wire::Gemini, &args, &profile, &mut seq).expect("args");
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallArgDelta { delta, index: 1 } if delta.contains("\"q\"")
            )),
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::ToolCallStart { .. })),
            "{events:?}"
        );
        assert_eq!(seq, 2, "an argument chunk must not open another call");
        let alone = decode_stream_events(Wire::Gemini, &args, &profile).expect("stateless");
        assert!(
            alone.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallArgDelta { delta, index: 0 } if delta.contains("\"q\"")
            )),
            "a one-call frame decoded alone stays at index 0, got {alone:?}"
        );
    }

    #[test]
    fn gemini_arg_chunk_keeps_the_thought_signature() {
        let profile = gemini_profile();
        let start = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"ping","args":{}}}]}}]}"#,
        );
        let args = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"","args":{"q":"x"}},"thoughtSignature":"sig-args"}]}}]}"#,
        );
        let mut decoder = StreamDecoder::new();
        decoder
            .decode(Wire::Gemini, &start, &profile)
            .expect("start");
        let second = decoder.decode(Wire::Gemini, &args, &profile).expect("args");
        assert!(
            second.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallArgDelta { delta, index: 0 } if delta.contains("\"q\"")
            )),
            "{second:?}"
        );
        assert!(
            !second
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::ToolCallStart { .. })),
            "argument chunk must not start a second call, got {second:?}"
        );
        assert!(
            second
                .iter()
                .any(|ev| signature_on(ev, 0) == Some("sig-args")),
            "signature must stay on the open call, got {second:?}"
        );

        let only = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":""},"thoughtSignature":"sig-only"}]}}]}"#,
        );
        let mut decoder = StreamDecoder::new();
        decoder
            .decode(Wire::Gemini, &start, &profile)
            .expect("start");
        let signed = decoder
            .decode(Wire::Gemini, &only, &profile)
            .expect("signature only");
        assert!(
            signed
                .iter()
                .any(|ev| signature_on(ev, 0) == Some("sig-only")),
            "signature-only chunk must surface sig-only, got {signed:?}"
        );
        assert!(
            !signed
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::ToolCallStart { .. })),
            "{signed:?}"
        );

        let named = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"ping","args":{"q":"x"}},"thoughtSignature":"sig-same"}]}}]}"#,
        );
        let events = decode_stream_events(Wire::Gemini, &named, &profile).expect("named");
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { name, thought_signature, .. }
                    if name == "ping" && thought_signature.as_deref() == Some("sig-same")
            )),
            "a named call keeps its signature on the start, got {events:?}"
        );
    }

    #[test]
    fn gemini_arg_chunk_with_the_same_id_stays_on_the_open_call() {
        let profile = gemini_profile();
        let start = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"ping","args":{}}}]}}]}"#,
        );
        let args = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"","args":{"q":"x"}},"thoughtSignature":"sig-same-id"}]}}]}"#,
        );
        let mut decoder = StreamDecoder::new();
        let mut events = decoder
            .decode(Wire::Gemini, &start, &profile)
            .expect("start");
        events.extend(decoder.decode(Wire::Gemini, &args, &profile).expect("args"));
        let starts: Vec<_> = events
            .iter()
            .filter(|ev| matches!(ev, IrStreamEvent::ToolCallStart { .. }))
            .collect();
        assert_eq!(starts.len(), 1, "{events:?}");
        assert!(
            matches!(
                starts[0],
                IrStreamEvent::ToolCallStart { id, name, index: 0, .. }
                    if id == "call-9" && name == "ping"
            ),
            "{events:?}"
        );
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallArgDelta { delta, index: 0 } if delta.contains("\"q\"")
            )),
            "{events:?}"
        );
        assert!(
            events
                .iter()
                .any(|ev| signature_on(ev, 0) == Some("sig-same-id")),
            "signature must stay on call-9, got {events:?}"
        );

        let other = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-8","name":"pong","args":{}}}]}}]}"#,
        );
        let third = decoder
            .decode(Wire::Gemini, &other, &profile)
            .expect("different id");
        assert!(
            third.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, name, index: 1, .. }
                    if id == "call-8" && name == "pong"
            )),
            "a different id with a real name starts its own call, got {third:?}"
        );
    }

    #[test]
    fn gemini_repeated_id_on_the_count_api_does_not_open_a_blank_call() {
        let profile = gemini_profile();
        let start = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"ping","args":{}}}]}}]}"#,
        );
        let args = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"","args":{"q":"x"}},"thoughtSignature":"sig-same-id"}]}}]}"#,
        );
        let mut call_seq = 0usize;
        decode_stream_events_seq(Wire::Gemini, &start, &profile, &mut call_seq).expect("start");
        assert_eq!(call_seq, 1);
        let err = decode_stream_events_seq(Wire::Gemini, &args, &profile, &mut call_seq)
            .expect_err("repeated id");
        let text = err.to_string();
        assert!(
            text.contains("StreamDecoder"),
            "the error must name StreamDecoder, got {text}"
        );
        assert_eq!(call_seq, 1, "the count must stay 1, got {text}");

        let whitespace = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":" ","args":{"q":"x"}}}]}}]}"#,
        );
        let err = decode_stream_events_seq(Wire::Gemini, &whitespace, &profile, &mut call_seq)
            .expect_err("whitespace name");
        assert!(err.to_string().contains("StreamDecoder"), "{err}");
        assert_eq!(call_seq, 1);

        let named = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"ping","args":{}}}]}}]}"#,
        );
        let again =
            decode_stream_events_seq(Wire::Gemini, &named, &profile, &mut call_seq).expect("named");
        assert!(
            again.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { name, .. } if name == "ping"
            )),
            "a chunk that still names the function starts a call, got {again:?}"
        );
        assert_eq!(call_seq, 2);
    }

    #[test]
    fn gemini_signature_event_names_the_open_call() {
        let profile = gemini_profile();
        let start = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"ping","args":{}}}]}}]}"#,
        );
        let args = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"","args":{"q":"x"}},"thoughtSignature":"sig-same-id"}]}}]}"#,
        );
        let mut decoder = StreamDecoder::new();
        let mut events = decoder
            .decode(Wire::Gemini, &start, &profile)
            .expect("start");
        events.extend(decoder.decode(Wire::Gemini, &args, &profile).expect("args"));
        assert!(
            events
                .iter()
                .any(|ev| signature_on(ev, 0) == Some("sig-same-id")),
            "ToolCallSignature stays the signature and the index, got {events:?}"
        );
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::OpenToolCall { name, id, index: 0 }
                    if name == "ping" && id == "call-9"
            )),
            "the continuation must name the open call, got {events:?}"
        );
        let open = events
            .iter()
            .find(|ev| matches!(ev, IrStreamEvent::OpenToolCall { .. }))
            .expect("open call");
        let raw = encode_stream_event(Wire::Gemini, open).expect("encode open call");
        let body: Value = serde_json::from_str(&raw.data).expect("json");
        assert!(
            body.pointer("/candidates/0/content/parts/0/functionCall/name")
                .is_none(),
            "{body}"
        );
        assert_eq!(
            body.pointer("/candidates/0/content/parts/0/functionCall/id")
                .and_then(Value::as_str),
            Some("call-9"),
            "{body}"
        );

        let args_only = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"","args":{"n":1}}}]}}]}"#,
        );
        let mut decoder = StreamDecoder::new();
        decoder
            .decode(Wire::Gemini, &start, &profile)
            .expect("start");
        let second = decoder
            .decode(Wire::Gemini, &args_only, &profile)
            .expect("args without signature");
        assert!(
            second.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::OpenToolCall { name, id, index: 0 }
                    if name == "ping" && id == "call-9"
            )),
            "arguments without a signature still name the open call, got {second:?}"
        );
        assert!(
            !second
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::ToolCallSignature { .. })),
            "{second:?}"
        );
    }

    #[derive(Clone, Copy)]
    enum WireKind {
        Chat,
        Messages,
        Responses,
        Gemini,
        Converse,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum EventContract {
        Invalid,
        RoundTrip,
        Keep,
        Continuation,
    }

    fn catalog_wire(name: &str) -> Option<Wire> {
        match name {
            "chat-completions" => Some(Wire::ChatCompletions),
            "messages" => Some(Wire::Messages),
            "responses" => Some(Wire::Responses),
            "gemini" => Some(Wire::Gemini),
            "converse" => Some(Wire::Converse),
            _ => None,
        }
    }

    fn contract_kind(wire: Wire) -> Option<WireKind> {
        match wire {
            Wire::ChatCompletions => Some(WireKind::Chat),
            Wire::Messages => Some(WireKind::Messages),
            Wire::Responses => Some(WireKind::Responses),
            Wire::Gemini => Some(WireKind::Gemini),
            Wire::Converse => Some(WireKind::Converse),
            _ => None,
        }
    }

    fn contract_profile(wire: &str) -> ResolvedProfile {
        wiremux_auth::parse_profile_str(&format!(
            "schema_version = 1\nid = \"t\"\nwire = \"{wire}\"\nbase_url = \"http://127.0.0.1\"\n"
        ))
        .unwrap_or_else(|_| panic!("profile {wire}"))
    }

    fn contract_samples() -> Vec<IrStreamEvent> {
        vec![
            IrStreamEvent::TextDelta { text: "hi".into() },
            IrStreamEvent::RefusalDelta { text: "no".into() },
            IrStreamEvent::ReasoningDelta {
                text: "because".into(),
            },
            IrStreamEvent::ReasoningSignature {
                signature: "rsig".into(),
            },
            IrStreamEvent::ToolCallStart {
                id: "call-1".into(),
                name: "ping".into(),
                thought_signature: None,
                index: 0,
            },
            IrStreamEvent::ToolCallArgDelta {
                delta: r#"{"q":"x"}"#.into(),
                index: 0,
            },
            IrStreamEvent::ToolCallEnd,
            IrStreamEvent::AnnotationAdded {
                annotation: serde_json::json!({
                    "type": "url_citation",
                    "url": "https://example.com"
                }),
            },
            IrStreamEvent::SearchEntryPoint {
                rendered_content: "<div>search-html</div>".into(),
            },
            IrStreamEvent::AudioDelta {
                data: "audiobytes".into(),
                format: None,
            },
            IrStreamEvent::ImageDelta {
                media_type: "image/png".into(),
                data: "aGVsbG8=".into(),
            },
            IrStreamEvent::AudioTranscriptDelta {
                text: "heard".into(),
            },
            IrStreamEvent::CustomToolCallStart {
                id: "call-2".into(),
                name: "custom".into(),
                index: 0,
            },
            IrStreamEvent::CustomToolCallInputDelta {
                delta: r#"{"n":1}"#.into(),
                index: 0,
            },
            IrStreamEvent::Logprobs {
                content: serde_json::json!([{"token": "hi", "logprob": -0.1}]),
                refusal: None,
            },
            IrStreamEvent::Created { unix: 10 },
            IrStreamEvent::ServiceTier {
                tier: "priority".into(),
            },
            IrStreamEvent::Metadata {
                metadata: std::collections::BTreeMap::from([("user".into(), "ada".into())]),
            },
            IrStreamEvent::Moderation {
                input: Some(serde_json::json!({"flagged": false})),
                output: None,
            },
            IrStreamEvent::Diagnostics {
                cache_miss_reason: serde_json::json!("cold"),
            },
            IrStreamEvent::Container {
                value: serde_json::json!({"id": "box"}),
            },
            IrStreamEvent::ContextManagement {
                value: serde_json::json!({"edits": []}),
            },
            IrStreamEvent::StopSequence { text: "END".into() },
            IrStreamEvent::Usage {
                prompt_tokens: 3,
                completion_tokens: 4,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                audio_tokens: 0,
                completion_audio_tokens: 0,
                inference_geo: None,
            },
            IrStreamEvent::FinishReason {
                reason: "stop".into(),
                vendor: None,
            },
            IrStreamEvent::Protocol {
                item_type: "system_fingerprint".into(),
                payload: serde_json::json!("fp_test"),
            },
            IrStreamEvent::Unknown {
                event: "ping".into(),
                raw: serde_json::json!({"type": "ping"}),
            },
            IrStreamEvent::Done,
            IrStreamEvent::ToolCallSignature {
                signature: "sig".into(),
                index: 1,
            },
            IrStreamEvent::OpenToolCall {
                name: "ping".into(),
                id: "call-9".into(),
                index: 0,
            },
            IrStreamEvent::WebSearchQueries {
                queries: vec!["query-one".into()],
            },
        ]
    }

    /// No wildcard on [`IrStreamEvent`]. A new variant does not compile here.
    fn stream_event_contract(kind: WireKind, ev: &IrStreamEvent) -> EventContract {
        use EventContract::{Continuation, Invalid, Keep, RoundTrip};
        use WireKind::{Chat, Converse, Gemini, Messages, Responses};
        match (kind, ev) {
            (
                Chat | Messages | Responses | Gemini | Converse,
                IrStreamEvent::TextDelta { .. }
                | IrStreamEvent::ReasoningDelta { .. }
                | IrStreamEvent::ReasoningSignature { .. }
                | IrStreamEvent::ToolCallStart { .. }
                | IrStreamEvent::ToolCallArgDelta { .. }
                | IrStreamEvent::AnnotationAdded { .. }
                | IrStreamEvent::ImageDelta { .. }
                | IrStreamEvent::Usage { .. }
                | IrStreamEvent::ServiceTier { .. },
            ) => RoundTrip,
            (Converse, IrStreamEvent::RefusalDelta { .. }) => Keep,
            (Chat | Messages | Responses | Gemini, IrStreamEvent::RefusalDelta { .. }) => RoundTrip,
            (Responses, IrStreamEvent::ToolCallEnd) => RoundTrip,
            (Chat | Messages | Gemini | Converse, IrStreamEvent::ToolCallEnd) => Keep,
            (Gemini, IrStreamEvent::SearchEntryPoint { .. }) => RoundTrip,
            (Chat | Messages | Responses | Converse, IrStreamEvent::SearchEntryPoint { .. }) => {
                Invalid
            }
            (Messages, IrStreamEvent::AudioDelta { .. }) => Invalid,
            (Chat | Responses | Gemini | Converse, IrStreamEvent::AudioDelta { .. }) => RoundTrip,
            (
                Chat | Responses,
                IrStreamEvent::AudioTranscriptDelta { .. }
                | IrStreamEvent::CustomToolCallStart { .. }
                | IrStreamEvent::CustomToolCallInputDelta { .. },
            ) => RoundTrip,
            (
                Messages | Gemini | Converse,
                IrStreamEvent::AudioTranscriptDelta { .. }
                | IrStreamEvent::CustomToolCallStart { .. }
                | IrStreamEvent::CustomToolCallInputDelta { .. },
            ) => Keep,
            (Messages | Converse, IrStreamEvent::Logprobs { .. }) => Invalid,
            (Chat | Responses | Gemini, IrStreamEvent::Logprobs { .. }) => RoundTrip,
            (Chat | Responses, IrStreamEvent::Created { .. }) => RoundTrip,
            (Messages | Gemini | Converse, IrStreamEvent::Created { .. }) => Invalid,
            (
                Chat | Responses,
                IrStreamEvent::Metadata { .. } | IrStreamEvent::Moderation { .. },
            ) => RoundTrip,
            (
                Messages | Gemini | Converse,
                IrStreamEvent::Metadata { .. } | IrStreamEvent::Moderation { .. },
            ) => Invalid,
            (Messages, IrStreamEvent::Diagnostics { .. }) => RoundTrip,
            (Chat | Responses | Gemini | Converse, IrStreamEvent::Diagnostics { .. }) => Invalid,
            (Messages, IrStreamEvent::Container { .. }) => RoundTrip,
            (Chat | Responses | Gemini | Converse, IrStreamEvent::Container { .. }) => Invalid,
            (Messages, IrStreamEvent::ContextManagement { .. }) => RoundTrip,
            (Chat | Responses | Gemini | Converse, IrStreamEvent::ContextManagement { .. }) => {
                Invalid
            }
            (Messages, IrStreamEvent::StopSequence { .. }) => RoundTrip,
            (Chat | Responses | Gemini | Converse, IrStreamEvent::StopSequence { .. }) => Invalid,
            (Responses, IrStreamEvent::FinishReason { .. }) => Keep,
            (Chat | Messages | Gemini | Converse, IrStreamEvent::FinishReason { .. }) => RoundTrip,
            (Chat, IrStreamEvent::Protocol { .. }) => RoundTrip,
            (Messages | Responses | Gemini | Converse, IrStreamEvent::Protocol { .. }) => Keep,
            (Chat | Messages | Responses | Gemini | Converse, IrStreamEvent::Unknown { .. }) => {
                Keep
            }
            (Chat | Messages | Responses, IrStreamEvent::Done) => RoundTrip,
            (Gemini | Converse, IrStreamEvent::Done) => Keep,
            (Gemini, IrStreamEvent::ToolCallSignature { .. }) => RoundTrip,
            (Chat | Messages | Responses | Converse, IrStreamEvent::ToolCallSignature { .. }) => {
                Invalid
            }
            (Gemini, IrStreamEvent::OpenToolCall { .. }) => Continuation,
            (Chat | Messages | Responses | Converse, IrStreamEvent::OpenToolCall { .. }) => Invalid,
            (Gemini, IrStreamEvent::WebSearchQueries { .. }) => RoundTrip,
            (Chat | Messages | Responses | Converse, IrStreamEvent::WebSearchQueries { .. }) => {
                Invalid
            }
        }
    }

    fn empty_shell(wire: Wire, data: &str) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            return false;
        };
        if !value.is_object() {
            return false;
        }
        match wire {
            Wire::ChatCompletions => {
                value
                    .get("choices")
                    .and_then(Value::as_array)
                    .is_some_and(|choices| choices.is_empty())
                    && ![
                        "created",
                        "service_tier",
                        "metadata",
                        "moderation",
                        "usage",
                        "system_fingerprint",
                    ]
                    .iter()
                    .any(|key| value.get(*key).is_some())
            }
            Wire::Messages => messages_empty_shell(&value),
            Wire::Converse => {
                value == serde_json::json!({}) || value == serde_json::json!({"metadata": {}})
            }
            Wire::Gemini => value == serde_json::json!({"candidates": []}),
            Wire::Responses => value == serde_json::json!({}),
            _ => false,
        }
    }

    fn messages_empty_shell(value: &Value) -> bool {
        if value.get("type").and_then(Value::as_str) == Some("content_block_delta") {
            return value.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
                && value.pointer("/delta/text").and_then(Value::as_str) == Some("");
        }
        if value.get("type").and_then(Value::as_str) != Some("message_delta") {
            return false;
        }
        let delta_empty = value.get("delta") == Some(&serde_json::json!({}));
        let stop_sequence = value
            .pointer("/delta/stop_sequence")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty());
        let stop_reason = value
            .pointer("/delta/stop_reason")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty());
        delta_empty
            && value.get("usage").is_none()
            && value.get("diagnostics").is_none()
            && value.get("container").is_none()
            && value.get("context_management").is_none()
            && !stop_sequence
            && !stop_reason
    }

    fn same_variant(left: &IrStreamEvent, right: &IrStreamEvent) -> bool {
        std::mem::discriminant(left) == std::mem::discriminant(right)
    }

    #[test]
    fn unsupported_stream_event_is_an_error() {
        let stop = IrStreamEvent::StopSequence { text: "END".into() };
        let search = IrStreamEvent::SearchEntryPoint {
            rendered_content: "<div>search-html</div>".into(),
        };
        let created = IrStreamEvent::Created { unix: 10 };
        assert_unsupported(
            Wire::ChatCompletions,
            &stop,
            "chat-completions",
            "StopSequence",
        );
        assert_unsupported(Wire::Messages, &search, "messages", "SearchEntryPoint");
        assert_unsupported(Wire::Converse, &search, "converse", "SearchEntryPoint");
        assert_unsupported(Wire::Gemini, &created, "gemini", "Created");
        let err = StreamEncoder::new(Wire::Gemini)
            .push(created)
            .expect_err("gemini encoder");
        assert!(err.to_string().contains("gemini"), "{err}");
    }

    #[test]
    fn stream_event_contract_matches_encode() {
        let samples = contract_samples();
        for name in Wire::NAMES {
            let wire = catalog_wire(name).unwrap_or_else(|| panic!("{name} has no contract kind"));
            let kind = contract_kind(wire).unwrap_or_else(|| panic!("{name} is unset"));
            let profile = contract_profile(name);
            for sample in &samples {
                let contract = stream_event_contract(kind, sample);
                let encoded = encode_stream_event(wire, sample);
                match contract {
                    EventContract::Invalid => {
                        let err = match encoded {
                            Err(err) => err,
                            Ok(raw) => panic!("{name} {sample:?} encoded {raw:?}"),
                        };
                        let text = err.to_string();
                        assert!(
                            matches!(err, MapError::Invalid(_)) && text.contains(wire.as_str()),
                            "{name} {sample:?} => {text}"
                        );
                    }
                    EventContract::RoundTrip => {
                        let raw = encoded.unwrap_or_else(|_| panic!("{name} {sample:?}"));
                        assert!(!empty_shell(wire, &raw.data), "{name} {sample:?} {raw:?}");
                        let events = if matches!(
                            (wire, sample),
                            (Wire::Gemini, IrStreamEvent::ToolCallSignature { .. })
                        ) {
                            let mut call_seq = 1usize;
                            let events =
                                decode_stream_events_seq(wire, &raw, &profile, &mut call_seq)
                                    .unwrap_or_else(|err| panic!("{name} {sample:?}: {err}"));
                            assert!(
                                events.iter().any(|event| matches!(
                                    event,
                                    IrStreamEvent::ToolCallSignature {
                                        signature,
                                        index: 1
                                    } if signature == "sig"
                                )),
                                "{name} {events:?}"
                            );
                            assert_eq!(call_seq, 1);
                            events
                        } else {
                            decode_stream_events(wire, &raw, &profile)
                                .unwrap_or_else(|err| panic!("{name} {sample:?}: {err}"))
                        };
                        assert!(
                            events.iter().any(|event| same_variant(event, sample)),
                            "{name} {sample:?} decoded {events:?}"
                        );
                    }
                    EventContract::Keep => {
                        let raw = encoded.unwrap_or_else(|_| panic!("{name} {sample:?}"));
                        assert!(!empty_shell(wire, &raw.data), "{name} {sample:?} {raw:?}");
                    }
                    EventContract::Continuation => {
                        let raw = encoded.unwrap_or_else(|_| panic!("{name} {sample:?}"));
                        assert!(!empty_shell(wire, &raw.data), "{name} {sample:?} {raw:?}");
                        let body: Value = serde_json::from_str(&raw.data).expect("json");
                        assert!(
                            body.pointer("/candidates/0/content/parts/0/functionCall/name")
                                .is_none(),
                            "{body}"
                        );
                        assert_eq!(
                            body.pointer("/candidates/0/content/parts/0/functionCall/id")
                                .and_then(Value::as_str),
                            Some("call-9"),
                            "{body}"
                        );
                    }
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum TierPolicy {
        Passthrough,
        Closed,
        Unset,
    }

    fn service_tier_policy(wire: Wire) -> TierPolicy {
        match wire {
            Wire::ChatCompletions | Wire::Responses => TierPolicy::Passthrough,
            Wire::Messages | Wire::Gemini | Wire::Converse => TierPolicy::Closed,
            _ => TierPolicy::Unset,
        }
    }

    fn assert_tier_error(wire: Wire, tier: &str) {
        let event = IrStreamEvent::ServiceTier { tier: tier.into() };
        let err = encode_stream_event(wire, &event).expect_err(tier);
        assert!(
            matches!(err, MapError::Invalid(_)) && err.to_string().contains(wire.as_str()),
            "{wire:?} {tier} {err}"
        );
        let err = StreamEncoder::new(wire).push(event).expect_err("encoder");
        assert!(
            err.to_string().contains(wire.as_str()),
            "{wire:?} {tier} {err}"
        );
    }

    #[test]
    fn unrecognized_service_tier_is_an_error() {
        for wire in [Wire::Messages, Wire::Gemini, Wire::Converse] {
            assert_tier_error(wire, "scale");
        }
        let raw = encode_stream_event(
            Wire::Messages,
            &IrStreamEvent::ServiceTier {
                tier: "default".into(),
            },
        )
        .expect("messages default");
        assert!(
            raw.data.contains("\"service_tier\":\"standard\""),
            "{raw:?}"
        );
    }

    #[test]
    fn service_tier_policy_covers_every_wire() {
        for name in Wire::NAMES {
            let wire = catalog_wire(name).unwrap_or_else(|| panic!("{name}"));
            assert_ne!(service_tier_policy(wire), TierPolicy::Unset, "{name}");
            let profile = contract_profile(name);
            match service_tier_policy(wire) {
                TierPolicy::Closed => {
                    for tier in ["scale", "not-a-tier", ""] {
                        assert_tier_error(wire, tier);
                    }
                }
                TierPolicy::Passthrough => {
                    let event = IrStreamEvent::ServiceTier {
                        tier: "scale".into(),
                    };
                    let raw = encode_stream_event(wire, &event).expect(name);
                    assert!(raw.data.contains("scale"), "{name} {raw:?}");
                    assert!(!empty_shell(wire, &raw.data), "{name} {raw:?}");
                    let events = decode_stream_events(wire, &raw, &profile).expect(name);
                    assert!(
                        events.iter().any(|event| matches!(
                            event,
                            IrStreamEvent::ServiceTier { tier } if tier == "scale"
                        )),
                        "{name} {events:?}"
                    );
                }
                TierPolicy::Unset => panic!("{name}"),
            }
        }
        for (tier, needle) in [
            ("default", "standard"),
            ("standard", "standard"),
            ("priority", "priority"),
        ] {
            let raw = encode_stream_event(
                Wire::Messages,
                &IrStreamEvent::ServiceTier { tier: tier.into() },
            )
            .expect(tier);
            assert!(
                raw.data.contains(&format!("\"service_tier\":\"{needle}\"")),
                "{tier} {raw:?}"
            );
        }
        let raw = encode_stream_event(
            Wire::Gemini,
            &IrStreamEvent::ServiceTier {
                tier: "default".into(),
            },
        )
        .expect("gemini default");
        assert!(raw.data.contains("\"serviceTier\":\"standard\""), "{raw:?}");
        let raw = encode_stream_event(
            Wire::Converse,
            &IrStreamEvent::ServiceTier {
                tier: "auto".into(),
            },
        )
        .expect("converse auto");
        assert!(raw.data.contains("\"type\":\"default\""), "{raw:?}");
        assert_tier_error(Wire::Messages, "batch");
        assert_tier_error(Wire::Gemini, "batch");
        assert_tier_error(Wire::Converse, "standard");
    }

    #[test]
    fn encoded_tool_call_signature_keeps_its_index() {
        let profile = gemini_profile();
        let event = IrStreamEvent::ToolCallSignature {
            signature: "sig".into(),
            index: 1,
        };
        let raw = encode_stream_event(Wire::Gemini, &event).expect("encode");
        let mut call_seq = 1usize;
        let events =
            decode_stream_events_seq(Wire::Gemini, &raw, &profile, &mut call_seq).expect("decode");
        assert!(
            events.iter().any(|decoded| matches!(
                decoded,
                IrStreamEvent::ToolCallSignature { signature, index: 1 }
                    if signature == "sig"
            )),
            "{events:?}"
        );
        assert_eq!(call_seq, 1);

        let with_id = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":""},"thoughtSignature":"sig"}]}}]}"#,
        );
        let err = decode_stream_events_seq(Wire::Gemini, &with_id, &profile, &mut call_seq)
            .expect_err("empty name plus id");
        assert!(err.to_string().contains("StreamDecoder"), "{err}");
        assert_eq!(call_seq, 1);

        let bare = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":""},"thoughtSignature":"sig-bare"}]}}]}"#,
        );
        let events =
            decode_stream_events_seq(Wire::Gemini, &bare, &profile, &mut call_seq).expect("bare");
        assert!(
            events.iter().any(|decoded| matches!(
                decoded,
                IrStreamEvent::ToolCallSignature { signature, index: 0 }
                    if signature == "sig-bare"
            )),
            "{events:?}"
        );
    }

    #[test]
    fn encoded_open_tool_call_stays_on_the_open_call() {
        let profile = gemini_profile();
        let start = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"ping","args":{}}}]}}]}"#,
        );
        let args = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":""}}]}}]}"#,
        );
        let mut decoder = StreamDecoder::new();
        decoder
            .decode(Wire::Gemini, &start, &profile)
            .expect("start");
        let continued = decoder.decode(Wire::Gemini, &args, &profile).expect("args");
        let open = continued
            .iter()
            .find(|event| matches!(event, IrStreamEvent::OpenToolCall { .. }))
            .expect("open call");
        let raw = encode_stream_event(Wire::Gemini, open).expect("encode open call");
        let again = decoder
            .decode(Wire::Gemini, &raw, &profile)
            .expect("encoded continuation");
        assert!(
            !again
                .iter()
                .any(|event| matches!(event, IrStreamEvent::ToolCallStart { .. })),
            "{again:?}"
        );
        assert!(
            again.iter().any(|event| matches!(
                event,
                IrStreamEvent::OpenToolCall { name, id, index: 0 }
                    if name == "ping" && id == "call-9"
            )),
            "{again:?}"
        );

        let event = IrStreamEvent::OpenToolCall {
            name: "ping".into(),
            id: "call-9".into(),
            index: 0,
        };
        let encoded = encode_stream_event(Wire::Gemini, &event).expect("one-shot");
        let body: Value = serde_json::from_str(&encoded.data).expect("json");
        assert!(
            body.pointer("/candidates/0/content/parts/0/functionCall/name")
                .is_none(),
            "{body}"
        );
        assert_eq!(
            body.pointer("/candidates/0/content/parts/0/functionCall/id")
                .and_then(Value::as_str),
            Some("call-9"),
            "{body}"
        );
        let mut enc = StreamEncoder::new(Wire::Gemini);
        let frames = enc.push(event).expect("fresh encoder");
        assert!(
            frames.is_empty(),
            "OpenToolCall is recorded, not emitted as a nameless part, got {frames:?}"
        );
        let done = enc.finish().expect("finish");
        let call = done.iter().find_map(|frame| {
            let value: Value = serde_json::from_str(&frame.data).ok()?;
            value
                .pointer("/candidates/0/content/parts/0/functionCall")
                .cloned()
        });
        let call = call.expect("finish emits the open call");
        assert_eq!(
            call.get("name").and_then(Value::as_str),
            Some("ping"),
            "{call}"
        );
        assert_eq!(
            call.get("id").and_then(Value::as_str),
            Some("call-9"),
            "{call}"
        );
        assert_eq!(call.get("args"), Some(&serde_json::json!({})), "{call}");
    }

    #[test]
    fn singular_gemini_id_only_call_does_not_start_index_zero() {
        let profile = gemini_profile();
        let with_args = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","args":{"a":1}}}]}}]}"#,
        );
        let err = decode_stream_event(Wire::Gemini, &with_args, &profile).expect_err("args");
        assert!(err.to_string().contains("decode_stream_events"), "{err}");
        let plural = decode_stream_events(Wire::Gemini, &with_args, &profile).expect("plural");
        assert!(
            plural.iter().any(|event| matches!(
                event,
                IrStreamEvent::ToolCallArgDelta { delta, .. } if delta.contains("\"a\":1")
            )) || plural.iter().any(|event| matches!(
                event,
                IrStreamEvent::OpenToolCall { id, .. } if id == "call-9"
            )),
            "{plural:?}"
        );

        let bare = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9"}}]}}]}"#,
        );
        let one = decode_stream_event(Wire::Gemini, &bare, &profile).expect("bare");
        assert!(
            matches!(
                one,
                Some(IrStreamEvent::OpenToolCall {
                    ref name,
                    ref id,
                    index: 0
                }) if name.is_empty() && id == "call-9"
            ),
            "{one:?}"
        );
        assert!(
            !matches!(one, Some(IrStreamEvent::ToolCallStart { .. })),
            "{one:?}"
        );
        let plural_bare = decode_stream_events(Wire::Gemini, &bare, &profile).expect("plural bare");
        assert!(
            plural_bare.iter().any(|event| matches!(
                event,
                IrStreamEvent::ToolCallStart { id, name, .. }
                    if id == "call-9" && name.is_empty()
            )),
            "{plural_bare:?}"
        );

        let encoded = encode_stream_event(
            Wire::Gemini,
            &IrStreamEvent::OpenToolCall {
                name: "ping".into(),
                id: "call-9".into(),
                index: 1,
            },
        )
        .expect("encode");
        let decoded =
            decode_stream_event(Wire::Gemini, &encoded, &profile).expect("decode encoded");
        assert!(
            matches!(
                decoded,
                Some(IrStreamEvent::OpenToolCall {
                    ref name,
                    ref id,
                    index: 0
                }) if name.is_empty() && id == "call-9"
            ),
            "{decoded:?}"
        );

        let empty_args = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","args":{}}}]}}]}"#,
        );
        let empty = decode_stream_event(Wire::Gemini, &empty_args, &profile).expect("empty args");
        assert!(
            matches!(
                empty,
                Some(IrStreamEvent::OpenToolCall {
                    ref name,
                    ref id,
                    index: 0
                }) if name.is_empty() && id == "call-9"
            ),
            "{empty:?}"
        );
    }

    #[test]
    fn gemini_web_search_queries_stay_on_the_entry() {
        let profile = gemini_profile();
        let raw = frame(
            None,
            r#"{"candidates":[{"groundingMetadata":{"webSearchQueries":["query-one"],"searchEntryPoint":{"renderedContent":"<div>search-html</div>"}}}]}"#,
        );
        let events = decode_stream_events(Wire::Gemini, &raw, &profile).expect("decode");
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::SearchEntryPoint { rendered_content }
                    if rendered_content == "<div>search-html</div>"
            )),
            "SearchEntryPoint stays the HTML only, got {events:?}"
        );
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::WebSearchQueries { queries }
                    if queries == &["query-one".to_string()]
            )),
            "webSearchQueries must decode, got {events:?}"
        );
        let queries = events
            .iter()
            .find(|ev| matches!(ev, IrStreamEvent::WebSearchQueries { .. }))
            .expect("queries");
        let raw = encode_stream_event(Wire::Gemini, queries).expect("encode queries");
        let body: Value = serde_json::from_str(&raw.data).expect("json");
        assert_eq!(
            body.pointer("/candidates/0/groundingMetadata/webSearchQueries"),
            Some(&serde_json::json!(["query-one"])),
            "{body}"
        );

        let several = frame(
            None,
            r#"{"candidates":[{"groundingMetadata":{"webSearchQueries":["query-one","query-two"]}}]}"#,
        );
        let events = decode_stream_events(Wire::Gemini, &several, &profile).expect("two queries");
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::WebSearchQueries { queries }
                    if queries == &["query-one".to_string(), "query-two".to_string()]
            )),
            "query order must stay, got {events:?}"
        );
        let blank = frame(
            None,
            r#"{"candidates":[{"groundingMetadata":{"webSearchQueries":["", "  "]}}]}"#,
        );
        let events = decode_stream_events(Wire::Gemini, &blank, &profile).expect("blank queries");
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::WebSearchQueries { .. })),
            "blank queries must not become an event, got {events:?}"
        );

        let bytes = serde_json::to_vec(&serde_json::json!({
            "candidates": [{
                "groundingMetadata": {
                    "webSearchQueries": ["query-one"],
                    "searchEntryPoint": { "renderedContent": "<div>search-html</div>" }
                }
            }]
        }))
        .expect("json");
        let complete = crate::stream::decode_response(Wire::Gemini, &bytes, &profile)
            .expect("complete decode");
        let mapped =
            crate::stream::encode_response(Wire::Gemini, &complete).expect("complete encode");
        assert_eq!(
            mapped.pointer("/candidates/0/groundingMetadata/webSearchQueries"),
            Some(&serde_json::json!(["query-one"])),
            "complete Gemini must keep webSearchQueries, got {mapped}"
        );
    }

    #[test]
    fn gemini_argument_chunk_keeps_the_open_call_across_ids() {
        let profile = gemini_profile();
        let parallel = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"ping","args":{}}},{"functionCall":{"id":"call-8","name":"pong","args":{}}}]}}]}"#,
        );
        let first_id = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":" ","args":{"q":"x"}},"thoughtSignature":"sig-first"}]}}]}"#,
        );
        let mut decoder = StreamDecoder::new();
        decoder
            .decode(Wire::Gemini, &parallel, &profile)
            .expect("parallel");
        let followed = decoder
            .decode(Wire::Gemini, &first_id, &profile)
            .expect("first id");
        assert!(
            followed.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallArgDelta { delta, index: 0 } if delta.contains("\"q\"")
            )),
            "whitespace name and the first id stay on index 0, got {followed:?}"
        );
        assert!(
            followed
                .iter()
                .any(|ev| signature_on(ev, 0) == Some("sig-first")),
            "{followed:?}"
        );
        assert!(
            !followed
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::ToolCallStart { .. })),
            "{followed:?}"
        );

        let mut foreign_decoder = StreamDecoder::new();
        foreign_decoder
            .decode(
                Wire::Gemini,
                &frame(
                    None,
                    r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"ping","args":{}}}]}}]}"#,
                ),
                &profile,
            )
            .expect("ping");
        let foreign = foreign_decoder
            .decode(
                Wire::Gemini,
                &frame(
                    None,
                    r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-7","name":"","args":{"n":1}}}]}}]}"#,
                ),
                &profile,
            )
            .expect("new id");
        assert!(
            foreign.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, index: 1, .. } if id == "call-7"
            )),
            "an empty name with a new id starts a call, got {foreign:?}"
        );

        let repeat_name = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-9","name":"ping","args":{}}}]}}]}"#,
        );
        let again = decoder
            .decode(Wire::Gemini, &repeat_name, &profile)
            .expect("repeated name");
        assert!(
            again.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { name, index: 2, .. } if name == "ping"
            )),
            "a repeated function name starts a new call, got {again:?}"
        );

        let mut seq = 2usize;
        let same_frame = frame(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-new","name":"next","args":{}}},{"functionCall":{"id":"call-new","name":"","args":{"q":"z"}},"thoughtSignature":"sig-new"}]}}]}"#,
        );
        let opened =
            decode_stream_events_seq(Wire::Gemini, &same_frame, &profile, &mut seq).expect("seq");
        assert!(
            opened.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, index: 2, .. } if id == "call-new"
            )),
            "{opened:?}"
        );
        assert!(
            opened.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallArgDelta { delta, index: 2 } if delta.contains("\"z\"")
            )),
            "{opened:?}"
        );
        assert!(
            opened
                .iter()
                .any(|ev| signature_on(ev, 2) == Some("sig-new")),
            "{opened:?}"
        );
        assert_eq!(seq, 3, "the continuation must not consume another index");

        let stateless_id =
            decode_stream_events(Wire::Gemini, &first_id, &profile).expect("no memory");
        assert!(
            stateless_id.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, name, .. } if id == "call-9" && name.trim().is_empty()
            )),
            "without StreamDecoder a same-id chunk is a new call, got {stateless_id:?}"
        );

        let mut decoder = StreamDecoder::new();
        let mut events = decoder
            .decode(Wire::Gemini, &frame(
                None,
                r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"ping","args":{}}}]}}]}"#,
            ), &profile)
            .expect("start");
        events.extend(
            decoder
                .decode(Wire::Gemini, &frame(
                    None,
                    r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"","args":{"q":"x"}},"thoughtSignature":"sig-args"}]}}]}"#,
                ), &profile)
                .expect("args"),
        );
        let body = encode_response(Wire::Gemini, &events).expect("complete body");
        let parts = body
            .pointer("/candidates/0/content/parts")
            .and_then(|value| value.as_array())
            .expect("parts");
        let call = parts
            .iter()
            .find(|part| {
                part.pointer("/functionCall/name").and_then(|v| v.as_str()) == Some("ping")
            })
            .expect("function call");
        assert_eq!(call["thoughtSignature"], "sig-args", "{body}");
        assert_eq!(
            call.pointer("/functionCall/args/q")
                .and_then(|v| v.as_str()),
            Some("x")
        );

        let mut enc = StreamEncoder::new(Wire::Gemini);
        for ev in events {
            enc.push(ev).expect("push");
        }
        let frames = enc.finish().expect("finish");
        let joined = frames
            .iter()
            .map(|raw| raw.data.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("\"thoughtSignature\":\"sig-args\"")
                && joined.contains("\"name\":\"ping\""),
            "stream encode must keep the signature on ping, got {joined}"
        );

        let thought = decode_stream_events(
            Wire::Gemini,
            &frame(
                None,
                r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"plan","thought":true,"thoughtSignature":"sig-thought"}]}}]}"#,
            ),
            &profile,
        )
        .expect("thought");
        assert!(
            thought.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ReasoningSignature { signature } if signature == "sig-thought"
            )),
            "{thought:?}"
        );
        assert!(
            !thought
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::ToolCallSignature { .. })),
            "a thought part signature is not a function-call signature, got {thought:?}"
        );
    }

    #[test]
    fn chat_error_on_an_unknown_event_keeps_stream_policy() {
        let raw = frame(
            Some("error"),
            r#"{"error":{"message":"overloaded","type":"server_error"}}"#,
        );
        let err = decode_stream_events(Wire::ChatCompletions, &raw, &profile())
            .expect_err("default policy is hard-error");
        match err {
            MapError::HardError { path, detail } => {
                assert_eq!(path, "error");
                assert!(detail.contains("unknown stream event"), "{detail}");
            }
            other => panic!("expected HardError, got {other}"),
        }

        let pass = wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "chat-completions"
stream_unknown_policy = "passthrough"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("passthrough");
        let events = decode_stream_events(Wire::ChatCompletions, &raw, &pass)
            .expect("passthrough keeps the frame");
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::Unknown { event, .. } if event == "error")),
            "{events:?}"
        );
    }

    #[cfg(any(feature = "client", feature = "proxy"))]
    #[test]
    fn sse_wrapped_error_message_extracts_error_object() {
        let msg = sse_wrapped_error_message(
            r#"{"error":{"message":"upstream failed","type":"server_error"}}"#,
        );
        assert_eq!(msg.as_deref(), Some("server_error: upstream failed"));
    }

    #[cfg(any(feature = "client", feature = "proxy"))]
    #[test]
    fn sse_wrapped_error_message_reads_responses_error_event() {
        let raw = r#"{"type":"error","code":"server_error","message":"The server had an error","param":null}"#;
        assert_eq!(
            sse_wrapped_error_message(raw).as_deref(),
            Some("server_error: The server had an error")
        );
    }

    #[test]
    fn responses_error_event_keeps_vendor_message() {
        let profile = wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "responses"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("profile");
        let raw = frame(
            Some("error"),
            r#"{"type":"error","code":"server_error","message":"The server had an error","param":null}"#,
        );
        let err = decode_stream_event(Wire::Responses, &raw, &profile)
            .expect_err("responses error event");
        let msg = err.to_string();
        assert!(
            msg.contains("The server had an error"),
            "vendor message must survive, got {msg}"
        );
        assert!(
            !msg.contains("unknown stream event"),
            "error is a known Responses event, got {msg}"
        );
    }

    #[test]
    fn responses_done_events_do_not_fail_or_repeat_deltas() {
        let profile = wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "responses"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("profile");
        let cases = [
            (
                "response.output_text.done",
                r#"{"type":"response.output_text.done","text":"Hi"}"#,
            ),
            (
                "response.content_part.done",
                r#"{"type":"response.content_part.done"}"#,
            ),
            (
                "response.function_call_arguments.done",
                r#"{"type":"response.function_call_arguments.done","arguments":"{}"}"#,
            ),
            (
                "response.refusal.done",
                r#"{"type":"response.refusal.done","refusal":"no"}"#,
            ),
            ("response.audio.done", r#"{"type":"response.audio.done"}"#),
            (
                "response.audio.transcript.done",
                r#"{"type":"response.audio.transcript.done","transcript":"Hi"}"#,
            ),
        ];
        for (event, data) in cases {
            let raw = frame(Some(event), data);
            let events = decode_stream_events(Wire::Responses, &raw, &profile)
                .unwrap_or_else(|err| panic!("{event} is part of a normal stream, got {err}"));
            assert!(
                events.iter().all(|ev| !matches!(
                    ev,
                    IrStreamEvent::TextDelta { .. }
                        | IrStreamEvent::RefusalDelta { .. }
                        | IrStreamEvent::ToolCallArgDelta { .. }
                        | IrStreamEvent::AudioDelta { .. }
                        | IrStreamEvent::AudioTranscriptDelta { .. }
                )),
                "{event} must not repeat the delta, got {events:?}"
            );
        }
    }

    #[test]
    fn responses_reasoning_and_custom_tool_events_keep_deltas() {
        let profile = wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "responses"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("profile");
        let think = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.reasoning_text.delta"),
                r#"{"type":"response.reasoning_text.delta","delta":"think"}"#,
            ),
            &profile,
        )
        .expect("reasoning text delta is a normal event");
        assert!(
            think.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ReasoningDelta { text } if text == "think"
            )),
            "{think:?}"
        );
        let quiet = [
            "response.reasoning_summary_part.added",
            "response.reasoning_summary_part.done",
            "response.reasoning_summary_text.done",
            "response.reasoning_text.done",
            "response.custom_tool_call_input.done",
        ];
        for event in quiet {
            let events = decode_stream_events(
                Wire::Responses,
                &frame(
                    Some(event),
                    &format!(r#"{{"type":"{event}","text":"full","input":"full"}}"#),
                ),
                &profile,
            )
            .unwrap_or_else(|err| panic!("{event} follows a delta we already accept, got {err}"));
            assert!(
                events.iter().all(|ev| !matches!(
                    ev,
                    IrStreamEvent::ReasoningDelta { .. }
                        | IrStreamEvent::CustomToolCallInputDelta { .. }
                )),
                "{event} must not repeat the delta, got {events:?}"
            );
        }
    }

    #[test]
    fn responses_hosted_tool_progress_is_protocol() {
        let profile = wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "responses"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("profile");
        let names = [
            "response.web_search_call.in_progress",
            "response.web_search_call.searching",
            "response.web_search_call.completed",
            "response.file_search_call.in_progress",
            "response.file_search_call.searching",
            "response.file_search_call.completed",
            "response.code_interpreter_call.in_progress",
            "response.code_interpreter_call.interpreting",
            "response.code_interpreter_call.completed",
            "response.image_generation_call.in_progress",
            "response.image_generation_call.generating",
            "response.image_generation_call.completed",
            "response.mcp_call.in_progress",
            "response.mcp_call.completed",
            "response.mcp_call.failed",
            "response.mcp_list_tools.in_progress",
            "response.mcp_list_tools.completed",
            "response.mcp_list_tools.failed",
        ];
        for event in names {
            let events = decode_stream_events(
                Wire::Responses,
                &frame(
                    Some(event),
                    &format!(r#"{{"type":"{event}","item_id":"id_1"}}"#),
                ),
                &profile,
            )
            .unwrap_or_else(|err| panic!("{event} must not abort the stream, got {err}"));
            assert!(
                events.iter().any(|ev| matches!(
                    ev,
                    IrStreamEvent::Protocol { item_type, .. } if item_type == event
                )),
                "{event} must stay protocol, got {events:?}"
            );
        }
    }

    #[test]
    fn responses_status_only_unknown_is_skipped_on_hard_error() {
        let profile =
            wiremux_auth::parse_profile_str(include_str!("../../../../presets/openai-codex.toml"))
                .expect("openai-codex");
        let text = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.output_text.delta"),
                r#"{"type":"response.output_text.delta","delta":"Hi"}"#,
            ),
            &profile,
        )
        .expect("text delta");
        assert!(
            text.iter()
                .any(|ev| matches!(ev, IrStreamEvent::TextDelta { text } if text == "Hi")),
            "text delta must be kept, got {text:?}"
        );
        let quiet = [
            (
                "response.queued",
                r#"{"type":"response.queued","response":{"id":"resp_1","output":[{"type":"message","content":[{"type":"output_text","text":"already sent"}]}]}}"#,
            ),
            (
                "response.compaction.compacting",
                r#"{"type":"response.compaction.compacting","sequence_number":0,"output_index":0,"item_id":"item_1"}"#,
            ),
            (
                "response.shell_call_command.added",
                r#"{"type":"response.shell_call_command.added","item_id":"sh_1","sequence_number":1}"#,
            ),
        ];
        for (event, data) in quiet {
            let events = decode_stream_events(Wire::Responses, &frame(Some(event), data), &profile)
                .unwrap_or_else(|err| panic!("{event} is status only, got {err}"));
            assert!(
                events.is_empty(),
                "{event} must not emit text or a second delta, got {events:?}"
            );
        }
        let searching = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.web_search_call.searching"),
                r#"{"type":"response.web_search_call.searching","item_id":"ws_1"}"#,
            ),
            &profile,
        )
        .expect("searching");
        assert!(
            searching
                .iter()
                .all(|ev| !matches!(ev, IrStreamEvent::TextDelta { .. })),
            "searching must not become text, got {searching:?}"
        );
        let completed = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.completed"),
                r#"{"type":"response.completed","response":{"id":"resp_1","status":"completed"}}"#,
            ),
            &profile,
        )
        .expect("completed");
        assert!(
            completed
                .iter()
                .all(|ev| !matches!(ev, IrStreamEvent::TextDelta { .. })),
            "completed must not repeat the text delta, got {completed:?}"
        );

        let payload = [
            (
                "response.mcp_call_arguments.delta",
                r#"{"type":"response.mcp_call_arguments.delta","delta":"{"}"#,
            ),
            (
                "response.mcp_call_arguments.done",
                r#"{"type":"response.mcp_call_arguments.done","arguments":"{}"}"#,
            ),
            (
                "response.code_interpreter_call_code.delta",
                r#"{"type":"response.code_interpreter_call_code.delta","delta":"print(1)"}"#,
            ),
            (
                "response.code_interpreter_call_code.done",
                r#"{"type":"response.code_interpreter_call_code.done","code":"print(1)"}"#,
            ),
            (
                "response.image_generation_call.partial_image",
                r#"{"type":"response.image_generation_call.partial_image","partial_image_b64":"abcd"}"#,
            ),
            (
                "response.shell_call_command.delta",
                r#"{"type":"response.shell_call_command.delta","delta":"ls"}"#,
            ),
            (
                "response.shell_call_command.added",
                r#"{"type":"response.shell_call_command.added","command":"ls"}"#,
            ),
            (
                "response.shell_call_output_content.delta",
                r#"{"type":"response.shell_call_output_content.delta","delta":{"stdout":"ok","stderr":""}}"#,
            ),
            (
                "response.shell_call_output_content.done",
                r#"{"type":"response.shell_call_output_content.done","output":[{"stdout":"ok","stderr":""}]}"#,
            ),
        ];
        for (event, data) in payload {
            let err = decode_stream_events(Wire::Responses, &frame(Some(event), data), &profile)
                .expect_err(event);
            let crate::map::MapError::HardError { detail, .. } = err else {
                panic!("{event} must stay a hard-error, got {err}");
            };
            assert!(
                detail.contains(event),
                "{event} detail must name the event, got {detail}"
            );
        }

        let pass = wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "responses"
stream_unknown_policy = "passthrough"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("passthrough");
        let events = decode_stream_events(
            Wire::Responses,
            &frame(
                Some("response.queued"),
                r#"{"type":"response.queued","sequence_number":1}"#,
            ),
            &pass,
        )
        .expect("passthrough queued");
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Unknown { event, .. } if event == "response.queued"
            )),
            "passthrough must forward queued, got {events:?}"
        );
    }

    #[test]
    fn responses_frameless_gateway_error_is_invalid() {
        let profile = responses_profile();
        let cases = [
            (
                r#"{"error":{"message":"model catalog unavailable","type":"server_error"}}"#,
                "server_error: model catalog unavailable",
            ),
            (
                r#"{"error":"model catalog unavailable"}"#,
                "model catalog unavailable",
            ),
            (r#"{"error":{"code":503}}"#, "503"),
            (
                r#"{"status":"failed","error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                r#"{"type":"response.queued","error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
        ];
        for (body, detail) in cases {
            assert_stream_invalid(Wire::Responses, &frame(None, body), &profile, detail);
        }

        let queued = frame(None, r#"{"type":"response.queued"}"#);
        let events = decode_stream_events(Wire::Responses, &queued, &profile)
            .expect("status frame stays a no-op");
        assert!(events.is_empty(), "{events:?}");
        let one = decode_stream_event(Wire::Responses, &queued, &profile)
            .expect("status frame stays a no-op");
        assert!(one.is_none(), "{one:?}");

        let failed = frame(
            Some("response.failed"),
            r#"{"type":"response.failed","response":{"status":"failed","error":{"code":"server_error","message":"model catalog unavailable"}}}"#,
        );
        assert_stream_invalid(
            Wire::Responses,
            &failed,
            &profile,
            "server_error: model catalog unavailable",
        );
    }

    #[test]
    fn responses_allowlisted_error_frame_is_invalid() {
        let profile = responses_profile();
        let cases = [
            (
                "response.output_text.done",
                r#"{"type":"response.output_text.done","error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                "response.output_text.done",
                r#"{"type":"response.output_text.done","error":{"code":"model_not_found","type":"invalid_request_error","message":"no such model"}}"#,
                "model_not_found: no such model",
            ),
            (
                "response.output_text.done",
                r#"{"type":"response.output_text.done","text":"","error":"model catalog unavailable"}"#,
                "model catalog unavailable",
            ),
            (
                "response.completed",
                r#"{"type":"response.completed","error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                "response.completed",
                r#"{"type":"response.completed","response":{"output":[]},"error":{"code":503,"type":"server_error"}}"#,
                "503",
            ),
            (
                "response.completed",
                r#"{"type":"response.completed","response":{"usage":{"input_tokens":1,"output_tokens":2}},"error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                "response.completed",
                r#"{"type":"response.completed","response":{"status":"failed","error":{"code":"server_error","message":"overloaded"}}}"#,
                "server_error: overloaded",
            ),
            (
                "response.failed",
                r#"{"type":"response.failed","error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                "response.refusal.done",
                r#"{"type":"response.refusal.done","error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                "response.incomplete",
                r#"{"type":"response.incomplete","error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                "response.created",
                r#"{"type":"response.created","error":{"code":"server_error","message":"overloaded"}}"#,
                "server_error: overloaded",
            ),
        ];
        for (event, body, detail) in cases {
            assert_stream_invalid(Wire::Responses, &frame(Some(event), body), &profile, detail);
        }

        let text = frame(
            Some("response.output_text.done"),
            r#"{"type":"response.output_text.done","text":"Hi","error":{"message":"overloaded","type":"server_error"}}"#,
        );
        let events =
            decode_stream_events(Wire::Responses, &text, &profile).expect("done text stays");
        assert!(events.is_empty(), "{events:?}");
        let one = decode_stream_event(Wire::Responses, &text, &profile).expect("done text stays");
        assert!(one.is_none(), "{one:?}");

        let output = frame(
            Some("response.completed"),
            r#"{"type":"response.completed","response":{"status":"completed","output":[{"type":"message"}]},"error":{"message":"overloaded","type":"server_error"}}"#,
        );
        assert_stream_invalid(
            Wire::Responses,
            &output,
            &profile,
            "server_error: overloaded",
        );

        let top_output = frame(
            Some("response.output_text.done"),
            r#"{"type":"response.output_text.done","output":[{"type":"message"}],"error":{"message":"overloaded","type":"server_error"}}"#,
        );
        assert_stream_invalid(
            Wire::Responses,
            &top_output,
            &profile,
            "server_error: overloaded",
        );

        let dropped = [
            r#"{"type":"response.failed","response":{"status":"failed","output":[{"type":"message","content":[{"type":"output_text","text":"Hi"}]}],"error":{"code":"server_error","message":"please wait"}}}"#,
            r#"{"type":"response.failed","response":{"status":"failed","output":[{"type":"function_call","name":"lookup","arguments":"{}"}],"error":{"code":"server_error","message":"please wait"}}}"#,
            r#"{"type":"response.failed","response":{"status":"failed","output":[{"type":"output_audio","data":"SUQz"}],"error":{"code":"server_error","message":"please wait"}}}"#,
        ];
        for body in dropped {
            assert_stream_invalid(
                Wire::Responses,
                &frame(Some("response.failed"), body),
                &profile,
                "server_error: please wait",
            );
            assert_stream_invalid(
                Wire::Responses,
                &frame(None, body),
                &profile,
                "server_error: please wait",
            );
        }

        let encrypted = frame(
            Some("response.failed"),
            r#"{"type":"response.failed","response":{"status":"failed","output":[{"type":"reasoning","id":"rs_1","encrypted_content":"enc-xyz"}],"error":{"message":"please wait"}}}"#,
        );
        let events = decode_stream_events(Wire::Responses, &encrypted, &profile)
            .expect("encrypted reasoning stays");
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Protocol { item_type, payload }
                    if item_type == "reasoning"
                        && payload.get("encrypted_content").and_then(Value::as_str)
                            == Some("enc-xyz")
            )),
            "{events:?}"
        );

        let usage = frame(
            Some("response.completed"),
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":4,"output_tokens":1}}}"#,
        );
        decode_stream_events(Wire::Responses, &usage, &profile).expect("usage stays");
        let one = decode_stream_event(Wire::Responses, &usage, &profile).expect("usage stays");
        assert!(
            one.is_some(),
            "usage without an error is not a no-op: {one:?}"
        );
    }

    #[test]
    fn converse_openai_error_envelope_is_invalid() {
        let profile = converse_profile();
        let cases = [
            (
                r#"{"error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                r#"{"error":"model catalog unavailable"}"#,
                "model catalog unavailable",
            ),
            (
                r#"{"output":null,"error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                r#"{"output":{},"error":{"message":"overloaded","type":"server_error"}}"#,
                "server_error: overloaded",
            ),
            (
                r#"{"stopReason":"","error":"model catalog unavailable"}"#,
                "model catalog unavailable",
            ),
        ];
        for (body, detail) in cases {
            assert_invalid(
                decode_response(Wire::Converse, body.as_bytes(), &profile)
                    .expect_err("decode_response"),
                detail,
            );
            assert_stream_invalid(Wire::Converse, &frame(None, body), &profile, detail);
        }

        let bedrock = r#"{"__type":"ValidationException","message":"The provided model identifier is invalid."}"#;
        let detail = "ValidationException: The provided model identifier is invalid.";
        assert_invalid(
            decode_response(Wire::Converse, bedrock.as_bytes(), &profile).expect_err("bedrock"),
            detail,
        );
        assert_stream_invalid(Wire::Converse, &frame(None, bedrock), &profile, detail);

        let with_output = r#"{"output":{"message":{"role":"assistant","content":[{"text":"Hi"}]}},"stopReason":"end_turn","error":{"message":"overloaded","type":"server_error"}}"#;
        let kept = decode_response(Wire::Converse, with_output.as_bytes(), &profile)
            .expect("output stays");
        assert!(
            kept.iter()
                .any(|ev| matches!(ev, IrStreamEvent::TextDelta { text } if text == "Hi")),
            "{kept:?}"
        );
        decode_stream_events(Wire::Converse, &frame(None, with_output), &profile)
            .expect("output is not a stream error");
        decode_stream_event(Wire::Converse, &frame(None, with_output), &profile)
            .expect("output is not a stream error");

        let with_stop = r#"{"stopReason":"end_turn","error":"model catalog unavailable"}"#;
        let kept = decode_response(Wire::Converse, with_stop.as_bytes(), &profile)
            .expect("stopReason stays");
        assert!(
            kept.iter().any(
                |ev| matches!(ev, IrStreamEvent::FinishReason { reason, .. } if reason == "stop")
            ),
            "{kept:?}"
        );
        decode_stream_events(Wire::Converse, &frame(None, with_stop), &profile)
            .expect("stopReason is not a stream error");
        decode_stream_event(Wire::Converse, &frame(None, with_stop), &profile)
            .expect("stopReason is not a stream error");

        let delta = r#"{"contentBlockDelta":{"delta":{"text":"Hi"}},"error":{"message":"overloaded","type":"server_error"}}"#;
        let events = decode_stream_events(Wire::Converse, &frame(None, delta), &profile)
            .expect("delta stays");
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::TextDelta { text } if text == "Hi")),
            "{events:?}"
        );
    }

    #[test]
    fn converse_empty_output_shell_does_not_hide_the_error() {
        let profile = converse_profile();
        let shells = [
            r#"{"output":{"message":{"role":"assistant","content":[{"text":""}]}},"error":{"message":"backend failed","type":"server_error"}}"#,
            r#"{"output":{"message":{"role":"assistant","content":[{"toolUse":{}}]}},"error":{"message":"backend failed","type":"server_error"}}"#,
            r#"{"output":{"message":{"role":"assistant","content":[{"image":{}}]}},"error":{"message":"backend failed","type":"server_error"}}"#,
            r#"{"output":{"message":{"role":"assistant","content":[{"document":{}}]}},"error":{"message":"backend failed","type":"server_error"}}"#,
        ];
        for body in shells {
            assert_invalid(
                decode_response(Wire::Converse, body.as_bytes(), &profile)
                    .expect_err("empty output shell"),
                "server_error: backend failed",
            );
            assert_stream_invalid(
                Wire::Converse,
                &frame(None, body),
                &profile,
                "server_error: backend failed",
            );
        }

        let bare = r#"{"output":{"message":{"content":[{"toolUse":{}}]}}}"#;
        let events = decode_response(Wire::Converse, bare.as_bytes(), &profile)
            .expect("empty toolUse without an error");
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::ToolCallStart { .. })),
            "{events:?}"
        );

        let named = r#"{"output":{"message":{"content":[{"toolUse":{"toolUseId":"t1","name":"ping","input":{}}}]}},"error":{"message":"backend failed","type":"server_error"}}"#;
        let kept =
            decode_response(Wire::Converse, named.as_bytes(), &profile).expect("named tool stays");
        assert!(
            kept.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { name, .. } if name == "ping"
            )),
            "{kept:?}"
        );

        let document = r#"{"output":{"message":{"content":[{"document":{"format":"pdf","name":"note","source":{"bytes":"JVBERi0x"}}}]}},"error":{"message":"backend failed"}}"#;
        decode_response(Wire::Converse, document.as_bytes(), &profile)
            .expect("document bytes stay");
        let guard = r#"{"output":{"message":{"content":[{"guardContent":{"text":{"text":"keep me"}}}]}},"error":{"message":"backend failed"}}"#;
        decode_response(Wire::Converse, guard.as_bytes(), &profile).expect("guard text stays");
    }

    #[test]
    fn messages_empty_tool_or_image_shell_does_not_hide_the_error() {
        let profile = wiremux_auth::parse_profile_str(
            "schema_version = 1\nid = \"messages\"\nwire = \"messages\"\n",
        )
        .expect("messages profile");
        let shells = [
            r#"{"content":[{"type":"tool_use"}],"error":{"message":"overloaded"}}"#,
            r#"{"content":[{"type":"image"}],"error":{"message":"overloaded"}}"#,
            r#"{"content":[{}],"error":{"message":"overloaded"}}"#,
        ];
        for body in shells {
            let err = decode_response(Wire::Messages, body.as_bytes(), &profile)
                .expect_err("empty messages shell");
            assert!(err.to_string().contains("overloaded"), "{body} -> {err}");
        }

        let named = r#"{"content":[{"type":"tool_use","id":"toolu_1","name":"ping","input":{}}],"error":{"message":"overloaded"}}"#;
        let kept =
            decode_response(Wire::Messages, named.as_bytes(), &profile).expect("named tool stays");
        assert!(
            kept.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, name, .. } if id == "toolu_1" && name == "ping"
            )),
            "{kept:?}"
        );

        let image = r#"{"content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGk="}}],"error":{"message":"overloaded"}}"#;
        decode_response(Wire::Messages, image.as_bytes(), &profile).expect("image bytes stay");

        let file_doc = r#"{"content":[{"type":"document","source":{"type":"file","file_id":"file_abc"}}],"error":{"message":"overloaded"}}"#;
        let kept_doc = decode_response(Wire::Messages, file_doc.as_bytes(), &profile)
            .expect("file document stays");
        assert!(
            kept_doc.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Protocol { item_type, payload }
                    if item_type == "document"
                        && payload.pointer("/source/file_id").and_then(Value::as_str)
                            == Some("file_abc")
            )),
            "{kept_doc:?}"
        );
        let file_image =
            r#"{"content":[{"type":"image","source":{"type":"file","file_id":"file_img"}}]}"#;
        let kept_image = decode_response(Wire::Messages, file_image.as_bytes(), &profile)
            .expect("file image stays");
        assert!(
            kept_image.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Protocol { item_type, payload }
                    if item_type == "image"
                        && payload.pointer("/source/file_id").and_then(Value::as_str)
                            == Some("file_img")
            )),
            "{kept_image:?}"
        );
    }

    #[cfg(any(feature = "client", feature = "proxy"))]
    #[test]
    fn sse_wrapped_error_message_reads_error_when_choices_are_empty() {
        let msg = sse_wrapped_error_message(r#"{"choices":[],"error":{"message":"nope"}}"#);
        assert_eq!(msg.as_deref(), Some("nope"));
    }

    #[cfg(any(feature = "client", feature = "proxy"))]
    #[test]
    fn sse_wrapped_error_message_reads_string_error() {
        let msg = sse_wrapped_error_message(r#"{"error":"model catalog unavailable"}"#);
        assert_eq!(msg.as_deref(), Some("model catalog unavailable"));
    }

    #[cfg(any(feature = "client", feature = "proxy"))]
    #[test]
    fn sse_wrapped_error_message_keeps_code_only_payload() {
        let raw = r#"{"error":{"code":"server_error"}}"#;
        assert_eq!(sse_wrapped_error_message(raw).as_deref(), Some(raw));
    }

    #[cfg(any(feature = "client", feature = "proxy"))]
    #[test]
    fn sse_wrapped_error_message_ignores_normal_chat_chunk() {
        let msg =
            sse_wrapped_error_message(r#"{"choices":[{"delta":{"content":"hi"},"index":0}]}"#);
        assert!(msg.is_none(), "{msg:?}");
    }

    #[cfg(any(feature = "client", feature = "proxy"))]
    #[test]
    fn sse_wrapped_error_message_reads_empty_delta() {
        let msg = sse_wrapped_error_message(
            r#"{"choices":[{"delta":{}}],"error":{"message":"overloaded"}}"#,
        );
        assert_eq!(msg.as_deref(), Some("overloaded"));
    }

    #[cfg(any(feature = "client", feature = "proxy"))]
    #[test]
    fn sse_wrapped_error_message_reads_empty_media_and_tool_shells() {
        for body in [
            r#"{"choices":[{"message":{"content":[{"type":"image_url"}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"choices":[{"message":{"content":[{"type":"input_audio"}]}}],"error":{"message":"backend failed"}}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{}]}}],"error":{"message":"backend failed"}}"#,
        ] {
            let msg = sse_wrapped_error_message(body);
            assert_eq!(msg.as_deref(), Some("backend failed"), "{body}: {msg:?}");
        }
        let kept = sse_wrapped_error_message(
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_1","function":{"name":"lookup"}}]}}],"error":{"message":"backend failed"}}"#,
        );
        assert!(kept.is_none(), "{kept:?}");
    }

    #[cfg(feature = "proxy")]
    #[test]
    fn event_has_slot_protocol_chunk_is_not_gemini_slot() {
        let ev = IrStreamEvent::Protocol {
            item_type: "chunk".into(),
            payload: Value::Null,
        };
        assert!(!event_has_slot(Wire::Gemini, &ev));
    }

    #[cfg(feature = "proxy")]
    #[test]
    fn event_has_slot_keeps_responses_web_search_call() {
        let ev = IrStreamEvent::Protocol {
            item_type: "web_search_call".into(),
            payload: serde_json::json!({"type": "web_search_call", "id": "ws_1"}),
        };
        assert!(event_has_slot(Wire::Responses, &ev));
    }

    #[test]
    fn converse_message_stop_is_terminal_and_a_delta_is_not() {
        let profile = profile();
        let stop = RawSse {
            event: None,
            data: r#"{"messageStop":{"stopReason":"end_turn"}}"#.into(),
        };
        assert!(frame_is_terminal(Wire::Converse, &stop, &profile));
        let delta = RawSse {
            event: None,
            data: r#"{"contentBlockDelta":{"delta":{"text":"hi"}}}"#.into(),
        };
        assert!(!frame_is_terminal(Wire::Converse, &delta, &profile));
        let empty_reason = RawSse {
            event: None,
            data: r#"{"messageStop":{"stopReason":""}}"#.into(),
        };
        assert!(
            frame_is_terminal(Wire::Converse, &empty_reason, &profile),
            "an empty stopReason string is still the terminal frame"
        );
    }

    #[cfg(feature = "proxy")]
    #[test]
    fn event_has_slot_messages_content_block_start_is_not_responses() {
        let ev = IrStreamEvent::Protocol {
            item_type: "content_block_start".into(),
            payload: serde_json::json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "text", "text": "" }
            }),
        };
        assert!(event_has_slot(Wire::Messages, &ev));
        assert!(
            !event_has_slot(Wire::Responses, &ev),
            "Messages lifecycle frames must not become Responses output items"
        );
    }

    #[cfg(feature = "proxy")]
    #[test]
    fn event_has_slot_keeps_converse_document_frame() {
        let ev = IrStreamEvent::Protocol {
            item_type: "converse_frame".into(),
            payload: serde_json::json!({ "contentBlockDelta": {} }),
        };
        assert!(event_has_slot(Wire::Converse, &ev));
        assert!(!event_has_slot(Wire::ChatCompletions, &ev));
        let citation = IrStreamEvent::Protocol {
            item_type: "converse_citation".into(),
            payload: serde_json::json!({ "location": { "documentChar": { "documentIndex": 0 } } }),
        };
        assert!(event_has_slot(Wire::Converse, &citation));
        assert!(!event_has_slot(Wire::Messages, &citation));
    }

    #[test]
    fn check_index_rejects_non_integer_without_saying_over_cap() {
        let err = check_index(
            &serde_json::json!({"index": "nope"}),
            "index",
            4,
            "tool call",
        )
        .expect_err("string index");
        let msg = err.to_string();
        assert!(msg.contains("must be an unsigned integer"), "{msg}");
        assert!(!msg.contains("exceeds cap"), "{msg}");

        let err = check_index(&serde_json::json!({"index": 99}), "index", 4, "tool call")
            .expect_err("index over cap");
        assert!(err.to_string().contains("exceeds cap"), "{err}");
    }

    fn messages_profile() -> ResolvedProfile {
        wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "m"
wire = "messages"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("messages profile")
    }

    #[test]
    fn messages_stop_sequence_round_trips() {
        let event = IrStreamEvent::StopSequence {
            text: "ENDSTOP".into(),
        };
        let raw = encode_stream_event(Wire::Messages, &event).expect("encode");
        assert!(
            raw.data.contains("\"stop_sequence\":\"ENDSTOP\""),
            "{raw:?}"
        );
        let events =
            decode_stream_events(Wire::Messages, &raw, &messages_profile()).expect("decode");
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::StopSequence { text } if text == "ENDSTOP"
            )),
            "{events:?}"
        );
        let with_usage = RawSse {
            event: Some("message_delta".into()),
            data: r#"{"type":"message_delta","delta":{"stop_sequence":"ENDSTOP"},"usage":{"output_tokens":3}}"#
                .into(),
        };
        let events =
            decode_stream_events(Wire::Messages, &with_usage, &messages_profile()).expect("usage");
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::StopSequence { text } if text == "ENDSTOP"
            )),
            "{events:?}"
        );
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Usage {
                    completion_tokens: 3,
                    ..
                }
            )),
            "usage beside a stop sequence must stay, got {events:?}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|ev| matches!(ev, IrStreamEvent::StopSequence { .. }))
                .count(),
            1,
            "the stop text must not be emitted twice, got {events:?}"
        );
    }

    #[test]
    fn unsupported_stream_event_does_not_invent_another_event() {
        let logprobs = IrStreamEvent::Logprobs {
            content: serde_json::json!([{"token": "hi", "logprob": -0.1}]),
            refusal: None,
        };
        let audio = IrStreamEvent::AudioDelta {
            data: "audiobytes".into(),
            format: None,
        };
        let diagnostics = IrStreamEvent::Diagnostics {
            cache_miss_reason: serde_json::json!({"reason": "too-short"}),
        };
        assert_unsupported(Wire::Converse, &logprobs, "converse", "Logprobs");
        assert_unsupported(Wire::Messages, &audio, "messages", "AudioDelta");
        assert_unsupported(Wire::Responses, &diagnostics, "responses", "Diagnostics");

        let created = IrStreamEvent::Created { unix: 1 };
        let metadata = IrStreamEvent::Metadata {
            metadata: std::collections::BTreeMap::from([("user".into(), "ada".into())]),
        };
        let moderation = IrStreamEvent::Moderation {
            input: None,
            output: None,
        };
        for event in [&created, &metadata, &moderation] {
            assert_unsupported(Wire::Converse, event, "converse", "");
            assert_unsupported(Wire::Messages, event, "messages", "");
        }
        for event in [
            IrStreamEvent::Container {
                value: serde_json::json!({"id": "box"}),
            },
            IrStreamEvent::ContextManagement {
                value: serde_json::json!({"edits": []}),
            },
            IrStreamEvent::StopSequence { text: "END".into() },
            IrStreamEvent::SearchEntryPoint {
                rendered_content: "<div>search-html</div>".into(),
            },
            IrStreamEvent::ToolCallSignature {
                signature: "sig".into(),
                index: 0,
            },
        ] {
            assert_unsupported(Wire::Responses, &event, "responses", "");
        }
    }

    fn assert_unsupported(wire: Wire, event: &IrStreamEvent, wire_name: &str, event_name: &str) {
        let err = encode_stream_event(wire, event).expect_err("unsupported event");
        let text = err.to_string();
        assert!(
            text.contains(wire_name),
            "{wire_name} must be named, got {text}"
        );
        if !event_name.is_empty() {
            assert!(
                text.contains(event_name),
                "{event_name} must be named, got {text}"
            );
        }
        assert!(
            !text.contains("text_delta") && !text.contains("response.created"),
            "the error must not be a frame, got {text}"
        );
    }

    #[test]
    fn messages_document_citation_is_not_dropped() {
        let profile = wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "t"
wire = "messages"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("profile");
        let data = r#"{"type":"content_block_delta","index":0,"delta":{"type":"citations_delta","citation":{"type":"char_location","cited_text":"The grass is green.","document_index":0,"document_title":"My Document","start_char_index":0,"end_char_index":20}}}"#;
        let events = decode_stream_events(
            Wire::Messages,
            &frame(Some("content_block_delta"), data),
            &profile,
        )
        .expect("char_location");
        assert!(
            events.iter().any(|ev| match ev {
                IrStreamEvent::Protocol { payload, .. } =>
                    payload.to_string().contains("The grass is green."),
                IrStreamEvent::AnnotationAdded { annotation } => {
                    annotation.to_string().contains("The grass is green.")
                        && !annotation
                            .to_string()
                            .contains("web_search_result_location")
                }
                _ => false,
            }),
            "document citation must be kept, got {events:?}"
        );
    }
}
