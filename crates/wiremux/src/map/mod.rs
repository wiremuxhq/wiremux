//! Bidirectional request encode/decode for the v1 dialects.

mod chat;
mod converse;
mod gemini;
mod messages;
mod responses;
mod tools;

pub(crate) use converse::converse_service_tier;
pub(crate) use gemini::{gemini_decode_service_tier, gemini_service_tier};
pub(crate) use messages::cache_floor_tokens as messages_cache_floor_tokens;
pub use messages::restore_same_wire_messages_tool_choice;

use std::collections::BTreeMap;

use serde_json::Value;
use wiremux_auth::{ForbiddenFieldPolicy, ResolvedProfile, ToolNameCase, Wire};

use crate::ir::{IrDocumentSource, IrItem, IrPart, IrRequest, IrSampling, LossAction, LossReport};

/// Failure from request decode or encode.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MapError {
    /// Body is not valid JSON.
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Policy refused the map (never a silent strip).
    #[error("hard-error at {path}: {detail}")]
    HardError {
        /// JSON-ish path of the refused field.
        path: String,
        /// Why the map failed.
        detail: String,
    },
    /// Request shape cannot be interpreted.
    #[error("{0}")]
    Invalid(String),
}

impl MapError {
    fn hard(path: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::HardError {
            path: path.into(),
            detail: detail.into(),
        }
    }
}

/// The field is an array, or it is absent. A present non-array is dropped.
pub(super) fn array_or_drop<'a>(
    value: &'a Value,
    key: &str,
    report: &mut LossReport,
) -> &'a [Value] {
    match value.get(key) {
        Some(Value::Array(items)) => items.as_slice(),
        Some(other) => {
            report.record(
                key,
                LossAction::Drop,
                format!("{key} must be an array, got {}", json_kind(other)),
            );
            &[]
        }
        None => &[],
    }
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// A JSON object field. A non-object stays visible under `wrap_key` and
/// is a Degrade. An empty object would drop the caller's text.
pub(super) fn json_object_or_raw(
    raw_text: &str,
    path: &str,
    report: &mut LossReport,
    detail: &str,
    wrap_key: &str,
) -> Value {
    let (value, degraded) = json_object_or_wrapped(raw_text, wrap_key);
    if degraded {
        report.record(path, LossAction::Degrade, detail);
    }
    value
}

/// JSON object passes through. Anything else is `{ wrap_key: value }`.
/// The bool is true when the text was wrapped.
fn json_object_or_wrapped(raw_text: &str, wrap_key: &str) -> (Value, bool) {
    match serde_json::from_str::<Value>(raw_text) {
        Ok(value) if value.is_object() => (value, false),
        Ok(value) => (wrapped_json(wrap_key, value), true),
        Err(_) => (
            wrapped_json(wrap_key, Value::String(raw_text.to_string())),
            true,
        ),
    }
}

fn wrapped_json(wrap_key: &str, value: Value) -> Value {
    let mut map = serde_json::Map::new();
    map.insert(wrap_key.to_string(), value);
    Value::Object(map)
}

/// Custom-tool input on a response wire that has no custom-tool frame.
/// Empty input stays `{}`. Any other non-object is `{ "raw": ... }`,
/// the same object the request encoder writes.
pub(crate) fn response_custom_tool_input(raw_text: &str) -> Value {
    if raw_text.is_empty() {
        return Value::Object(serde_json::Map::new());
    }
    json_object_or_wrapped(raw_text, "raw").0
}

/// Drop a leading UTF-8 BOM. Notepad and PowerShell write one, and
/// serde_json then reports invalid JSON at column 1.
fn without_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

/// Decode a dialect request body into IR. Does not apply profile policy.
pub fn decode(wire: Wire, bytes: &[u8]) -> Result<(IrRequest, LossReport), MapError> {
    let value: Value = match serde_json::from_slice(without_utf8_bom(bytes)) {
        Ok(value) => value,
        Err(err) => {
            return Err(MapError::Invalid(format!(
                "request body for wire `{}` is invalid JSON: {err}",
                wire.as_str()
            )));
        }
    };
    if !value.is_object() {
        return Err(MapError::Invalid(format!(
            "request body for wire `{}` must be a JSON object, got {}",
            wire.as_str(),
            json_kind(&value)
        )));
    }
    match wire {
        Wire::ChatCompletions => chat::decode(&value),
        Wire::Messages => messages::decode(&value),
        Wire::Responses => responses::decode(&value),
        Wire::Gemini => gemini::decode(&value),
        Wire::Converse => converse::decode(&value),
        _ => Err(MapError::Invalid(format!(
            "unsupported wire `{}`",
            wire.as_str()
        ))),
    }
}

/// `detail` has a slot on Chat Completions and Responses. Other wires must say so.
pub(super) fn note_dropped_image_detail(detail: Option<&str>, wire: &str, report: &mut LossReport) {
    if detail.is_some_and(|text| !text.is_empty()) {
        report.record(
            "part.image.detail",
            LossAction::Drop,
            format!("image detail has no {wire} slot"),
        );
    }
}

/// Citations and context have no slot on Chat, Responses, or Gemini.
/// Call only after the file itself is kept. `Some(false)` is still a drop.
fn note_dropped_document_sidecar(
    citations_enabled: Option<bool>,
    context: Option<&str>,
    wire: &str,
    report: &mut LossReport,
) {
    if citations_enabled.is_some() {
        report.record(
            "part.document.citations",
            LossAction::Drop,
            format!("citations has no {wire} slot"),
        );
    }
    if context.map(str::trim).is_some_and(|text| !text.is_empty()) {
        report.record(
            "part.document.context",
            LossAction::Drop,
            format!("context has no {wire} slot"),
        );
    }
}

/// Chat and Responses `prompt_cache_breakpoint`, when the part carries one.
pub(super) fn with_prompt_cache(part: Option<IrPart>, src: &Value) -> Option<IrPart> {
    let part = part?;
    let Some(marker) = src.get("prompt_cache_breakpoint") else {
        return Some(part);
    };
    if !marker.is_object() {
        return Some(part);
    }
    let mode = marker
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|mode| !mode.is_empty())
        .unwrap_or("explicit");
    Some(IrPart::PromptCacheBreakpoint {
        mode: mode.to_string(),
        inner: Box::new(part),
    })
}

/// Split a part into its payload and an optional cache breakpoint mode.
pub(super) fn peel_prompt_cache(part: &IrPart) -> (&IrPart, Option<&str>) {
    match part {
        IrPart::PromptCacheBreakpoint { mode, inner } => (inner, Some(mode.as_str())),
        other => (other, None),
    }
}

/// Payload plus every cache breakpoint mode, outermost first.
pub(super) fn peel_prompt_cache_modes(part: &IrPart) -> (&IrPart, Vec<&str>) {
    let mut modes = Vec::new();
    let mut current = part;
    while let IrPart::PromptCacheBreakpoint { mode, inner } = current {
        modes.push(mode.as_str());
        current = inner.as_ref();
    }
    (current, modes)
}

/// Payload plus the outermost cache breakpoint mode.
/// Every nested breakpoint unwraps. The first layer's mode is kept.
pub(super) fn peel_prompt_cache_all(part: &IrPart) -> (&IrPart, Option<&str>) {
    let IrPart::PromptCacheBreakpoint { mode, inner } = part else {
        return (part, None);
    };
    let mut current = inner.as_ref();
    while let IrPart::PromptCacheBreakpoint { inner, .. } = current {
        current = inner.as_ref();
    }
    (current, Some(mode.as_str()))
}

/// Write `prompt_cache_breakpoint` when this wire has the field.
/// Other wires keep the part and record the drop.
pub(super) fn apply_prompt_cache(
    value: &mut Value,
    mode: Option<&str>,
    keep: bool,
    report: &mut LossReport,
) {
    let Some(mode) = mode.filter(|mode| !mode.is_empty()) else {
        return;
    };
    if !keep {
        report.record(
            "part.prompt_cache_breakpoint",
            LossAction::Drop,
            "prompt cache breakpoint has no slot",
        );
        return;
    }
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "prompt_cache_breakpoint".to_string(),
            serde_json::json!({ "mode": mode }),
        );
    }
}

/// Mode when a system or developer role is one text part with a breakpoint.
pub(super) fn role_text_breakpoint(parts: &[IrPart]) -> Option<String> {
    if parts.len() != 1 {
        return None;
    }
    peel_prompt_cache(&parts[0]).1.map(str::to_string)
}

