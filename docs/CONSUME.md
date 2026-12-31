# Host attach

How a host application depends on `wiremux` and `wiremux-auth`. This
repository does not add a host path-dep, wrapper, or request map.

Published crates.io is `0.12.11`. <!-- x-release-please-version -->
Current tag is `v0.12.11`. <!-- x-release-please-version -->

The pins follow the manifest. The registry and the tag stay on the previous release until the release pull merges.

`wiremux-auth` is ready to pin (`Static` + `Profile`, IsolatedHome
behind `test-util`, shipped `anthropic-oauth` and
`openai-codex-oauth`). Dialect maps already exist:
`wiremux::{decode,encode}` for Chat Completions, Messages, Responses,
Gemini (`wire = "gemini"`), and Converse. Stream maps include
thoughtSignature and a Chat id-then-name assembler.
A later Gemini argument chunk with an empty name stays on the open
call. `decode_stream_events` starts that sequence at 0, so the chunk's
index is 0. Pass the count to `decode_stream_events_seq`, or use
`StreamDecoder`, which also keeps a chunk that repeats the open call
id on that call. A `thoughtSignature` on the chunk is
`ToolCallSignature` for that index. Converse encode of a function
call with `thought_signature` records a drop and does not write the
signature on `toolUse`.

```rust
let opts = wiremux_auth::LoadOptions::default();
let profile = wiremux_auth::load_profile("anthropic", &opts)?;
let _provider = wiremux_auth::provider_from_profile(&profile)?;
let (ir, _decode_loss) = wiremux::decode(wiremux::Wire::ChatCompletions, bytes)?;
let (_body, _encode_loss) = wiremux::encode(wiremux::Wire::Messages, &ir, &profile)?;
```

`load_profile_for_wire` is the same attach when the host has a wire
and no catalog id. Auth-only is a valid first attach (`wiremux-auth`
alone). A missing or empty `$VAR`, `${VAR}`, or `{env:VAR}` unsets
that profile field instead of leaving the placeholder or a blank
host.

## Crate history

