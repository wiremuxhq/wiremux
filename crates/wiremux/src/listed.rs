//! Models-catalog parse. Maps-only hosts call this without feature `client`.
//!
//! [`parse_listed_models`] reads a `GET /v1/models` body. The HTTP GET
//! stays on `WireClient::list_models` when feature `client` is on.

use serde_json::Value;

/// One row from a models catalog. OpenAI-compat uses `data[]`. Gemini uses `models[]`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedModel {
    /// Vendor model id. Gemini `name` drops a leading `models/` prefix.
    pub id: String,
    /// On a `data[]` row the order is `max_model_len`, `context_length`,
    /// `n_ctx_train`, `max_context_length`, `max_input_tokens`,
    /// `context_window`, `inputTokenLimit`. The first positive `u32`
    /// wins. Zero, negative, and values above `u32` fall through. A
    /// numeric string and a positive fraction truncated toward zero
    /// count. When those keys miss, `meta.n_ctx` then `meta.n_ctx_train`.
    /// Top-level `n_ctx` stays unread. Gemini `models[]` still reads
    /// `inputTokenLimit`.
    pub context_tokens: Option<u32>,
    /// True when `architecture.input_modalities` includes `image` or `vision`.
    pub vision: Option<bool>,
}

/// A catalog body that is not a `data` or `models` array.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum ListedModelsError {
    /// The body is not a catalog. `message` is clipped vendor text.
    #[error("{message}")]
    Vendor {
        /// Clipped text. URL userinfo is removed before the clip.
        /// The HTTP client redacts again.
        message: String,
    },
    /// JSON with neither a `data` array nor a `models` array, and no `error` object.
    #[error("model list has no data or models array")]
    NoCatalog,
}

/// Vendor keys on an OpenAI-compat `data[]` row, first positive `u32` wins.
const OPENAI_LIST_CONTEXT_KEYS: &[&str] = &[
    "max_model_len",
    "context_length",
    "n_ctx_train",
    "max_context_length",
    "max_input_tokens",
    "context_window",
    "inputTokenLimit",
];

/// Parse an OpenAI-compat `{"data":[...]}` body or a Gemini `{"models":[...]}` body.
///
/// A llama.cpp row that only sets the window under `meta` uses `meta.n_ctx`,
/// then `meta.n_ctx_train`. Top-level `n_ctx` stays unread.
pub fn parse_listed_models(bytes: &[u8]) -> Result<Vec<ListedModel>, ListedModelsError> {
    let value: Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(_) => {
            return Err(ListedModelsError::Vendor {
                message: clip_text(&String::from_utf8_lossy(bytes)),
            });
        }
    };
    if let Some(data) = value.get("data").and_then(Value::as_array) {
        return Ok(parse_openai_listed_models(data));
    }
    if let Some(models) = value.get("models").and_then(Value::as_array) {
        return Ok(parse_gemini_listed_models(models));
    }
    if value.get("error").is_some() {
        return Err(ListedModelsError::Vendor {
            message: vendor_message(&value, bytes),
        });
    }
    Err(ListedModelsError::NoCatalog)
}

fn vendor_message(value: &Value, bytes: &[u8]) -> String {
    value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(clip_text)
        .unwrap_or_else(|| clip_text(&String::from_utf8_lossy(bytes)))
}

fn clip_text(text: &str) -> String {
    let trimmed = wiremux_auth::redact_embedded_urls(text).trim().to_string();
    if trimmed.is_empty() {
        "request failed".into()
    } else {
        trimmed.chars().take(512).collect()
    }
}

fn positive_u32_from_json(value: &Value) -> Option<u32> {
    match value {
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                return u32::try_from(u).ok().filter(|n| *n > 0);
            }
            if let Some(i) = n.as_i64() {
                return u32::try_from(i).ok().filter(|n| *n > 0);
            }
            finite_positive_u32(n.as_f64()?)
        }
        Value::String(s) => {
            let s = s.trim();
            if let Ok(u) = s.parse::<u64>() {
                return u32::try_from(u).ok().filter(|n| *n > 0);
            }
            s.parse::<f64>().ok().and_then(finite_positive_u32)
        }
        _ => None,
    }
}