/// Parts to keep in order when a role has more than one block and a breakpoint.
pub(super) fn role_content_parts(parts: &[IrPart]) -> Vec<IrPart> {
    if parts.len() > 1 && parts.iter().any(|part| peel_prompt_cache(part).1.is_some()) {
        parts.to_vec()
    } else {
        Vec::new()
    }
}

/// Record a dropped system or developer breakpoint on wires that have no field.
pub(super) fn note_role_breakpoint(mode: Option<&str>, report: &mut LossReport) {
    if mode.is_some_and(|mode| !mode.is_empty()) {
        report.record(
            "part.prompt_cache_breakpoint",
            LossAction::Drop,
            "prompt cache breakpoint has no slot",
        );
    }
}

/// Text to send when a system or developer role has ordered parts.
/// Non-text parts have no slot on Messages, Gemini, and Converse.
pub(super) fn system_role_text(
    text: &str,
    content_parts: &[IrPart],
    report: &mut LossReport,
) -> String {
    if content_parts.is_empty() {
        return text.to_string();
    }
    let mut texts = Vec::new();
    for part in content_parts {
        let (inner, _) = peel_prompt_cache_all(part);
        match inner {
            IrPart::Text(value) => texts.push(value.as_str()),
            IrPart::Thinking { text, .. } => texts.push(text.as_str()),
            IrPart::PromptCacheBreakpoint { .. } => {}
            IrPart::ImageUrl { .. } | IrPart::ImageBase64 { .. } => {
                report.record(
                    "part.image",
                    LossAction::Drop,
                    "system role has no image slot",
                );
            }
            IrPart::Document { .. } => {
                report.record(
                    "part.document",
                    LossAction::Drop,
                    "system role has no document slot",
                );
            }
            IrPart::Audio { .. } => {
                report.record(
                    "part.audio",
                    LossAction::Drop,
                    "system role has no audio slot",
                );
            }
            IrPart::Raw { .. } => {
                report.record("part.raw", LossAction::Drop, "system role has no slot");
            }
        }
    }
    texts.join("")
}

/// Responses `input_image.file_id` with no URL.
/// Chat, Messages, Converse, and Gemini have no slot for that image.
pub(super) fn image_file_id_without_url(url: &str, file_id: Option<&str>) -> bool {
    url.is_empty() && file_id.is_some_and(|id| !id.is_empty())
}

/// Record a Drop when `file_id` is the only image identity and this wire cannot send it.
pub(super) fn drop_image_file_id_without_url(
    url: &str,
    file_id: Option<&str>,
    report: &mut LossReport,
) -> bool {
    if image_file_id_without_url(url, file_id) {
        report.record("part.image.file_id", LossAction::Drop, "no slot");
        true
    } else {
        false
    }
}

pub(super) fn dropped_details(report: &LossReport) -> Vec<&str> {
    report
        .events
        .iter()
        .filter(|event| event.action == LossAction::Drop)
        .map(|event| event.detail.as_str())
        .collect()
}

/// A blank or whitespace tool id is not a call. Converse already
/// rejects it. The other wires must fail here too, before encode
/// writes `""`, `"  "`, or a Messages id of `_`.
pub(super) fn reject_blank_tool_ids(ir: &IrRequest) -> Result<(), MapError> {
    for (idx, item) in ir.items.iter().enumerate() {
        let call_id = match item {
            IrItem::FunctionCall { call_id, .. }
            | IrItem::CustomToolCall { call_id, .. }
            | IrItem::FunctionOutput { call_id, .. } => call_id.as_str(),
            _ => continue,
        };
        if call_id.trim().is_empty() {
            return Err(MapError::hard(
                format!("items[{idx}]"),
                "tool call id is empty",
            ));
        }
    }
    Ok(())
}

/// A function or custom tool call with no name is not a call.
/// Tool definitions already fail this way. The call must too.
pub(super) fn reject_blank_tool_names(ir: &IrRequest) -> Result<(), MapError> {
    for (idx, item) in ir.items.iter().enumerate() {
        let name = match item {
            IrItem::FunctionCall { name, .. } | IrItem::CustomToolCall { name, .. } => {
                name.as_str()
            }
            _ => continue,
        };
        if name.trim().is_empty() {
            return Err(MapError::hard(
                format!("items[{idx}]"),
                "tool call name is empty",
            ));
        }
    }
    Ok(())
}

/// Missing, empty, and whitespace-only tool ids are not an identity.
pub(crate) fn require_tool_id(id: Option<&str>, what: &str) -> Result<String, MapError> {
    match id {
        Some(id) if !id.trim().is_empty() => Ok(id.to_string()),
        _ => Err(MapError::Invalid(format!("{what} is empty"))),
    }
}

/// Chat Completions, Responses, and Gemini have no vendor field for a
/// failed tool. A drop would send the same body as a success. Messages
/// writes `is_error` and Converse writes `toolResult.status`, so those
/// encoders do not call this.
pub(super) fn refuse_tool_error_without_slot(ir: &IrRequest, wire: Wire) -> Result<(), MapError> {
    for (idx, item) in ir.items.iter().enumerate() {
        if let IrItem::FunctionOutput { is_error: true, .. } = item {
            return Err(MapError::hard(
                format!("items[{idx}].is_error"),
                format!("{} has no tool error field", wire.as_str()),
            ));
        }
    }
    Ok(())
}

/// Encode IR into a dialect request body. Applies `tool_type_policy` and fingerprint.
pub fn encode(
    wire: Wire,
    ir: &IrRequest,
    profile: &ResolvedProfile,
) -> Result<(Vec<u8>, LossReport), MapError> {
    let mut report = LossReport::default();
    let mut ir = apply_system_prefix(ir, profile);
    strip_or_refuse_store(&mut ir, profile, &mut report)?;
    let prepared = tools::prepare_tools(wire, &ir, profile, &mut report)?;
    let mut body = match wire {
        Wire::ChatCompletions => chat::encode(&ir, &prepared, &mut report)?,
        Wire::Messages => messages::encode(&ir, &prepared, &mut report)?,
        Wire::Responses => responses::encode(&ir, &prepared, profile, &mut report)?,
        Wire::Gemini => gemini::encode(&ir, &prepared, &mut report)?,
        Wire::Converse => converse::encode(&ir, &prepared, &mut report)?,
        _ => {
            return Err(MapError::Invalid(format!(
                "unsupported wire `{}`",
                wire.as_str()
            )));
        }
    };
    merge_extra_body(&mut body, profile);
    apply_forbidden_fields(&mut body, profile, &mut report)?;
    Ok((serde_json::to_vec(&body)?, report))
}

fn apply_system_prefix(ir: &IrRequest, profile: &ResolvedProfile) -> IrRequest {
    let mut out = ir.clone();
    let Some(prefix) = profile
        .fingerprint
        .as_ref()
        .and_then(|fp| fp.system_prompt_prefix.as_deref())
    else {
        return out;
    };
    if prefix.is_empty() {
        return out;
    }
    match out
        .items
        .iter_mut()
        .find(|item| matches!(item, IrItem::System { .. }))
    {
        Some(IrItem::System { text, .. }) => {
            if !text.starts_with(prefix) {
                *text = format!("{prefix}{text}");
            }
        }
        _ => out.items.insert(
            0,
            IrItem::System {
                text: prefix.to_string(),
                prompt_cache_breakpoint: None,
                content_parts: vec![],
            },
        ),
    }
    out
}

fn strip_or_refuse_store(
    ir: &mut IrRequest,
    profile: &ResolvedProfile,
    report: &mut LossReport,
) -> Result<(), MapError> {
    let Some(fp) = profile.fingerprint.as_ref() else {
        return Ok(());
    };
    if ir.sampling.store.is_none() {
        return Ok(());
    }
    if !fp.forbidden_body_fields.iter().any(|key| key == "store") {
        return Ok(());
    }
    match fp.forbidden_field_policy {
        ForbiddenFieldPolicy::HardError => Err(MapError::hard(
            "sampling.store",
            "forbidden body field `store`",
        )),
        ForbiddenFieldPolicy::Strip => {
            ir.sampling.store = None;
            report.record(
                "sampling.store",
                LossAction::Drop,
                "forbidden_body_fields strip",
            );
            Ok(())
        }
    }
}

fn merge_extra_body(body: &mut Value, profile: &ResolvedProfile) {
    let Some(fp) = profile.fingerprint.as_ref() else {
        return;
    };
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    for (key, value) in &fp.extra_body {
        obj.insert(key.clone(), value.clone());
    }
}

