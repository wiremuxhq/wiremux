//! Chat Completions SSE (`data:` chunks, no `event:` field).

use serde_json::{Value, json};

use crate::ir::IrStreamEvent;
use crate::map::MapError;

use super::usage;
use super::{MAX_TOOL_CALL_INDEX, RawSse, check_index, str_field};

pub(super) fn decode(value: &Value) -> Result<Option<IrStreamEvent>, MapError> {
    reject_bare_chat_error(value)?;
    let choices = value.get("choices").and_then(Value::as_array);
    let empty_choices = choices.map(|c| c.is_empty()).unwrap_or(true);
    if empty_choices && let Some(usage) = value.get("usage").filter(|v| v.is_object()) {
        return Ok(Some(usage::from_chat(usage)));
    }

    let Some(choice) = choices.and_then(|c| c.first()) else {
        if let Some(usage) = value.get("usage").filter(|v| v.is_object()) {
            return Ok(Some(usage::from_chat(usage)));
        }
        if let Some(ev) = super::complete::moderation_event(value) {
            return Ok(Some(ev));
        }
        if let Some(ev) = system_fingerprint_event(value) {
            return Ok(Some(ev));
        }
        return Ok(None);
    };

    if let Some(calls) = choice
        .pointer("/delta/tool_calls")
        .and_then(Value::as_array)
    {
        for call in calls {
            check_index(call, "index", MAX_TOOL_CALL_INDEX, "tool call")?;
            super::json_text_field(function_body(call), "arguments")?;
        }
        // One event cannot carry two calls, or a start plus its arguments.
        // `decode_stream_events` keeps both. An arguments-only delta stays.
        if calls.len() > 1 || calls.first().is_some_and(call_bundles_arguments) {
            return Err(singular_tool_limit());
        }
        if let Some(call) = calls.first() {
            if str_field(call, "id").is_some_and(|id| id.trim().is_empty()) {
                return Err(MapError::Invalid("tool call id is empty".into()));
            }
            return Ok(Some(decode_tool_call(call, value)));
        }
    }
    if let Some(fc) = choice
        .pointer("/delta/function_call")
        .filter(|v| v.is_object())
    {
        super::json_text_field(function_body(fc), "arguments")?;
        if call_bundles_arguments(fc) {
            return Err(singular_tool_limit());
        }
        if str_field(fc, "id").is_some_and(|id| id.trim().is_empty()) {
            return Err(MapError::Invalid("tool call id is empty".into()));
        }
        return Ok(Some(decode_tool_call(fc, value)));
    }

    let delta = choice.get("delta");
    if let Some(text) = delta
        .and_then(|d| d.get("content"))
        .and_then(flatten_content)
    {
        return Ok(Some(IrStreamEvent::TextDelta { text }));
    }
    if let Some(text) = delta
        .and_then(|d| d.get("refusal"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(IrStreamEvent::RefusalDelta {
            text: text.to_string(),
        }));
    }
    if let Some(ev) = chat_logprobs_event(choice) {
        return Ok(Some(ev));
    }
    if let Some(text) = delta
        .and_then(|d| d.get("reasoning_content").or_else(|| d.get("reasoning")))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(IrStreamEvent::ReasoningDelta {
            text: text.to_string(),
        }));
    }
    if let Some(signature) = delta
        .and_then(|d| d.get("reasoning_signature"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(IrStreamEvent::ReasoningSignature {
            signature: signature.to_string(),
        }));
    }
    let mut media = Vec::new();
    if let Some(content) = delta.and_then(|d| d.get("content")) {
        media.extend(content_events(content));
    }
    if let Some(audio) = delta.and_then(|d| d.get("audio")).filter(|v| v.is_object()) {
        if let Some(data) = str_field(audio, "data").filter(|s| !s.is_empty()) {
            media.push(IrStreamEvent::AudioDelta { data, format: None });
        }
        if let Some(text) = str_field(audio, "transcript").filter(|s| !s.is_empty()) {
            media.push(IrStreamEvent::AudioTranscriptDelta { text });
        }
        media.extend(audio_identity_events(audio));
    }
    let finish = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|reason| IrStreamEvent::FinishReason {
            reason: map_finish(reason).to_string(),
            vendor: None,
        });
    let usage = value
        .get("usage")
        .filter(|v| v.is_object())
        .map(usage::from_chat);
    if media.len() > 1 || (!media.is_empty() && (finish.is_some() || usage.is_some())) {
        return Err(singular_media_limit());
    }
    if let Some(ev) = media.into_iter().next() {
        return Ok(Some(ev));
    }
    if let Some(ev) = finish {
        return Ok(Some(ev));
    }
    if let Some(ev) = usage {
        return Ok(Some(ev));
    }
    Ok(None)
}

