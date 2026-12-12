//! Anthropic Messages SSE (`event:` + `data:`).

use serde_json::{Value, json};

use crate::ir::IrStreamEvent;
use crate::map::MapError;

use super::usage;
use super::{MAX_CONTENT_BLOCK_INDEX, RawSse, check_index, protocol, str_field};

pub(super) fn decode(name: &str, value: &Value) -> Result<Option<IrStreamEvent>, MapError> {
    match name {
        "ping" => Ok(None),
        "error" => {
            let err = value.get("error").unwrap_or(value);
            let ty = str_field(err, "type").unwrap_or_else(|| "error".into());
            let msg = str_field(err, "message").unwrap_or_default();
            Err(MapError::Invalid(format!("{ty}: {msg}")))
        }
        "message_stop" => Ok(Some(IrStreamEvent::Done)),
        "message_start" => {
            if let Some(usage) = value.pointer("/message/usage") {
                Ok(Some(usage::from_anthropic(usage)))
            } else {
                Ok(Some(protocol(name, value)))
            }
        }
        "content_block_start" => {
            check_index(value, "index", MAX_CONTENT_BLOCK_INDEX, "content block")?;
            let block = value.get("content_block").unwrap_or(value);
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use") => Ok(Some(IrStreamEvent::ToolCallStart {
                    id: crate::map::require_tool_id(
                        str_field(block, "id").as_deref(),
                        "tool_use id",
                    )?,
                    name: str_field(block, "name").unwrap_or_default(),
                    thought_signature: None,
                    index: block_index(value),
                })),
                Some("image") => Ok(Some(
                    image_delta_from_block(block).unwrap_or_else(|| protocol(name, value)),
                )),
                Some("redacted_thinking") => {
                    if str_field(block, "data").filter(|s| !s.is_empty()).is_none() {
                        return Ok(None);
                    }
                    Ok(Some(protocol(name, value)))
                }
                _ => Ok(Some(protocol(name, value))),
            }
        }
        "content_block_delta" => {
            check_index(value, "index", MAX_CONTENT_BLOCK_INDEX, "content block")?;
            let delta = value.get("delta").unwrap_or(value);
            match delta.get("type").and_then(Value::as_str) {
                Some("text_delta") => nonempty_text(str_field(delta, "text"), |text| {
                    IrStreamEvent::TextDelta { text }
                }),
                Some("thinking_delta") => nonempty_text(str_field(delta, "thinking"), |text| {
                    IrStreamEvent::ReasoningDelta { text }
                }),
                Some("signature_delta") => {
                    nonempty_text(str_field(delta, "signature"), |signature| {
                        IrStreamEvent::ReasoningSignature { signature }
                    })
                }
                Some("input_json_delta") => Ok(Some(IrStreamEvent::ToolCallArgDelta {
                    delta: str_field(delta, "partial_json").unwrap_or_default(),
                    index: block_index(value),
                })),
                Some("citations_delta") => {
                    let citation = delta.get("citation").unwrap_or(delta);
                    match annotation_from_messages_citation(citation) {
                        Some(annotation) => Ok(Some(IrStreamEvent::AnnotationAdded { annotation })),
                        // A document citation has no URL. Dropping it loses cited_text.
                        None if citation.get("type").and_then(Value::as_str).is_some() => {
                            Ok(Some(protocol(name, value)))
                        }
                        None => Ok(None),
                    }
                }
                _ => Ok(Some(protocol(name, value))),
            }
        }
        "content_block_stop" => {
            check_index(value, "index", MAX_CONTENT_BLOCK_INDEX, "content block")?;
            Ok(Some(protocol(name, value)))
        }
        "message_delta" => {
            if message_delta_has_both_stop_fields(value) {
                return Err(MapError::Invalid(MESSAGE_DELTA_BOTH_STOPS.into()));
            }
            if let Some(reason) = message_delta_stop_reason(value) {
                Ok(Some(IrStreamEvent::FinishReason {
                    reason: map_stop_reason(reason).to_string(),
                    vendor: None,
                }))
            } else if let Some(text) = stop_details_explanation(value) {
                Ok(Some(IrStreamEvent::RefusalDelta { text }))
            } else if let Some(text) = message_delta_stop_sequence(value) {
                Ok(Some(IrStreamEvent::StopSequence {
                    text: text.to_string(),
                }))
            } else if let Some(usage) = value.get("usage").filter(|v| v.is_object()) {
                Ok(Some(usage::from_anthropic(usage)))
            } else if let Some(event) = message_delta_diagnostics(value)
                .or_else(|| message_delta_container(value))
                .or_else(|| message_delta_context(value))
            {
                Ok(Some(event))
            } else {
                Ok(Some(protocol(name, value)))
            }
        }
        other => Ok(Some(protocol(other, value))),
    }
}