fn apply_forbidden_fields(
    body: &mut Value,
    profile: &ResolvedProfile,
    report: &mut LossReport,
) -> Result<(), MapError> {
    let Some(fp) = profile.fingerprint.as_ref() else {
        return Ok(());
    };
    let Some(obj) = body.as_object_mut() else {
        return Ok(());
    };
    for key in &fp.forbidden_body_fields {
        if !obj.contains_key(key) {
            continue;
        }
        match fp.forbidden_field_policy {
            ForbiddenFieldPolicy::HardError => {
                return Err(MapError::hard(
                    key.clone(),
                    format!("forbidden body field `{key}`"),
                ));
            }
            ForbiddenFieldPolicy::Strip => {
                obj.remove(key);
                report.record(key.clone(), LossAction::Drop, "forbidden_body_fields strip");
            }
        }
    }
    Ok(())
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_string)
}

/// Non-blank Responses assistant `phase`. Blank and whitespace stay absent.
pub(super) fn assistant_phase(phase: &Option<String>) -> Option<&str> {
    phase.as_deref().filter(|value| !value.trim().is_empty())
}

/// Record a Drop when this dest has no assistant `phase` field.
pub(super) fn drop_assistant_phase(phase: &Option<String>, path: &str, report: &mut LossReport) {
    if assistant_phase(phase).is_some() {
        report.record(path, LossAction::Drop, "phase has no slot");
    }
}

fn drop_dest_chat_sampling_extras(s: &IrSampling, report: &mut LossReport) {
    if s.prompt_cache_mode.is_some() {
        report.record("sampling.prompt_cache_mode", LossAction::Drop, "no slot");
    }
    if s.prompt_cache_ttl.is_some() {
        report.record("sampling.prompt_cache_ttl", LossAction::Drop, "no slot");
    }
    if s.moderation_model.is_some() {
        report.record("sampling.moderation_model", LossAction::Drop, "no slot");
    }
    if s.moderation_input.is_some() {
        report.record("sampling.moderation_input", LossAction::Drop, "no slot");
    }
    if s.moderation_output.is_some() {
        report.record("sampling.moderation_output", LossAction::Drop, "no slot");
    }
    if s.include_obfuscation.is_some() {
        report.record("sampling.include_obfuscation", LossAction::Drop, "no slot");
    }
    drop_dest_chat_logit_bias(s, report);
}

fn drop_dest_chat_logit_bias(s: &IrSampling, report: &mut LossReport) {
    if !s.logit_bias.is_empty() {
        report.record("sampling.logit_bias", LossAction::Drop, "no slot");
    }
    if s.prediction.is_some() {
        report.record("sampling.prediction", LossAction::Drop, "no slot");
    }
    if s.web_search_options.is_some() {
        report.record("sampling.web_search_options", LossAction::Drop, "no slot");
    }
}

fn drop_dest_top_logprobs(s: &IrSampling, report: &mut LossReport) {
    if s.top_logprobs.is_some() {
        report.record("sampling.top_logprobs", LossAction::Drop, "no slot");
    }
}

fn drop_dest_logprobs(s: &IrSampling, report: &mut LossReport) {
    if s.logprobs.is_some() {
        report.record("sampling.logprobs", LossAction::Drop, "no slot");
    }
}

fn drop_dest_n_and_penalties(s: &IrSampling, report: &mut LossReport) {
    if s.frequency_penalty.is_some() {
        report.record("sampling.frequency_penalty", LossAction::Drop, "no slot");
    }
    if s.presence_penalty.is_some() {
        report.record("sampling.presence_penalty", LossAction::Drop, "no slot");
    }
    if s.seed.is_some() {
        report.record("sampling.seed", LossAction::Drop, "no slot");
    }
    if s.n.is_some() {
        report.record("sampling.n", LossAction::Drop, "no slot");
    }
    if s.media_resolution.is_some() {
        report.record("sampling.media_resolution", LossAction::Drop, "no slot");
    }
    if s.image_config.is_some() {
        report.record("sampling.image_config", LossAction::Drop, "no slot");
    }
    if s.audio_transcription_config.is_some() {
        report.record(
            "sampling.audio_transcription_config",
            LossAction::Drop,
            "no slot",
        );
    }
    if s.translation_config.is_some() {
        report.record("sampling.translation_config", LossAction::Drop, "no slot");
    }
    if s.affective_dialog.is_some() {
        report.record("sampling.affective_dialog", LossAction::Drop, "no slot");
    }
    if s.enhanced_civic_answers.is_some() {
        report.record(
            "sampling.enhanced_civic_answers",
            LossAction::Drop,
            "no slot",
        );
    }
    if s.multi_speaker_speech.is_some() {
        report.record("sampling.multi_speaker_speech", LossAction::Drop, "no slot");
    }
    if s.cached_content.is_some() {
        report.record("sampling.cached_content", LossAction::Drop, "no slot");
    }
    if s.safety_settings.is_some() {
        report.record("sampling.safety_settings", LossAction::Drop, "no slot");
    }
    if s.request_labels.is_some() {
        report.record("sampling.request_labels", LossAction::Drop, "no slot");
    }
}

fn drop_responses_request_fields(s: &IrSampling, report: &mut LossReport) {
    if s.truncation
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty())
    {
        report.record("sampling.truncation", LossAction::Drop, "no slot");
    }
    if s.max_tool_calls.is_some() {
        report.record("sampling.max_tool_calls", LossAction::Drop, "no slot");
    }
    if s.background.is_some() {
        report.record("sampling.background", LossAction::Drop, "no slot");
    }
    if s.conversation.is_some() {
        report.record("sampling.conversation", LossAction::Drop, "no slot");
    }
    if s.responses_context_management.is_some() {
        report.record(
            "sampling.responses_context_management",
            LossAction::Drop,
            "no slot",
        );
    }
}

fn drop_messages_native_thinking(s: &IrSampling, report: &mut LossReport) {
    if s.messages_thinking.is_some() {
        report.record("sampling.messages_thinking", LossAction::Drop, "no slot");
    }
}

fn drop_dest_output_modalities(s: &IrSampling, report: &mut LossReport) {
    if !s.output_modalities.is_empty() {
        report.record("sampling.output_modalities", LossAction::Drop, "no slot");
    }
    if s.audio_voice.is_some() {
        report.record("sampling.audio_voice", LossAction::Drop, "no slot");
    }
    if s.audio_format.is_some() {
        report.record("sampling.audio_format", LossAction::Drop, "no slot");
    }
}

fn string_object_field(value: &Value, key: &str) -> BTreeMap<String, String> {
    let Some(obj) = value.get(key).and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    obj.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

fn split_data_url(url: &str) -> Option<(&str, &str)> {
    url.strip_prefix("data:")?.split_once(";base64,")
}

fn is_pdf_media_type(media: &str) -> bool {
    let media = media.to_ascii_lowercase();
    media == "application/pdf" || media == "application/x-pdf" || media == "pdf"
}

fn is_audio_media_type(media: &str) -> bool {
    media.to_ascii_lowercase().starts_with("audio/")
}

fn audio_format_from_mime(mime: &str) -> String {
    mime.split_once('/')
        .map(|(_, rest)| rest.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| mime.to_string())
}

fn audio_mime_from_format(format: &str) -> String {
    if format.contains('/') {
        format.to_string()
    } else {
        format!("audio/{format}")
    }
}

fn converse_document_format(media_type: &str) -> Option<&'static str> {
    let media = media_type.to_ascii_lowercase();
    match media.as_str() {
        "application/pdf" | "application/x-pdf" | "pdf" => Some("pdf"),
        "text/csv" | "csv" => Some("csv"),
        "application/msword" | "doc" => Some("doc"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" | "docx" => {
            Some("docx")
        }
        "application/vnd.ms-excel" | "xls" => Some("xls"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" | "xlsx" => {
            Some("xlsx")
        }
        "text/html" | "html" => Some("html"),
        "text/plain" | "txt" => Some("txt"),
        "text/markdown" | "md" => Some("md"),
        _ => None,
    }
}

fn media_type_from_converse_format(format: &str) -> String {
    match format.to_ascii_lowercase().as_str() {
        "pdf" => "application/pdf".into(),
        "csv" => "text/csv".into(),
        "doc" => "application/msword".into(),
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document".into(),
        "xls" => "application/vnd.ms-excel".into(),
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".into(),
        "html" => "text/html".into(),
        "txt" => "text/plain".into(),
        "md" => "text/markdown".into(),
        other => other.to_string(),
    }
}

fn media_type_from_converse_image_format(format: &str) -> String {
    let format = format.trim();
    if format.contains('/') {
        return format.to_string();
    }
    match format.to_ascii_lowercase().as_str() {
        "png" => "image/png".into(),
        "jpeg" | "jpg" => "image/jpeg".into(),
        "gif" => "image/gif".into(),
        "webp" => "image/webp".into(),
        "" => String::new(),
        other => format!("image/{other}"),
    }
}

