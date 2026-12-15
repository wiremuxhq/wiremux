//! Bedrock Converse stream and complete JSON (not AWS eventstream bytes).

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::ir::IrStreamEvent;
use crate::map::MapError;

use super::{MAX_CONTENT_BLOCK_INDEX, check_index};

pub(super) fn decode(value: &Value) -> Result<Option<IrStreamEvent>, MapError> {
    if let Some(detail) = complete_exception_detail(value) {
        return Err(MapError::Invalid(detail));
    }
    if let Some(delta) = value.pointer("/contentBlockDelta/delta") {
        if let Some(text) = delta.get("text").and_then(Value::as_str) {
            return Ok(Some(IrStreamEvent::TextDelta {
                text: text.to_string(),
            }));
        }
        if let Some(text) = delta
            .pointer("/reasoningContent/text")
            .and_then(Value::as_str)
        {
            return Ok(Some(IrStreamEvent::ReasoningDelta {
                text: text.to_string(),
            }));
        }
        if let Some(signature) = delta
            .pointer("/reasoningContent/signature")
            .and_then(Value::as_str)
        {
            return Ok(Some(IrStreamEvent::ReasoningSignature {
                signature: signature.to_string(),
            }));
        }
        if let Some(blob) = delta
            .pointer("/reasoningContent/redactedContent")
            .and_then(Value::as_str)
            .filter(|blob| !blob.is_empty())
        {
            return Ok(Some(IrStreamEvent::Protocol {
                item_type: "converse_redacted_content".into(),
                payload: json!(blob),
            }));
        }
        if let Some(input) = delta.pointer("/toolUse/input").and_then(Value::as_str) {
            let block = value.get("contentBlockDelta").unwrap_or(value);
            return Ok(Some(IrStreamEvent::ToolCallArgDelta {
                delta: input.to_string(),
                index: content_block_index(block)?,
            }));
        }
        if let Some(citation) = delta.get("citation") {
            if let Some(annotation) = annotation_from_converse_citation(citation) {
                return Ok(Some(IrStreamEvent::AnnotationAdded { annotation }));
            }
            // A document citation has no web URL. The Unknown bucket
            // is not a Converse slot, so the proxy would drop it.
            return Ok(Some(IrStreamEvent::Protocol {
                item_type: "converse_frame".into(),
                payload: value.clone(),
            }));
        }
    }
    if let Some(start) = value.get("contentBlockStart")
        && let Some(tool) = start.pointer("/start/toolUse")
    {
        let id = crate::map::require_tool_id(
            tool.get("toolUseId").and_then(Value::as_str),
            "toolUse toolUseId",
        )?;
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return Ok(Some(IrStreamEvent::ToolCallStart {
            id,
            name,
            thought_signature: None,
            index: content_block_index(start)?,
        }));
    }
    if let Some(start) = value.get("contentBlockStart")
        && let Some(image) = start.pointer("/start/image")
    {
        // Empty bytes are a no-op, same as contentBlockStop, not an error.
        return Ok(image_delta_from_converse(image));
    }
    if let Some(start) = value.get("contentBlockStart")
        && let Some(audio) = start.pointer("/start/audio")
    {
        return Ok(audio_delta_from_block(audio));
    }
    if value.get("contentBlockStop").is_some() {
        // AWS also emits this for text/reasoning blocks.
        return Ok(None);
    }
    if let Some(stop) = value
        .pointer("/messageStop/stopReason")
        .and_then(Value::as_str)
    {
        return Ok(Some(IrStreamEvent::FinishReason {
            reason: map_converse_stop(stop).to_string(),
            vendor: None,
        }));
    }
    if let Some(usage) = value.pointer("/metadata/usage") {
        return Ok(Some(usage_from_converse(usage)));
    }
    if let Some(tier) = service_tier_from(value) {
        return Ok(Some(IrStreamEvent::ServiceTier { tier }));
    }
    if value.get("messageStart").is_some() {
        return Ok(None);
    }
    Ok(Some(IrStreamEvent::Unknown {
        event: "converse".into(),
        raw: value.clone(),
    }))
}