/// Vendor error when the chunk has no visible choice.
///
/// `id`, `created`, and `finish_reason` are not a completion. An `error`
/// object with no usable detail is `vendor error`. Same rule as unary
/// `decode_chat_complete`.
fn reject_bare_chat_error(value: &Value) -> Result<(), MapError> {
    if crate::completion::json_has_completion(value) {
        return Ok(());
    }
    if let Some(text) = crate::completion::json_string_error(value) {
        return Err(MapError::Invalid(text.to_string()));
    }
    if let Some(err) = value.get("error").filter(|err| err.is_object()) {
        let detail = crate::completion::error_object_detail(err)
            .unwrap_or_else(|| "vendor error".to_string());
        return Err(MapError::Invalid(detail));
    }
    Ok(())
}

/// Every signal on one Chat chunk, including `created`, `service_tier`,
/// and `metadata` when `choices` is empty. First-wins lives in [`decode`].
pub(super) fn decode_all(value: &Value) -> Result<Vec<IrStreamEvent>, MapError> {
    reject_bare_chat_error(value)?;
    let choices = value.get("choices").and_then(Value::as_array);
    let empty_choices = choices.map(|c| c.is_empty()).unwrap_or(true);
    if empty_choices && let Some(usage) = value.get("usage").filter(|v| v.is_object()) {
        let mut out = chat_chunk_fields(value);
        out.push(usage::from_chat(usage));
        out.extend(usage::chat_prediction_token_events(usage));
        return Ok(out);
    }

    let Some(choice) = choices.and_then(|c| c.first()) else {
        let mut out = chat_chunk_fields(value);
        if let Some(usage) = value.get("usage").filter(|v| v.is_object()) {
            out.push(usage::from_chat(usage));
            out.extend(usage::chat_prediction_token_events(usage));
        }
        return Ok(out);
    };

    let mut out = chat_chunk_fields(value);
    if let Some(calls) = choice
        .pointer("/delta/tool_calls")
        .and_then(Value::as_array)
    {
        for call in calls {
            check_index(call, "index", MAX_TOOL_CALL_INDEX, "tool call")?;
            out.extend(expand_tool_call(call, value)?);
        }
    } else if let Some(fc) = choice
        .pointer("/delta/function_call")
        .filter(|v| v.is_object())
    {
        out.extend(expand_tool_call(fc, value)?);
    }

    let delta = choice.get("delta");
    if let Some(text) = delta
        .and_then(|d| d.get("reasoning_content").or_else(|| d.get("reasoning")))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.push(IrStreamEvent::ReasoningDelta {
            text: text.to_string(),
        });
    }
    if let Some(signature) = delta
        .and_then(|d| d.get("reasoning_signature"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.push(IrStreamEvent::ReasoningSignature {
            signature: signature.to_string(),
        });
    }
    if let Some(content) = delta.and_then(|d| d.get("content")) {
        out.extend(content_events(content));
    }
    if let Some(anns) = delta
        .and_then(|d| d.get("annotations"))
        .and_then(Value::as_array)
    {
        for ann in anns {
            if ann.is_object() {
                out.push(IrStreamEvent::AnnotationAdded {
                    annotation: annotation_from_chat(ann),
                });
            }
        }
    }
    if let Some(text) = delta
        .and_then(|d| d.get("refusal"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.push(IrStreamEvent::RefusalDelta {
            text: text.to_string(),
        });
    }
    if let Some(audio) = delta.and_then(|d| d.get("audio")).filter(|v| v.is_object()) {
        if let Some(data) = str_field(audio, "data").filter(|s| !s.is_empty()) {
            out.push(IrStreamEvent::AudioDelta { data, format: None });
        }
        if let Some(text) = str_field(audio, "transcript").filter(|s| !s.is_empty()) {
            out.push(IrStreamEvent::AudioTranscriptDelta { text });
        }
        out.extend(audio_identity_events(audio));
    }
    if let Some(ev) = chat_logprobs_event(choice) {
        out.push(ev);
    }
    if let Some(reason) = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.push(IrStreamEvent::FinishReason {
            reason: map_finish(reason).to_string(),
            vendor: None,
        });
    }
    if let Some(usage) = value.get("usage").filter(|v| v.is_object()) {
        out.push(usage::from_chat(usage));
        out.extend(usage::chat_prediction_token_events(usage));
    }
    Ok(out)
}