pub(crate) fn converse_image_format(media_type: &str) -> Option<&'static str> {
    let media = media_type.to_ascii_lowercase();
    let media = media.strip_prefix("image/").unwrap_or(media.as_str());
    match media {
        "png" => Some("png"),
        "jpeg" | "jpg" => Some("jpeg"),
        "gif" => Some("gif"),
        "webp" => Some("webp"),
        _ => None,
    }
}

/// Inline bytes Gemini `functionResponse.parts` can carry.
pub(super) struct FunctionResponseInline {
    pub mime: String,
    pub data: String,
    pub display_name: Option<String>,
}

fn function_response_mime_allowed(mime: &str) -> bool {
    let mime = mime.to_ascii_lowercase();
    mime.starts_with("image/") || is_pdf_media_type(&mime) || mime == "text/plain"
}

/// JSON tool payload, including one wrapped in cache breakpoints.
/// The breakpoint is a marker. It is not the payload.
pub(super) fn function_output_json_text(part: &IrPart) -> Option<String> {
    match peel_prompt_cache_all(part).0 {
        IrPart::Raw { type_name, raw } if type_name == "json" => Some(raw.to_string()),
        _ => None,
    }
}

/// Record every cache breakpoint on `part`. The wire cannot attach
/// those modes to this payload.
pub(super) fn drop_prompt_cache_modes(part: &IrPart, report: &mut LossReport) {
    let (_, modes) = peel_prompt_cache_modes(part);
    for mode in modes {
        apply_prompt_cache(&mut serde_json::Value::Null, Some(mode), false, report);
    }
}

/// Text other wires can show for a tool result. JSON blocks stay structured
/// on Converse and become text here. A cache breakpoint around the JSON is
/// unwrapped. When text parts are present they already carry the prose, in
/// block order with the JSON. Wrapped text stays on the part encoder so a
/// breakpoint mode is not flattened into this string.
pub(super) fn function_output_text(output: &str, parts: &[IrPart]) -> String {
    let has_text_part = parts
        .iter()
        .any(|part| matches!(part, IrPart::Text(text) if !text.is_empty()));
    if has_text_part {
        let mut text = String::new();
        for part in parts {
            let Some(piece) = top_level_text_or_json(part) else {
                continue;
            };
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&piece);
        }
        return text;
    }
    let mut text = String::new();
    if !output.is_empty() {
        text.push_str(output);
    }
    for part in parts {
        let Some(piece) = function_output_json_text(part) else {
            continue;
        };
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&piece);
    }
    text
}

fn top_level_text_or_json(part: &IrPart) -> Option<String> {
    if let IrPart::Text(piece) = part
        && !piece.is_empty()
    {
        return Some(piece.clone());
    }
    function_output_json_text(part)
}

/// Image bytes inside a function result, including a Gemini part that
/// kept `displayName` as raw `inlineData`.
pub(super) fn function_response_image(part: &IrPart) -> Option<(String, String)> {
    let inline = function_response_inline(part)?;
    inline
        .mime
        .to_ascii_lowercase()
        .starts_with("image/")
        .then_some((inline.mime, inline.data))
}

pub(super) fn part_has_media_hint(part: &Value) -> bool {
    part.get("mediaResolution").is_some()
        || part.get("mediaProcessing").is_some()
        || part.get("videoMetadata").is_some()
        || part.get("audioTranscription").is_some()
        || part.get("speechMetadata").is_some()
        || part.get("partMetadata").is_some()
        || part.get("thoughtSignature").is_some()
}

/// Chars Messages writes for a raw part. Borrows the payload; does not copy it.
///
/// Matches [`plain_media_part`] and then an inline image. Audio and opaque
/// JSON contribute nothing.
pub(super) fn raw_prompt_chars(part: &IrPart) -> usize {
    let IrPart::Raw { raw, .. } = part else {
        return 0;
    };
    if part_has_media_hint(raw) {
        if raw.get("inlineData").is_some() {
            return hinted_inline_prompt_chars(raw);
        }
        if let Some(text) = raw.get("text").and_then(Value::as_str) {
            return if text.trim().is_empty() {
                0
            } else {
                text.len()
            };
        }
        if let Some(chars) = hinted_pdf_uri_chars(raw) {
            return chars;
        }
    }
    inline_image_prompt_chars(raw).unwrap_or(0)
}

fn hinted_inline_prompt_chars(raw: &Value) -> usize {
    let Some(inline) = raw.get("inlineData") else {
        return 0;
    };
    let media = inline.get("mimeType").and_then(Value::as_str).unwrap_or("");
    let data = inline.get("data").and_then(Value::as_str).unwrap_or("");
    if data.is_empty() || is_audio_media_type(media) {
        return 0;
    }
    data.len()
}

fn hinted_pdf_uri_chars(raw: &Value) -> Option<usize> {
    let file = raw.get("fileData")?;
    let media = file.get("mimeType").and_then(Value::as_str).unwrap_or("");
    let uri = file.get("fileUri").and_then(Value::as_str).unwrap_or("");
    (is_pdf_media_type(media) && !uri.is_empty())
        .then_some(uri.len().max(messages::MESSAGES_REMOTE_SOURCE_CHARS))
}

fn inline_image_prompt_chars(raw: &Value) -> Option<usize> {
    let inline = raw.get("inlineData")?;
    let mime = inline.get("mimeType").and_then(Value::as_str)?;
    let data = inline.get("data").and_then(Value::as_str)?;
    if data.is_empty() || !function_response_mime_allowed(mime) {
        return None;
    }
    mime.to_ascii_lowercase()
        .starts_with("image/")
        .then_some(data.len())
}

/// Bytes-only view of a Gemini part kept whole so `mediaResolution`,
/// `mediaProcessing`, or `videoMetadata` can round-trip.
pub(super) fn plain_media_part(part: &IrPart) -> Option<IrPart> {
    let IrPart::Raw { raw, .. } = part else {
        return None;
    };
    if !part_has_media_hint(raw) {
        return None;
    }
    if let Some(inline) = raw.get("inlineData") {
        let media = str_field(inline, "mimeType").unwrap_or_default();
        let data = str_field(inline, "data").unwrap_or_default();
        if data.is_empty() {
            return None;
        }
        if is_audio_media_type(&media) {
            return Some(IrPart::Audio {
                data,
                format: audio_format_from_mime(&media),
            });
        }
        if is_pdf_media_type(&media) {
            return Some(IrPart::Document {
                source: IrDocumentSource::Base64(data),
                media_type: media,
                name: None,
                citations_enabled: None,
                context: None,
            });
        }
        return Some(IrPart::ImageBase64 {
            media_type: media,
            data,
        });
    }
    if let Some(text) = raw.get("text").and_then(Value::as_str) {
        return Some(IrPart::Text(text.to_string()));
    }
    let file = raw.get("fileData")?;
    let media = str_field(file, "mimeType").unwrap_or_default();
    let uri = str_field(file, "fileUri").unwrap_or_default();
    if is_pdf_media_type(&media) && !uri.is_empty() {
        return Some(IrPart::Document {
            source: document_ref_source(uri),
            media_type: media,
            name: None,
            citations_enabled: None,
            context: None,
        });
    }
    None
}

pub(super) fn function_response_inline(part: &IrPart) -> Option<FunctionResponseInline> {
    let (mime, data, name) = match part {
        IrPart::ImageBase64 { media_type, data } => (media_type.clone(), data.clone(), None),
        IrPart::ImageUrl { url, .. } => {
            let (mime, data) = split_data_url(url)?;
            (mime.to_string(), data.to_string(), None)
        }
        IrPart::Document {
            source: IrDocumentSource::Base64(data),
            media_type,
            name,
            ..
        } => (media_type.clone(), data.clone(), name.clone()),
        IrPart::Raw { raw, .. } => {
            let inline = raw.get("inlineData")?;
            (
                str_field(inline, "mimeType")?,
                str_field(inline, "data")?,
                str_field(inline, "displayName"),
            )
        }
        _ => return None,
    };
    if data.trim().is_empty() || !function_response_mime_allowed(&mime) {
        return None;
    }
    Some(FunctionResponseInline {
        mime,
        data,
        display_name: name.filter(|item| !item.is_empty()),
    })
}

fn converse_image_format_from_url(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = path
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "png",
        "jpg" | "jpeg" => "jpeg",
        "gif" => "gif",
        "webp" => "webp",
        _ => "png",
    }
}