/// A tool start and a tool argument delta write `contentBlockIndex`
/// from that event's index.
pub(super) fn encode(ev: &IrStreamEvent) -> Result<Value, MapError> {
    let mut value = match ev {
        IrStreamEvent::TextDelta { text }
        | IrStreamEvent::RefusalDelta { text }
        | IrStreamEvent::AudioTranscriptDelta { text } => Ok(json!({
            "contentBlockDelta": { "delta": { "text": text } }
        })),
        IrStreamEvent::ReasoningDelta { text } => Ok(json!({
            "contentBlockDelta": { "delta": { "reasoningContent": { "text": text } } }
        })),
        IrStreamEvent::ReasoningSignature { signature } => Ok(json!({
            "contentBlockDelta": { "delta": { "reasoningContent": { "signature": signature } } }
        })),
        IrStreamEvent::ToolCallStart { id, name, .. } => Ok(json!({
            "contentBlockStart": {
                "start": { "toolUse": { "toolUseId": id, "name": name } }
            }
        })),
        IrStreamEvent::CustomToolCallStart { id, name, .. } => Ok(json!({
            "contentBlockStart": {
                "start": { "toolUse": { "toolUseId": id, "name": name } }
            }
        })),
        IrStreamEvent::AnnotationAdded { annotation } => Ok(json!({
            "contentBlockDelta": { "delta": { "citation": citation_from_annotation(annotation) } }
        })),
        IrStreamEvent::ImageDelta { media_type, data } => {
            let Some(format) = crate::map::converse_image_format(media_type) else {
                return Err(MapError::Invalid(format!(
                    "converse image format is not supported: {media_type}"
                )));
            };
            Ok(json!({
                "contentBlockStart": {
                    "start": {
                        "image": {
                            "format": format,
                            "source": { "bytes": data }
                        }
                    }
                }
            }))
        }
        IrStreamEvent::AudioDelta { data, format } => {
            let audio_format = converse_delta_format(format.as_deref())?;
            Ok(json!({
                "contentBlockStart": {
                    "start": {
                        "audio": {
                            "format": audio_format,
                            "source": { "bytes": data }
                        }
                    }
                }
            }))
        }
        IrStreamEvent::Logprobs { .. }
        | IrStreamEvent::Created { .. }
        | IrStreamEvent::Metadata { .. }
        | IrStreamEvent::Moderation { .. }
        | IrStreamEvent::SearchEntryPoint { .. }
        | IrStreamEvent::ToolCallSignature { .. } => {
            Err(super::stream_cannot_encode("converse", ev))
        }
        IrStreamEvent::ServiceTier { tier } => {
            let Some((mapped, _)) = crate::map::converse_service_tier(tier) else {
                return Err(super::stream_cannot_encode("converse", ev));
            };
            Ok(json!({
                "metadata": { "serviceTier": { "type": mapped } }
            }))
        }
        IrStreamEvent::ToolCallArgDelta { delta, .. } => Ok(json!({
            "contentBlockDelta": { "delta": { "toolUse": { "input": delta } } }
        })),
        // Delta `input` is a string of JSON text. Custom input is the same
        // object the complete body writes, so a client can parse the fragment.
        IrStreamEvent::CustomToolCallInputDelta { delta, .. } => {
            let text = crate::map::response_custom_tool_input(delta).to_string();
            Ok(json!({
                "contentBlockDelta": { "delta": { "toolUse": { "input": text } } }
            }))
        }
        IrStreamEvent::ToolCallEnd => Ok(json!({ "contentBlockStop": {} })),
        IrStreamEvent::FinishReason { reason, .. } => Ok(json!({
            "messageStop": { "stopReason": finish_reason(reason) }
        })),
        IrStreamEvent::Usage {
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            ..
        } => Ok(json!({
            "metadata": {
                "usage": encode_converse_usage(
                    *prompt_tokens,
                    *completion_tokens,
                    *cache_read_tokens,
                    *cache_write_tokens,
                    *reasoning_tokens,
                )
            }
        })),
        IrStreamEvent::Done => Ok(json!({ "messageStop": { "stopReason": "end_turn" } })),
        other => Err(super::stream_cannot_encode("converse", other)),
    }?;
    if let Some(index) = encoded_block_index(ev) {
        super::encoder::attach_block_index(&mut value, index);
    }
    Ok(value)
}

fn encoded_block_index(ev: &IrStreamEvent) -> Option<u32> {
    match ev {
        IrStreamEvent::ToolCallStart { index, .. }
        | IrStreamEvent::CustomToolCallStart { index, .. }
        | IrStreamEvent::ToolCallArgDelta { index, .. }
        | IrStreamEvent::CustomToolCallInputDelta { index, .. } => Some(*index),
        // This event has no index, so the stop object is not stamped.
        IrStreamEvent::ToolCallEnd => None,
        _ => None,
    }
}