/// Base64 image block (`source.type` absent or `"base64"`).
/// Empty `data` and non-image media types stay `None` so the caller
/// keeps the Protocol path.
pub(super) fn image_delta_from_block(block: &Value) -> Option<IrStreamEvent> {
    let source = block.get("source")?;
    match source.get("type").and_then(Value::as_str) {
        None | Some("base64") => {}
        Some(_) => return None,
    }
    let data = source
        .get("data")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let media_type = source.get("media_type").and_then(Value::as_str)?;
    if !media_type.to_ascii_lowercase().starts_with("image/") {
        return None;
    }
    Some(IrStreamEvent::ImageDelta {
        media_type: media_type.to_string(),
        data: data.to_string(),
    })
}

pub(super) fn annotation_from_messages_citation(citation: &Value) -> Option<Value> {
    let ty = citation.get("type").and_then(Value::as_str).unwrap_or("");
    let url = match ty {
        "web_search_result_location" => citation.get("url").and_then(Value::as_str),
        "search_result_location" => citation.get("source").and_then(Value::as_str),
        _ => None,
    }
    .filter(|s| !s.is_empty())?;
    let mut out = json!({ "type": "url_citation", "url": url });
    if let Some(title) = citation
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out["title"] = json!(title);
    }
    for key in ["encrypted_index", "cited_text"] {
        if let Some(value) = citation
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out[key] = json!(value);
        }
    }
    Some(out)
}

pub(super) fn citation_from_annotation(annotation: &Value) -> Value {
    let url = super::chat::annotation_url(annotation).unwrap_or("");
    let text_field = |key: &str| {
        annotation
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
    };
    let mut citation = json!({
        "type": "web_search_result_location",
        "url": url,
        "encrypted_index": text_field("encrypted_index"),
        "cited_text": text_field("cited_text"),
    });
    if let Some(title) = super::chat::annotation_title(annotation) {
        citation["title"] = json!(title);
    }
    citation
}

