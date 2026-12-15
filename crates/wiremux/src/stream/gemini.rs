//! Gemini generateContent SSE (`data:` JSON chunks).

use serde_json::{Value, json};

use crate::ir::IrStreamEvent;
use crate::map::MapError;

use super::usage;
use super::{RawSse, str_field};

pub(super) fn decode(value: &Value) -> Result<Option<IrStreamEvent>, MapError> {
    let candidate = value
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|items| items.first());
    // blockReason stays a finish when there is no candidate. An error
    // object still wins when a candidate shell has no visible part.
    if candidate.is_none()
        && let Some(reason) = value
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        return Ok(Some(IrStreamEvent::FinishReason {
            reason: map_block(reason),
            vendor: Some(reason.to_string()),
        }));
    }
    let visible = candidate.is_some_and(crate::completion::candidate_visible);
    if !visible && let Some(detail) = gemini_error_detail(value) {
        return Err(MapError::HardError {
            path: "error".into(),
            detail,
        });
    }

    if let Some(ev) = usage_from_chunk(value)
        && value
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
            .is_none_or(|p| p.is_empty())
        && value
            .pointer("/candidates/0/finishReason")
            .and_then(Value::as_str)
            .is_none()
    {
        return Ok(Some(ev));
    }

    let Some(candidate) = value
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
    else {
        if let Some(ev) = usage_from_chunk(value) {
            return Ok(Some(ev));
        }
        return Ok(None);
    };

    if let Some(parts) = candidate
        .pointer("/content/parts")
        .and_then(Value::as_array)
    {
        for part in parts {
            if part.get("thought").and_then(Value::as_bool) == Some(true)
                && let Some(text) = part
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                return Ok(Some(IrStreamEvent::ReasoningDelta {
                    text: text.to_string(),
                }));
            }
            if let Some(sig) = part
                .get("thoughtSignature")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                && part.get("functionCall").is_none()
            {
                return Ok(Some(IrStreamEvent::ReasoningSignature {
                    signature: sig.to_string(),
                }));
            }
            if let Some(fc) = part.get("functionCall") {
                let name = str_field(fc, "name").unwrap_or_default();
                let thought_signature = part
                    .get("thoughtSignature")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let visible = crate::completion::gemini_function_call_visible(fc);
                // Singular decode has no call sequence. An id with no args
                // is OpenToolCall. An id with args is Invalid and names
                // decode_stream_events, not ToolCallStart. A missing part
                // index stays 0. A written part index is that slot.
                // Arguments win when the chunk also has a signature.
                if gemini_name_missing(&name)
                    && gemini_real_call_id(fc).is_none()
                    && (visible || thought_signature.is_some())
                {
                    let index = written_part_index(part)?.unwrap_or(0);
                    if let Some(args) = gemini_nonempty_args(fc) {
                        return Ok(Some(IrStreamEvent::ToolCallArgDelta {
                            delta: args.to_string(),
                            index,
                        }));
                    }
                    if let Some(signature) = thought_signature {
                        return Ok(Some(IrStreamEvent::ToolCallSignature { signature, index }));
                    }
                } else if gemini_name_missing(&name)
                    && let Some(id) = gemini_real_call_id(fc)
                {
                    if gemini_nonempty_args(fc).is_some() {
                        return Err(MapError::Invalid(
                            "decode_stream_event cannot represent an id-only Gemini functionCall that includes arguments; use decode_stream_events".into(),
                        ));
                    }
                    return Ok(Some(IrStreamEvent::OpenToolCall {
                        name: String::new(),
                        id: id.to_string(),
                        index: 0,
                    }));
                } else if visible {
                    return Ok(Some(IrStreamEvent::ToolCallStart {
                        id: gemini_call_id(fc, &name, 0)?,
                        name,
                        thought_signature,
                        index: 0,
                    }));
                }
            }
            if let Some(ev) = inline_data_event(part) {
                return Ok(Some(ev));
            }
            if let Some(text) = part
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Ok(Some(IrStreamEvent::TextDelta {
                    text: text.to_string(),
                }));
            }
        }
    }

    if let Some(chunks) = candidate
        .pointer("/groundingMetadata/groundingChunks")
        .and_then(Value::as_array)
    {
        let supports = candidate
            .pointer("/groundingMetadata/groundingSupports")
            .and_then(Value::as_array);
        for (idx, chunk) in chunks.iter().enumerate() {
            if let Some(mut annotation) = annotation_from_grounding_chunk(chunk) {
                if let Some(supports) = supports {
                    apply_grounding_support(&mut annotation, idx, supports);
                }
                return Ok(Some(IrStreamEvent::AnnotationAdded { annotation }));
            }
        }
    }

    if let Some(annotation) = first_citation_annotation(candidate) {
        return Ok(Some(IrStreamEvent::AnnotationAdded { annotation }));
    }

    if let Some(attrs) = candidate
        .get("groundingAttributions")
        .and_then(Value::as_array)
    {
        for attr in attrs {
            if let Some(annotation) = annotation_from_grounding_chunk(attr) {
                return Ok(Some(IrStreamEvent::AnnotationAdded { annotation }));
            }
        }
    }

    if let Some(content) = candidate
        .get("logprobsResult")
        .and_then(logprobs_from_result)
    {
        return Ok(Some(IrStreamEvent::Logprobs {
            content,
            refusal: None,
        }));
    }

    if let Some(reason) = candidate
        .get("finishReason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(IrStreamEvent::FinishReason {
            reason: map_finish(reason, candidate_has_function_call(candidate)),
            vendor: Some(reason.to_string()),
        }));
    }

    if let Some(text) = candidate
        .get("finishMessage")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(IrStreamEvent::RefusalDelta {
            text: text.to_string(),
        }));
    }

    if let Some(ev) = usage_from_chunk(value) {
        return Ok(Some(ev));
    }
    if let Some(ev) = search_entry_from_value(value) {
        return Ok(Some(ev));
    }
    Ok(None)
}