/// Chat `logprobs.content` and `logprobs.refusal` stay separate.
/// A refusal-only array is not stored as content. Empty arrays are absent.
pub(super) fn chat_logprobs_event(choice: &Value) -> Option<IrStreamEvent> {
    let logprobs = choice.get("logprobs")?;
    let content = present_logprob_array(logprobs.get("content"));
    let refusal = present_logprob_array(logprobs.get("refusal"));
    if content.is_none() && refusal.is_none() {
        return None;
    }
    Some(IrStreamEvent::Logprobs {
        content: content.unwrap_or(Value::Null),
        refusal,
    })
}

fn present_logprob_array(value: Option<&Value>) -> Option<Value> {
    let items = value?.as_array()?;
    (!items.is_empty()).then(|| Value::Array(items.clone()))
}

pub(super) fn push_logprob_items(dst: &mut Vec<Value>, value: &Value) {
    match value {
        Value::Array(items) => dst.extend(items.iter().cloned()),
        Value::Null => {}
        other => dst.push(other.clone()),
    }
}

/// Content tokens, then refusal tokens, for dests that have one logprobs list.
pub(super) fn merged_logprob_items(content: &Value, refusal: &Option<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    push_logprob_items(&mut out, content);
    if let Some(refusal) = refusal {
        push_logprob_items(&mut out, refusal);
    }
    out
}

pub(super) fn chat_logprobs_value(content: &Value, refusal: &Option<Value>) -> Option<Value> {
    let mut logprobs = serde_json::Map::new();
    insert_logprob_field(&mut logprobs, "content", Some(content));
    insert_logprob_field(&mut logprobs, "refusal", refusal.as_ref());
    (!logprobs.is_empty()).then_some(Value::Object(logprobs))
}

fn insert_logprob_field(
    logprobs: &mut serde_json::Map<String, Value>,
    key: &str,
    value: Option<&Value>,
) {
    let Some(value) = value else {
        return;
    };
    if value.is_null() || value.as_array().is_some_and(|items| items.is_empty()) {
        return;
    }
    logprobs.insert(key.to_string(), value.clone());
}

pub(super) fn chat_image_url_part(media_type: &str, data: &str) -> Value {
    json!({
        "type": "image_url",
        "image_url": { "url": format!("data:{media_type};base64,{data}") }
    })
}