pub(super) fn encode_complete(events: &[IrStreamEvent]) -> Result<Value, MapError> {
    let mut text = String::new();
    let mut content = Vec::new();
    // Parallel calls announce every start before any argument text.
    // Key by index so a later start does not steal the earlier call's deltas.
    let mut open_tools: BTreeMap<u32, ConverseTool> = BTreeMap::new();
    let mut done_tools: Vec<(u32, ConverseTool)> = Vec::new();
    let mut citations = Vec::new();
    let mut reasoning = String::new();
    let mut reasoning_signature = None;
    let mut redacted_reasoning = Vec::new();
    let mut audio_data = String::new();
    let mut audio_format: Option<&'static str> = None;
    let mut stop = "end_turn";
    let mut usage = None;
    let mut service_tier = None;
    let mut passthrough = Vec::new();
    for ev in events {
        match ev {
            IrStreamEvent::TextDelta { text: delta }
            | IrStreamEvent::AudioTranscriptDelta { text: delta }
            | IrStreamEvent::RefusalDelta { text: delta } => text.push_str(delta),
            IrStreamEvent::ReasoningDelta { text: delta } => reasoning.push_str(delta),
            IrStreamEvent::ReasoningSignature { signature } => {
                reasoning_signature = Some(signature.clone());
            }
            IrStreamEvent::Protocol { item_type, payload }
                if item_type == "converse_redacted_content" =>
            {
                if let Some(blob) = payload.as_str().filter(|blob| !blob.is_empty()) {
                    redacted_reasoning.push(blob.to_string());
                }
            }
            IrStreamEvent::AudioDelta { data, format } => {
                let resolved = converse_delta_format(format.as_deref())?;
                if let Some(prev) = audio_format
                    && prev != resolved
                {
                    return Err(MapError::Invalid("converse audio formats differ".into()));
                }
                audio_format = Some(resolved);
                audio_data.push_str(data);
            }
            IrStreamEvent::ImageDelta { media_type, data } => {
                let Some(format) = crate::map::converse_image_format(media_type) else {
                    return Err(MapError::Invalid(format!(
                        "converse image format is not supported: {media_type}"
                    )));
                };
                flush_text(&mut text, &mut content);
                content.push(json!({
                    "image": {
                        "format": format,
                        "source": { "bytes": data }
                    }
                }));
            }
            IrStreamEvent::AnnotationAdded { annotation } => {
                citations.push(citation_from_annotation(annotation));
            }
            IrStreamEvent::ToolCallStart {
                id, name, index, ..
            }
            | IrStreamEvent::CustomToolCallStart { id, name, index } => {
                let custom = matches!(ev, IrStreamEvent::CustomToolCallStart { .. });
                flush_text(&mut text, &mut content);
                note_converse_tool(&mut open_tools, &mut done_tools, *index, id, name, custom);
            }
            IrStreamEvent::ToolCallArgDelta { delta, index }
            | IrStreamEvent::CustomToolCallInputDelta { delta, index } => {
                open_tools.entry(*index).or_default().args.push_str(delta);
            }
            // `ToolCallEnd` has no index. Committing the newest call here
            // would emit it before a sibling call's arguments arrive.
            IrStreamEvent::ToolCallEnd => {}
            IrStreamEvent::FinishReason { reason, .. } => stop = finish_reason(reason),
            IrStreamEvent::ServiceTier { tier } => {
                if let Some((mapped, _)) = crate::map::converse_service_tier(tier) {
                    service_tier = Some(mapped);
                }
            }
            IrStreamEvent::Usage {
                prompt_tokens,
                completion_tokens,
                cache_read_tokens,
                cache_write_tokens,
                reasoning_tokens,
                ..
            } => {
                usage = Some((
                    *prompt_tokens,
                    *completion_tokens,
                    *cache_read_tokens,
                    *cache_write_tokens,
                    *reasoning_tokens,
                ));
            }
            IrStreamEvent::Protocol { item_type, payload }
                if item_type == "converse_citation" && payload.is_object() =>
            {
                citations.push(payload.clone());
            }
            IrStreamEvent::Protocol { item_type, payload }
                if payload.is_object()
                    && let Some(key) = match item_type.as_str() {
                        "converse_guard_content" => Some("guardContent"),
                        "converse_document" => Some("document"),
                        "converse_video" => Some("video"),
                        "converse_image" => Some("image"),
                        "converse_audio" => Some("audio"),
                        _ => None,
                    } =>
            {
                flush_text(&mut text, &mut content);
                content.push(json!({ key: payload }));
            }
            IrStreamEvent::Protocol { item_type, payload }
                if converse_passthrough(item_type) && !payload.is_null() =>
            {
                passthrough.push((item_type.clone(), payload.clone()));
            }
            _ => {}
        }
    }
    let mut prefix = Vec::new();
    for blob in &redacted_reasoning {
        prefix.push(json!({
            "reasoningContent": { "redactedContent": blob }
        }));
    }
    if !reasoning.is_empty()
        || reasoning_signature
            .as_deref()
            .is_some_and(|s| !s.is_empty())
    {
        let mut reasoning_text = json!({ "text": reasoning });
        if let Some(signature) = reasoning_signature.as_deref().filter(|s| !s.is_empty()) {
            reasoning_text["signature"] = json!(signature);
        }
        prefix.push(json!({
            "reasoningContent": { "reasoningText": reasoning_text }
        }));
    }
    if !audio_data.is_empty() {
        prefix.push(json!({
            "audio": {
                "format": audio_format.unwrap_or("mp3"),
                "source": { "bytes": audio_data }
            }
        }));
    }
    prefix.append(&mut content);
    content = prefix;
    if !citations.is_empty() {
        if !text.is_empty() {
            content.push(json!({ "text": text }));
            text.clear();
        }
        let mut kept = Vec::new();
        let mut run = Vec::new();
        let mut cited = false;
        let flush_run =
            |kept: &mut Vec<Value>, run: &mut Vec<Value>, cited: &mut bool, citations: &[Value]| {
                if run.is_empty() {
                    return;
                }
                if !*cited {
                    kept.push(json!({
                        "citationsContent": {
                            "content": run.clone(),
                            "citations": citations
                        }
                    }));
                    *cited = true;
                    run.clear();
                } else {
                    kept.append(run);
                }
            };
        for block in content.drain(..) {
            if block.get("text").is_some() {
                run.push(block);
            } else {
                flush_run(&mut kept, &mut run, &mut cited, &citations);
                kept.push(block);
            }
        }
        flush_run(&mut kept, &mut run, &mut cited, &citations);
        if !cited {
            kept.push(json!({
                "citationsContent": {
                    "content": [],
                    "citations": citations
                }
            }));
        }
        content = kept;
    }
    flush_text(&mut text, &mut content);
    done_tools.extend(open_tools);
    let saw_tool = done_tools.iter().any(|(_, tool)| tool.named());
    for (_, tool) in done_tools {
        if !tool.named() {
            continue;
        }
        content.push(tool_use(&tool.id, &tool.name, &tool.args, tool.custom));
    }
    if saw_tool && stop == "end_turn" {
        stop = "tool_use";
    }
    let mut body = json!({
        "output": { "message": { "role": "assistant", "content": content } },
        "stopReason": stop
    });
    if let Some(tier) = service_tier {
        body["serviceTier"] = json!({ "type": tier });
    }
    if let Some((input, output, cache_read, cache_write, reasoning)) = usage {
        body["usage"] = encode_converse_usage(input, output, cache_read, cache_write, reasoning);
    }
    for (key, fields) in passthrough {
        body[key] = fields;
    }
    Ok(body)
}

/// Bedrock `__type` and `message`, or an OpenAI `error` when the body
/// has no `output`, `stopReason`, or Converse stream frame.
/// An `error` object with no message and no usable code is `vendor error`.
pub(crate) fn complete_exception_detail(value: &Value) -> Option<String> {
    if converse_has_completion(value) {
        return None;
    }
    let ty = value
        .get("__type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    match (ty, message) {
        (Some(ty), Some(message)) => Some(format!("{ty}: {message}")),
        (Some(ty), None) => Some(ty.to_string()),
        (None, Some(message)) => Some(message.to_string()),
        (None, None) if converse_stream_frame(value) => None,
        (None, None) => openai_error_detail(value),
    }
}