pub(crate) fn converse_audio_format(format: &str) -> Option<&'static str> {
    let lower = format.to_ascii_lowercase();
    let lower = lower.strip_prefix("audio/").unwrap_or(&lower);
    Some(match lower {
        "mp3" => "mp3",
        "opus" => "opus",
        "wav" => "wav",
        "aac" => "aac",
        "flac" => "flac",
        "mp4" => "mp4",
        "ogg" => "ogg",
        "mkv" => "mkv",
        "mka" => "mka",
        "x-aac" => "x-aac",
        "m4a" => "m4a",
        "mpeg" => "mpeg",
        "mpga" => "mpga",
        "pcm" => "pcm",
        "webm" => "webm",
        _ => return None,
    })
}

fn document_filename(name: Option<&str>, media_type: &str) -> String {
    if let Some(name) = name.map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_string();
    }
    match converse_document_format(media_type) {
        Some(ext) => format!("document.{ext}"),
        None => "document".into(),
    }
}

fn document_ref_source(uri: String) -> IrDocumentSource {
    let lower = uri.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("s3://")
        || lower.starts_with("gs://")
    {
        IrDocumentSource::Url(uri)
    } else {
        IrDocumentSource::FileId(uri)
    }
}

fn original_file_part(part: &Value) -> IrPart {
    IrPart::Raw {
        type_name: part
            .get("type")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or("input_file")
            .to_string(),
        raw: part.clone(),
    }
}

fn decode_openai_file_part(part: &Value) -> Option<IrPart> {
    let file = part.get("file").unwrap_or(part);
    let name = str_field(file, "filename")
        .or_else(|| str_field(part, "filename"))
        .or_else(|| str_field(file, "name"))
        .or_else(|| str_field(part, "name"))
        .filter(|s| !s.is_empty());
    let media_type = str_field(file, "media_type")
        .or_else(|| str_field(part, "media_type"))
        .unwrap_or_default();
    if let Some(file_id) = str_field(file, "file_id").or_else(|| str_field(part, "file_id")) {
        return Some(IrPart::Document {
            source: IrDocumentSource::FileId(file_id),
            media_type,
            name,
            citations_enabled: None,
            context: None,
        });
    }
    if let Some(url) = str_field(file, "file_url")
        .or_else(|| str_field(part, "file_url"))
        .or_else(|| str_field(file, "url"))
        .or_else(|| str_field(part, "url"))
    {
        // `data:;base64,...` is not an http file id. Keeping the part
        // avoids rewriting it as `file_id` of the whole URL.
        if split_data_url(&url).is_some_and(|(mime, _)| mime.trim().is_empty()) {
            return Some(original_file_part(part));
        }
        return Some(IrPart::Document {
            source: document_ref_source(url),
            media_type,
            name,
            citations_enabled: None,
            context: None,
        });
    }
    let data = str_field(file, "file_data")
        .or_else(|| str_field(part, "file_data"))
        .or_else(|| str_field(file, "data"))?;
    // A data URL with no mime, or bare bytes with no media_type, must stay
    // the original part. Building a document here drops the bytes on encode.
    let split = split_data_url(&data);
    let keep_original = match split {
        Some((mt, _)) => mt.trim().is_empty(),
        None => media_type.trim().is_empty(),
    };
    if keep_original {
        return Some(original_file_part(part));
    }
    let (media_type, payload) = if let Some((mt, b64)) = split {
        (mt.to_string(), b64.to_string())
    } else {
        (media_type, data)
    };
    Some(IrPart::Document {
        source: IrDocumentSource::Base64(payload),
        media_type,
        name,
        citations_enabled: None,
        context: None,
    })
}

fn decode_input_audio_part(part: &Value) -> Option<IrPart> {
    let audio = part.get("input_audio").unwrap_or(part);
    let data = str_field(audio, "data")?;
    let format = str_field(audio, "format").unwrap_or_else(|| "wav".into());
    Some(IrPart::Audio { data, format })
}

/// `pred` is the gate's existing leaf test.
///
/// Also true when that test is true for a suffix that starts immediately
/// after `-`. The helper does not allocate and does not case-fold.
pub(crate) fn model_id_matches_at_hyphen_boundary(id: &str, pred: impl Fn(&str) -> bool) -> bool {
    let mut rest = id;
    loop {
        if pred(rest) {
            return true;
        }
        let Some((_, suffix)) = rest.split_once('-') else {
            return false;
        };
        if suffix.is_empty() {
            return false;
        }
        rest = suffix;
    }
}

pub(crate) fn openai_model_leaf(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or(model)
}

/// Chat Completions reference: stop is not supported on o3 and o4-mini.
///
/// The leaf test also applies to a suffix that starts after `-`.
/// See [`model_id_matches_at_hyphen_boundary`]. `o3-mini` is not in
/// this drop, including `sxs-o3-mini`.
pub(crate) fn chat_stop_unsupported(model: &str) -> bool {
    let id = openai_model_leaf(model).to_ascii_lowercase();
    model_id_matches_at_hyphen_boundary(&id, stop_unsupported_leaf)
}

fn stop_unsupported_leaf(id: &str) -> bool {
    let o3 = id == "o3" || (id.starts_with("o3-") && !id.starts_with("o3-mini"));
    let o4_mini = id == "o4-mini" || id.starts_with("o4-mini-");
    o3 || o4_mini
}

/// Older gpt-5, gpt-5-mini, and gpt-5-nano always reject temperature,
/// top_p, and logprobs. gpt-5.1 and gpt-5.2 reject them only when
/// reasoning effort is set to something other than none.
///
/// The leaf test also applies to a suffix that starts after `-`.
/// See [`model_id_matches_at_hyphen_boundary`].
pub(crate) fn gpt5_sampling_params_rejected(model: &str, effort: Option<&str>) -> bool {
    let id = openai_model_leaf(model).to_ascii_lowercase();
    model_id_matches_at_hyphen_boundary(&id, |leaf| gpt5_sampling_leaf_rejected(leaf, effort))
}

fn gpt5_sampling_leaf_rejected(id: &str, effort: Option<&str>) -> bool {
    let older = id == "gpt-5"
        || id.starts_with("gpt-5-20")
        || id == "gpt-5-mini"
        || id.starts_with("gpt-5-mini-")
        || id == "gpt-5-nano"
        || id.starts_with("gpt-5-nano-");
    if older {
        return true;
    }
    let later = id == "gpt-5.1"
        || id.starts_with("gpt-5.1-")
        || id == "gpt-5.2"
        || id.starts_with("gpt-5.2-");
    if !later {
        return false;
    }
    match effort.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => !text.eq_ignore_ascii_case("none"),
        None => false,
    }
}

fn json_f32(value: f32) -> Value {
    let parsed = value.to_string().parse::<f64>().unwrap_or(f64::from(value));
    serde_json::json!(parsed)
}