fn block_index(value: &Value) -> u32 {
    value
        .get("index")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

/// `diagnostics.cache_miss_reason` when it is present and not null.
/// A string and an object both count. Complete-body decode still
/// requires an object and does not call this.
pub(super) fn message_delta_diagnostics(value: &Value) -> Option<IrStreamEvent> {
    let reason = value
        .pointer("/diagnostics/cache_miss_reason")
        .filter(|reason| !reason.is_null())?;
    Some(IrStreamEvent::Diagnostics {
        cache_miss_reason: reason.clone(),
    })
}

pub(super) fn message_delta_container(value: &Value) -> Option<IrStreamEvent> {
    let container = value
        .get("container")
        .filter(|container| container.is_object())?;
    Some(IrStreamEvent::Container {
        value: container.clone(),
    })
}

pub(super) fn message_delta_context(value: &Value) -> Option<IrStreamEvent> {
    let managed = value
        .get("context_management")
        .filter(|managed| managed.is_object())?;
    Some(IrStreamEvent::ContextManagement {
        value: managed.clone(),
    })
}

pub(super) fn stop_details_explanation(value: &Value) -> Option<String> {
    value
        .pointer("/delta/stop_details/explanation")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn nonempty_text(
    text: Option<String>,
    wrap: impl FnOnce(String) -> IrStreamEvent,
) -> Result<Option<IrStreamEvent>, MapError> {
    Ok(text.filter(|s| !s.is_empty()).map(wrap))
}

pub(super) fn encode(ev: &IrStreamEvent) -> Result<RawSse, MapError> {
    let (event, data) = match ev {
        IrStreamEvent::TextDelta { text } | IrStreamEvent::AudioTranscriptDelta { text } => (
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": text }
            }),
        ),
        IrStreamEvent::RefusalDelta { text } => (
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {
                    "stop_details": {
                        "type": "refusal",
                        "explanation": text
                    }
                }
            }),
        ),
        IrStreamEvent::ReasoningDelta { text } => (
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "thinking_delta", "thinking": text }
            }),
        ),
        IrStreamEvent::ReasoningSignature { signature } => (
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "signature_delta", "signature": signature }
            }),
        ),
        IrStreamEvent::ToolCallStart {
            id, name, index, ..
        } => (
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": index,
                "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} }
            }),
        ),
        IrStreamEvent::CustomToolCallStart {
            id, name, index, ..
        } => (
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": index,
                "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} }
            }),
        ),
        IrStreamEvent::ToolCallArgDelta { delta, index } => (
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": index,
                "delta": { "type": "input_json_delta", "partial_json": delta }
            }),
        ),
        IrStreamEvent::CustomToolCallInputDelta { delta, index } => {
            let partial = crate::map::response_custom_tool_input(delta).to_string();
            (
                "content_block_delta",
                json!({
                    "type": "content_block_delta",
                    "index": index,
                    "delta": { "type": "input_json_delta", "partial_json": partial }
                }),
            )
        }
        IrStreamEvent::AnnotationAdded { annotation } => (
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "citations_delta", "citation": citation_from_annotation(annotation) }
            }),
        ),
        IrStreamEvent::ServiceTier { tier } => match usage_service_tier_to_messages(tier) {
            Some(mapped) => (
                "message_start",
                json!({
                    "type": "message_start",
                    "message": {
                        "usage": {
                            "input_tokens": 0,
                            "output_tokens": 0,
                            "service_tier": mapped
                        }
                    }
                }),
            ),
            None => return Err(super::stream_cannot_encode("messages", ev)),
        },
        IrStreamEvent::ImageDelta { media_type, data } => (
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": media_type,
                        "data": data
                    }
                }
            }),
        ),
        IrStreamEvent::AudioDelta { .. }
        | IrStreamEvent::Logprobs { .. }
        | IrStreamEvent::Created { .. }
        | IrStreamEvent::Metadata { .. }
        | IrStreamEvent::Moderation { .. } => {
            return Err(super::stream_cannot_encode("messages", ev));
        }
        IrStreamEvent::ToolCallEnd => (
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": 0 }),
        ),
        IrStreamEvent::Usage {
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            inference_geo,
            ..
        } => (
            "message_delta",
            usage::encode_anthropic(
                *prompt_tokens,
                *completion_tokens,
                *cache_read_tokens,
                *cache_write_tokens,
                *reasoning_tokens,
                inference_geo.as_deref(),
            ),
        ),
        IrStreamEvent::FinishReason { reason, .. } => (
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": { "stop_reason": encode_stop_reason(reason), "stop_sequence": null }
            }),
        ),
        IrStreamEvent::Diagnostics { cache_miss_reason } => (
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {},
                "diagnostics": { "cache_miss_reason": cache_miss_reason }
            }),
        ),
        IrStreamEvent::Container { value } => (
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {},
                "container": value
            }),
        ),
        IrStreamEvent::StopSequence { text } => (
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": { "stop_sequence": text }
            }),
        ),
        IrStreamEvent::SearchEntryPoint { .. }
        | IrStreamEvent::ToolCallSignature { .. }
        | IrStreamEvent::OpenToolCall { .. }
        | IrStreamEvent::WebSearchQueries { .. } => {
            return Err(super::stream_cannot_encode("messages", ev));
        }
        IrStreamEvent::ContextManagement { value } => (
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {},
                "context_management": value
            }),
        ),
        IrStreamEvent::Done => ("message_stop", json!({ "type": "message_stop" })),
        IrStreamEvent::Protocol { .. } | IrStreamEvent::Unknown { .. } => {
            return Err(MapError::Invalid(
                "protocol/unknown events are encoded at the stream root".into(),
            ));
        }
    };
    Ok(RawSse {
        event: Some(event.into()),
        data: data.to_string(),
    })
}

