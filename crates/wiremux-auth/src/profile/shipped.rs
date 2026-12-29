//! Compiled-in shipped preset documents.
//!
//! Deleting an entry yanks that profile from a release. It does not remove
//! `load_profile` or `TokenProvider`.

/// One shipped catalog row. `id` and `document` come from the same table
/// [`load_profile`] walks.
pub(crate) struct ShippedDocument {
    pub id: &'static str,
    pub document: &'static str,
}

macro_rules! shipped_presets {
    ($(($id:literal, $file:literal)),+ $(,)?) => {
        const DOCUMENTS: &[ShippedDocument] = &[
            $(
                ShippedDocument {
                    id: $id,
                    document: include_str!(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/presets/",
                        $file
                    )),
                }
            ),+
        ];

        /// Catalog ids from the same table [`load_profile`] walks.
        pub const SHIPPED_PROFILE_IDS: &[&str] = &[$($id),+];
    };
}

// Workspace presets/ stays the edit surface. A test fails if the
// crate-local copies drift. include_str! cannot reach outside the
// package root on crates.io.
shipped_presets! {
    ("anthropic-oauth", "anthropic-oauth.toml"),
    ("anthropic", "anthropic.toml"),
    ("gemini", "gemini.toml"),
    ("grok-ollama", "grok-ollama.toml"),
    ("lmstudio", "lmstudio.toml"),
    ("openai-codex", "openai-codex.toml"),
    ("openai-codex-oauth", "openai-codex-oauth.toml"),
    ("openai", "openai.toml"),
    ("openrouter-codex", "openrouter-codex.toml"),
    ("openrouter", "openrouter.toml"),
    ("vllm", "vllm.toml"),
    ("xai-grok-build", "xai-grok-build.toml"),
    ("xai-grok-build-messages", "xai-grok-build-messages.toml"),
    ("xai-oauth", "xai-oauth.toml"),
    ("xai", "xai.toml"),
    ("amazon-bedrock", "amazon-bedrock.toml"),
    ("azure-openai", "azure-openai.toml"),
    ("cerebras", "cerebras.toml"),
    ("cohere", "cohere.toml"),
    ("dashscope", "dashscope.toml"),
    ("deepseek", "deepseek.toml"),
    ("fireworks", "fireworks.toml"),
    ("groq", "groq.toml"),
    ("hugging-face", "hugging-face.toml"),
    ("llama-cpp", "llama-cpp.toml"),
    ("minimax", "minimax.toml"),
    ("mistral", "mistral.toml"),
    ("moonshot", "moonshot.toml"),
    ("nvidia-nim", "nvidia-nim.toml"),
    ("ollama", "ollama.toml"),
    ("perplexity", "perplexity.toml"),
    ("qianfan", "qianfan.toml"),
    ("together", "together.toml"),
    ("vertex-anthropic", "vertex-anthropic.toml"),
    ("vertex-gemini", "vertex-gemini.toml"),
    ("volcengine-ark", "volcengine-ark.toml"),
    ("zhipu", "zhipu.toml"),
}

pub(crate) fn documents() -> &'static [ShippedDocument] {
    DOCUMENTS
}

/// Every shipped catalog id, in the same order `load_profile` walks.
///
/// Hosts pin-lock this list on a version bump instead of copying names
/// by hand.
pub fn shipped_profile_ids() -> &'static [&'static str] {
    SHIPPED_PROFILE_IDS
}

/// `{env:VAR}` names in the shipped `[headers]` table, before subst.
///
/// Load unsets a missing header value, so [`crate::ResolvedProfile::http`]
/// headers are empty when the env is unset. Login still needs the name.
#[must_use]
pub fn shipped_header_env_names(id: &str) -> Vec<String> {
    let Some(doc) = DOCUMENTS.iter().find(|d| d.id == id) else {
        return Vec::new();
    };
    header_env_names_from_toml(doc.document)
}

fn header_env_names_from_toml(src: &str) -> Vec<String> {
    let Ok(table) = src.parse::<toml::Table>() else {
        return Vec::new();
    };
    let Some(headers) = table.get("headers") else {
        return Vec::new();
    };
    let mut names = Vec::new();
    collect_env_names(headers, &mut names);
    names.sort();
    names.dedup();
    names
}

fn collect_env_names(value: &toml::Value, names: &mut Vec<String>) {
    match value {
        toml::Value::String(s) => names.extend(env_names_in(s)),
        toml::Value::Array(items) => {
            for item in items {
                collect_env_names(item, names);
            }
        }
        toml::Value::Table(map) => {
            for child in map.values() {
                collect_env_names(child, names);
            }
        }
        _ => {}
    }
}

fn env_names_in(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(idx) = rest.find("{env:") {
        rest = &rest[idx + "{env:".len()..];
        let Some(end) = rest.find('}') else {
            break;
        };
        let name = &rest[..end];
        if !name.is_empty() {
            out.push(name.to_string());
        }
        rest = &rest[end + 1..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::header_env_names_from_toml;

    #[test]
    fn header_env_names_read_headers_only() {
        let src = r#"
id = "x"
base_url = "https://{env:BASE_URL}"
access_env = ["ACCESS_ENV"]
# Authorization = "Bearer {env:COMMENTED}"
[headers]
Authorization = "Bearer {env:REAL_KEY}"
# x-api-key = "{env:COMMENTED_HEADER}"
[oauth]
client_id = "{env:OAUTH_ID}"
"#;
        assert_eq!(
            header_env_names_from_toml(src),
            vec!["REAL_KEY".to_string()]
        );
    }
}