fn f32_field(value: &Value, key: &str) -> Option<f32> {
    match value.get(key)? {
        Value::Number(number) => number.as_f64().map(|n| n as f32),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn i64_field(value: &Value, key: &str) -> Option<i64> {
    value.get(key)?.as_i64()
}

fn u32_field(value: &Value, key: &str) -> Option<u32> {
    match value.get(key)? {
        Value::Number(number) => number.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn bool_field(value: &Value, key: &str) -> Option<bool> {
    value.get(key)?.as_bool()
}

fn is_gemini_file_raw(raw: &Value) -> bool {
    raw.get("fileData").is_some() || raw.get("fileUri").is_some()
}

fn raw_type_name(raw: &Value) -> Option<&str> {
    raw.get("type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// Messages-shaped Raw has a nonempty `type` and no Gemini file keys.
fn messages_raw_passthrough(raw: &Value) -> bool {
    raw_type_name(raw).is_some() && !is_gemini_file_raw(raw)
}

/// Chat Completions file object. Responses `input_file` uses a different type.
fn chat_file_raw(raw: &Value) -> bool {
    raw.get("type").and_then(Value::as_str) == Some("file")
        && (raw.get("file").is_some()
            || raw.get("file_data").is_some()
            || raw.get("file_id").is_some()
            || raw.get("file_url").is_some())
}

/// Messages image and document blocks carry `source`. A Responses `type: image`
/// part does not, so the two must not share a passthrough.
fn messages_media_block(raw: &Value) -> bool {
    matches!(
        raw.get("type").and_then(Value::as_str),
        Some("image" | "document")
    ) && raw.get("source").is_some()
}

/// Media raw that belongs on Chat or Responses. Pasting it into Messages
/// fails that schema and records no loss.
fn foreign_media_for_messages(raw: &Value) -> bool {
    match raw.get("type").and_then(Value::as_str) {
        Some("input_image" | "input_file") => true,
        Some("image") => raw.get("source").is_none(),
        Some("file") => chat_file_raw(raw),
        _ => false,
    }
}

/// Responses-shaped Raw has a nonempty `type` and no Gemini file keys.
fn responses_raw_passthrough(raw: &Value) -> bool {
    messages_raw_passthrough(raw)
}

fn off_dialect_raw_path(raw: &Value) -> &'static str {
    if raw.get("fileData").is_some() {
        "item.part.fileData"
    } else if raw.get("fileUri").is_some() {
        "item.part.fileUri"
    } else {
        "item.part.raw"
    }
}

/// Stop sequences with a real value. An empty string matches every position, and
/// Chat, Messages, Gemini, and Converse reject it.
pub(super) fn kept_stop<'a>(stop: &'a [String], report: &mut LossReport) -> Vec<&'a str> {
    let mut kept = Vec::new();
    for seq in stop {
        if seq.is_empty() {
            report.record("sampling.stop", LossAction::Drop, "stop sequence is empty");
        } else {
            kept.push(seq.as_str());
        }
    }
    kept
}

pub(super) fn reject_sampling_number(
    value: Option<f32>,
    min: f32,
    max: f32,
    path: &str,
    detail: &str,
) -> Result<(), MapError> {
    if let Some(value) = value
        && (!value.is_finite() || value < min || value > max)
    {
        return Err(MapError::hard(path, detail));
    }
    Ok(())
}

/// A missing role uses `fallback`. A present role that is not allowed is dropped.
pub(super) fn known_role<'a>(
    raw: Option<&'a str>,
    allowed: &[&str],
    fallback: &'static str,
    report: &mut LossReport,
    path: &str,
) -> Option<&'a str> {
    match raw {
        None => Some(fallback),
        Some(role) if allowed.contains(&role) => Some(role),
        Some(role) => {
            report.record(path, LossAction::Drop, format!("{role} is not a role"));
            None
        }
    }
}

fn stop_values(value: &Value, keys: &[&str], report: &mut LossReport) -> Vec<String> {
    for key in keys {
        let Some(raw) = value.get(*key) else {
            continue;
        };
        if let Some(text) = raw.as_str() {
            return vec![text.to_string()];
        }
        if let Some(arr) = raw.as_array() {
            let mut out = Vec::new();
            let mut bad = false;
            for item in arr {
                if let Some(text) = item.as_str() {
                    out.push(text.to_string());
                } else {
                    bad = true;
                }
            }
            if bad {
                report.record(*key, LossAction::Drop, "stop value is not a string");
            }
            return out;
        }
        report.record(
            *key,
            LossAction::Drop,
            format!("stop must be a string or array, got {}", json_kind(raw)),
        );
        return Vec::new();
    }
    Vec::new()
}

/// Official OpenAI json_schema needs a nonempty name and an object schema.
fn official_json_schema<'a>(
    schema: &'a Value,
    name: Option<&'a str>,
    report: &mut LossReport,
) -> Option<(&'a Value, &'a str)> {
    let name = name.map(str::trim).filter(|s| !s.is_empty());
    match name {
        Some(name) if schema.is_object() => Some((schema, name)),
        _ => {
            report.record(
                "sampling.json_schema",
                LossAction::Drop,
                "json_schema requires nonempty name and object schema",
            );
            None
        }
    }
}

fn value_as_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn apply_tool_name_case(name: &str, case: Option<ToolNameCase>) -> String {
    match case {
        None | Some(ToolNameCase::AsIs) => name.to_string(),
        Some(ToolNameCase::Snake) => convert_case(name, '_'),
        Some(ToolNameCase::Kebab) => convert_case(name, '-'),
    }
}