fn finite_positive_u32(f: f64) -> Option<u32> {
    if !f.is_finite() || f < 1.0 || f > f64::from(u32::MAX) {
        return None;
    }
    let n = f.trunc() as u32;
    (n > 0).then_some(n)
}

fn listed_context_tokens(item: &Value, keys: &[&str]) -> Option<u32> {
    keys.iter()
        .find_map(|key| item.get(*key).and_then(positive_u32_from_json))
}

fn parse_openai_listed_models(data: &[Value]) -> Vec<ListedModel> {
    let mut out = Vec::new();
    for item in data {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let context_tokens = listed_context_tokens(item, OPENAI_LIST_CONTEXT_KEYS).or_else(|| {
            item.get("meta")
                .and_then(|meta| listed_context_tokens(meta, &["n_ctx", "n_ctx_train"]))
        });
        let vision = item
            .pointer("/architecture/input_modalities")
            .and_then(Value::as_array)
            .map(|mods| {
                mods.iter()
                    .any(|m| matches!(m.as_str(), Some("image" | "vision")))
            });
        out.push(ListedModel {
            id: id.to_string(),
            context_tokens,
            vision,
        });
    }
    out
}

fn parse_gemini_listed_models(models: &[Value]) -> Vec<ListedModel> {
    let mut out = Vec::new();
    for item in models {
        let Some(id) = item
            .get("name")
            .and_then(Value::as_str)
            .map(|name| name.strip_prefix("models/").unwrap_or(name))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let context_tokens = item
            .get("inputTokenLimit")
            .or_else(|| item.get("input_token_limit"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        let vision = gemini_listed_vision(item);
        out.push(ListedModel {
            id: id.to_string(),
            context_tokens,
            vision,
        });
    }
    out
}

fn gemini_listed_vision(item: &Value) -> Option<bool> {
    const KEYS: &[&str] = &[
        "supportedInputModalities",
        "supported_input_modalities",
        "inputModalities",
        "input_modalities",
    ];
    for key in KEYS {
        let Some(mods) = item.get(*key).and_then(Value::as_array) else {
            continue;
        };
        return Some(mods.iter().any(|m| {
            matches!(
                m.as_str().map(str::to_ascii_lowercase).as_deref(),
                Some("image" | "vision")
            )
        }));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{ListedModel, ListedModelsError, parse_listed_models};

    #[test]
    fn openai_list_reads_vllm_and_llamacpp_context() {
        fn listed(row: &str) -> ListedModel {
            let body = format!(r#"{{"data":[{row}]}}"#);
            let models = parse_listed_models(body.as_bytes()).expect("parse");
            assert_eq!(models.len(), 1, "{row}");
            models.into_iter().next().expect("one model")
        }
        fn context(row: &str) -> Option<u32> {
            listed(row).context_tokens
        }
        assert_eq!(
            context(r#"{"id":"Qwen/Qwen3-0.6B","max_model_len":8192}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"llama","n_ctx_train":131072}"#),
            Some(131072)
        );
        assert_eq!(
            context(r#"{"id":"m","max_context_length":32768}"#),
            Some(32768)
        );
        assert_eq!(
            context(r#"{"id":"z","max_model_len":0,"context_length":8192}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"z2","context_length":0,"max_input_tokens":8192}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"neg","context_length":-1,"max_input_tokens":8192}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"huge2","context_length":5000000000,"max_input_tokens":8192}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"both","max_model_len":8192,"context_length":32768}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"str","max_model_len":"8192"}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"str0","max_model_len":"0","n_ctx_train":"131072"}"#),
            Some(131072)
        );
        assert_eq!(
            context(r#"{"id":"frac","max_model_len":8192.9}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"huge","max_model_len":5000000000,"context_length":8192}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"gem","inputTokenLimit":1048576}"#),
            Some(1048576)
        );
        assert_eq!(context(r#"{"id":"nctx","n_ctx":4096}"#), None);
        assert_eq!(context(r#"{"id":"len","context_length":4096}"#), Some(4096));
        assert_eq!(
            context(r#"{"id":"win","context_window":128000}"#),
            Some(128000)
        );
        assert_eq!(
            context(r#"{"id":"in","max_input_tokens":200000}"#),
            Some(200000)
        );
        for key in super::OPENAI_LIST_CONTEXT_KEYS {
            let row = format!(r#"{{"id":"k","{key}":4096}}"#);
            assert_eq!(context(&row), Some(4096), "solo {key}");
        }
        assert_eq!(
            context(r#"{"id":"llama-server","meta":{"n_ctx":8192,"n_ctx_train":131072}}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"trained-only","meta":{"n_ctx":0,"n_ctx_train":131072}}"#),
            Some(131072)
        );
        assert_eq!(
            context(r#"{"id":"router","context_length":4096,"meta":{"n_ctx_train":131072}}"#),
            Some(4096)
        );
        let llama = listed(
            r#"{"id":"llama-server","object":"model","architecture":{"input_modalities":["text"]},"meta":{"n_ctx":8192,"n_ctx_train":131072}}"#,
        );
        assert_eq!(llama.id, "llama-server");
        assert_eq!(llama.context_tokens, Some(8192));
        assert_eq!(llama.vision, Some(false));
        assert_eq!(
            context(r#"{"id":"mz","meta":{"n_ctx":0,"n_ctx_train":131072}}"#),
            Some(131072)
        );
        assert_eq!(
            context(r#"{"id":"mneg","meta":{"n_ctx":-1,"n_ctx_train":8192}}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"mhuge","meta":{"n_ctx":5000000000,"n_ctx_train":8192}}"#),
            Some(8192)
        );
        assert_eq!(context(r#"{"id":"mstr","meta":"nope"}"#), None);
        assert_eq!(context(r#"{"id":"marr","meta":[8192]}"#), None);
        assert_eq!(context(r#"{"id":"mnull","meta":null}"#), None);
        assert_eq!(
            context(r#"{"id":"mstrnum","meta":{"n_ctx":"8192"}}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"mfrac","meta":{"n_ctx":8192.9}}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"top","context_length":4096,"meta":{"n_ctx":131072}}"#),
            Some(4096)
        );
        assert_eq!(
            context(r#"{"id":"slot","meta":{"n_ctx":8192,"n_ctx_train":131072}}"#),
            Some(8192)
        );
        assert_eq!(
            context(r#"{"id":"mix","n_ctx":4096,"meta":{"n_ctx":8192}}"#),
            Some(8192)
        );
        assert_eq!(context(r#"{"id":"nometa"}"#), None);
        assert_eq!(context(r#"{"id":"emptymeta","meta":{}}"#), None);
        match parse_listed_models(br#"{"object":"list"}"#) {
            Err(ListedModelsError::NoCatalog) => {}
            other => panic!("expected NoCatalog, got {other:?}"),
        }
    }

    #[test]
    fn invalid_catalog_json_is_vendor_text() {
        match parse_listed_models(b"<html>oops</html>") {
            Err(ListedModelsError::Vendor { message }) => {
                assert!(message.contains("<html>"), "{message}");
                assert!(message.contains("oops"), "{message}");
            }
            other => panic!("expected Vendor, got {other:?}"),
        }
        match parse_listed_models(b"{") {
            Err(ListedModelsError::Vendor { message }) => {
                assert_eq!(message, "{");
            }
            other => panic!("expected Vendor, got {other:?}"),
        }
        match parse_listed_models(b"<html>https://user:secret@evil.test/x oops</html>") {
            Err(ListedModelsError::Vendor { message }) => {
                assert!(message.contains("oops"), "{message}");
                assert!(message.contains("https://evil.test"), "{message}");
                assert!(!message.contains("user:secret"), "{message}");
                assert!(!message.contains("secret@"), "{message}");
            }
            other => panic!("expected Vendor, got {other:?}"),
        }
    }
}