pub(super) fn service_tier_from_chunk(value: &Value) -> Option<IrStreamEvent> {
    let usage = value.get("usageMetadata").filter(|v| v.is_object())?;
    crate::map::gemini_decode_service_tier(usage).map(|tier| IrStreamEvent::ServiceTier { tier })
}

pub(super) fn usage_from_chunk(value: &Value) -> Option<IrStreamEvent> {
    if let Some(usage) = value.get("usageMetadata").filter(|v| v.is_object()) {
        return Some(usage::from_gemini(usage));
    }
    let n = value
        .pointer("/candidates/0/tokenCount")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)?;
    let completion = u32::try_from(n).unwrap_or(u32::MAX);
    Some(IrStreamEvent::Usage {
        prompt_tokens: 0,
        completion_tokens: completion,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        audio_tokens: 0,
        completion_audio_tokens: 0,
        inference_geo: None,
    })
}

fn candidate_has_function_call(candidate: &Value) -> bool {
    candidate
        .pointer("/content/parts")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts.iter().any(|p| {
                p.get("functionCall")
                    .is_some_and(crate::completion::gemini_function_call_visible)
            })
        })
}

pub(super) fn inline_data_event(part: &Value) -> Option<IrStreamEvent> {
    let inline = part.get("inlineData")?;
    let mime = str_field(inline, "mimeType").unwrap_or_default();
    let data = str_field(inline, "data").filter(|s| !s.is_empty())?;
    let mime_l = mime.to_ascii_lowercase();
    if mime_l.starts_with("audio/") {
        return Some(IrStreamEvent::AudioDelta { data, format: None });
    }
    if mime_l.starts_with("image/") {
        return Some(IrStreamEvent::ImageDelta {
            media_type: mime,
            data,
        });
    }
    None
}

pub(crate) fn gemini_call_id(fc: &Value, name: &str, seq: usize) -> Result<String, MapError> {
    match fc.get("id") {
        Some(Value::String(id)) if id.trim().is_empty() => {
            Err(MapError::Invalid("functionCall id is empty".into()))
        }
        Some(Value::String(id)) => Ok(id.clone()),
        _ => Ok(format!("{name}#{seq}")),
    }
}

/// Part-level continuation slot. Absent means the caller keeps `seq - 1`.
/// A call id does not use this number.
pub(super) fn written_part_index(part: &Value) -> Result<Option<u32>, MapError> {
    if part.get("index").is_none() {
        return Ok(None);
    }
    super::check_index(part, "index", super::MAX_TOOL_CALL_INDEX, "tool call")?;
    Ok(part
        .get("index")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok()))
}

pub(super) fn gemini_real_call_id(fc: &Value) -> Option<&str> {
    fc.get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
}