pub(super) const MESSAGE_DELTA_BOTH_STOPS: &str = "decode_stream_event cannot represent a Messages message_delta that has both stop_reason and stop_sequence; use decode_stream_events";

pub(super) fn message_delta_stop_reason(value: &Value) -> Option<&str> {
    value.pointer("/delta/stop_reason").and_then(Value::as_str)
}

pub(super) fn message_delta_stop_sequence(value: &Value) -> Option<&str> {
    value
        .pointer("/delta/stop_sequence")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

pub(super) fn message_delta_has_both_stop_fields(value: &Value) -> bool {
    message_delta_stop_reason(value).is_some() && message_delta_stop_sequence(value).is_some()
}

pub(super) fn map_stop_reason(reason: &str) -> &str {
    match reason {
        "refusal" => "content_filter",
        "max_tokens" => "max_tokens",
        "tool_use" => "tool_calls",
        "end_turn" => "stop",
        other => other,
    }
}

pub(super) fn service_tier_from_usage(usage: &Value) -> Option<String> {
    let raw = usage.get("service_tier").and_then(Value::as_str)?.trim();
    if raw.eq_ignore_ascii_case("priority") {
        Some("priority".into())
    } else if raw.eq_ignore_ascii_case("standard") {
        Some("default".into())
    } else {
        None
    }
}

/// Dest Messages Usage `service_tier` is `standard` | `priority` | `batch`.
/// That list is destination spellings, not the inputs of this function.
/// Dest Chat `priority` is 1:1; dest Chat `default` maps to `standard`.
/// A tier outside the wire's set is `MapError::Invalid`, not an empty
/// text delta or an empty metadata object.
pub(super) fn usage_service_tier_to_messages(tier: &str) -> Option<String> {
    match tier.trim().to_ascii_lowercase().as_str() {
        "priority" => Some("priority".into()),
        "default" | "standard" => Some("standard".into()),
        _ => None,
    }
}

pub(super) fn encode_stop_reason(reason: &str) -> &str {
    match reason {
        "stop" | "end_turn" => "end_turn",
        "length" | "max_tokens" => "max_tokens",
        "tool_calls" | "tool_use" => "tool_use",
        "content_filter" | "content-filter" | "malformed_function_call" => "refusal",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use crate::ir::IrStreamEvent;

    use super::{annotation_from_messages_citation, citation_from_annotation, encode_stop_reason};

    #[test]
    fn web_citation_keeps_encrypted_index_and_cited_text() {
        let citation = serde_json::json!({
            "type": "web_search_result_location",
            "url": "https://example.com",
            "title": "Example",
            "encrypted_index": "idx",
            "cited_text": "example.com"
        });
        let annotation = annotation_from_messages_citation(&citation).expect("annotation");
        let back = citation_from_annotation(&annotation);
        assert_eq!(
            back.get("encrypted_index").and_then(|v| v.as_str()),
            Some("idx")
        );
        assert_eq!(
            back.get("cited_text").and_then(|v| v.as_str()),
            Some("example.com")
        );
        assert_eq!(
            back.get("url").and_then(|v| v.as_str()),
            Some("https://example.com")
        );
    }

    fn messages_profile() -> wiremux_auth::ResolvedProfile {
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

    fn round_trip(event: &IrStreamEvent) -> Vec<IrStreamEvent> {
        let raw =
            super::super::encode_stream_event(wiremux_auth::Wire::Messages, event).expect("encode");
        super::super::decode_stream_events(wiremux_auth::Wire::Messages, &raw, &messages_profile())
            .expect("decode")
    }

    #[test]
    fn messages_delta_keeps_diagnostics_container_and_context() {
        let diagnostics = round_trip(&IrStreamEvent::Diagnostics {
            cache_miss_reason: serde_json::json!("cold"),
        });
        assert!(
            matches!(
                diagnostics.as_slice(),
                [IrStreamEvent::Diagnostics { cache_miss_reason }]
                    if cache_miss_reason.as_str() == Some("cold")
            ),
            "{diagnostics:?}"
        );

        let container = round_trip(&IrStreamEvent::Container {
            value: serde_json::json!({"id": "box"}),
        });
        assert!(
            matches!(
                container.as_slice(),
                [IrStreamEvent::Container { value }] if value["id"] == "box"
            ),
            "{container:?}"
        );

        let managed = round_trip(&IrStreamEvent::ContextManagement {
            value: serde_json::json!({"edits": []}),
        });
        assert!(
            matches!(
                managed.as_slice(),
                [IrStreamEvent::ContextManagement { value }] if value["edits"].as_array().is_some()
            ),
            "{managed:?}"
        );

        let stop = round_trip(&IrStreamEvent::StopSequence { text: "END".into() });
        assert!(
            matches!(
                stop.as_slice(),
                [IrStreamEvent::StopSequence { text }] if text == "END"
            ),
            "{stop:?}"
        );

        let both = super::super::RawSse {
            event: Some("message_delta".into()),
            data: r#"{"type":"message_delta","delta":{},"usage":{"output_tokens":4},"diagnostics":{"cache_miss_reason":"cold"}}"#
                .into(),
        };
        let events = super::super::decode_stream_events(
            wiremux_auth::Wire::Messages,
            &both,
            &messages_profile(),
        )
        .expect("usage and diagnostics");
        assert!(
            matches!(
                events.as_slice(),
                [
                    IrStreamEvent::Diagnostics { cache_miss_reason },
                    IrStreamEvent::Usage {
                        completion_tokens: 4,
                        ..
                    },
                ] if cache_miss_reason.as_str() == Some("cold")
            ),
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, IrStreamEvent::Protocol { .. })),
            "{events:?}"
        );
    }

    #[test]
    fn content_filter_and_malformed_call_encode_as_refusal() {
        assert_eq!(encode_stop_reason("content_filter"), "refusal");
        assert_eq!(encode_stop_reason("content-filter"), "refusal");
        assert_eq!(encode_stop_reason("malformed_function_call"), "refusal");
        assert_eq!(encode_stop_reason("stop"), "end_turn");
        assert_eq!(encode_stop_reason("tool_calls"), "tool_use");
        assert_eq!(encode_stop_reason("max_tokens"), "max_tokens");
    }

    fn message_delta(data: &str) -> super::super::RawSse {
        super::super::RawSse {
            event: Some("message_delta".into()),
            data: data.into(),
        }
    }

    #[test]
    fn singular_message_delta_with_stop_reason_and_sequence_names_decode_stream_events() {
        let profile = messages_profile();
        let both = message_delta(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":"ENDSTOP"}}"#,
        );
        let err = super::super::decode_stream_event(wiremux_auth::Wire::Messages, &both, &profile)
            .expect_err("both");
        let text = err.to_string();
        assert_eq!(text, super::MESSAGE_DELTA_BOTH_STOPS);
        assert!(!text.contains("ENDSTOP"), "{text}");
        let events =
            super::super::decode_stream_events(wiremux_auth::Wire::Messages, &both, &profile)
                .expect("plural both");
        assert!(
            events.iter().any(|event| matches!(
                event,
                IrStreamEvent::StopSequence { text } if text == "ENDSTOP"
            )),
            "{events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                IrStreamEvent::FinishReason { reason, vendor: None } if reason == "stop"
            )),
            "{events:?}"
        );

        let sequence =
            message_delta(r#"{"type":"message_delta","delta":{"stop_sequence":"ENDSTOP"}}"#);
        let one =
            super::super::decode_stream_event(wiremux_auth::Wire::Messages, &sequence, &profile)
                .expect("sequence");
        assert!(
            matches!(one, Some(IrStreamEvent::StopSequence { ref text }) if text == "ENDSTOP"),
            "{one:?}"
        );

        let spaces = message_delta(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":"   "}}"#,
        );
        let reason =
            super::super::decode_stream_event(wiremux_auth::Wire::Messages, &spaces, &profile)
                .expect("spaces");
        assert!(
            matches!(reason, Some(IrStreamEvent::FinishReason { .. })),
            "{reason:?}"
        );
        let spaced =
            super::super::decode_stream_events(wiremux_auth::Wire::Messages, &spaces, &profile)
                .expect("plural spaces");
        assert!(
            !spaced
                .iter()
                .any(|event| matches!(event, IrStreamEvent::StopSequence { .. })),
            "{spaced:?}"
        );

        let empty_reason = message_delta(
            r#"{"type":"message_delta","delta":{"stop_reason":"","stop_sequence":"ENDSTOP"}}"#,
        );
        let empty_err = super::super::decode_stream_event(
            wiremux_auth::Wire::Messages,
            &empty_reason,
            &profile,
        )
        .expect_err("empty reason");
        let empty_text = empty_err.to_string();
        assert_eq!(empty_text, super::MESSAGE_DELTA_BOTH_STOPS);
        assert!(!empty_text.contains("ENDSTOP"), "{empty_text}");
        let empty_events = super::super::decode_stream_events(
            wiremux_auth::Wire::Messages,
            &empty_reason,
            &profile,
        )
        .expect("plural empty reason");
        assert!(
            empty_events.iter().any(|event| matches!(
                event,
                IrStreamEvent::StopSequence { text } if text == "ENDSTOP"
            )),
            "{empty_events:?}"
        );
        assert!(
            empty_events.iter().any(|event| matches!(
                event,
                IrStreamEvent::FinishReason { reason, vendor: None } if reason.is_empty()
            )),
            "{empty_events:?}"
        );

        let rich = message_delta(
            r#"{"type":"message_delta","delta":{"stop_reason":"stop_sequence","stop_sequence":"END"},"usage":{"output_tokens":4},"container":{"id":"box"}}"#,
        );
        let rich_err =
            super::super::decode_stream_event(wiremux_auth::Wire::Messages, &rich, &profile)
                .expect_err("rich");
        assert_eq!(rich_err.to_string(), super::MESSAGE_DELTA_BOTH_STOPS);
        let rich_events =
            super::super::decode_stream_events(wiremux_auth::Wire::Messages, &rich, &profile)
                .expect("plural rich");
        assert!(
            rich_events.iter().any(|event| matches!(
                event,
                IrStreamEvent::Container { value } if value["id"] == "box"
            )),
            "{rich_events:?}"
        );
        assert!(
            rich_events.iter().any(|event| matches!(
                event,
                IrStreamEvent::StopSequence { text } if text == "END"
            )),
            "{rich_events:?}"
        );
        assert!(
            rich_events.iter().any(|event| matches!(
                event,
                IrStreamEvent::FinishReason { reason, vendor: None } if reason == "stop_sequence"
            )),
            "{rich_events:?}"
        );
        assert!(
            rich_events.iter().any(|event| matches!(
                event,
                IrStreamEvent::Usage {
                    completion_tokens: 4,
                    ..
                }
            )),
            "{rich_events:?}"
        );
    }
}