fn convert_case(name: &str, sep: char) -> String {
    let mut out = String::new();
    for (i, ch) in name.chars().enumerate() {
        if ch == '-' || ch == '_' {
            out.push(sep);
            continue;
        }
        if ch.is_uppercase() {
            if i > 0 && !out.ends_with(sep) && !out.ends_with('.') {
                out.push(sep);
            }
            out.extend(ch.to_lowercase());
            continue;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremux_auth::Wire;

    #[test]
    fn model_id_matches_at_hyphen_boundary() {
        let claude = |id: &str| {
            id == "claude-opus-4-7"
                || id
                    .strip_prefix("claude-opus-4-7")
                    .is_some_and(|rest| rest.starts_with('-'))
        };
        let o3 = |id: &str| id == "o3" || id.starts_with("o3-");
        assert!(super::model_id_matches_at_hyphen_boundary(
            "claude-opus-4-7",
            claude
        ));
        assert!(super::model_id_matches_at_hyphen_boundary(
            "sxs-claude-opus-4-7",
            claude
        ));
        assert!(super::model_id_matches_at_hyphen_boundary("pre-sxs-o3", o3));
        assert!(super::model_id_matches_at_hyphen_boundary("o3", o3));
        assert!(!super::model_id_matches_at_hyphen_boundary(
            "myclaude-opus-4-7",
            claude
        ));
        assert!(!super::model_id_matches_at_hyphen_boundary(
            "sxs-claude-opus-4-70",
            claude
        ));
        assert!(!super::model_id_matches_at_hyphen_boundary("o30", o3));
        assert!(!super::model_id_matches_at_hyphen_boundary("sxs-", |id| {
            assert!(!id.is_empty(), "empty suffix is not a candidate");
            false
        }));
    }

    #[test]
    fn decode_non_object_names_the_wire_and_json_kind() {
        let err = decode(Wire::Messages, b"[1]").expect_err("array is not an object");
        let text = err.to_string();
        assert!(
            text.contains("wire `messages`") && text.contains("got array"),
            "{text}"
        );
    }

    #[test]
    fn cache_only_request_names_the_dropped_checkpoint() {
        let ir = crate::ir::IrRequest::new(
            "m",
            vec![crate::ir::IrItem::SystemCache {
                raw: serde_json::json!({"type": "default"}),
            }],
        );
        let cases = [
            (
                Wire::ChatCompletions,
                "chat-completions",
                "chat messages must not be empty",
                "system cache point has no slot",
            ),
            (
                Wire::Messages,
                "messages",
                "messages must not be empty",
                "system cache point has no slot",
            ),
            (
                Wire::Responses,
                "responses",
                "responses input must not be empty",
                "system cache point has no slot",
            ),
            (
                Wire::Gemini,
                "gemini",
                "gemini contents must not be empty",
                "system cache point has no slot",
            ),
            (
                Wire::Converse,
                "converse",
                "converse messages must not be empty",
                "system block needs a message turn",
            ),
        ];
        for (wire, name, needle, reason) in cases {
            let profile = crate::parse_profile_str(&format!(
                "schema_version = 1\nid = \"t\"\nwire = \"{name}\"\n"
            ))
            .expect("profile");
            let err = encode(wire, &ir, &profile).expect_err(name);
            let text = err.to_string();
            assert!(
                text.contains(needle) && text.contains(reason),
                "{name}: {text}"
            );
        }
    }

    #[test]
    fn system_only_chat_does_not_become_an_empty_messages_or_responses_success() {
        let src = br#"{"model":"gpt-4o","messages":[{"role":"system","content":"be brief"}]}"#;
        let (ir, _) = decode(Wire::ChatCompletions, src).expect("decode");
        for (wire, name, needle) in [
            (
                Wire::Messages,
                "messages",
                "system text needs a message turn",
            ),
            (
                Wire::Responses,
                "responses",
                "instructions need an input turn",
            ),
        ] {
            let profile = crate::parse_profile_str(&format!(
                "schema_version = 1\nid = \"t\"\nwire = \"{name}\"\n"
            ))
            .expect("profile");
            let err = encode(wire, &ir, &profile).expect_err(name);
            let text = err.to_string();
            assert!(text.contains(needle), "{name}: {text}");
        }
    }

    #[test]
    fn system_only_chat_does_not_become_an_empty_gemini_success() {
        let src = br#"{"model":"gpt-4o","messages":[{"role":"system","content":"be brief"}]}"#;
        let (ir, _) = decode(Wire::ChatCompletions, src).expect("decode");
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"g\"\nwire = \"gemini\"\n")
                .expect("profile");
        let err = encode(Wire::Gemini, &ir, &profile).expect_err("system only");
        let text = err.to_string();
        assert!(
            text.contains("gemini contents must not be empty")
                && text.contains("system instruction needs a contents turn"),
            "{text}"
        );
    }

    #[test]
    fn empty_chat_turn_does_not_become_an_empty_gemini_success() {
        let src = br#"{"model":"gpt-4o","messages":[{"role":"user","content":[]}]}"#;
        let (ir, _) = decode(Wire::ChatCompletions, src).expect("decode");
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"g\"\nwire = \"gemini\"\n")
                .expect("profile");
        let err = encode(Wire::Gemini, &ir, &profile).expect_err("empty contents");
        let text = err.to_string();
        assert!(
            text.contains("gemini contents must not be empty")
                && text.contains("empty turn has no gemini parts"),
            "{text}"
        );
    }

    #[test]
    fn chat_image_detail_is_dropped_on_messages_with_a_loss_line() {
        let src = br#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"text","text":"what is this"},{"type":"image_url","image_url":{"url":"https://example.com/cat.png","detail":"high"}}]}]}"#;
        let (ir, decode_loss) = decode(Wire::ChatCompletions, src).expect("decode");
        assert!(
            decode_loss
                .events
                .iter()
                .all(|event| event.path != "part.image.detail"),
            "chat keeps detail, got {decode_loss:?}"
        );
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"m\"\nwire = \"messages\"\n")
                .expect("profile");
        let (body, loss) = encode(Wire::Messages, &ir, &profile).expect("encode");
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains("https://example.com/cat.png"), "{text}");
        assert!(!text.contains("high"), "{text}");
        assert!(
            loss.events.iter().any(|event| {
                event.path == "part.image.detail" && event.detail.contains("no messages slot")
            }),
            "{loss:?}"
        );
        let chat = crate::parse_profile_str(
            "schema_version = 1\nid = \"c\"\nwire = \"chat-completions\"\n",
        )
        .expect("profile");
        let (kept, kept_loss) = encode(Wire::ChatCompletions, &ir, &chat).expect("chat");
        let kept_text = String::from_utf8(kept).expect("utf8");
        assert!(kept_text.contains("high"), "{kept_text}");
        assert!(
            kept_loss
                .events
                .iter()
                .all(|event| event.path != "part.image.detail"),
            "{kept_loss:?}"
        );
    }

    #[test]
    fn chat_image_detail_stays_on_responses_and_drops_on_gemini_and_converse() {
        let src = br#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.com/cat.png","detail":"low"}}]}]}"#;
        let (ir, _) = decode(Wire::ChatCompletions, src).expect("decode");
        let responses =
            crate::parse_profile_str("schema_version = 1\nid = \"t\"\nwire = \"responses\"\n")
                .expect("profile");
        let (body, loss) = encode(Wire::Responses, &ir, &responses).expect("responses");
        let text = String::from_utf8(body).expect("utf8");
        assert!(
            text.contains("low"),
            "responses must keep image detail: {text}"
        );
        assert!(
            loss.events
                .iter()
                .all(|event| event.path != "part.image.detail"),
            "responses must not drop image detail: {loss:?}"
        );
        let gemini =
            crate::parse_profile_str("schema_version = 1\nid = \"t\"\nwire = \"gemini\"\n")
                .expect("profile");
        let (_body, loss) = encode(Wire::Gemini, &ir, &gemini).expect("gemini");
        assert!(
            loss.events.iter().any(|event| {
                event.path == "part.image.detail" && event.detail.contains("no gemini slot")
            }),
            "gemini dropped image detail without a loss line: {loss:?}"
        );
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"t\"\nwire = \"converse\"\n")
                .expect("profile");
        let err = encode(Wire::Converse, &ir, &profile).expect_err("image-only https");
        let text = err.to_string();
        assert!(
            text.contains("converse messages must not be empty")
                && text.contains("image url has no converse slot")
                && text.contains("image detail has no converse slot"),
            "{text}"
        );
    }

    #[test]
    fn chat_data_url_detail_round_trips_and_other_wires_record_the_drop() {
        let src = br#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"text","text":"what is this"},{"type":"image_url","image_url":{"url":"data:image/png;base64,abc","detail":"high"}}]}]}"#;
        let (ir, decode_loss) = decode(Wire::ChatCompletions, src).expect("decode");
        assert!(
            decode_loss
                .events
                .iter()
                .all(|event| event.path != "part.image.detail"),
            "same-wire decode must keep detail, got {decode_loss:?}"
        );
        assert!(
            ir.items.iter().any(|item| matches!(
                item,
                crate::ir::IrItem::User { parts } if parts.iter().any(|part| matches!(
                    part,
                    crate::ir::IrPart::ImageUrl { url, detail, .. }
                        if url == "data:image/png;base64,abc" && detail.as_deref() == Some("high")
                ))
            )),
            "data URL detail must stay on ImageUrl, got {:?}",
            ir.items
        );
        let chat = crate::parse_profile_str(
            "schema_version = 1\nid = \"c\"\nwire = \"chat-completions\"\n",
        )
        .expect("profile");
        let (kept, kept_loss) = encode(Wire::ChatCompletions, &ir, &chat).expect("chat");
        let kept_text = String::from_utf8(kept).expect("utf8");
        assert!(
            kept_text.contains("data:image/png;base64,abc")
                && kept_text.contains("\"detail\":\"high\""),
            "{kept_text}"
        );
        assert!(
            kept_loss
                .events
                .iter()
                .all(|event| event.path != "part.image.detail"),
            "{kept_loss:?}"
        );

        let auto = br#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,abc","detail":"auto"}}]}]}"#;
        let (auto_ir, _) = decode(Wire::ChatCompletions, auto).expect("auto");
        let (auto_body, _) = encode(Wire::ChatCompletions, &auto_ir, &chat).expect("auto encode");
        let auto_text = String::from_utf8(auto_body).expect("utf8");
        assert!(
            !auto_text.contains("detail") && auto_text.contains("data:image/png;base64,abc"),
            "{auto_text}"
        );

        let https = br#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.com/cat.png","detail":"high"}}]}]}"#;
        let (https_ir, _) = decode(Wire::ChatCompletions, https).expect("https");
        let (https_body, _) =
            encode(Wire::ChatCompletions, &https_ir, &chat).expect("https encode");
        let https_text = String::from_utf8(https_body).expect("utf8");
        assert!(https_text.contains("\"detail\":\"high\""), "{https_text}");

        let responses =
            crate::parse_profile_str("schema_version = 1\nid = \"r\"\nwire = \"responses\"\n")
                .expect("profile");
        let responses_src = br#"{"model":"gpt-4o","input":[{"role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,abc","detail":"high"}]}]}"#;
        let (responses_ir, _) = decode(Wire::Responses, responses_src).expect("responses decode");
        let (responses_body, responses_loss) =
            encode(Wire::Responses, &responses_ir, &responses).expect("responses");
        let responses_text = String::from_utf8(responses_body).expect("utf8");
        assert!(
            responses_text.contains("\"detail\":\"high\""),
            "{responses_text}"
        );
        assert!(
            responses_loss
                .events
                .iter()
                .all(|event| event.path != "part.image.detail"),
            "{responses_loss:?}"
        );

        let messages =
            crate::parse_profile_str("schema_version = 1\nid = \"m\"\nwire = \"messages\"\n")
                .expect("profile");
        let (messages_body, messages_loss) =
            encode(Wire::Messages, &ir, &messages).expect("messages");
        let messages_text = String::from_utf8(messages_body).expect("utf8");
        assert!(
            messages_text.contains("\"data\":\"abc\"") && !messages_text.contains("high"),
            "{messages_text}"
        );
        assert!(
            messages_loss.events.iter().any(|event| {
                event.path == "part.image.detail" && event.detail.contains("no messages slot")
            }),
            "{messages_loss:?}"
        );

        let gemini =
            crate::parse_profile_str("schema_version = 1\nid = \"g\"\nwire = \"gemini\"\n")
                .expect("profile");
        let (gemini_body, gemini_loss) = encode(Wire::Gemini, &ir, &gemini).expect("gemini");
        let gemini_text = String::from_utf8(gemini_body).expect("utf8");
        assert!(
            gemini_text.contains("\"data\":\"abc\"") && !gemini_text.contains("high"),
            "{gemini_text}"
        );
        assert!(
            gemini_loss.events.iter().any(|event| {
                event.path == "part.image.detail" && event.detail.contains("no gemini slot")
            }),
            "{gemini_loss:?}"
        );

        let converse =
            crate::parse_profile_str("schema_version = 1\nid = \"v\"\nwire = \"converse\"\n")
                .expect("profile");
        let (converse_body, converse_loss) =
            encode(Wire::Converse, &ir, &converse).expect("converse");
        let converse_text = String::from_utf8(converse_body).expect("utf8");
        assert!(
            converse_text.contains("\"bytes\":\"abc\"") && !converse_text.contains("high"),
            "{converse_text}"
        );
        assert!(
            converse_loss.events.iter().any(|event| {
                event.path == "part.image.detail" && event.detail.contains("no converse slot")
            }),
            "{converse_loss:?}"
        );
    }

    #[test]
    fn decode_utf8_bom_chat_request() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend(br#"{"model":"gpt-4o","messages":[{"role":"user","content":"ping"}]}"#);
        let (ir, _) = decode(Wire::ChatCompletions, &bytes).expect("bom is json");
        assert_eq!(ir.model, "gpt-4o");
    }

    #[test]
    fn decode_invalid_json_names_the_wire() {
        let err = decode(Wire::ChatCompletions, b"").expect_err("empty");
        let text = err.to_string();
        assert!(
            text.contains("wire `chat-completions`") && text.contains("invalid JSON"),
            "{text}"
        );
    }

    #[test]
    fn snake_and_kebab_leave_dots() {
        assert_eq!(convert_case("crm.lookupId", '_'), "crm.lookup_id");
        assert_eq!(convert_case("crm.lookup_id", '-'), "crm.lookup-id");
    }

    fn tool_output(call_id: &str) -> IrRequest {
        IrRequest::new(
            "m",
            vec![IrItem::FunctionOutput {
                call_id: call_id.into(),
                output: "ok".into(),
                parts: Vec::new(),
                is_error: false,
            }],
        )
    }

    #[test]
    fn blank_tool_id_fails_encode_on_every_wire() {
        for call_id in ["", "  "] {
            let ir = tool_output(call_id);
            let mut report = LossReport::default();
            for result in [
                chat::encode(&ir, &[], &mut report).map(|_| ()),
                messages::encode(&ir, &[], &mut report).map(|_| ()),
                gemini::encode(&ir, &[], &mut report).map(|_| ()),
            ] {
                let err = result.expect_err("blank id");
                let text = err.to_string();
                assert!(
                    text.contains("items[0]") && text.contains("tool call id is empty"),
                    "{call_id:?} {text}"
                );
            }
            let profile = wiremux_auth::parse_profile_str(
                "schema_version = 1\nid = \"t\"\nwire = \"responses\"\nauth_scheme = \"bearer\"\n",
            )
            .expect("profile");
            let err = encode(Wire::Responses, &ir, &profile).expect_err("responses");
            let text = err.to_string();
            assert!(
                text.contains("items[0]") && text.contains("tool call id is empty"),
                "{text}"
            );
            let err = converse::encode(&ir, &[], &mut report).expect_err("converse");
            assert!(err.to_string().contains("toolUseId is empty"), "{err}");
            let call = IrRequest::new(
                "m",
                vec![IrItem::FunctionCall {
                    call_id: call_id.into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                    thought_signature: None,
                }],
            );
            let err = chat::encode(&call, &[], &mut report).expect_err("blank call");
            let text = err.to_string();
            assert!(
                text.contains("items[0]") && text.contains("tool call id is empty"),
                "{call_id:?} {text}"
            );
        }
    }

    #[test]
    fn nonempty_tool_id_still_encodes_on_chat() {
        let ir = tool_output("call_1");
        let mut report = LossReport::default();
        let body = chat::encode(&ir, &[], &mut report).expect("encode");
        assert_eq!(body["messages"][0]["tool_call_id"], "call_1");
    }

    #[test]
    fn blank_tool_id_fails_request_decode() {
        let cases: &[(_, &[u8], &str)] = &[
            (
                Wire::Messages,
                br#"{"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"  ","name":"read_file","input":{}}]}]}"#,
                "tool_use id is empty",
            ),
            (
                Wire::Messages,
                br#"{"messages":[{"role":"assistant","content":[{"type":"tool_use","name":"read_file","input":{}}]}]}"#,
                "tool_use id is empty",
            ),
            (
                Wire::Messages,
                br#"{"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"","content":"ok"}]}]}"#,
                "tool_result tool_use_id is empty",
            ),
            (
                Wire::Responses,
                br#"{"input":[{"type":"function_call","call_id":" ","name":"read_file","arguments":"{}"}]}"#,
                "function_call call_id is empty",
            ),
            (
                Wire::Responses,
                br#"{"input":[{"type":"custom_tool_call","call_id":"","name":"read_file","input":"{}"}]}"#,
                "custom_tool_call call_id is empty",
            ),
            (
                Wire::Responses,
                br#"{"input":[{"type":"function_call_output","call_id":"  ","output":"ok"}]}"#,
                "function_call_output call_id is empty",
            ),
            (
                Wire::Gemini,
                br#"{"contents":[{"role":"model","parts":[{"functionCall":{"id":"","name":"read_file","args":{}}}]}]}"#,
                "functionCall id is empty",
            ),
            (
                Wire::Gemini,
                br#"{"contents":[{"role":"model","parts":[{"functionCall":{"id":"  ","name":"read_file","args":{}}}]}]}"#,
                "functionCall id is empty",
            ),
            (
                Wire::Gemini,
                br#"{"contents":[{"role":"user","parts":[{"functionResponse":{"id":"","name":"read_file","response":{"ok":true}}}]}]}"#,
                "functionResponse id is empty",
            ),
        ];
        for (wire, body, detail) in cases {
            let err = decode(*wire, body).expect_err(detail);
            assert!(
                err.to_string().contains(detail),
                "{wire:?} {detail} got {err}"
            );
        }
    }

    #[test]
    fn gemini_omitted_function_call_id_still_synthesizes() {
        let body = br#"{"contents":[{"role":"model","parts":[{"functionCall":{"name":"read_file","args":{}}}]}]}"#;
        let (ir, _) = decode(Wire::Gemini, body).expect("omitted id");
        match &ir.items[0] {
            crate::ir::IrItem::FunctionCall { call_id, .. } => {
                assert_eq!(call_id, "read_file#0");
            }
            other => panic!("expected a function call, got {other:?}"),
        }
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"t\"\nwire = \"gemini\"\n")
                .expect("profile");
        let (bytes, _) = encode(Wire::Gemini, &ir, &profile).expect("round trip");
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(text.contains("read_file#0"), "{text}");
    }

    #[test]
    fn blank_tool_name_fails_encode() {
        for name in ["", "  "] {
            for item in [
                crate::ir::IrItem::FunctionCall {
                    call_id: "call_1".into(),
                    name: name.into(),
                    arguments: "{}".into(),
                    thought_signature: None,
                },
                crate::ir::IrItem::CustomToolCall {
                    call_id: "call_1".into(),
                    name: name.into(),
                    input: "{}".into(),
                    responses_item: None,
                },
            ] {
                let ir = crate::ir::IrRequest::new("m", vec![item]);
                let mut report = LossReport::default();
                for result in [
                    chat::encode(&ir, &[], &mut report).map(|_| ()),
                    messages::encode(&ir, &[], &mut report).map(|_| ()),
                    gemini::encode(&ir, &[], &mut report).map(|_| ()),
                    converse::encode(&ir, &[], &mut report).map(|_| ()),
                ] {
                    let err = result.expect_err("blank name");
                    let text = err.to_string();
                    assert!(
                        text.contains("items[0]") && text.contains("tool call name is empty"),
                        "{name:?} {text}"
                    );
                }
                let profile = crate::parse_profile_str(
                    "schema_version = 1\nid = \"t\"\nwire = \"responses\"\nauth_scheme = \"bearer\"\n",
                )
                .expect("profile");
                let err = encode(Wire::Responses, &ir, &profile).expect_err("responses");
                let text = err.to_string();
                assert!(
                    text.contains("items[0]") && text.contains("tool call name is empty"),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn tool_name_with_a_space_still_encodes() {
        let ir = crate::ir::IrRequest::new(
            "m",
            vec![crate::ir::IrItem::FunctionCall {
                call_id: "call_1".into(),
                name: "read file".into(),
                arguments: "{}".into(),
                thought_signature: None,
            }],
        );
        let mut report = LossReport::default();
        for body in [
            chat::encode(&ir, &[], &mut report).expect("chat"),
            messages::encode(&ir, &[], &mut report).expect("messages"),
            gemini::encode(&ir, &[], &mut report).expect("gemini"),
            converse::encode(&ir, &[], &mut report).expect("converse"),
        ] {
            assert!(
                body.to_string().contains("read file"),
                "name must stay, got {body}"
            );
        }
        let profile = crate::parse_profile_str(
            "schema_version = 1\nid = \"t\"\nwire = \"responses\"\nauth_scheme = \"bearer\"\n",
        )
        .expect("profile");
        let (bytes, _) = encode(Wire::Responses, &ir, &profile).expect("responses");
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(text.contains("read file"), "{text}");
    }
}