pub(crate) fn converse_has_completion(value: &Value) -> bool {
    if value
        .get("stopReason")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
    {
        return true;
    }
    match value.get("output") {
        Some(Value::Object(_)) => converse_output_visible(value),
        Some(Value::Array(items)) => items.iter().any(converse_block_visible),
        _ => false,
    }
}

fn converse_output_visible(value: &Value) -> bool {
    value
        .pointer("/output/message/content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| blocks.iter().any(converse_block_visible))
}

fn converse_block_visible(block: &Value) -> bool {
    nonempty_converse_str(block, "text")
        || block
            .pointer("/reasoningContent/reasoningText/text")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
        || block
            .pointer("/reasoningContent/reasoningText/signature")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
        || block
            .pointer("/reasoningContent/redactedContent")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
        || block.get("toolUse").is_some_and(converse_tool_visible)
        || block.get("image").is_some_and(converse_media_visible)
        || block.get("document").is_some_and(converse_media_visible)
        || block.get("video").is_some_and(converse_media_visible)
        || block.get("audio").is_some_and(|audio| {
            audio
                .pointer("/source/bytes")
                .and_then(Value::as_str)
                .is_some_and(|bytes| !bytes.is_empty())
        })
        || block
            .get("guardContent")
            .is_some_and(nested_nonempty_string)
        || block
            .pointer("/citationsContent/citations")
            .is_some_and(nested_nonempty_string)
}

fn converse_tool_visible(tool: &Value) -> bool {
    nonempty_converse_str(tool, "toolUseId")
        || nonempty_converse_str(tool, "name")
        || match tool.get("input") {
            None | Some(Value::Null) => false,
            Some(Value::String(text)) => !text.is_empty(),
            Some(_) => true,
        }
}

fn converse_media_visible(value: &Value) -> bool {
    nonempty_converse_str(value, "name")
        || value
            .pointer("/source/bytes")
            .and_then(Value::as_str)
            .is_some_and(|bytes| !bytes.is_empty())
        || value
            .pointer("/source/s3Location/uri")
            .and_then(Value::as_str)
            .is_some_and(|uri| !uri.is_empty())
}

fn nonempty_converse_str(value: &Value, key: &str) -> bool {
    value
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
}

fn nested_nonempty_string(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(items) => items.iter().any(nested_nonempty_string),
        Value::Object(map) => map.values().any(nested_nonempty_string),
        _ => false,
    }
}

fn converse_stream_frame(value: &Value) -> bool {
    [
        "messageStart",
        "contentBlockStart",
        "contentBlockDelta",
        "contentBlockStop",
        "messageStop",
        "metadata",
    ]
    .iter()
    .any(|key| value.get(*key).is_some())
}

fn openai_error_detail(value: &Value) -> Option<String> {
    if let Some(text) = crate::completion::json_string_error(value) {
        return Some(text.to_string());
    }
    let err = value.get("error").filter(|err| err.is_object())?;
    Some(crate::completion::error_object_detail(err).unwrap_or_else(|| "vendor error".to_string()))
}

pub(super) fn decode_complete(value: &Value) -> Result<Vec<IrStreamEvent>, MapError> {
    if let Some(detail) = complete_exception_detail(value) {
        return Err(MapError::Invalid(detail));
    }
    let mut out = Vec::new();
    let blocks = value
        .pointer("/output/message/content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut tool_index = 0u32;
    for block in &blocks {
        let sibling = block.get("text").and_then(Value::as_str).unwrap_or("");
        let generated = citations_content_text(block);
        let text = if sibling.is_empty() {
            generated
        } else if generated.is_empty() || sibling == generated {
            sibling.to_string()
        } else {
            format!("{sibling}{generated}")
        };
        if !text.is_empty() {
            out.push(IrStreamEvent::TextDelta { text });
        }
        if let Some(text) = block
            .pointer("/reasoningContent/reasoningText/text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.push(IrStreamEvent::ReasoningDelta {
                text: text.to_string(),
            });
        }
        if let Some(signature) = block
            .pointer("/reasoningContent/reasoningText/signature")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.push(IrStreamEvent::ReasoningSignature {
                signature: signature.to_string(),
            });
        }
        if let Some(blob) = block
            .pointer("/reasoningContent/redactedContent")
            .and_then(Value::as_str)
            .filter(|blob| !blob.is_empty())
        {
            out.push(IrStreamEvent::Protocol {
                item_type: "converse_redacted_content".into(),
                payload: json!(blob),
            });
        }
        if let Some(audio) = block.get("audio") {
            if let Some(ev) = audio_delta_from_block(audio) {
                out.push(ev);
            } else if audio.is_object() {
                out.push(IrStreamEvent::Protocol {
                    item_type: "converse_audio".into(),
                    payload: audio.clone(),
                });
            }
        }
        if let Some(image) = block.get("image") {
            if let Some(ev) = image_delta_from_converse(image) {
                out.push(ev);
            } else if image.is_object() {
                out.push(IrStreamEvent::Protocol {
                    item_type: "converse_image".into(),
                    payload: image.clone(),
                });
            }
        }
        if let Some(guard) = block.get("guardContent").filter(|guard| guard.is_object()) {
            out.push(IrStreamEvent::Protocol {
                item_type: "converse_guard_content".into(),
                payload: guard.clone(),
            });
        }
        for (key, item_type) in [
            ("document", "converse_document"),
            ("video", "converse_video"),
        ] {
            if let Some(value) = block.get(key).filter(|value| value.is_object()) {
                out.push(IrStreamEvent::Protocol {
                    item_type: item_type.into(),
                    payload: value.clone(),
                });
            }
        }
        if let Some(citations) = block
            .pointer("/citationsContent/citations")
            .and_then(Value::as_array)
        {
            for citation in citations {
                if let Some(annotation) = annotation_from_converse_citation(citation) {
                    out.push(IrStreamEvent::AnnotationAdded { annotation });
                } else if citation.is_object() {
                    out.push(IrStreamEvent::Protocol {
                        item_type: "converse_citation".into(),
                        payload: citation.clone(),
                    });
                }
            }
        }
        if let Some(tool) = block
            .get("toolUse")
            .filter(|tool| converse_tool_visible(tool))
        {
            let id = crate::map::require_tool_id(
                tool.get("toolUseId").and_then(Value::as_str),
                "toolUse toolUseId",
            )?;
            let name = tool
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = tool
                .get("input")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "{}".into());
            let index = tool_index;
            tool_index = tool_index.saturating_add(1);
            out.push(IrStreamEvent::ToolCallStart {
                id,
                name,
                thought_signature: None,
                index,
            });
            out.push(IrStreamEvent::ToolCallArgDelta { delta: args, index });
            out.push(IrStreamEvent::ToolCallEnd);
        }
    }
    if let Some(reason) = value.get("stopReason").and_then(Value::as_str) {
        out.push(IrStreamEvent::FinishReason {
            reason: map_converse_stop(reason).to_string(),
            vendor: None,
        });
    }
    if let Some(tier) = service_tier_from(value) {
        out.push(IrStreamEvent::ServiceTier { tier });
    }
    if let Some(usage) = value.get("usage") {
        out.push(usage_from_converse(usage));
    }
    for key in [
        "additionalModelResponseFields",
        "metrics",
        "trace",
        "performanceConfig",
    ] {
        if let Some(fields) = value.get(key).filter(|fields| !fields.is_null()) {
            out.push(IrStreamEvent::Protocol {
                item_type: key.into(),
                payload: fields.clone(),
            });
        }
    }
    out.push(IrStreamEvent::Done);
    Ok(out)
}