/// Args that belong on a tool call. An empty object is not a fragment.
pub(super) fn gemini_nonempty_args(fc: &Value) -> Option<&Value> {
    fc.get("args")
        .filter(|args| args.as_object().is_none_or(|map| !map.is_empty()) && !args.is_null())
}

pub(super) fn gemini_name_missing(name: &str) -> bool {
    name.trim().is_empty()
}

pub(super) fn map_finish(reason: &str, has_function_call: bool) -> String {
    match reason {
        "STOP" if has_function_call => "tool_calls",
        "STOP" => "stop",
        "MAX_TOKENS" => "max_tokens",
        "SAFETY" | "RECITATION" | "OTHER" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
        | "IMAGE_SAFETY" | "LANGUAGE" => "content_filter",
        "MALFORMED_FUNCTION_CALL" => "malformed_function_call",
        other if other.eq_ignore_ascii_case("stop") => "stop",
        other => return other.to_string(),
    }
    .to_string()
}

fn gemini_error_detail(value: &Value) -> Option<String> {
    if let Some(text) = crate::completion::json_string_error(value) {
        return Some(text.to_string());
    }
    let err = value.get("error").filter(|item| item.is_object())?;
    Some(crate::completion::error_object_detail(err).unwrap_or_else(|| "vendor error".to_string()))
}

pub(super) fn map_block(reason: &str) -> String {
    let mapped = map_finish(reason, false);
    let preserved_unknown = mapped == reason && !reason.eq_ignore_ascii_case("stop");
    if preserved_unknown || (mapped == "stop" && !reason.eq_ignore_ascii_case("stop")) {
        return "content_filter".to_string();
    }
    mapped
}