`shipped_profile_ids()`, `xai-grok-build-messages`, URL-first Grok
Build headers, and Messages `Continue.` shipped in crates.io `0.5.0`.
They were not in crates.io `0.4.0`. crates.io `0.6.0` adds
`list_models` `context_window`, the AWS default credential chain,
Converse `outputConfig` / `serviceTier`, `Wire` plus public IR
`#[non_exhaustive]`, and the extra shipped presets. crates.io
`0.7.0` adds transient connect vs timeout `Display` suffixes
([#181](https://github.com/wiremuxhq/wiremux/pull/181)).
`0.12.0` adds `AudioDelta.format`.
Lock the catalog with `shipped_profile_ids()` instead of copying names.

## LLM layer is wiremux

Dialect maps, IR, TokenProviders (OAuth, static, GCP, Azure, AWS STS,
Copilot store and device login), profile catalog, and login engines
live in this workspace. The host must not keep a second production
copy of those.

The host still owns the agent loop, router, failover, wire logger,
and diagnose. Those are not LLM wire.

`IrRequest` is the LLM request. Do not grow a parallel host dialect
map. Do not `pub use wiremux::IrRequest as ChatRequest`. Public IR
and error enums (`IrItem`, `IrPart`, `IrToolChoice`, `IrStreamEvent`,
`LossAction`, `MapError`, `ClientError`) and the structs `IrRequest`,
`IrSampling`, and `LossReport` are `#[non_exhaustive]`. Hosts build
with `IrRequest::new(model, items)` and `IrSampling::default()` /
`IrSampling::patch`. `IrStreamEvent::ToolCallStart` and
`ToolCallArgDelta` carry `index`.

`wiremux-auth` must not depend on host types. `AuthError` stays
independent of `LlmError`.

## Order

Pin `wiremux-auth` first, then maps at the adapter boundary.

1. Depend on `wiremux-auth` from crates.io (or a path dep for local
   dogfood).
2. Wrap `wiremux_auth::TokenProvider` inside the host token type.
3. Map `AuthError` to the host auth error. `LockTimeout` /
   `EmptyWriteRefused` / `VendorRejected` stay distinguishable.
4. Map the host request type at the adapter boundary
   (`wiremux::{decode,encode}`). Use `default-features = false` so
   clap, tokio, and reqwest stay off the maps crate.
5. Ship the host change behind a feature flag or a single adapter
   call site so rollback is one host revert.
6. Delete the host's parallel TokenProviders and dialect
   conversions. Claude Code oat, IsolatedHome, `secret_store`, and
   host SigV4 Bedrock signing may stay in the host.

crates.io is the attach path for published hosts. Pin the current
published tag `v0.12.11` until the next cut: <!-- x-release-please-version -->

```toml
[dependencies]
wiremux-auth = "0.12.11" # x-release-please-version
wiremux = { version = "0.12.11", default-features = false } # x-release-please-version
```

`default-features = false` is maps plus re-exported profile types.
It does not pull clap, tokio, reqwest, hyper, jsonwebtoken, or
aws-lc. TokenProvider HTTP lives on `wiremux-auth` feature `net`,
which `wiremux` features `client`, `cli`, and `proxy` enable.
`parse_listed_models` reads a `GET /v1/models` body on this maps
crate. A llama.cpp row
`{"id":"llama-server","meta":{"n_ctx":8192,"n_ctx_train":131072}}`
yields context 8192. Top-level `n_ctx` stays unread. The HTTP GET
stays on `WireClient::list_models`.

Local dogfood may use a path dependency on `crates/wiremux-auth`
instead.

## Wrapper

- The host owns a `wiremux_auth::AnyTokenProvider` (or
  `ProfileTokenProvider`) behind the existing host `TokenProvider`
  trait.
- `get_token`, `mark_stale`, and `wake` forward.
- Every `AuthError` becomes the host auth error. Typed variants
  (`LockTimeout`, `EmptyWriteRefused`, `VendorRejected`,
  `CredentialStoreStale`) stay
  distinguishable so diagnose can tell flake from "re-run
  setup-token".
- Construction is `load_profile(id)` then `provider_from_profile`.
  Shipped `anthropic-oauth` and `openai-codex-oauth` are files, not
  new enum variants.

## Then maps

Map requests at the host adapter boundary only:

| Host today | After attach |
|------------|--------------|
| In-tree dialect conversions | `wiremux::{decode,encode}` inside the adapter |
| Host request type | Unchanged. Adapter maps only |
| Host IR is function tools only | Still host IR. Loss and namespace policy live in wiremux; the adapter reports `LossReport` |

Maps-only hosts that need dest Chat `model` on complete JSON call
`encode_response_with_model`. Crate-root `encode_response` is the
empty-model wrapper and omits the key. STREAM uses
`StreamEncoder::with_model`. `encode_stream_event` encodes one IR
event and has no dest-model argument.

Do not `pub use` `IrRequest` as the host request type. The host
factory continues to construct adapters and still owns router and
failover. Wiremux does not become the router.

Gemini is `wire = "gemini"` in wiremux. The host adapter calls
`decode` / `encode` on `IrRequest`. It does not keep a second Gemini
map.

Gemini finish and block reasons decode to `IrStreamEvent::FinishReason`.
`reason` is the mapped word. `vendor` is the original token.

| Vendor token | `reason` | Notes |
|--------------|----------|-------|
| `STOP` | `stop` or `tool_calls` | `tool_calls` when the candidate has a function call |
| `MAX_TOKENS` | `max_tokens` | |
| `SAFETY`, `RECITATION`, `BLOCKLIST`, `PROHIBITED_CONTENT`, `SPII`, `IMAGE_SAFETY`, `LANGUAGE`, `OTHER` | `content_filter` | `vendor` keeps the token |
| `MALFORMED_FUNCTION_CALL` | `malformed_function_call` | Not a successful stop. The host decides whether the turn fails |
| any other `finishReason` | the vendor string | Not rewritten to `stop` |
| unknown `promptFeedback.blockReason` | `content_filter` | `vendor` is the unseen token, not only `content_filter` |

Host thinking slots and `LossReport`:

| IR | Messages | Gemini | Responses | Chat Completions |
|----|----------|--------|-----------|------------------|
| Signed `IrPart::Thinking` | Replay `thinking` + `signature` | `thought` + `thoughtSignature` | Peel to `reasoning` | Drop |
| Unsigned `IrPart::Thinking` | Drop (not on wire) | `thought` (no signature) | Drop | Drop |
| `max_reasoning_tokens` | `thinking.budget_tokens` for models that still take an enabled budget, including Haiku 4.5 (`claude-haiku-4-5` and `claude-haiku-4-5-20251001`). Opus 4.7, Opus 4.8, Opus 5, Sonnet 5, Fable 5, Mythos 5, Haiku 5.5, Opus 5.5, Sonnet 5.5, Opus 5.6, and Sonnet 5.6 write `thinking.type` adaptive and omit `budget_tokens`. The loss detail is `model rejects thinking.type enabled`. Opus 4.6 and Sonnet 4.6 also write adaptive and omit `budget_tokens` because that budget is deprecated. The loss detail is `model should use adaptive thinking`, not `model rejects thinking.type enabled`. Fable 5, Mythos 5, Opus 5.5, Opus 5.6, and Sonnet 5.6 omit `thinking` when `include_thoughts` is false. The loss detail is `model rejects thinking.type disabled`. Sonnet 5.5 writes `thinking.type` between_tools when `include_thoughts` is false. Opus 4.7, Opus 4.8, Opus 5, Sonnet 5, Haiku 5.5, Opus 4.6, and Sonnet 4.6 still write `thinking.type` disabled. That omit, between_tools, or disabled result holds only when `messages_thinking` is not a native `adaptive` or `between_tools` object. A suffix that starts with `-` is the same family, including a date. `claude-fable-5-1` and `claude-fable-5-2` are their own rows for sampling and follow Fable 5 for the thinking object. `claude-mythos-5-1` and `claude-mythos-5-2` are their own rows for sampling and follow Mythos 5 for the thinking object. A `-` immediately before the family is the same family (`sxs-claude-fable-5`). `claude-opus-4-70` is not Opus 4.7. `claude-opus-4-60` is not Opus 4.6. `claude-haiku-50` and `claude-haiku-5` are not Haiku 5.5. `claude-fable-50` and `myclaude-fable-5` are not Fable 5. `claude-opus-5-50` is not Opus 5.5 or Opus 5.6. `claude-sonnet-5-50` is not Sonnet 5.5 or Sonnet 5.6. `claude-fable-5-10` is not Fable 5.1. | `thinkingBudget` when `thinking_budget` is unset and no `thinkingLevel` is parsed. Gemini 2.x keeps that budget and drops the level. Generation 2 means the digits after `gemini-` are exactly `2`, including a `-` immediately before `gemini-`. On `gemini-3.5-flash`, `gemini-3.5-flash-lite`, `gemini-3.1-pro`, `gemini-3.1-flash-lite`, `gemini-3-flash`, `gemini-3-pro`, `gemini-3.6-flash`, `gemini-3.7-flash`, `gemini-3.8-flash`, `gemini-4-carbon`, and `gemini-4-argon`, a trimmed effort of `xhigh` or `x-high` is parsed as a level and then omitted. The paired budget is dropped before that omit. The budget detail is `thinking_budget and thinking_level are not supported together`. The level detail is `model rejects thinkingLevel xhigh`. The body has neither `thinkingBudget` nor `thinkingLevel`. Every other model drops the budget when a level is written. `gemini-3.50` still writes `thinkingLevel` `xhigh`. `gemini-4-neon` and `gemini-4-hydrogen` still write it. | Drop | Drop |
| `include_thoughts` | `thinking.type` is `enabled`, `adaptive`, `between_tools`, or `disabled`. Fable 5, Mythos 5, Opus 5.5, Opus 5.6, and Sonnet 5.6 omit the object instead of writing `disabled` (`model rejects thinking.type disabled`). Sonnet 5.5 writes `thinking.type` between_tools instead of `disabled`. A caller `messages_thinking` object whose type is `adaptive` or `between_tools` is copied and is not rewritten, so those results do not apply, and `include_thoughts` is dropped (`native thinking object`). Fable 5.1, Fable 5.2, Mythos 5.1, and Mythos 5.2 follow Fable 5 and Mythos 5 for that object. | `includeThoughts` | `reasoning.summary=auto` | Drop |
| `reasoning_effort` | `output_config.effort` when the trimmed string is non-empty. It is left unset when `include_thoughts` is false and the body writes `thinking.type` disabled, or when `include_thoughts` is false and a copied native object stays `adaptive` or `between_tools` on a model that would write `disabled`, dropping effort (`thinking disabled`), while models that omit `thinking` or write `between_tools` still write effort and do not rewrite that object. Fable 5, Mythos 5, Opus 5.5, Opus 5.6, and Sonnet 5.6 still write `output_config.effort` when `include_thoughts` is false, because they omit `thinking` instead. Sonnet 5.5 still writes `output_config.effort` when `include_thoughts` is false, because it writes `between_tools` instead of `disabled`. When Opus 4.6 and Sonnet 4.6 write the field, a trimmed effort that compares equal to `xhigh` in ASCII case-insensitive compare is written as `max`. The loss detail is `model rejects effort xhigh`. Any other effort, and any model whose effort column is blank, is written trimmed and unchanged, including `xhigh`. | `thinkingLevel` for `low`, `medium`, `high`, `minimal`, and `xhigh`. Gemini 2.x drops the level. `gemini-3.5-flash`, `gemini-3.5-flash-lite`, `gemini-3.1-pro`, `gemini-3.1-flash-lite`, `gemini-3-flash`, `gemini-3-pro`, `gemini-3.6-flash`, `gemini-3.7-flash`, `gemini-3.8-flash`, `gemini-4-carbon`, and `gemini-4-argon` omit `thinkingLevel` when the trimmed effort is `xhigh` or `x-high`. The loss detail is `model rejects thinkingLevel xhigh`. That omit does not rewrite `xhigh` to `high` and does not write `thinkingBudget`. A paired budget is dropped first, with detail `thinking_budget and thinking_level are not supported together`, so the body has neither field. Every other model drops `thinkingBudget` when the level is written. `gemini-3.50` still writes `thinkingLevel` `xhigh`. `gemini-3.50` is not `gemini-3.5-flash` and is not `gemini-3-pro`. `gemini-4-neon` and `gemini-4-hydrogen` still write `xhigh`. `gemini-3-flash-preview` matches `gemini-3-flash`. `gemini-3.1-pro-preview` matches `gemini-3.1-pro`. `gemini-3-pro-preview` matches `gemini-3-pro`. Any other nonempty effort is not written. | `reasoning.effort`. grok-4.7, grok-4.6, and grok-4.5 omit a trimmed effort of `none`. The loss detail is `model rejects reasoning effort none`. grok-4.3 still sends `none`. A suffix that starts with `-` is the same family. `grok-4.50` is not grok-4.5. `low`, `medium`, `high`, and `xhigh` stay. Locked by `grok_none_effort_is_omitted_when_the_model_rejects_it`. | `reasoning_effort`. The same three ids omit a trimmed effort of `none`, with the same loss detail. grok-4.3 still sends `none`. `grok-4.50` is not grok-4.5. `low`, `medium`, `high`, and `xhigh` stay. |

Changing Messages `thinking` from `type` `enabled` with `budget_tokens` to `type` `adaptive`, omitting `thinking` when `include_thoughts` is false, or replacing `thinking.type` `disabled` with no `thinking` key or with `type` `between_tools`, changes the request body. Dropping `temperature`, `top_p`, or `top_k`, writing `max` instead of `xhigh`, or sending `tool_choice` `auto` instead of `any` or `tool` on Opus 5.6 and Sonnet 5.6, changes the body too. Sonnet 5.5 and the Fable and Mythos rows already sent that `auto`. Their tool body is not a new miss. Converse omits `inferenceConfig.temperature` and `inferenceConfig.topP` for those sampling-reject ids, and for `grok-4.6`, including a Bedrock `xai.` prefix. The first request after that change misses the prompt cache. That miss is accepted.

The model ids in that table are rendered in [model-matrix.md](model-matrix.md).

Responses `sampling.include` is the Responses `include` array. Encode
writes that list and omits the field when it is empty. It does not add
`reasoning.encrypted_content`, and it does not record `sampling.include`
for that addition. Chat Completions, Messages, Gemini, and Converse
drop a non-empty list. Locked by
`responses_encode_omits_unset_include`,
`responses_encode_writes_caller_encrypted_include`, and
`responses_encode_writes_only_caller_include`.

Chat Completions and Responses emit `store`. OpenRouter Responses
`openrouter-codex` refuses `store` (`forbidden_field_policy =
hard-error`). Chat Completions `openrouter` does not refuse
`store`. Gemini writes `store` on the body and records Preserve
`gemini store` when `sampling.store` is `Some`. Messages has no slot.

Diagnose should print `LossReport` for `part.thinking` and
`sampling.max_reasoning_tokens`.

Messages encode: an empty or whitespace-only assistant turn becomes
one text block `"."`. Anthropic rejects empty text. Adapters take
the crate choice. Locked by
`messages_whitespace_only_assistant_becomes_dot`.

Messages encode writes `"."` when a failed tool result has no text.
Anthropic rejects `tool_result` content that is empty while `is_error`
is true. A successful empty result stays empty. Locked by
`messages_empty_error_tool_result_is_not_blank`.

Messages encode puts `tool_result` blocks before any other blocks in
that user message, including when a later user turn is joined onto
earlier text. Text that arrived first is written after the results.
A blank user turn does not insert `"."` when a tool result follows
it. Anthropic rejects text before `tool_result`. Locked by
`messages_user_text_before_tool_result_puts_tool_result_first` and
`messages_joined_users_keep_tool_result_before_earlier_text`.

Messages encode also appends one user text turn `Continue.` when the
last IR item is Assistant, FunctionCall, or CustomToolCall. xAI
sxs-claude on the Grok Build proxy rejects assistant-last. Empty and
user-last IR stay unchanged. Chat Completions, Gemini, and Responses
do not append. Locked by
`messages_encode_appends_continue_on_assistant_last` and
`messages_encode_appends_continue_on_custom_tool_call_last`.

Messages `min_cacheable_tokens` uses `estimate_prompt_tokens`
(`chars / 4`). The count includes image bytes, document text and
base64, and tool-result parts that Messages writes. An image URL, a
document URL, and a document file id count as at least 4096 characters
(1024 tokens), because the string on the wire is a handle, not the
billed bytes. A longer handle still counts its own length. It skips
unsigned thinking (`unsigned thinking is not replayed`) and
whitespace-only text parts. Audio stays uncounted. Hosted items and
unknown raw JSON stay uncounted, so a short prompt is not treated as
long. When the user turn has no text block, the breakpoint is placed
on the image, document, or tool result Messages wrote. A thinking
block is not a breakpoint. An empty-turn `.` does not take the
breakpoint away from a following tool result.

## Stay in the host

| Stay in the host | Why |
|------------------|-----|
| Agent loop | Not LLM wire. |
| Router, failover, wire logger, diagnose, repair | Host control plane. |
| OS wake watcher | Host installs the watcher. It must call `TokenProvider::wake` (or `mark_stale`) on the wiremux provider. Do not keep a second TokenProvider just for wake. |
| Account / provider UI | Host config. Values feed a wiremux profile. |
| Claude Code oat, IsolatedHome, `secret_store`, SigV4 Bedrock | Host-only after attach. |

These belong in wiremux, not a second host copy:

| Surface | Where |
|---------|-------|
| `GcpTokenProvider`, `AzureTokenProvider`, `AwsStsTokenProvider` | `wiremux-auth` |
| Copilot device-flow login | Engine + gist already here. Persist is `copilot-hosts`. |
| `min_cacheable_tokens` / `estimate_prompt_tokens` | `IrCache` |
| Unknown name + Anthropic protocol | `load_profile_for_wire(Wire::Messages)`. Dialect skeleton (no `[oauth]`), not a shipped vendor pack. Load `anthropic-oauth` by catalog id for Anthropic OAuth. |
| Dialect maps / host request conversions | `wiremux::{decode,encode}` |

A refresh-only host should call `token_for_profile_cached` on a
catalog id when it only wants the stored Bearer ("is login
present?"). That helper does not POST `token_url`. Call
`token_for_profile` when the host wants a refresh. Keep
`provider_for_profile` for `mark_stale` / `wake`. Those helpers take
a catalog id, not a file path. Do not wrap host types here.

On a version bump, pin-lock `wiremux_auth::shipped_profile_ids()`
instead of copying catalog names by hand. The list is the same table
`load_profile` walks.

## WireClient (optional `client` feature)

`default-features = false` stays maps-only. Hosts that want POST/SSE
without clap or the `proxy` stack enable feature `client` on crate
`wiremux` only. Catalog JSON does not need that feature:
`parse_listed_models` is on the maps crate. `list_models` is still
the HTTP GET.

A 200 body that is not JSON, including an HTML page, is a vendor error
from `send` and `list_models`. A stream that never becomes a frame uses
that same vendor error. The message is the page text, not a JSON parse
error. A 200 JSON body with an `error` object and no `data` or `models`
array uses that vendor message. `data: null` without an error object
is still a vendor error, not an empty catalog.

Maps-only hosts that read SSE themselves call `stream_has_terminal`
(or `frame_is_terminal` per frame) after the HTTP body ends. EOF
after content is a failure unless one frame was terminal. Chat is
terminal on `data: [DONE]` or a non-empty `finish_reason`. Messages
is terminal on `message_stop` or a `message_delta` with `stop_reason`.
A Messages citation with a URL becomes an annotation. A document
citation such as `char_location` has no URL and stays a protocol
event, so the cited text is not dropped. The proxy sends that frame
on when the destination is Messages, and does not send it to Chat.
Responses is terminal on `response.completed`, `response.incomplete`,
or `response.failed`. A Responses `error` event fails the stream with
the vendor message. Text already received in that read is kept.
`server_error`, `internal_error`, `connection_failed`,
`request_timeout`, `server_is_overloaded`, and `server_overloaded`
are `ClientError::Transient` with `TransientKind::Http`.
A Messages `api_error` is that same transient error.
`slow_down` and `rate_limit_exceeded` are `ClientError::RateLimit`.
A Gemini rate-limit object inside HTTP 200 (`code` 429 or
`RESOURCE_EXHAUSTED`) is HTTP 429 on a cross-wire proxy response,
and Chat `error.type` is `rate_limit_exceeded`. A billing error in
that same HTTP 200 stays HTTP 400. `api_error`, `server_error`, and
`overloaded_error` in that HTTP 200 are HTTP 503, the same retry the
client uses for those classes. A numeric `code` of 503, including the string `"503"`, or Gemini
`status` `UNAVAILABLE` is that same HTTP 503. Gemini `status`
`INVALID_ARGUMENT` stays HTTP 400 even when the message says overloaded.
A numeric 4xx other than 408 and 429 wins over a rate-limit phrase.
Code 408 with that phrase is still a rate limit. Code 408 without
it is HTTP 503.
A bad-key phrase wins over a numeric 5xx and is HTTP 401. A rate-limit
phrase in `error.detail` is a rate limit.
`InvalidTimeoutException` is a rejected parameter, not a retry.
`quota_not_overloaded` is not a server overload. An `invalid_request_error` that only
mentions the word overloaded stays HTTP 400. Locked by
`gemini_rate_limit_inside_http_200_is_chat_429`. Locked by
`gemini_rate_limit_inside_http_200_is_chat_429`.
`insufficient_quota` stays `ClientError::Vendor`. An auth message
stays `ClientError::Auth`, and a `model_not_found` message stays
`ClientError::NotFound`. A Gemini `API key not valid` message and a
Bedrock `not authorized` message are Auth. A permanent
`invalid_request_error` stays a vendor error when the message only
mentions `rate_limit` or `overloaded` as a field name. `does not exist`
is a missing model only when the text is about a model. `model not found`,
`no such model`, and `models/<id> is not found` are a missing model too.
Gemini `status` `RESOURCE_EXHAUSTED` is a rate limit. A JSON `code` of
404 is a missing model. `TooManyRequestsException` is a rate limit. The words `too many requests`
are a rate limit unless the class is `invalid_request_error`. An explicit
code 429 stays a rate limit when the details mention another model.
Locked by `classify_http_field_names_do_not_change_the_class`. `response.failed` uses `last_error.code`
and `last_error.message` the same way. A code or a message does not
finish as `failed` when that frame has no payload the stream decoder
emits. Non-empty `encrypted_content` and a hosted item with a payload
are delivered and are not a client error. Assistant text, a tool call,
or audio that shows up only on that failed frame still returns the
vendor error. `decode_stream_events` returns that same error, including
when the frame has no SSE `event:` line and the name is only `type`.
The proxy sends the vendor error and does not finish that stream as
`failed`. A failed frame with neither a code nor a message still
finishes as `failed`.
A 200 body with an error is a vendor error when that body has no leaf.
An empty Responses message, an empty `output_text`, an empty audio
item, and a type-only hosted item have no leaf. Non-empty
`encrypted_content`, reasoning text, and a hosted item that carries
an id or another payload do. An empty Messages text or thinking block
has no leaf. Text, a typed citation, a thinking signature, and a named
tool call do. Converse text, a named tool, and a non-empty
`stopReason` do. `response.completed` and `response.failed` use that
same leaf check, so an empty message shell keeps the vendor message
and encrypted reasoning stays on the completion.
`response.output_text.done`, `response.content_part.done`,
`response.function_call_arguments.done`, `response.refusal.done`,
`response.audio.done`, and `response.audio.transcript.done` are
recognized and do not repeat the matching delta. The same is true
for `response.reasoning_summary_part.added`,
`response.reasoning_summary_part.done`,
`response.reasoning_summary_text.done`, `response.reasoning_text.done`,
and `response.custom_tool_call_input.done`.
`response.reasoning_text.delta` is reasoning text, same as
`response.reasoning.delta`. Built-in tool progress
(`web_search_call`, `file_search_call`, `code_interpreter_call`,
`image_generation_call`, and `mcp_call` status frames) stays a
protocol event instead of failing the stream. On `hard-error`, a
Responses event that is not on the allowlist and carries no new text,
arguments, code, command, or image bytes is skipped.
`response.queued` and `response.compaction.compacting` are that kind
of frame. The same unknown event still fails when it carries `delta`,
`arguments`, `code`, `command`, `text`, `partial_image_b64`, or
`output` (shell output).
Passthrough still forwards that frame as an unknown event. Gemini
is terminal on a non-empty `finishReason`,
or on a non-empty `promptFeedback.blockReason` when that frame has no
candidate `finishReason`. Converse is terminal when a frame decodes to
`FinishReason`. A Converse `tool_use` stop is canonical `tool_calls`,
and `end_turn` is `stop`. Messages
`model_context_window_exceeded` encodes as Converse `max_tokens`
and Gemini `MAX_TOKENS`, and Responses
`response.incomplete` with `max_output_tokens`. That is the same
cut Chat already writes as `length`. It does not encode as a
normal end. Converse `end_turn`, Chat `tool_calls`, and
`stop_sequence` encode as Responses `completed`. They do not
become the `status` string. That context-window stop is
`incomplete` on a stream event, on `StreamEncoder::finish`, and
on complete JSON. Messages `content_filter` encodes as `refusal`.
An open tool on that turn stays `refusal` and does not become
`tool_use`. Gemini `malformed_function_call` encodes as
`MALFORMED_FUNCTION_CALL`, including when `vendor` is empty. It
does not encode as `STOP`. Chat encodes that reason as
`content_filter`. Converse encodes it as `content_filtered`, so
an open tool does not become `tool_use`. Responses encodes it as
`failed`. A Responses turn whose status is `cancelled` stays
`cancelled` on the stream event, on `StreamEncoder::finish`, and
on complete JSON. The one-l spelling `canceled` encodes as
`cancelled`. It does not encode as `completed`. An empty frame list is not terminal. `RawSse::parse_all`
returns an error when a line or `data:` payload exceeds the SSE size
cap. It does not turn that document into an empty frame list.
`StreamEncoder::finish()` is for a stream the caller already knows
completed. Do not call it just because the socket closed.

`ClientError::Transient` carries `TransientKind` (`Connect`,
`Timeout`, `Reset`, `Http`). Hosts call `is_connect()` /
`is_timeout()` / `is_reset()` instead of scraping Display
([#216](https://github.com/wiremuxhq/wiremux/issues/216)).
`is_connect()` is suite-abort (never reached the host).
`is_timeout()` and `is_reset()` are after connect; do not abort a
probe suite. Display text is unchanged from 0.7.0.

`decode_response` treats an empty Chat choice or an empty Gemini
candidate as a vendor error when an `error` field is set and that
slot has no text, refusal, audio bytes or transcript, or tool call.
An `image_url` or `input_audio` part with no URL, data, or transcript
does not count. `tool_calls: [{}]` does not count. A call with an id,
a name, or arguments still wins, on `decode_response` and on
`decode_stream_events`. A numeric `code` or `status` is part of the
error text. A choice or candidate that already has that payload stays
a completion. Messages `{"error":{"message":"..."}}` with no `type`
and no content blocks is the same kind of error. Content blocks still
win. On an allowlisted Chat chunk, `decode_stream_events` returns that
same vendor error for an empty Chat `error` object, including one whose
only type is `error`, and including when `id` and `created` are set. An
unknown event name stays on `stream_unknown_policy`. `finish_reason`,
`usage`, `service_tier`, `system_fingerprint`, `metadata`, and
`moderation` do not hide it. `decode_stream_event` returns the same
error. Locked by `chat_stream_empty_error_object_is_vendor_error`.

A Converse HTTP 200 JSON exception (`__type` and `message`) is
`ClientError::Vendor` with status 200 on `send` and on `stream`,
not `ClientError::Map` and not an Event Stream CRC error.
`ThrottlingException` is `ClientError::RateLimit`. An internal
exception is `ClientError::Transient`. A Converse JSON completion
(`output` and `stopReason`) on `stream` is decoded, including when
the proxy is same-wire.

A profile `chat_path` may carry a query. Gemini, Vertex Messages,
and Converse streaming rewrites keep that query. Gemini appends
`alt=sse` with `&` when a query is already present.

`WireClient::from_profile` loads a catalog id (shipped `base_url`,
`chat_path`, `auth_scheme`, `[headers]`, `[betas]`) and
`provider_for_profile`. `send` encodes IR, POSTs, and decodes a
complete JSON body, and returns the encode `LossReport`. `stream`
remaps SSE frames and drops that report. `stream_with_loss` returns
the same report before the first event. An encode error from
`stream_with_loss` fails before any HTTP call. Chat encode of
`grok-4.20-multi-agent` fails before a body is built. The detail is
`chat completions reject this model`. A suffix that starts with `-`
matches, including `grok-4.20-multi-agent-0309`.
`grok-4.20-multi-agent0` does not. Responses still encodes that id.
Locked by `multi_agent_chat_encode_is_rejected`. HTTP and SSE errors
stay on the event stream. `list_models` GETs
the models catalog. OpenAI-compat uses the chat version prefix,
including directories in front of it.
`/v1/chat/completions` and `/v1/messages` become `{base}/v1/models`.
`/openai/v1/chat/completions` becomes `{base}/openai/v1/models`.
`/api/v3/chat/completions` becomes `{base}/api/v3/models`.
Azure OpenAI's shipped chat path,
`/openai/deployments/{model}/chat/completions?api-version=2024-10-21`,
lists `{base}/openai/models?api-version=2024-10-21`. The `api-version`
comes from that chat path. `{base}/models` is not the Azure list.
The GET sends the profile `api-key` header. A 200 body with `data[].id`
is the catalog. A 404 on the Azure URL is still an empty catalog.
A Vertex path keeps `publishers/.../models`, so
`/v1/projects/p/locations/us-central1/publishers/google/models/{model}:generateContent`
becomes `{base}/v1/projects/p/locations/us-central1/publishers/google/models`,
not `{base}/v1/models`.
On a `data[]` row it reads `max_model_len`, `context_length`,
`n_ctx_train`, `max_context_length`, `max_input_tokens`,
`context_window`, then `inputTokenLimit`. The first positive `u32`
wins. Zero, negative, and values above `u32` fall through. A numeric
string and a positive fraction truncated toward zero count. When those
keys miss, `meta.n_ctx` then `meta.n_ctx_train`. Grok Build
`/v1/models` sends `context_window`. `context_window` is not in crates.io `0.5.0`. `list_models` retries HTTP 401 once
when the provider can refresh, same as `send`. A static token still
returns an auth error. The GET is SigV4-signed when the profile sets
`aws_service` and no bearer token is applied. A profile that cannot
sign does not look like an empty catalog. A 404 after the request is
sent, including a signed one, is still an empty catalog.
A profile file that will not load is `ClientError::Transport`, not
`Auth`. A missing catalog id stays `NotFound`.

Converse `toolResult.status` is `error` when the IR tool result is
`is_error`. A missing status is success, on encode and on decode.
Messages writes `is_error` on the tool result. Chat Completions,
Responses, and Gemini have no tool error field. `encode` fails when
`is_error` is true on those wires, including from `send` and the
proxy, instead of emitting the same body as a success. A tool result
whose text is `{"ok":false}` is still a success when `is_error` is
false. An unknown role inside `messages` is a loss. The top-level
`system` array is unchanged.

Refresh-only hosts call `token_for_profile_cached`. A URL-first host
whose `base_url` host is `cli-chat-proxy.grok.com` (trailing-dot FQDN
too) still gets the Grok Build header pack. The version is
`GROK_CHAT_PROXY_CLIENT_VERSION`. This crate's identifier is
`GROK_CHAT_PROXY_CLIENT_IDENTIFIER`. A handmade profile that already
sets either header keeps that value. Other hosts send their own
identifier with the same version. `https://api.x.ai` does not get
those headers.

Shipped catalog ids:

| Common host flag | wiremux catalog id |
|------------------|--------------------|
| `--provider xai` / `--provider grok` | `xai` / `xai-oauth` |
| `--provider grok-build` | `xai-grok-build` |
| `--provider grok-build-messages` | `xai-grok-build-messages` |
| claude + API key | `anthropic` |
| claude, no key | `anthropic-oauth` |
| openai | `openai` |
| openai Responses API key | `openai-codex` |
| openai Codex OAuth (login disabled) | `openai-codex-oauth` |
| openrouter Chat Completions | `openrouter` |
| openrouter Responses API key | `openrouter-codex` |
| gemini | `gemini` |
| lmstudio | `lmstudio` |
| vllm | `vllm` |

Shipped `openai-codex-oauth` is catalog-present with `login = none`
and empty `client_id`. `wiremux auth login` exits not-ready. Hosts
that need Codex use `openai-codex` (API key). Do not fill a product
client id. `auth login openrouter-codex` names `OPENROUTER_API_KEY`
and does not ask for an oauth table.

Also shipped: `grok-ollama`,
`xai-oauth` (`https://api.x.ai`), `xai-grok-build` (Grok Build CLI
proxy `https://cli-chat-proxy.grok.com`, Chat Completions, same
empty-client `oidc-auth-json` pack as `xai-oauth`, plus
`x-grok-client-version` set to `GROK_CHAT_PROXY_CLIENT_VERSION`
so the proxy does not return HTTP 426; `0.1.202` was rejected and
that body names `1.0.13` as the floor), and `xai-grok-build-messages`
(same host and pack, Messages at `/v1/messages`). crates.io `0.6.0` also ships Bedrock, Azure,
Vertex, Groq, Together, Mistral, DashScope, Moonshot, Zhipu, and
the rest of `shipped_profile_ids()`. Lock that function on a
version bump. Do not hand-copy the name list. Hosts that need a
non-default sxs / composer model set `x-grok-model-override` on
`[headers]`. Do not ship leftover host model ids. Key ids use
top-level `access_env` (first non-empty wins). `lmstudio` and
`vllm` are `auth_scheme = none`. Do not ship a product client id
on either xAI OAuth profile.

## Strict tools and Gemini bounds

A strict Chat or Responses tool, and a strict `json_schema` response,
sets `additionalProperties` to false and lists every property in
`required` on every object. That includes `$defs`, combinators, and
tuple `items`, not only the root.

Messages and Converse do the same when `strict` is true. Converse
also fills `properties: {}` on a bare object. Gemini has no
`additionalProperties` slot. A strict Gemini tool lists every
property in `required` and the loss report drops
`strict additionalProperties`. Gemini also drops
`exclusiveMinimum` and `exclusiveMaximum`. It does not write that
number as `minimum` or `maximum`.

## Out of scope

- No public Claude-Pro-in-Codex, Cline, or OpenCode preset.
  Fingerprint pack is data; do not ship the spoof.
- No third published crate.

Product README and architecture live at the repository root and in
`docs/ARCHITECTURE.md`. This page stays the host attach contract.

## Fields added in 0.11.2

`IrItem::System`, `IrItem::Developer`, `IrItem::Assistant`, and
`IrPart::ImageUrl` gained fields in crates.io `0.11.2`. A struct
literal from `0.11.1` does not compile (`E0063`).
`#[non_exhaustive]` does not let an outside crate omit them.
Set a field you do not use to `None` or an empty vec.

A pull request that adds another field to one of
these variants fails the Semver check before publish. The baseline
is the latest `v0.12.*` tag, not the pull request base, so the
baseline does not already contain the new field. `IrSampling` is
different: it is a `#[non_exhaustive]` struct, and hosts build it
with `IrSampling::patch` from `Default`. A new field there, left
unset by `patch`, still passes.

Chat `image_url.detail` of `low` or `high` is kept when the URL is
`data:`. Same-wire Chat writes `detail` back. `auto` stays omitted.
Messages, Gemini, and Converse still receive the image bytes and
record `part.image.detail`. An `https` URL with `detail` is unchanged.

Chat tool-call argument deltas that arrive before the id and the
name stay on that index. The host sees `ToolCallStart`, then the
fragments in order. If the stream ends with arguments and never
sends an id or a name, those fragments are still released. Parallel
indexes do not take each other's arguments.
Gemini stream encoding stores each argument delta on the index
that carried it, including a custom-tool delta. A delta for an
index that is not open yet waits on that index. It is not appended
to the other open call. A later start at that index fills the name
and keeps the bytes. Locked by
`gemini_encoder_keeps_args_on_the_delta_index`.

```rust
IrItem::System {
    text: "You are concise.".into(),
    prompt_cache_breakpoint: None,
    content_parts: vec![],
}
IrItem::Developer {
    text: "Prefer short answers.".into(),
    prompt_cache_breakpoint: None,
    content_parts: vec![],
}
IrItem::Assistant {
    parts: vec![IrPart::Text("Hi".into())],
    phase: None,
}
IrPart::ImageUrl {
    url: "https://example.com/a.png".into(),
    detail: None,
    bucket_owner: None,
    file_id: None,
}
```

`prompt_cache_breakpoint` is the Chat mode on a one-part system or
developer role. `content_parts` keeps a later breakpoint on that role.
`phase` is the Responses assistant phase (`commentary` or
`final_answer`). `bucket_owner` is the Converse S3 account id.
`file_id` is the Responses input image file id. Chat, Messages,
Converse, and Gemini have no slot for `file_id`.

On Responses, unmarked system and developer text joins `instructions`
until an item carries a non-empty `prompt_cache_breakpoint` mode, or
encoded content still has that object with a non-empty mode. A mode
dropped with its part does not close the prefix. That item stays in
`input`. Every later system or developer item stays in `input` too,
and does not gain a breakpoint it did not have. A parts item with no
breakpoint, and an empty mode, do not close `instructions`.

A tool result can wrap its text or image in more than one cache
breakpoint. Chat writes the outer mode and records each inner mode
as a drop. Gemini has no breakpoint field, so every layer is a drop,
and the tool text or inline image stays. One breakpoint and two
breakpoints send the same payload. System and developer
`content_parts` unwrap every layer too, so Messages, Gemini, and
Converse still send that text. Locked by
`chat_tool_nested_cache_breakpoint_keeps_text`,
`gemini_function_output_keeps_text_inside_nested_cache_breakpoints`,
and
`gemini_function_output_keeps_image_inside_nested_cache_breakpoints`,
and `system_content_parts_nested_breakpoint_keeps_text`.
Converse tool text inside those breakpoints is that text alone.
It does not gain a leading `.`. Locked by
`converse_tool_nested_cache_breakpoint_keeps_text`.
A Chat tool image inside a breakpoint still has no image slot.
The loss log records that drop and the breakpoint mode. Locked by
`chat_tool_image_inside_cache_breakpoint_records_the_drop`.
That marker does not erase `FunctionOutput.output`. The tool text
stays in `content`. A document inside the marker is the same.
Empty text inside the marker is the same, and the unused mode stays
a drop. Locked by
`chat_tool_output_survives_breakpoint_around_image`,
`chat_tool_output_survives_breakpoint_around_document`, and
`chat_tool_output_survives_breakpoint_around_empty_text`.
Messages, Gemini, Responses, and Converse already keep that text.
Locked by `other_wires_keep_tool_output_around_breakpoint_image`.
A JSON tool part wrapped in one or two cache breakpoints is still
the tool payload. Chat, Responses, Converse, Messages, and Gemini
send the same JSON as the bare part. Text beside that JSON stays,
and `FunctionOutput.output` stays. The breakpoint is a drop when
that wire cannot attach it to the payload. The loss log does not
call the JSON an unknown raw part, and Converse does not replace
it with `.`. Locked by
`json_tool_output_inside_cache_breakpoint_is_kept`.

## Pin

Published hosts pin crates.io `0.12.11`. <!-- x-release-please-version -->
Matching tag is `v0.12.11`. <!-- x-release-please-version -->
Published hosts stay on `0.12.11` until they choose a later crates.io cut. <!-- x-release-please-version -->