pub(super) fn content_events(content: &Value) -> Vec<IrStreamEvent> {
    if let Some(text) = content.as_str().filter(|s| !s.is_empty()) {
        return vec![IrStreamEvent::TextDelta {
            text: text.to_string(),
        }];
    }
    let Some(parts) = content.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut text = String::new();
    for part in parts {
        if let Some(piece) = part.as_str() {
            text.push_str(piece);
            continue;
        }
        if part.get("type").and_then(Value::as_str) == Some("image_url") {
            if !text.is_empty() {
                out.push(IrStreamEvent::TextDelta {
                    text: std::mem::take(&mut text),
                });
            }
            out.push(
                image_event_from_part(part).unwrap_or_else(|| super::protocol("image_url", part)),
            );
            continue;
        }
        let ty = part.get("type").and_then(Value::as_str);
        if (ty.is_none() || ty == Some("text"))
            && let Some(piece) = part.get("text").and_then(Value::as_str)
        {
            text.push_str(piece);
        }
    }
    if !text.is_empty() {
        out.push(IrStreamEvent::TextDelta { text });
    }
    out
}

fn image_event_from_part(part: &Value) -> Option<IrStreamEvent> {
    if part.get("type").and_then(Value::as_str) != Some("image_url") {
        return None;
    }
    let url = part.pointer("/image_url/url").and_then(Value::as_str)?;
    let rest = url.strip_prefix("data:")?;
    let (media_type, data) = rest.split_once(";base64,")?;
    if data.is_empty() || !media_type.to_ascii_lowercase().starts_with("image/") {
        return None;
    }
    Some(IrStreamEvent::ImageDelta {
        media_type: media_type.to_string(),
        data: data.to_string(),
    })
}

pub(super) fn flatten_content(content: &Value) -> Option<String> {
    if let Some(s) = content.as_str().filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    let arr = content.as_array()?;
    let mut out = String::new();
    for part in arr {
        if let Some(s) = part.as_str() {
            out.push_str(s);
            continue;
        }
        let ty = part.get("type").and_then(Value::as_str);
        if (ty.is_none() || ty == Some("text"))
            && let Some(s) = part.get("text").and_then(Value::as_str)
        {
            out.push_str(s);
        }
    }
    (!out.is_empty()).then_some(out)
}

pub(crate) fn map_finish(reason: &str) -> &str {
    match reason {
        "eos" => "stop",
        "function_call" => "tool_calls",
        "content_filter" | "content-filter" => "content_filter",
        other => other,
    }
}

pub(super) fn encode_finish(reason: &str) -> &str {
    match reason {
        "max_tokens" | "model_context_window_exceeded" => "length",
        "failed" | "cancelled" | "canceled" | "end_turn" | "stop_sequence" | "pause_turn" => "stop",
        // Chat has no malformed-call token. `content_filter` is a legal
        // finish_reason and does not promote an open tool to `tool_calls`.
        "malformed_function_call" => "content_filter",
        other => other,
    }
}

/// Dest Chat finish once a tool call has been opened.
///
/// Only a real `stop` or Messages `end_turn` becomes `tool_calls`.
/// `failed`, `cancelled`, `canceled`, `pause_turn`, and `stop_sequence`
/// stay on [`encode_finish`], so a cut-off call is not executed.
pub(super) fn finish_after_tool(reason: &str, saw_tool: bool) -> String {
    if saw_tool && matches!(reason, "stop" | "end_turn") {
        "tool_calls".to_string()
    } else {
        encode_finish(reason).to_string()
    }
}