pub(super) fn encode(ev: &IrStreamEvent) -> Result<RawSse, MapError> {
    let data = match ev {
        IrStreamEvent::TextDelta { text } | IrStreamEvent::AudioTranscriptDelta { text } => json!({
            "candidates": [{
                "content": { "role": "model", "parts": [{ "text": text }] }
            }]
        }),
        IrStreamEvent::RefusalDelta { text } => json!({
            "candidates": [{ "finishMessage": text }]
        }),
        IrStreamEvent::ReasoningDelta { text } => json!({
            "candidates": [{
                "content": { "role": "model", "parts": [{ "text": text, "thought": true }] }
            }]
        }),
        IrStreamEvent::ReasoningSignature { signature } => json!({
            "candidates": [{
                "content": { "role": "model", "parts": [{ "thoughtSignature": signature }] }
            }]
        }),
        IrStreamEvent::ToolCallStart {
            id,
            name,
            thought_signature,
            ..
        } => {
            let mut function_call = json!({ "name": name, "args": {} });
            if !id.is_empty() {
                function_call["id"] = json!(id);
            }
            let mut part = json!({ "functionCall": function_call });
            if let Some(sig) = thought_signature.as_deref().filter(|s| !s.is_empty()) {
                part["thoughtSignature"] = json!(sig);
            }
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [part]
                    }
                }]
            })
        }
        IrStreamEvent::CustomToolCallStart { id, name, .. } => {
            let mut function_call = json!({ "name": name, "args": {} });
            if !id.is_empty() {
                function_call["id"] = json!(id);
            }
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "functionCall": function_call }]
                    }
                }]
            })
        }
        IrStreamEvent::AnnotationAdded { annotation } => json!({
            "candidates": [{
                "groundingMetadata": {
                    "groundingChunks": [grounding_chunk_from_annotation(annotation)],
                    "groundingSupports": [grounding_support_from_annotation(annotation, 0)]
                }
            }]
        }),
        IrStreamEvent::SearchEntryPoint { rendered_content } => json!({
            "candidates": [{
                "groundingMetadata": {
                    "searchEntryPoint": { "renderedContent": rendered_content }
                }
            }]
        }),
        IrStreamEvent::WebSearchQueries { queries } => json!({
            "candidates": [{
                "groundingMetadata": {
                    "webSearchQueries": queries
                }
            }]
        }),
        IrStreamEvent::OpenToolCall { id, .. } => {
            // The name key stays absent. A present name starts another call.
            let function_call = if id.is_empty() {
                json!({})
            } else {
                json!({ "id": id })
            };
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "functionCall": function_call }]
                    }
                }]
            })
        }
        IrStreamEvent::AudioDelta { data, .. } => json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "inlineData": { "mimeType": "audio/mpeg", "data": data }
                    }]
                }
            }]
        }),
        IrStreamEvent::ImageDelta { media_type, data } => json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "inlineData": { "mimeType": media_type, "data": data }
                    }]
                }
            }]
        }),
        IrStreamEvent::Logprobs { content, refusal } => {
            let merged = Value::Array(super::chat::merged_logprob_items(content, refusal));
            json!({
                "candidates": [{ "logprobsResult": logprobs_to_result(&merged) }]
            })
        }
        IrStreamEvent::ServiceTier { tier } => match crate::map::gemini_service_tier(tier) {
            Some((mapped, _)) => json!({ "usageMetadata": { "serviceTier": mapped } }),
            None => return Err(super::stream_cannot_encode("gemini", ev)),
        },
        IrStreamEvent::Created { .. }
        | IrStreamEvent::Metadata { .. }
        | IrStreamEvent::Moderation { .. } => {
            return Err(super::stream_cannot_encode("gemini", ev));
        }
        IrStreamEvent::ToolCallSignature { signature, index } => json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "index": index,
                        "functionCall": { "name": "" },
                        "thoughtSignature": signature
                    }]
                }
            }]
        }),
        IrStreamEvent::ToolCallArgDelta { delta, .. } => {
            let args: Value = serde_json::from_str(delta).unwrap_or_else(|_| json!({}));
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "functionCall": { "name": "", "args": args } }]
                    }
                }]
            })
        }
        IrStreamEvent::CustomToolCallInputDelta { delta, .. } => {
            let args = crate::map::response_custom_tool_input(delta);
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "functionCall": { "name": "", "args": args } }]
                    }
                }]
            })
        }
        IrStreamEvent::ToolCallEnd => json!({
            "candidates": [{ "content": { "role": "model", "parts": [] } }]
        }),
        IrStreamEvent::Usage {
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            reasoning_tokens,
            audio_tokens,
            completion_audio_tokens,
            ..
        } => usage::encode_gemini(
            *prompt_tokens,
            *completion_tokens,
            *cache_read_tokens,
            *reasoning_tokens,
            *audio_tokens,
            *completion_audio_tokens,
        ),
        IrStreamEvent::FinishReason { reason, vendor } => json!({
            "candidates": [{ "finishReason": finish_token(reason, vendor.as_deref()) }]
        }),
        IrStreamEvent::Diagnostics { .. }
        | IrStreamEvent::Container { .. }
        | IrStreamEvent::ContextManagement { .. }
        | IrStreamEvent::StopSequence { .. } => {
            return Err(super::stream_cannot_encode("gemini", ev));
        }
        IrStreamEvent::Done => {
            return Ok(RawSse {
                event: None,
                data: "[DONE]".into(),
            });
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

pub(super) fn logprobs_from_result(result: &Value) -> Option<Value> {
    let chosen = result.get("chosenCandidates").and_then(Value::as_array)?;
    if chosen.is_empty() {
        return None;
    }
    let tops = result.get("topCandidates").and_then(Value::as_array);
    let mut content = Vec::with_capacity(chosen.len());
    for (i, cand) in chosen.iter().enumerate() {
        let mut item = chat_token_from_gemini(cand);
        if let Some(top) = tops.and_then(|t| t.get(i)) {
            let alts = top
                .get("candidates")
                .and_then(Value::as_array)
                .map(|arr| Value::Array(arr.iter().map(chat_token_from_gemini).collect()))
                .unwrap_or_else(|| json!([]));
            item["top_logprobs"] = alts;
        }
        content.push(item);
    }
    Some(Value::Array(content))
}

pub(super) fn logprobs_to_result(content: &Value) -> Value {
    let mut chosen = Vec::new();
    let mut tops = Vec::new();
    if let Some(arr) = content.as_array() {
        for item in arr {
            chosen.push(gemini_token_from_chat(item));
            let candidates = item
                .get("top_logprobs")
                .and_then(Value::as_array)
                .map(|alts| alts.iter().map(gemini_token_from_chat).collect::<Vec<_>>())
                .unwrap_or_default();
            tops.push(json!({ "candidates": candidates }));
        }
    }
    json!({
        "chosenCandidates": chosen,
        "topCandidates": tops,
    })
}

fn chat_token_from_gemini(cand: &Value) -> Value {
    let token = cand.get("token").and_then(Value::as_str).unwrap_or("");
    let mut item = json!({
        "token": token,
        "bytes": token.as_bytes(),
    });
    if let Some(lp) = cand.get("logProbability") {
        item["logprob"] = lp.clone();
    }
    item
}

fn gemini_token_from_chat(item: &Value) -> Value {
    let mut cand = json!({});
    if let Some(token) = item.get("token") {
        cand["token"] = token.clone();
    }
    if let Some(lp) = item.get("logprob") {
        cand["logProbability"] = lp.clone();
    }
    cand
}

const CITATION_LIST_POINTERS: &[&str] = &[
    "/citationMetadata/citations",
    "/citationMetadata/citationSources",
    "/urlContextMetadata/urlMetadata",
];

pub(super) fn first_citation_annotation(candidate: &Value) -> Option<Value> {
    citation_annotations(candidate).next()
}

pub(super) fn citation_annotations(candidate: &Value) -> impl Iterator<Item = Value> + '_ {
    CITATION_LIST_POINTERS.iter().flat_map(|pointer| {
        let from_url_context = *pointer == "/urlContextMetadata/urlMetadata";
        let from_citation = pointer.starts_with("/citationMetadata/");
        candidate
            .pointer(pointer)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(move |cite| {
                let mut annotation = annotation_from_citation(cite)?;
                if from_url_context {
                    annotation["url_context"] = json!(true);
                }
                if from_citation {
                    annotation["citation_metadata"] = json!(true);
                }
                Some(annotation)
            })
    })
}