pub(super) fn annotation_from_converse_citation(citation: &Value) -> Option<Value> {
    let url = citation
        .pointer("/location/web/url")
        .or_else(|| citation.get("source"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let mut out = json!({ "type": "url_citation", "url": url });
    if let Some(title) = citation
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out["title"] = json!(title);
    }
    Some(out)
}

pub(super) fn citation_from_annotation(annotation: &Value) -> Value {
    let url = super::chat::annotation_url(annotation).unwrap_or("");
    let mut citation = json!({
        "source": url,
        "location": { "web": { "url": url } }
    });
    if let Some(title) = super::chat::annotation_title(annotation) {
        citation["title"] = json!(title);
    }
    citation
}

pub(super) fn decode_metadata_events(value: &Value) -> Vec<IrStreamEvent> {
    let mut out = Vec::new();
    if let Some(tier) = service_tier_from(value) {
        out.push(IrStreamEvent::ServiceTier { tier });
    }
    let source = value.get("metadata").unwrap_or(value);
    for key in [
        "additionalModelResponseFields",
        "metrics",
        "trace",
        "performanceConfig",
    ] {
        if let Some(fields) = source.get(key).filter(|fields| !fields.is_null()) {
            out.push(IrStreamEvent::Protocol {
                item_type: key.into(),
                payload: fields.clone(),
            });
        }
    }
    if let Some(usage) = value.pointer("/metadata/usage") {
        out.push(usage_from_converse(usage));
    }
    out
}

fn converse_passthrough(item_type: &str) -> bool {
    matches!(
        item_type,
        "additionalModelResponseFields" | "metrics" | "trace" | "performanceConfig"
    )
}

fn service_tier_from(value: &Value) -> Option<String> {
    value
        .pointer("/metadata/serviceTier/type")
        .or_else(|| value.pointer("/serviceTier/type"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn usage_from_converse(usage: &Value) -> IrStreamEvent {
    IrStreamEvent::Usage {
        prompt_tokens: usage_u32(usage, "inputTokens"),
        completion_tokens: usage_u32(usage, "outputTokens"),
        cache_read_tokens: usage_u32(usage, "cacheReadInputTokens"),
        cache_write_tokens: usage_u32(usage, "cacheWriteInputTokens"),
        reasoning_tokens: 0,
        audio_tokens: 0,
        completion_audio_tokens: 0,
        inference_geo: None,
    }
}

fn encode_converse_usage(
    prompt_tokens: u32,
    completion_tokens: u32,
    cache_read_tokens: u32,
    cache_write_tokens: u32,
    reasoning_tokens: u32,
) -> Value {
    // Chat, Messages, and Responses fold reasoning into the visible
    // output count. Converse has no separate reasoning field, so
    // `outputTokens` includes it. A reasoning-only total is not zero.
    let output_tokens = completion_tokens.saturating_add(reasoning_tokens);
    let mut usage = json!({
        "inputTokens": prompt_tokens,
        "outputTokens": output_tokens,
    });
    if cache_read_tokens > 0 {
        usage["cacheReadInputTokens"] = json!(cache_read_tokens);
    }
    if cache_write_tokens > 0 {
        usage["cacheWriteInputTokens"] = json!(cache_write_tokens);
    }
    let input_tokens = usage
        .get("inputTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = usage
        .get("outputTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    usage["totalTokens"] = json!(input_tokens.saturating_add(output_tokens));
    usage
}

fn citations_content_text(block: &Value) -> String {
    let Some(parts) = block
        .pointer("/citationsContent/content")
        .and_then(Value::as_array)
    else {
        return String::new();
    };
    let mut out = String::new();
    for part in parts {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            out.push_str(text);
        }
    }
    out
}

fn usage_u32(usage: &Value, key: &str) -> u32 {
    usage.get(key).and_then(Value::as_u64).unwrap_or(0) as u32
}

fn flush_text(text: &mut String, content: &mut Vec<Value>) {
    if !text.is_empty() {
        content.push(json!({ "text": text.as_str() }));
        text.clear();
    }
}

#[derive(Default)]
struct ConverseTool {
    id: String,
    name: String,
    args: String,
    custom: bool,
}

impl ConverseTool {
    fn named(&self) -> bool {
        !self.id.is_empty() || !self.name.is_empty()
    }
}

fn note_converse_tool(
    open: &mut BTreeMap<u32, ConverseTool>,
    done: &mut Vec<(u32, ConverseTool)>,
    index: u32,
    id: &str,
    name: &str,
    custom: bool,
) {
    if let Some(existing) = open.get(&index)
        && !id.is_empty()
        && !existing.id.is_empty()
        && existing.id != id
        && let Some(prev) = open.remove(&index)
    {
        done.push((index, prev));
    }
    let slot = open.entry(index).or_default();
    if slot.id.is_empty() {
        slot.id = id.to_string();
    }
    if slot.name.is_empty() {
        slot.name = name.to_string();
    }
    slot.custom = custom;
}

fn tool_use(id: &str, name: &str, args: &str, custom: bool) -> Value {
    let input = if custom {
        crate::map::response_custom_tool_input(args)
    } else {
        serde_json::from_str(args).unwrap_or_else(|_| json!(args))
    };
    json!({
        "toolUse": {
            "toolUseId": id,
            "name": name,
            "input": input
        }
    })
}

fn audio_delta_from_block(audio: &Value) -> Option<IrStreamEvent> {
    let data = audio
        .pointer("/source/bytes")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let format = audio
        .get("format")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    Some(IrStreamEvent::AudioDelta {
        data: data.to_string(),
        format,
    })
}

fn converse_delta_format(format: Option<&str>) -> Result<&'static str, MapError> {
    let Some(format) = format.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok("mp3");
    };
    crate::map::converse_audio_format(format).ok_or_else(|| {
        MapError::Invalid(format!("converse audio format is not supported: {format}"))
    })
}

fn image_delta_from_converse(image: &Value) -> Option<IrStreamEvent> {
    let data = image
        .pointer("/source/bytes")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let format = image
        .get("format")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    Some(IrStreamEvent::ImageDelta {
        media_type: converse_image_media_type(format),
        data: data.to_string(),
    })
}

fn converse_image_media_type(format: &str) -> String {
    match format.to_ascii_lowercase().as_str() {
        "png" => "image/png".into(),
        "jpeg" | "jpg" => "image/jpeg".into(),
        "gif" => "image/gif".into(),
        "webp" => "image/webp".into(),
        _ => format!("image/{format}"),
    }
}

fn content_block_index(block: &Value) -> Result<u32, MapError> {
    check_index(
        block,
        "contentBlockIndex",
        MAX_CONTENT_BLOCK_INDEX,
        "content block",
    )?;
    Ok(block
        .get("contentBlockIndex")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0))
}

fn map_converse_stop(reason: &str) -> &str {
    match reason {
        "tool_use" | "tool-use" => "tool_calls",
        "end_turn" => "stop",
        other => other,
    }
}

fn finish_reason(reason: &str) -> &'static str {
    match reason {
        "tool_use" | "tool-use" | "tool_calls" => "tool_use",
        "max_tokens" | "length" | "model_context_window_exceeded" => "max_tokens",
        "content_filtered" | "content_filter" | "content-filter" | "malformed_function_call" => {
            "content_filtered"
        }
        "stop_sequence" => "stop_sequence",
        "guardrail_intervened" => "guardrail_intervened",
        _ => "end_turn",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exception_frame_is_an_error() {
        let err = decode(&json!({
            "__type": "ValidationException",
            "message": "The provided model identifier is invalid."
        }))
        .expect_err("exception frame");
        let text = err.to_string();
        assert!(
            text.contains("ValidationException") && text.contains("model identifier"),
            "{text}"
        );
        let kept = decode(&json!({
            "contentBlockDelta": { "delta": { "text": "Hi" } }
        }))
        .expect("text frame");
        assert!(
            matches!(kept, Some(IrStreamEvent::TextDelta { ref text }) if text == "Hi"),
            "{kept:?}"
        );
    }

    #[test]
    fn converse_decode_maps_stop_reasons() {
        let tool = decode(&json!({"messageStop":{"stopReason":"tool_use"}}))
            .expect("decode tool_use")
            .expect("finish");
        assert!(
            matches!(
                tool,
                IrStreamEvent::FinishReason {
                    ref reason,
                    vendor: None
                } if reason == "tool_calls"
            ),
            "Converse tool_use must be tool_calls with no vendor, got {tool:?}"
        );
        let hyphen = decode(&json!({"messageStop":{"stopReason":"tool-use"}}))
            .expect("decode tool-use")
            .expect("finish");
        assert!(
            matches!(
                hyphen,
                IrStreamEvent::FinishReason {
                    ref reason,
                    vendor: None
                } if reason == "tool_calls"
            ),
            "Converse tool-use must be tool_calls with no vendor, got {hyphen:?}"
        );
        let end = decode(&json!({"messageStop":{"stopReason":"end_turn"}}))
            .expect("decode end_turn")
            .expect("finish");
        assert!(
            matches!(
                end,
                IrStreamEvent::FinishReason {
                    ref reason,
                    vendor: None
                } if reason == "stop"
            ),
            "Converse end_turn must be stop with no vendor, got {end:?}"
        );
        let max = decode(&json!({"messageStop":{"stopReason":"max_tokens"}}))
            .expect("decode max_tokens")
            .expect("finish");
        assert!(
            matches!(
                max,
                IrStreamEvent::FinishReason {
                    ref reason,
                    vendor: None
                } if reason == "max_tokens"
            ),
            "Converse max_tokens stays max_tokens, got {max:?}"
        );
        for reason in ["content_filtered", "stop_sequence", "guardrail_intervened"] {
            let ev = decode(&json!({"messageStop":{"stopReason": reason}}))
                .expect("decode other")
                .expect("finish");
            assert!(
                matches!(
                    ev,
                    IrStreamEvent::FinishReason {
                        reason: ref got,
                        vendor: None
                    } if got == reason
                ),
                "{reason} must stay unchanged, got {ev:?}"
            );
        }
        let complete =
            decode_complete(&json!({"stopReason":"tool_use"})).expect("complete tool_use");
        assert!(
            complete.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::FinishReason {
                    reason,
                    vendor: None
                } if reason == "tool_calls"
            )),
            "complete tool_use must be tool_calls, got {complete:?}"
        );
        let complete =
            decode_complete(&json!({"stopReason":"end_turn"})).expect("complete end_turn");
        assert!(
            complete.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::FinishReason {
                    reason,
                    vendor: None
                } if reason == "stop"
            )),
            "complete end_turn must be stop, got {complete:?}"
        );
    }

    #[test]
    fn converse_encode_finish_maps_chat_stop_and_tool_calls() {
        let stop = encode(&IrStreamEvent::FinishReason {
            reason: "stop".into(),
            vendor: None,
        })
        .expect("encode stop");
        assert_eq!(
            stop.pointer("/messageStop/stopReason")
                .and_then(Value::as_str),
            Some("end_turn"),
            "Chat stop must become AWS end_turn, got {stop}"
        );
        let tools = encode(&IrStreamEvent::FinishReason {
            reason: "tool_calls".into(),
            vendor: None,
        })
        .expect("encode tool_calls");
        assert_eq!(
            tools
                .pointer("/messageStop/stopReason")
                .and_then(Value::as_str),
            Some("tool_use"),
            "Chat tool_calls must become AWS tool_use, got {tools}"
        );
        let window = encode(&IrStreamEvent::FinishReason {
            reason: "model_context_window_exceeded".into(),
            vendor: None,
        })
        .expect("encode context window");
        assert_eq!(
            window
                .pointer("/messageStop/stopReason")
                .and_then(Value::as_str),
            Some("max_tokens"),
            "a context-window stop must not look like a normal end, got {window}"
        );
        let done = encode(&IrStreamEvent::Done).expect("encode done");
        assert_eq!(
            done.pointer("/messageStop/stopReason")
                .and_then(Value::as_str),
            Some("end_turn"),
            "Done stays end_turn, got {done}"
        );
    }

    #[test]
    fn converse_encode_finish_maps_content_filter() {
        let stop = encode(&IrStreamEvent::FinishReason {
            reason: "content_filter".into(),
            vendor: None,
        })
        .expect("encode content_filter");
        assert_eq!(
            stop.pointer("/messageStop/stopReason")
                .and_then(Value::as_str),
            Some("content_filtered"),
            "IR content_filter must become AWS content_filtered, got {stop}"
        );
        let complete = encode_complete(&[IrStreamEvent::FinishReason {
            reason: "content_filter".into(),
            vendor: None,
        }])
        .expect("complete");
        assert_eq!(
            complete.get("stopReason").and_then(Value::as_str),
            Some("content_filtered"),
            "complete JSON must map content_filter, got {complete}"
        );
    }

    #[test]
    fn malformed_function_call_is_not_tool_use() {
        let stop = encode(&IrStreamEvent::FinishReason {
            reason: "malformed_function_call".into(),
            vendor: None,
        })
        .expect("encode malformed");
        assert_eq!(
            stop.pointer("/messageStop/stopReason")
                .and_then(Value::as_str),
            Some("content_filtered"),
            "a malformed call must not encode as end_turn, got {stop}"
        );
        let complete = encode_complete(&[
            IrStreamEvent::ToolCallStart {
                id: "call_a".into(),
                name: "read_file".into(),
                thought_signature: None,
                index: 0,
            },
            IrStreamEvent::ToolCallArgDelta {
                delta: "{".into(),
                index: 0,
            },
            IrStreamEvent::FinishReason {
                reason: "malformed_function_call".into(),
                vendor: None,
            },
        ])
        .expect("complete malformed");
        assert_eq!(
            complete.get("stopReason").and_then(Value::as_str),
            Some("content_filtered"),
            "an open tool must not turn a malformed call into tool_use, got {complete}"
        );
    }

    #[test]
    fn converse_encode_reasoning_signature() {
        let value = encode(&IrStreamEvent::ReasoningSignature {
            signature: "sig-1".into(),
        })
        .expect("encode signature");
        assert_eq!(
            value
                .pointer("/contentBlockDelta/delta/reasoningContent/signature")
                .and_then(Value::as_str),
            Some("sig-1"),
            "dest Converse must emit reasoningContent.signature, got {value}"
        );
    }

    #[test]
    fn converse_decode_reasoning_signature() {
        let value = json!({
            "contentBlockDelta": {
                "delta": { "reasoningContent": { "signature": "sig-1" } }
            }
        });
        let ev = decode(&value)
            .expect("decode dest Converse STREAM reasoningContent.signature")
            .expect("event");
        assert!(
            matches!(ev, IrStreamEvent::ReasoningSignature { ref signature } if signature == "sig-1"),
            "dest Converse STREAM reasoningContent.signature must decode ReasoningSignature, got {ev:?}"
        );
    }

    fn converse_profile() -> wiremux_auth::ResolvedProfile {
        wiremux_auth::parse_profile_str(
            r#"
schema_version = 1
id = "v"
wire = "converse"
base_url = "http://127.0.0.1"
"#,
        )
        .expect("profile")
    }

    #[test]
    fn converse_tool_index_round_trips_through_encode_stream_event() {
        let profile = converse_profile();
        let start = IrStreamEvent::ToolCallStart {
            id: "call-9".into(),
            name: "ping".into(),
            thought_signature: None,
            index: 1,
        };
        let delta = IrStreamEvent::ToolCallArgDelta {
            delta: r#"{"q":"x"}"#.into(),
            index: 1,
        };
        for event in [start, delta] {
            let raw = super::super::encode_stream_event(wiremux_auth::Wire::Converse, &event)
                .expect("encode");
            assert!(raw.data.contains("\"contentBlockIndex\":1"), "{raw:?}");
            let events =
                super::super::decode_stream_events(wiremux_auth::Wire::Converse, &raw, &profile)
                    .expect("decode");
            match &event {
                IrStreamEvent::ToolCallStart { .. } => assert!(
                    events.iter().any(|ev| matches!(
                        ev,
                        IrStreamEvent::ToolCallStart {
                            id,
                            name,
                            index: 1,
                            ..
                        } if id == "call-9" && name == "ping"
                    )),
                    "{events:?}"
                ),
                IrStreamEvent::ToolCallArgDelta { .. } => assert!(
                    events.iter().any(|ev| matches!(
                        ev,
                        IrStreamEvent::ToolCallArgDelta { delta, index: 1 }
                            if delta.contains("\"q\"")
                    )),
                    "{events:?}"
                ),
                _ => unreachable!(),
            }
        }

        let custom = IrStreamEvent::CustomToolCallStart {
            id: "call-2".into(),
            name: "pong".into(),
            index: 2,
        };
        let raw = super::super::encode_stream_event(wiremux_auth::Wire::Converse, &custom)
            .expect("encode custom");
        assert!(raw.data.contains("\"contentBlockIndex\":2"), "{raw:?}");
        let events =
            super::super::decode_stream_events(wiremux_auth::Wire::Converse, &raw, &profile)
                .expect("decode custom");
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                IrStreamEvent::ToolCallStart { id, name, index: 2, .. }
                    if id == "call-2" && name == "pong"
            )),
            "{events:?}"
        );
    }

    #[test]
    fn converse_tool_call_end_does_not_stamp_index_zero() {
        let stop = super::super::encode_stream_event(
            wiremux_auth::Wire::Converse,
            &IrStreamEvent::ToolCallEnd,
        )
        .expect("encode stop");
        assert!(stop.data.contains("contentBlockStop"), "{stop:?}");
        assert!(!stop.data.contains("contentBlockIndex"), "{stop:?}");
        let value: Value = serde_json::from_str(&stop.data).expect("json");
        let block = value
            .get("contentBlockStop")
            .and_then(Value::as_object)
            .expect("contentBlockStop object");
        assert!(value.get("contentBlockIndex").is_none(), "{value}");
        assert!(block.get("contentBlockIndex").is_none(), "{value}");
    }

    fn reasoning_only_usage() -> IrStreamEvent {
        IrStreamEvent::Usage {
            prompt_tokens: 0,
            completion_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 12,
            audio_tokens: 0,
            completion_audio_tokens: 0,
            inference_geo: None,
        }
    }

    #[test]
    fn converse_output_tokens_include_reasoning() {
        let usage = reasoning_only_usage();
        let body = super::super::encode_response(
            wiremux_auth::Wire::Converse,
            &[
                IrStreamEvent::FinishReason {
                    reason: "stop".into(),
                    vendor: None,
                },
                usage.clone(),
            ],
        )
        .expect("complete");
        assert_eq!(body["usage"]["outputTokens"], 12, "{body}");
        assert_eq!(body["usage"]["totalTokens"], 12, "{body}");
        assert_eq!(body["stopReason"], "end_turn");
        let frame = super::super::encode_stream_event(wiremux_auth::Wire::Converse, &usage)
            .expect("stream");
        let value: Value = serde_json::from_str(&frame.data).expect("json");
        assert_eq!(value["metadata"]["usage"]["outputTokens"], 12, "{value}");
        assert_eq!(value["metadata"]["usage"]["totalTokens"], 12, "{value}");
    }

    #[test]
    fn converse_audio_delta_writes_wav_format() {
        let wav = IrStreamEvent::AudioDelta {
            data: "AAAA".into(),
            format: Some("wav".into()),
        };
        let encoded = encode(&wav).expect("wav");
        assert_eq!(
            encoded
                .pointer("/contentBlockStart/start/audio/format")
                .and_then(Value::as_str),
            Some("wav"),
            "{encoded}"
        );
        let err = encode(&IrStreamEvent::AudioDelta {
            data: "AAAA".into(),
            format: Some("xyz".into()),
        })
        .expect_err("xyz");
        let text = err.to_string();
        assert!(text.contains("xyz"), "{text}");
        assert!(!text.contains("mp3"), "{text}");
        assert!(matches!(err, MapError::Invalid(_)));
        let missing = encode(&IrStreamEvent::AudioDelta {
            data: "AAAA".into(),
            format: None,
        })
        .expect("missing");
        assert_eq!(
            missing
                .pointer("/contentBlockStart/start/audio/format")
                .and_then(Value::as_str),
            Some("mp3"),
            "{missing}"
        );
        let complete = encode_complete(std::slice::from_ref(&wav)).expect("complete wav");
        assert_eq!(
            complete
                .pointer("/output/message/content/0/audio/format")
                .and_then(Value::as_str),
            Some("wav"),
            "{complete}"
        );
        let err = encode_complete(&[IrStreamEvent::AudioDelta {
            data: "AAAA".into(),
            format: Some("xyz".into()),
        }])
        .expect_err("complete xyz");
        assert!(matches!(err, MapError::Invalid(_)), "{err}");
        let mut encoder = crate::StreamEncoder::new(crate::Wire::Converse);
        let frames = encoder.push(wav).expect("push");
        let blob: String = frames.iter().map(|frame| frame.data.as_str()).collect();
        assert!(blob.contains("\"format\":\"wav\""), "{blob}");
        assert!(!blob.contains("mp3"), "{blob}");
    }
}
