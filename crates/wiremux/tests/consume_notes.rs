//! Consume notes stay current for any host, not one product.

#[test]
fn consume_notes_do_not_claim_consume_is_unstarted() {
    let version = env!("CARGO_PKG_VERSION");
    let notes = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/CONSUME.md"
    ));
    let release_please = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../release-please-config.json"
    ));
    assert!(
        !notes.to_ascii_lowercase().contains("bline"),
        "host attach notes must not name Bline"
    );
    let attach = notes
        .split("```toml")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("suggested attach toml fence");
    assert!(
        attach.contains(&format!("wiremux-auth = \"{version}\""))
            && attach.contains(&format!("version = \"{version}\""))
            && attach.contains("default-features = false")
            && attach.contains("x-release-please-version"),
        "published-host attach must list crates.io {version} with a release-please marker, got {attach}"
    );
    assert!(
        !notes.contains("tag = \"v0.1.0\""),
        "host attach is crates.io {version}, not git tag v0.1.0"
    );
    assert!(
        notes.contains("Wrap `wiremux_auth::TokenProvider` inside the host token type.")
            && notes.contains("Map requests at the host adapter boundary only"),
        "notes must describe a generic host wrap"
    );
    assert!(
        notes.contains(&format!("crates.io is `{version}`"))
            && notes.contains(&format!("v{version}"))
            && notes.contains("not in crates.io `0.4.0`")
            && notes.contains("not in crates.io `0.5.0`")
            && notes.contains("#181"),
        "notes must name crates.io {version} and keep crate-cut history"
    );
    for needle in [
        format!("crates.io is `{version}`"),
        format!("Current tag is `v{version}`"),
        format!("published tag `v{version}`"),
        format!("pin crates.io `{version}`"),
        format!("Matching tag is `v{version}`"),
        format!("stay on `{version}`"),
    ] {
        let line = notes
            .lines()
            .find(|line| line.contains(&needle))
            .unwrap_or_else(|| panic!("missing current-pin line: {needle}"));
        assert!(
            line.contains("x-release-please-version"),
            "current-pin line must carry a release-please marker: {line}"
        );
        assert_eq!(
            line.matches(version).count(),
            1,
            "generic extra-files rewrites only the first semver on a marked line: {line}"
        );
    }
    let history_cut = notes
        .lines()
        .find(|line| line.contains("crates.io `0.6.0` adds"))
        .expect("0.6.0 crate-cut history");
    assert!(
        !history_cut.contains("x-release-please-version"),
        "history cuts must not be extra-files targets: {history_cut}"
    );
    assert!(
        release_please.contains("docs/CONSUME.md")
            && release_please.contains("\"type\": \"generic\""),
        "release-please extra-files must bump the consume pin as generic"
    );
    assert!(
        notes.contains("default-features = false"),
        "maps pin stays maps-only"
    );
    assert!(
        notes.contains("`--provider xai`")
            && notes.contains("`--provider grok-build`")
            && notes.contains("`--provider grok-build-messages`")
            && notes.contains("`xai`")
            && notes.contains("`anthropic`")
            && notes.contains("`anthropic-oauth`")
            && notes.contains("`openai`")
            && notes.contains("`openai-codex`")
            && notes.contains("`openai-codex-oauth`")
            && notes.contains("`openrouter`")
            && notes.contains("`openrouter-codex`")
            && notes.contains("`gemini`")
            && notes.contains("`lmstudio`")
            && notes.contains("`vllm`")
            && notes.contains("`xai-oauth`")
            && notes.contains("`xai-grok-build`")
            && notes.contains("`xai-grok-build-messages`")
            && notes.contains("cli-chat-proxy.grok.com")
            && notes.contains("x-grok-client-version")
            && notes.contains("x-grok-model-override")
            && notes.contains("shipped_profile_ids"),
        "consume notes must list catalog ids"
    );
    assert!(
        notes.contains("LLM layer is wiremux"),
        "heading must say the LLM layer is wiremux"
    );
    assert!(
        notes.contains("`GcpTokenProvider`, `AzureTokenProvider`, `AwsStsTokenProvider`")
            && notes.contains("`wiremux-auth`"),
        "cloud TokenProviders belong in wiremux-auth"
    );
    assert!(
        notes.contains("load_profile_for_wire"),
        "resolve-by-wire belongs here"
    );
    assert!(
        notes.contains("min_cacheable_tokens")
            && notes.contains("image bytes")
            && notes.contains("unsigned thinking is not replayed"),
        "cache floor belongs on IrCache and must match the Messages body"
    );
    assert!(
        notes.contains("Signed `IrPart::Thinking`")
            && notes.contains("part.thinking")
            && notes.contains("sampling.max_reasoning_tokens")
            && notes.contains("thinking.budget_tokens")
            && notes.contains("thinking.type` adaptive")
            && notes.contains("Opus 4.7")
            && notes.contains("digits after `gemini-` are exactly `2`")
            && notes.contains("reasoning.summary=auto")
            && notes.contains("thinkingLevel")
            && notes.contains("Gemini 2.x drops the level")
            && notes.contains("Chat Completions and Responses emit `store`")
            && notes.contains("`openrouter-codex` refuses `store`"),
        "thinking / LossReport table must exist for adapters"
    );
    assert!(
        notes.contains("encode_response_with_model")
            && notes.contains("StreamEncoder::with_model")
            && notes.contains("encode_stream_event"),
        "notes must name dest-model attach helpers"
    );
    assert!(
        notes.contains("`login = none`")
            && notes.contains("empty `client_id`")
            && notes.contains("exits not-ready"),
        "notes must say openai-codex-oauth is catalog-present and login-disabled"
    );
    assert!(
        notes.contains("`auth login openrouter-codex`")
            && notes.contains("`OPENROUTER_API_KEY`")
            && notes.contains("does not ask for an oauth table"),
        "notes must say openrouter-codex login names the header env"
    );
    assert!(
        notes.contains("WireClient")
            && notes.contains("TransientKind")
            && notes.contains("is_connect()")
            && notes.contains("is_reset()")
            && notes.contains("do not abort a")
            && notes.contains("from_profile")
            && notes.contains("send")
            && notes.contains("stream")
            && notes.contains("list_models")
            && notes.contains("`max_model_len`")
            && notes.contains("`n_ctx_train`")
            && notes.contains("`max_context_length`")
            && notes.contains("`inputTokenLimit`"),
        "consume notes must name WireClient, list_models, and the data[] context key order"
    );
    assert!(
        notes.contains("token_for_profile_cached")
            && notes.contains("token_for_profile")
            && !notes.contains("should call `token_for_profile` on a catalog id")
            && !notes.contains("Refresh-only hosts still call `token_for_profile`"),
        "refresh-only hosts must be told to call token_for_profile_cached"
    );
    assert!(
        notes.contains("URL-first host")
            && notes.contains("cli-chat-proxy.grok.com")
            && notes.contains("handmade"),
        "URL-first hosts must still get the Grok Build header pack"
    );
    assert!(
        notes.contains("Continue.")
            && notes.contains("messages_encode_appends_continue_on_assistant_last"),
        "notes must lock Messages assistant-last Continue."
    );
    assert!(
        notes.contains("one text block `\".\"`")
            && notes.contains("messages_whitespace_only_assistant_becomes_dot"),
        "notes must lock Messages empty-text as '.' (issue #90)"
    );
}