pub(super) fn annotation_url(ann: &Value) -> Option<&str> {
    ann.pointer("/url_citation/url")
        .or_else(|| ann.get("url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(super) fn annotation_title(ann: &Value) -> Option<&str> {
    ann.pointer("/url_citation/title")
        .or_else(|| ann.get("title"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(super) fn annotation_from_chat(ann: &Value) -> Value {
    if ann.get("type").and_then(Value::as_str) != Some("url_citation") {
        return ann.clone();
    }
    let Some(cit) = ann.get("url_citation") else {
        return ann.clone();
    };
    let mut out = json!({ "type": "url_citation" });
    for key in ["start_index", "end_index", "title", "url"] {
        if let Some(value) = cit.get(key) {
            out[key] = value.clone();
        }
    }
    out
}

pub(super) fn annotation_to_chat(ann: &Value) -> Value {
    if ann.get("type").and_then(Value::as_str) != Some("url_citation")
        || ann.get("url_citation").is_some()
    {
        return ann.clone();
    }
    json!({
        "type": "url_citation",
        "url_citation": {
            "start_index": ann.get("start_index").cloned().unwrap_or(json!(0)),
            "end_index": ann.get("end_index").cloned().unwrap_or(json!(0)),
            "title": ann.get("title").cloned().unwrap_or(json!("")),
            "url": ann.get("url").cloned().unwrap_or(json!("")),
        }
    })
}

fn function_body(call: &Value) -> &Value {
    call.get("function").unwrap_or(call)
}

pub(super) fn tool_call_index(call: &Value) -> u32 {
    call.get("index")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

fn protocol_chunk(chunk: &Value) -> Vec<IrStreamEvent> {
    vec![IrStreamEvent::Protocol {
        item_type: "chunk".into(),
        payload: chunk.clone(),
    }]
}

/// `type: custom`, or a continuation that only carries `custom`.
fn is_custom_tool_call(call: &Value) -> bool {
    match call.get("type").and_then(Value::as_str) {
        Some("custom") => true,
        Some(_) => false,
        None => call.get("custom").is_some() && call.get("function").is_none(),
    }
}

fn expand_custom_tool_call(call: &Value, chunk: &Value) -> Result<Vec<IrStreamEvent>, MapError> {
    if str_field(call, "id").is_some_and(|id| id.trim().is_empty()) {
        return Err(MapError::Invalid("tool call id is empty".into()));
    }
    let custom = call.get("custom").unwrap_or(call);
    let id = str_field(call, "id").unwrap_or_default();
    let name = str_field(custom, "name").unwrap_or_default();
    let input = super::json_text_field(custom, "input")?;
    let index = tool_call_index(call);
    let mut out = Vec::new();
    if !id.is_empty() || !name.is_empty() {
        out.push(IrStreamEvent::CustomToolCallStart { id, name, index });
    }
    if let Some(delta) = input {
        out.push(IrStreamEvent::CustomToolCallInputDelta { delta, index });
    }
    if out.is_empty() {
        Ok(protocol_chunk(chunk))
    } else {
        Ok(out)
    }
}

/// Expand one Chat `tool_calls[]` entry into Start and/or ArgDelta.
///
/// Number, boolean, and null `arguments` / `custom.input` are
/// [`MapError::Invalid`]. An unknown `type` stays `Protocol`.
pub(super) fn expand_tool_call(
    call: &Value,
    chunk: &Value,
) -> Result<Vec<IrStreamEvent>, MapError> {
    if str_field(call, "id").is_some_and(|id| id.trim().is_empty()) {
        return Err(MapError::Invalid("tool call id is empty".into()));
    }
    if is_custom_tool_call(call) {
        return expand_custom_tool_call(call, chunk);
    }
    if let Some(ty) = call.get("type").and_then(Value::as_str)
        && ty != "function"
    {
        return Ok(protocol_chunk(chunk));
    }
    let func = function_body(call);
    let id = str_field(call, "id").unwrap_or_default();
    let name = str_field(func, "name").unwrap_or_default();
    let args = super::json_text_field(func, "arguments")?;
    let index = tool_call_index(call);
    let mut out = Vec::new();
    if !id.is_empty() || !name.is_empty() {
        out.push(IrStreamEvent::ToolCallStart {
            id,
            name,
            thought_signature: None,
            index,
        });
    }
    if let Some(delta) = args {
        out.push(IrStreamEvent::ToolCallArgDelta { delta, index });
    }
    if out.is_empty() {
        Ok(protocol_chunk(chunk))
    } else {
        Ok(out)
    }
}

/// `id` or `name` together with a non-empty `arguments` string.
///
/// Non-function types stay on the Protocol path. Empty `arguments` is a start.
fn call_bundles_arguments(call: &Value) -> bool {
    if let Some(ty) = call.get("type").and_then(Value::as_str)
        && ty != "function"
    {
        return false;
    }
    let func = function_body(call);
    let started = str_field(call, "id").is_some() || str_field(func, "name").is_some();
    let args = super::json_text_field(func, "arguments")
        .ok()
        .flatten()
        .is_some();
    started && args
}

fn singular_media_limit() -> MapError {
    MapError::Invalid(
        "decode_stream_event cannot represent every event in this Chat chunk; use decode_stream_events"
            .into(),
    )
}

pub(super) fn singular_tool_limit() -> MapError {
    MapError::Invalid(
        "decode_stream_event cannot represent multiple Chat tool calls or a call that includes arguments; use decode_stream_events"
            .into(),
    )
}

fn decode_tool_call(call: &Value, chunk: &Value) -> IrStreamEvent {
    let keep = || IrStreamEvent::Protocol {
        item_type: "chunk".into(),
        payload: chunk.clone(),
    };
    if let Some(ty) = call.get("type").and_then(Value::as_str)
        && ty != "function"
    {
        return keep();
    }
    let func = function_body(call);
    let id = str_field(call, "id");
    let name = str_field(func, "name");
    let args = super::json_text_field(func, "arguments").ok().flatten();
    let index = tool_call_index(call);
    if id.is_some() || name.is_some() {
        return IrStreamEvent::ToolCallStart {
            id: id.unwrap_or_default(),
            name: name.unwrap_or_default(),
            thought_signature: None,
            index,
        };
    }
    match args {
        Some(delta) => IrStreamEvent::ToolCallArgDelta { delta, index },
        None => keep(),
    }
}

fn chat_chunk_fields(value: &Value) -> Vec<IrStreamEvent> {
    let mut out = Vec::new();
    if let Some(ev) = completion_id_event(value) {
        out.push(ev);
    }
    if let Some(tier) = value
        .get("service_tier")
        .and_then(Value::as_str)
        .filter(|tier| !tier.is_empty())
    {
        out.push(IrStreamEvent::ServiceTier {
            tier: tier.to_string(),
        });
    }
    if let Some(ev) = system_fingerprint_event(value) {
        out.push(ev);
    }
    if let Some(unix) = value.get("created").and_then(Value::as_i64) {
        out.push(IrStreamEvent::Created { unix });
    }
    if let Some(obj) = value.get("metadata").and_then(Value::as_object) {
        let metadata: std::collections::BTreeMap<String, String> = obj
            .iter()
            .filter_map(|(key, item)| item.as_str().map(|text| (key.clone(), text.to_string())))
            .collect();
        if !metadata.is_empty() {
            out.push(IrStreamEvent::Metadata { metadata });
        }
    }
    if let Some(ev) = super::complete::moderation_event(value) {
        out.push(ev);
    }
    out
}

pub(super) fn completion_id_event(value: &Value) -> Option<IrStreamEvent> {
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())?;
    Some(IrStreamEvent::Protocol {
        item_type: "chat_completion_id".into(),
        payload: json!(id),
    })
}

pub(super) fn system_fingerprint_event(value: &Value) -> Option<IrStreamEvent> {
    let fingerprint = value
        .get("system_fingerprint")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())?;
    Some(IrStreamEvent::Protocol {
        item_type: "system_fingerprint".into(),
        payload: json!(fingerprint),
    })
}

pub(super) fn audio_identity_events(audio: &Value) -> Vec<IrStreamEvent> {
    let mut out = Vec::new();
    if let Some(id) = str_field(audio, "id").filter(|id| !id.is_empty()) {
        out.push(IrStreamEvent::Protocol {
            item_type: "chat_audio_id".into(),
            payload: json!(id),
        });
    }
    if let Some(expires) = audio
        .get("expires_at")
        .filter(|expires| expires.is_number())
    {
        out.push(IrStreamEvent::Protocol {
            item_type: "chat_audio_expires".into(),
            payload: expires.clone(),
        });
    }
    out
}

pub(super) fn encode(ev: &IrStreamEvent) -> Result<RawSse, MapError> {
    let data = match ev {
        IrStreamEvent::TextDelta { text } => json!({
            "choices": [{ "index": 0, "delta": { "content": text } }]
        }),
        IrStreamEvent::RefusalDelta { text } => json!({
            "choices": [{ "index": 0, "delta": { "refusal": text } }]
        }),
        IrStreamEvent::ReasoningDelta { text } => json!({
            "choices": [{ "index": 0, "delta": { "reasoning_content": text } }]
        }),
        IrStreamEvent::ReasoningSignature { signature } => json!({
            "choices": [{ "index": 0, "delta": { "reasoning_signature": signature } }]
        }),
        IrStreamEvent::ToolCallStart {
            id, name, index, ..
        } => json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": index,
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": "" }
                    }]
                }
            }]
        }),
        IrStreamEvent::ToolCallArgDelta { delta, index } => json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": index,
                        "function": { "arguments": delta }
                    }]
                }
            }]
        }),
        IrStreamEvent::ToolCallEnd => json!({
            "choices": [{ "index": 0, "delta": {} }]
        }),
        IrStreamEvent::AnnotationAdded { annotation } => json!({
            "choices": [{
                "index": 0,
                "delta": { "annotations": [annotation_to_chat(annotation)] }
            }]
        }),
        IrStreamEvent::AudioDelta { data, .. } => json!({
            "choices": [{ "index": 0, "delta": { "audio": { "data": data } } }]
        }),
        IrStreamEvent::Protocol { item_type, payload } if item_type == "chat_audio_id" => json!({
            "choices": [{ "index": 0, "delta": { "audio": { "id": payload } } }]
        }),
        IrStreamEvent::Protocol { item_type, payload } if item_type == "chat_audio_expires" => {
            json!({
                "choices": [{ "index": 0, "delta": { "audio": { "expires_at": payload } } }]
            })
        }
        IrStreamEvent::ImageDelta { media_type, data } => json!({
            "choices": [{
                "index": 0,
                "delta": { "content": [chat_image_url_part(media_type, data)] }
            }]
        }),
        IrStreamEvent::AudioTranscriptDelta { text } => json!({
            "choices": [{ "index": 0, "delta": { "audio": { "transcript": text } } }]
        }),
        IrStreamEvent::CustomToolCallStart { id, name, index } => json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": index,
                        "id": id,
                        "type": "custom",
                        "custom": { "name": name, "input": "" }
                    }]
                }
            }]
        }),
        IrStreamEvent::CustomToolCallInputDelta { delta, index } => json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": index,
                        "type": "custom",
                        "custom": { "input": delta }
                    }]
                }
            }]
        }),
        IrStreamEvent::Logprobs { content, refusal } => {
            let mut choice = json!({
                "index": 0,
                "delta": {},
            });
            if let Some(logprobs) = chat_logprobs_value(content, refusal) {
                choice["logprobs"] = logprobs;
            }
            json!({ "choices": [choice] })
        }
        IrStreamEvent::Created { unix } => json!({
            "created": unix,
            "choices": []
        }),
        IrStreamEvent::ServiceTier { tier } => json!({
            "service_tier": tier,
            "choices": []
        }),
        IrStreamEvent::Metadata { metadata } => json!({
            "metadata": metadata,
            "choices": []
        }),
        IrStreamEvent::Moderation { input, output } => {
            let mut moderation = serde_json::Map::new();
            if let Some(input) = input {
                moderation.insert("input".into(), input.clone());
            }
            if let Some(output) = output {
                moderation.insert("output".into(), output.clone());
            }
            json!({
                "moderation": moderation,
                "choices": []
            })
        }
        IrStreamEvent::Usage {
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            audio_tokens,
            completion_audio_tokens,
            inference_geo: _,
        } => usage::encode_chat(
            *prompt_tokens,
            *completion_tokens,
            *cache_read_tokens,
            *cache_write_tokens,
            *reasoning_tokens,
            *audio_tokens,
            *completion_audio_tokens,
        ),
        IrStreamEvent::FinishReason { reason, .. } => json!({
            "choices": [{ "index": 0, "delta": {}, "finish_reason": encode_finish(reason) }]
        }),
        IrStreamEvent::Diagnostics { .. }
        | IrStreamEvent::Container { .. }
        | IrStreamEvent::ContextManagement { .. }
        | IrStreamEvent::StopSequence { .. }
        | IrStreamEvent::SearchEntryPoint { .. }
        | IrStreamEvent::ToolCallSignature { .. }
        | IrStreamEvent::OpenToolCall { .. }
        | IrStreamEvent::WebSearchQueries { .. } => {
            return Err(super::stream_cannot_encode("chat-completions", ev));
        }
        IrStreamEvent::Done => {
            return Ok(RawSse {
                event: None,
                data: "[DONE]".into(),
            });
        }
        IrStreamEvent::Protocol { item_type, payload }
            if item_type == "system_fingerprint"
                && payload.as_str().is_some_and(|text| !text.trim().is_empty()) =>
        {
            json!({
                "system_fingerprint": payload.as_str().unwrap_or_default(),
                "choices": []
            })
        }
        IrStreamEvent::Protocol { .. } | IrStreamEvent::Unknown { .. } => {
            return Err(MapError::Invalid(
                "protocol/unknown events are encoded at the stream root".into(),
            ));
        }
    };
    Ok(RawSse {
        event: None,
        data: data.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::super::{RawSse, decode_stream_events};
    use crate::ir::IrStreamEvent;
    use crate::map::MapError;
    use wiremux_auth::Wire;

    fn profile() -> wiremux_auth::ResolvedProfile {
        wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "c"
wire = "chat-completions"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("profile")
    }

    fn decode(data: &str) -> Vec<IrStreamEvent> {
        decode_stream_events(
            Wire::ChatCompletions,
            &RawSse {
                event: None,
                data: data.into(),
            },
            &profile(),
        )
        .expect("decode")
    }

    #[test]
    fn chat_empty_choices_keep_created_tier_and_metadata() {
        let events = decode(
            r#"{"choices":[],"created":1700000000,"service_tier":"default","metadata":{"user":"ada"},"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}}"#,
        );
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::Created { unix: 1700000000 })),
            "{events:?}"
        );
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ServiceTier { tier } if tier == "default"
            )),
            "{events:?}"
        );
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::Metadata { metadata } if metadata.get("user").map(String::as_str) == Some("ada"))),
            "{events:?}"
        );
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Usage {
                    prompt_tokens: 1,
                    completion_tokens: 2,
                    ..
                }
            )),
            "{events:?}"
        );

        let created_only = decode(r#"{"choices":[],"created":1700000000}"#);
        assert!(
            created_only
                .iter()
                .any(|ev| matches!(ev, IrStreamEvent::Created { unix: 1700000000 })),
            "{created_only:?}"
        );

        let fingerprint = decode(r#"{"choices":[],"system_fingerprint":"fp_test"}"#);
        assert!(
            fingerprint.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::Protocol { item_type, payload }
                    if item_type == "system_fingerprint" && payload.as_str() == Some("fp_test")
            )),
            "an empty choices array must keep system_fingerprint, got {fingerprint:?}"
        );
    }

    #[test]
    fn decode_stream_events_rejects_empty_chat_error_object() {
        let profile = profile();
        for data in [
            r#"{"error":{}}"#,
            r#"{"id":"chatcmpl-1","created":1700000000,"error":{"type":"error"}}"#,
        ] {
            let err = decode_stream_events(
                Wire::ChatCompletions,
                &RawSse {
                    event: None,
                    data: data.into(),
                },
                &profile,
            )
            .expect_err("id and created must not hide an empty error");
            match err {
                MapError::Invalid(text) => {
                    assert!(text.contains("vendor error"), "{data}: {text}");
                }
                other => panic!("expected Invalid, got {other}"),
            }
        }
    }
}