pub(super) fn annotation_from_citation(cite: &Value) -> Option<Value> {
    let url = cite
        .get("uri")
        .or_else(|| cite.get("url"))
        .or_else(|| cite.get("retrievedUrl"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let mut out = json!({ "type": "url_citation", "url": url });
    if let Some(title) = cite
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out["title"] = json!(title);
    }
    apply_citation_span(&mut out, cite.get("startIndex"), cite.get("endIndex"));
    Some(out)
}

fn apply_citation_span(out: &mut Value, start: Option<&Value>, end: Option<&Value>) {
    if let Some(start) = start.filter(|v| v.is_number()) {
        out["start_index"] = start.clone();
    }
    if let Some(end) = end.filter(|v| v.is_number()) {
        out["end_index"] = end.clone();
    }
}

pub(super) fn apply_grounding_support(
    annotation: &mut Value,
    chunk_index: usize,
    supports: &[Value],
) {
    let idx = u64::try_from(chunk_index).ok();
    for support in supports {
        let matches = support
            .get("groundingChunkIndices")
            .and_then(Value::as_array)
            .is_some_and(|indices| {
                indices
                    .iter()
                    .any(|v| idx.is_some_and(|i| v.as_u64() == Some(i)))
            });
        if !matches {
            continue;
        }
        apply_citation_span(
            annotation,
            support.pointer("/segment/startIndex"),
            support.pointer("/segment/endIndex"),
        );
        if let Some(text) = support
            .pointer("/segment/text")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        {
            annotation["segment_text"] = json!(text);
        }
        break;
    }
}

pub(super) fn search_entry_from_value(value: &Value) -> Option<IrStreamEvent> {
    let rendered_content = value
        .pointer("/candidates/0/groundingMetadata/searchEntryPoint/renderedContent")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    Some(IrStreamEvent::SearchEntryPoint { rendered_content })
}

pub(super) fn web_search_queries_from_value(value: &Value) -> Option<IrStreamEvent> {
    let items = value
        .pointer("/candidates/0/groundingMetadata/webSearchQueries")
        .and_then(Value::as_array)?;
    let queries: Vec<String> = items
        .iter()
        .filter_map(|item| {
            let text = item.as_str()?;
            (!text.trim().is_empty()).then(|| text.to_string())
        })
        .collect();
    if queries.is_empty() {
        return None;
    }
    Some(IrStreamEvent::WebSearchQueries { queries })
}

pub(super) fn annotation_from_grounding_chunk(chunk: &Value) -> Option<Value> {
    let url = chunk
        .pointer("/web/uri")
        .or_else(|| chunk.pointer("/web/url"))
        .or_else(|| chunk.pointer("/image/sourceUri"))
        .or_else(|| chunk.pointer("/retrievedContext/uri"))
        .or_else(|| chunk.pointer("/maps/uri"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let mut out = json!({ "type": "url_citation", "url": url });
    if let Some(title) = chunk
        .pointer("/web/title")
        .or_else(|| chunk.pointer("/image/title"))
        .or_else(|| chunk.pointer("/retrievedContext/title"))
        .or_else(|| chunk.pointer("/maps/title"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out["title"] = json!(title);
    }
    Some(out)
}

pub(super) fn grounding_support_from_annotation(annotation: &Value, chunk_index: usize) -> Value {
    let mut support = json!({
        "segment": {
            "startIndex": annotation.get("start_index").cloned().unwrap_or(json!(0)),
            "endIndex": annotation.get("end_index").cloned().unwrap_or(json!(0))
        },
        "groundingChunkIndices": [chunk_index]
    });
    if let Some(text) = annotation
        .get("segment_text")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        support["segment"]["text"] = json!(text);
    }
    support
}

pub(super) fn grounding_chunk_from_annotation(annotation: &Value) -> Value {
    let url = super::chat::annotation_url(annotation).unwrap_or("");
    let mut web = json!({ "uri": url });
    if let Some(title) = super::chat::annotation_title(annotation) {
        web["title"] = json!(title);
    }
    json!({ "web": web })
}

pub(super) fn finish_token(reason: &str, vendor: Option<&str>) -> String {
    if let Some(token) = vendor.filter(|token| is_gemini_finish_token(token)) {
        return (*token).to_string();
    }
    // Unknown candidate finishReason stays on both fields. A blockReason
    // is mapped to content_filter and must still encode as SAFETY.
    if let Some(token) = vendor.filter(|token| *token == reason && !is_mapped_finish_reason(reason))
    {
        return (*token).to_string();
    }
    encode_finish(reason).to_string()
}

fn is_mapped_finish_reason(reason: &str) -> bool {
    matches!(
        reason,
        "stop"
            | "max_tokens"
            | "length"
            | "content_filter"
            | "tool_calls"
            | "malformed_function_call"
    )
}

fn is_gemini_finish_token(token: &str) -> bool {
    matches!(
        token,
        "STOP"
            | "MAX_TOKENS"
            | "SAFETY"
            | "RECITATION"
            | "OTHER"
            | "BLOCKLIST"
            | "PROHIBITED_CONTENT"
            | "SPII"
            | "IMAGE_SAFETY"
            | "LANGUAGE"
            | "MALFORMED_FUNCTION_CALL"
    )
}

pub(super) fn encode_finish(reason: &str) -> &'static str {
    match reason {
        "max_tokens" | "length" | "model_context_window_exceeded" => "MAX_TOKENS",
        "content_filter" => "SAFETY",
        "malformed_function_call" => "MALFORMED_FUNCTION_CALL",
        "tool_calls" => "STOP",
        _ => "STOP",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_window_stop_is_max_tokens() {
        assert_eq!(encode_finish("model_context_window_exceeded"), "MAX_TOKENS");
    }

    #[test]
    fn malformed_function_call_is_not_stop() {
        assert_eq!(
            encode_finish("malformed_function_call"),
            "MALFORMED_FUNCTION_CALL"
        );
        assert_eq!(
            finish_token("malformed_function_call", None).as_str(),
            "MALFORMED_FUNCTION_CALL"
        );
        assert_eq!(
            finish_token("malformed_function_call", Some("MALFORMED_FUNCTION_CALL")).as_str(),
            "MALFORMED_FUNCTION_CALL"
        );
    }

    #[test]
    fn string_error_without_candidate_is_an_error() {
        let err = decode(&serde_json::json!({"error": "model catalog unavailable"}))
            .expect_err("string error");
        assert!(
            err.to_string().contains("model catalog unavailable"),
            "{err}"
        );
        let kept = decode(&serde_json::json!({
            "candidates": [{"content": {"parts": [{"text": "Hi"}]}, "finishReason": "STOP"}]
        }))
        .expect("candidate");
        assert_eq!(
            kept,
            Some(IrStreamEvent::TextDelta {
                text: "Hi".to_string(),
            })
        );
        let err = decode(&serde_json::json!({
            "candidates": [{}],
            "error": {"message": "overloaded"}
        }))
        .expect_err("empty candidate");
        assert!(err.to_string().contains("overloaded"), "{err}");
    }
}
