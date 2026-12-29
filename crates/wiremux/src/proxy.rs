//! Optional local HTTP proxy: source dialect -> IR -> profile target.

use std::convert::Infallible;
use std::io::Write;
use std::sync::Arc;

use tokio::sync::Mutex;

use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use wiremux_auth::{
    AnyTokenProvider, ResolvedProfile, StaticToken, TokenProvider, Wire,
    format_oauth_transport_error, provider_from_profile,
};

use crate::aws_sign::{apply_aws_sigv4, bearer_token_applied};
use crate::cli::{ProxyTokenError, parse_listen, proxy_token};
use crate::headers::{apply_profile_headers, apply_provider_headers};
use crate::ir::{LossAction, LossReport};
use crate::map::{decode, encode};
use crate::stream::{
    INCOMPLETE_STREAM_MESSAGE, RawSse, StreamDecoder, StreamEncoder, ToolCallAssembler,
    UpstreamFrames, decode_response, encode_eventstream_exception, encode_eventstream_message,
    encode_response_with_model, event_has_slot, frame_event_name, frame_is_terminal,
    sse_wrapped_error_message, unwrap_event_payload,
};
use crate::upstream::upstream_url_for_model;

type ProxyBody = UnsyncBoxBody<Bytes, Infallible>;

const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_UPSTREAM_BODY: usize = 16 * 1024 * 1024;

fn request_body_too_large() -> Response<ProxyBody> {
    text(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!("request body too large (max {MAX_BODY} bytes)\n"),
    )
}

fn request_body_too_large_len(len: u64) -> Response<ProxyBody> {
    text(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!("request body too large (Content-Length: {len} bytes, max {MAX_BODY} bytes)\n"),
    )
}

/// Bind 127.0.0.1 and serve until the process is signaled.
pub async fn run(
    listen: &str,
    from: Wire,
    profile: ResolvedProfile,
    dump_loss: bool,
    model_override: Option<String>,
) -> Result<(), String> {
    let addr = parse_listen(listen)?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    if !bound.ip().is_loopback() {
        return Err("refusing to serve on a non-loopback address".into());
    }
    println!("listening on {bound}");
    let _ = std::io::stdout().flush();

    // A failed build is not cached. The next request tries again, so a
    // creds file written by `auth login` after startup is picked up.
    // Header keys and SigV4 do not need a TokenProvider.
    let provider = Mutex::new(provider_from_profile(&profile).ok());
    let client = crate::headers::default_http_client(&profile)?;
    let state = Arc::new(ProxyState {
        from,
        profile,
        dump_loss,
        provider,
        client,
        model_override: model_override.filter(|model| !model.is_empty()),
    });

    loop {
        let (stream, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let svc = service_fn(move |req| {
                let state = Arc::clone(&state);
                async move { handle(state, req).await }
            });
            if let Err(err) = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, svc)
                .await
            {
                eprintln!("proxy conn: {err}");
            }
        });
    }
}

struct ProxyState {
    from: Wire,
    profile: ResolvedProfile,
    dump_loss: bool,
    provider: Mutex<Option<AnyTokenProvider>>,
    client: reqwest::Client,
    model_override: Option<String>,
}

async fn handle(
    state: Arc<ProxyState>,
    req: Request<Incoming>,
) -> Result<Response<ProxyBody>, Infallible> {
    Ok(handle_inner(state, req).await)
}

fn profile_auths_without_provider(profile: &ResolvedProfile) -> bool {
    crate::profile_auth::profile_header_credential(profile).is_some()
        || profile
            .http
            .aws_service
            .as_deref()
            .is_some_and(|service| !service.is_empty())
        || (matches!(
            profile.http.auth_scheme,
            Some(wiremux_auth::AuthScheme::None)
        ) && profile.oauth.is_none())
}

async fn resolve_proxy_token(state: &ProxyState) -> Result<Option<String>, ProxyTokenError> {
    let mut slot = state.provider.lock().await;
    if slot.is_none() {
        match provider_from_profile(&state.profile) {
            Ok(provider) => *slot = Some(provider),
            Err(err) => {
                if profile_auths_without_provider(&state.profile) {
                    let fallback = AnyTokenProvider::from(StaticToken::new(""));
                    return proxy_token(&state.profile, &fallback).await;
                }
                return Err(match wiremux_auth::is_oauth_transport_error(&err) {
                    true => ProxyTokenError::Gateway(err.to_string()),
                    false => ProxyTokenError::Unauthorized(err.to_string()),
                });
            }
        }
    }
    let provider = slot.as_ref().expect("provider was just stored");
    proxy_token(&state.profile, provider).await
}

struct UpstreamSendError {
    detail: String,
    response: Response<ProxyBody>,
}

fn upstream_send_error(status: StatusCode, detail: String) -> UpstreamSendError {
    UpstreamSendError {
        response: text(status, format!("{detail}\n")),
        detail,
    }
}

fn log_upstream_send_error(method: &str, path: &str, profile_id: &str, detail: &str) {
    eprintln!("{method} {path} profile={profile_id} upstream=error: {detail}");
}

async fn send_upstream(
    state: &ProxyState,
    profile: &ResolvedProfile,
    anthropic_version: Option<&str>,
    url: &str,
    encoded: &[u8],
) -> Result<reqwest::Response, UpstreamSendError> {
    let mut retried = false;
    loop {
        let token = match resolve_proxy_token(state).await {
            Ok(token) => token,
            Err(ProxyTokenError::Unauthorized(detail)) => {
                return Err(upstream_send_error(StatusCode::UNAUTHORIZED, detail));
            }
            Err(ProxyTokenError::Gateway(detail)) => {
                return Err(upstream_send_error(StatusCode::BAD_GATEWAY, detail));
            }
        };
        let mut upstream = state
            .client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(encoded.to_vec());
        if url.contains("/converse-stream") {
            upstream = upstream.header("accept", "application/vnd.amazon.eventstream");
        }
        upstream = apply_profile_headers(upstream, profile, token.as_deref());
        if let Some(version) = anthropic_version.filter(|value| !value.is_empty()) {
            upstream = upstream.header("anthropic-version", version);
        }
        if let Some(provider) = state.provider.lock().await.as_ref() {
            upstream = apply_provider_headers(upstream, &state.profile, provider);
        }
        let built = match apply_aws_sigv4(
            &state.profile,
            url,
            "POST",
            encoded,
            upstream,
            bearer_token_applied(&state.profile, token.as_deref()),
        )
        .await
        {
            Ok(req) => req,
            Err(crate::aws_sign::AwsSignError::Auth(err)) => {
                return Err(upstream_send_error(StatusCode::UNAUTHORIZED, err));
            }
            Err(crate::aws_sign::AwsSignError::Transport(err)) => {
                return Err(upstream_send_error(StatusCode::BAD_GATEWAY, err));
            }
        };
        let resp = match state.client.execute(built).await {
            Ok(r) => r,
            Err(err) => {
                return Err(upstream_send_error(
                    StatusCode::BAD_GATEWAY,
                    format_oauth_transport_error("upstream", &err, url),
                ));
            }
        };
        let can_refresh = state
            .provider
            .lock()
            .await
            .as_ref()
            .is_some_and(AnyTokenProvider::can_refresh);
        if resp.status().as_u16() == 401 && !retried && can_refresh {
            if let Some(provider) = state.provider.lock().await.as_ref() {
                provider.mark_stale();
            }
            retried = true;
            continue;
        }
        return Ok(resp);
    }
}

/// Loopback Host only. Rejects DNS-rebinding names, trailing dots,
/// decimal IPs, and unbracketed IPv6 except the exact `::1` token.
fn host_is_loopback(host: &str) -> bool {
    let host = host.trim();
    if host.is_empty() {
        return false;
    }
    if host == "::1" {
        return true;
    }
    if let Some(rest) = host.strip_prefix('[') {
        let Some((addr, after)) = rest.split_once(']') else {
            return false;
        };
        if addr != "::1" {
            return false;
        }
        return match after.strip_prefix(':') {
            Some(port) => !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()),
            None => after.is_empty(),
        };
    }
    let name = match host.rsplit_once(':') {
        Some((name, port))
            if !name.is_empty() && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) =>
        {
            name
        }
        _ => host,
    };
    name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost")
}

/// Browser `Origin` is `scheme://host[:port]` with no path. Loopback
/// origins are same-site to this listener. `null`, `file:`, and a
/// foreign host stay forbidden.
fn origin_is_loopback(origin: &str) -> bool {
    let origin = origin.trim();
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    let Some(rest) = rest else {
        return false;
    };
    if rest.is_empty()
        || rest.contains('/')
        || rest.contains('\\')
        || rest.contains('@')
        || rest.contains('?')
        || rest.contains('#')
    {
        return false;
    }
    host_is_loopback(rest)
}

fn is_json_content_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case("application/json")
}

/// Same-wire success is passed through. An HTML status-200 page is not a
/// completion, so only a JSON object or array may take that path.
fn same_wire_success_is_json(content_type: &str, body: &[u8]) -> bool {
    if !content_type.is_empty() && !is_json_content_type(content_type) {
        return false;
    }
    let trimmed = body.trim_ascii_start();
    if !(trimmed.starts_with(b"{") || trimmed.starts_with(b"[")) {
        return false;
    }
    match serde_json::from_slice::<serde_json::Value>(trimmed) {
        Ok(value) => value.is_object() || value.is_array(),
        Err(_) => false,
    }
}

/// Why a same-wire 2xx was refused, or `None` when it can be passed through.
fn same_wire_success_rejection(content_type: &str, body: &[u8]) -> Option<&'static str> {
    if same_wire_success_is_json(content_type, body) {
        return None;
    }
    if !content_type.is_empty() && !is_json_content_type(content_type) {
        return Some("upstream success content type is not application/json\n");
    }
    Some("upstream success body is not a JSON object or array\n")
}

fn request_guard(req: &Request<Incoming>, post: bool) -> Option<Response<ProxyBody>> {
    let host = req
        .headers()
        .get(hyper::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !host_is_loopback(host) {
        return Some(text(StatusCode::FORBIDDEN, "forbidden host\n"));
    }
    if let Some(origin) = req.headers().get(hyper::header::ORIGIN) {
        let origin = origin.to_str().unwrap_or("");
        if !origin_is_loopback(origin) {
            return Some(text(StatusCode::FORBIDDEN, "forbidden origin\n"));
        }
    }
    if let Some(site) = req
        .headers()
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        && site.eq_ignore_ascii_case("cross-site")
    {
        return Some(text(StatusCode::FORBIDDEN, "forbidden site\n"));
    }
    if post
        && !is_json_content_type(
            req.headers()
                .get(hyper::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )
    {
        return Some(text(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json required\n"));
    }
    None
}

async fn handle_inner(state: Arc<ProxyState>, req: Request<Incoming>) -> Response<ProxyBody> {
    let is_post = req.method() == Method::POST;
    if let Some(denied) = request_guard(&req, is_post) {
        return denied;
    }
    if req.method() == Method::GET && matches!(req.uri().path(), "/" | "/health" | "/healthz") {
        return text(StatusCode::OK, "ok\n");
    }
    if req.method() == Method::GET && req.uri().path() == "/v1/models" {
        return models_list(&state);
    }
    if req.method() != Method::POST {
        return text(StatusCode::METHOD_NOT_ALLOWED, "POST required\n");
    }

    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    if let Some(len) = req
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        && len > MAX_BODY as u64
    {
        return request_body_too_large_len(len);
    }
    let inbound_headers = req.headers().clone();
    let collected = match read_capped_body(req.into_body(), MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(err)
            if err
                .downcast_ref::<http_body_util::LengthLimitError>()
                .is_some() =>
        {
            return request_body_too_large();
        }
        Err(err) => return text(StatusCode::BAD_REQUEST, format!("read body: {err}\n")),
    };
    if collected.len() > MAX_BODY {
        return request_body_too_large();
    }

    if let Some(route) = count_route(&path) {
        return handle_count(
            state,
            route,
            &method,
            &path,
            &query,
            &inbound_headers,
            &collected,
        )
        .await;
    }

    let (mut ir, mut dec_loss) = match decode(state.from, &collected) {
        Ok(v) => v,
        Err(err) => return text(StatusCode::BAD_REQUEST, format!("{err}\n")),
    };
    if dest_stream_from_request(state.from, &path, &query) {
        ir.sampling.stream = Some(true);
    }
    record_unused_query(&mut dec_loss, state.from, &query);
    if ir.model.is_empty()
        && let Some(model) = model_from_dest_path(state.from, &path)
    {
        ir.model = model;
    }
    if let Some(model) = state
        .model_override
        .as_deref()
        .filter(|model| !model.is_empty())
        && ir.model != model
    {
        dec_loss.record("model", LossAction::Degrade, "proxy --model");
        ir.model = model.to_string();
    }
    let target = match state.profile.dialect.wire {
        Some(w) => w,
        None => {
            return text(
                StatusCode::BAD_REQUEST,
                "profile has no wire; cannot encode\n",
            );
        }
    };
    // This request can extend betas. The shared profile stays unchanged.
    let mut header_profile = state.profile.clone();
    let anthropic_version =
        forward_inbound_headers(&mut header_profile, &mut dec_loss, target, &inbound_headers);
    let (mut encoded, mut enc_loss) = match encode(target, &ir, &state.profile) {
        Ok(v) => v,
        Err(err) => return text(StatusCode::BAD_REQUEST, format!("{err}\n")),
    };
    crate::map::restore_same_wire_messages_tool_choice(
        state.from,
        target,
        &ir,
        &mut encoded,
        &mut enc_loss,
    );
    if state.dump_loss {
        for event in dec_loss.lossy() {
            eprintln!("loss.decode: {event}");
        }
        for event in enc_loss.lossy() {
            eprintln!("loss.encode: {event}");
        }
    }

    let url = match upstream_url_for_model(
        &state.profile,
        Some(ir.model.as_str()),
        ir.sampling.stream == Some(true),
    ) {
        Ok(u) => u,
        Err(err) => {
            log_upstream_send_error(&method, &path, &state.profile.id, &err);
            return text(StatusCode::BAD_REQUEST, format!("{err}\n"));
        }
    };
    let resp = match send_upstream(
        &state,
        &header_profile,
        anthropic_version.as_deref(),
        &url,
        &encoded,
    )
    .await
    {
        Ok(r) => r,
        Err(err) => {
            log_upstream_send_error(&method, &path, &state.profile.id, &err.detail);
            return err.response;
        }
    };
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let loss_summary = loss_summary(&dec_loss, &enc_loss);
    eprintln!(
        "{method} {path} profile={} upstream={} loss={loss_summary}",
        state.profile.id,
        status.as_u16()
    );

    if content_type.contains("text/event-stream") || content_type.contains("eventstream") {
        let status = status_from_reqwest(status);
        if target == state.from {
            return passthrough_sse(
                state.from,
                state.profile.clone(),
                &method,
                &path,
                status,
                resp,
                &content_type,
            );
        }
        return map_sse_stream(state, target, status, resp, ir.model.clone());
    }
    let body = match read_capped_upstream(resp, MAX_UPSTREAM_BODY).await {
        Ok(b) => b,
        Err(err) => {
            log_upstream_send_error(&method, &path, &state.profile.id, &err);
            return text(StatusCode::BAD_GATEWAY, format!("{err}\n"));
        }
    };
    if status.is_success()
        && let Some(mapped) =
            cross_wire_vendor_failure(state.from, target, ir.sampling.stream == Some(true), &body)
    {
        if ir.sampling.stream == Some(true) {
            return bytes_response(
                status_from_reqwest(status),
                dest_stream_content_type(state.from),
                mapped,
            );
        }
        // 5xx is retried as a transient HTTP failure. A billing or
        // request error that arrived inside HTTP 200 must stay a
        // client error so the caller surfaces the vendor message.
        // A rate limit in that body is still retried, so it is 429.
        // api_error, server_error, and overloaded_error are 503 for
        // the same reason the client treats them as transient.
        return bytes_response(vendor_failure_status(&body), "application/json", mapped);
    }
    if ir.sampling.stream == Some(true)
        && status.is_success()
        && let Some(sse) =
            json_completion_to_sse(state.from, target, &body, &state.profile, &ir.model)
    {
        return bytes_response(
            status_from_reqwest(status),
            dest_stream_content_type(state.from),
            sse,
        );
    }
    if target == state.from || !status.is_success() {
        if target == state.from {
            if status.is_success()
                && let Some(message) = same_wire_success_rejection(&content_type, &body)
            {
                return text(StatusCode::BAD_GATEWAY, message);
            }
            return bytes_response(status_from_reqwest(status), &content_type, body);
        }
        // A known vendor body is rewritten into the caller dialect.
        // The upstream status stays, including 5xx. HTTP 200 vendor
        // failures are turned into 400 above.
        if let Some(mapped) =
            cross_wire_vendor_failure(state.from, target, ir.sampling.stream == Some(true), &body)
        {
            if ir.sampling.stream == Some(true) {
                return bytes_response(
                    status_from_reqwest(status),
                    dest_stream_content_type(state.from),
                    mapped,
                );
            }
            return bytes_response(status_from_reqwest(status), "application/json", mapped);
        }
        return bytes_response(status_from_reqwest(status), &content_type, body);
    }
    match decode_response(target, &body, &state.profile) {
        Ok(events) => match encode_response_with_model(state.from, &events, &ir.model) {
            Ok(mapped) => {
                let bytes = Bytes::from(mapped.to_string());
                bytes_response(status_from_reqwest(status), "application/json", bytes)
            }
            Err(err) => text(
                StatusCode::BAD_GATEWAY,
                format!("encode client body: {err}\n"),
            ),
        },
        Err(err) => text(
            StatusCode::BAD_GATEWAY,
            format!("decode upstream body: {err}\n"),
        ),
    }
}

#[derive(Clone, Copy)]
enum CountRoute {
    Messages,
    Gemini,
}

#[derive(Debug)]
enum CountUrlError {
    NoEndpoint,
    Upstream(String),
}

fn count_route(path: &str) -> Option<CountRoute> {
    let path = path.trim_end_matches('/');
    if path.ends_with("/count_tokens") {
        Some(CountRoute::Messages)
    } else if path.ends_with(":countTokens") {
        Some(CountRoute::Gemini)
    } else {
        None
    }
}

fn count_model(
    from: Wire,
    path: &str,
    body: &[u8],
    override_model: Option<&str>,
) -> Option<String> {
    if let Some(model) = override_model.filter(|model| !model.is_empty()) {
        return Some(model.to_string());
    }
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(model) = value.get("model").and_then(|value| value.as_str())
        && !model.is_empty()
    {
        return Some(model.to_string());
    }
    let lookup = path.trim_end_matches('/');
    let lookup = lookup
        .strip_suffix(":countTokens")
        .map(|prefix| format!("{prefix}:generateContent"))
        .unwrap_or_else(|| lookup.to_string());
    model_from_dest_path(from, &lookup)
}

/// Replace a top-level string `model` when `--model` names a different one.
///
/// Messages count has no model in the URL, so a missing or non-string
/// `model` is written when `insert_if_missing` is set. Gemini carries
/// the model in the `:countTokens` URL, so a body with no `model`
/// field is left unchanged.
fn rewrite_count_body_model(body: &[u8], model: &str, insert_if_missing: bool) -> Option<Vec<u8>> {
    let mut value = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let obj = value.as_object_mut()?;
    match obj.get("model") {
        Some(existing) => match existing.as_str() {
            Some(text) if text == model => return None,
            Some(_) => {}
            None if insert_if_missing => {}
            None => return None,
        },
        None if insert_if_missing => {}
        None => return None,
    }
    obj.insert(
        "model".to_string(),
        serde_json::Value::String(model.to_string()),
    );
    serde_json::to_vec(&value).ok()
}

fn rewrite_count_url(url: &str, route: CountRoute) -> Option<String> {
    let (base, query, fragment) = split_query_fragment(url);
    let trimmed = base.trim_end_matches('/');
    let rewritten = match route {
        CountRoute::Messages if trimmed.ends_with("/messages") => {
            format!("{trimmed}/count_tokens")
        }
        CountRoute::Gemini => {
            let prefix = trimmed.strip_suffix(":generateContent")?;
            format!("{prefix}:countTokens")
        }
        CountRoute::Messages => return None,
    };
    Some(join_query_fragment(&rewritten, query, fragment))
}

fn split_query_fragment(url: &str) -> (&str, Option<&str>, Option<&str>) {
    let (before_fragment, fragment) = match url.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (url, None),
    };
    match before_fragment.split_once('?') {
        Some((path, query)) => (path, Some(query), fragment),
        None => (before_fragment, None, fragment),
    }
}

fn join_query_fragment(path: &str, query: Option<&str>, fragment: Option<&str>) -> String {
    let mut out = path.to_string();
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

fn count_body_hides_vendor_error(route: CountRoute, body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    if !value.is_object() {
        return false;
    }
    let token_key = match route {
        CountRoute::Messages => "input_tokens",
        CountRoute::Gemini => "totalTokens",
    };
    if value
        .get(token_key)
        .is_some_and(serde_json::Value::is_number)
    {
        return false;
    }
    if crate::completion::json_string_error(&value).is_some() {
        return true;
    }
    let Some(err) = value.get("error").filter(|item| item.is_object()) else {
        return false;
    };
    vendor_error_detail(err).is_some()
}

/// 501 text when this count URL cannot be served for the profile.
///
/// A same-wire profile on the other count path is the wrong URL.
/// Different source and destination wires are an unmapped count.
fn count_dialect_rejection(from: Wire, target: Wire, route: Wire) -> Option<&'static str> {
    if from == route && target == route {
        return None;
    }
    if from != target {
        Some("token count is not mapped across dialects\n")
    } else {
        Some("this count URL does not match the profile wire\n")
    }
}

fn count_upstream_url(
    profile: &ResolvedProfile,
    model: Option<&str>,
    route: CountRoute,
) -> Result<String, CountUrlError> {
    let url = upstream_url_for_model(profile, model, false).map_err(CountUrlError::Upstream)?;
    rewrite_count_url(&url, route).ok_or(CountUrlError::NoEndpoint)
}

async fn handle_count(
    state: Arc<ProxyState>,
    route: CountRoute,
    method: &str,
    path: &str,
    query: &str,
    inbound_headers: &hyper::HeaderMap,
    body: &Bytes,
) -> Response<ProxyBody> {
    let route_wire = match route {
        CountRoute::Messages => Wire::Messages,
        CountRoute::Gemini => Wire::Gemini,
    };
    let target = match state.profile.dialect.wire {
        Some(wire) => wire,
        None => {
            return text(
                StatusCode::BAD_REQUEST,
                "profile has no wire; set `wire` on the profile\n",
            );
        }
    };
    if let Some(message) = count_dialect_rejection(state.from, target, route_wire) {
        return text(StatusCode::NOT_IMPLEMENTED, message);
    }
    let mut header_profile = state.profile.clone();
    let mut loss = LossReport::default();
    record_unused_query(&mut loss, state.from, query);
    let anthropic_version =
        forward_inbound_headers(&mut header_profile, &mut loss, target, inbound_headers);
    let override_model = state.model_override.as_deref();
    let untouched = count_model(state.from, path, body, None);
    let model = count_model(state.from, path, body, override_model);
    let overridden = override_model.is_some_and(|model| !model.is_empty());
    let insert_missing_model = matches!(route, CountRoute::Messages);
    let send_body = if overridden
        && let Some(model) = model.as_deref()
        && let Some(rewritten) = rewrite_count_body_model(body, model, insert_missing_model)
    {
        Bytes::from(rewritten)
    } else {
        body.clone()
    };
    if overridden && untouched.as_deref() != model.as_deref() {
        loss.record("model", LossAction::Degrade, "proxy --model");
    }
    if state.dump_loss {
        for event in loss.lossy() {
            eprintln!("loss.decode: {event}");
        }
    }
    let url = match count_upstream_url(&state.profile, model.as_deref(), route) {
        Ok(url) => url,
        Err(CountUrlError::NoEndpoint) => {
            return text(
                StatusCode::NOT_IMPLEMENTED,
                "this profile has no count endpoint\n",
            );
        }
        Err(CountUrlError::Upstream(err)) => {
            log_upstream_send_error(method, path, &state.profile.id, &err);
            return text(StatusCode::BAD_REQUEST, format!("{err}\n"));
        }
    };
    let resp = match send_upstream(
        &state,
        &header_profile,
        anthropic_version.as_deref(),
        &url,
        &send_body,
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => {
            log_upstream_send_error(method, path, &state.profile.id, &err.detail);
            return err.response;
        }
    };
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let upstream_body = match read_capped_upstream(resp, MAX_UPSTREAM_BODY).await {
        Ok(bytes) => bytes,
        Err(err) => {
            log_upstream_send_error(method, path, &state.profile.id, &err);
            return text(StatusCode::BAD_GATEWAY, format!("{err}\n"));
        }
    };
    eprintln!(
        "{method} {path} profile={} upstream={} loss={}",
        state.profile.id,
        status.as_u16(),
        loss_summary(&loss, &LossReport::default())
    );
    if status.is_success()
        && let Some(message) = same_wire_success_rejection(&content_type, &upstream_body)
    {
        return text(StatusCode::BAD_GATEWAY, message);
    }
    if status.is_success() && count_body_hides_vendor_error(route, &upstream_body) {
        // 5xx is retried as a transient HTTP failure. A vendor error
        // that arrived inside HTTP 200 must stay a client error,
        // except a rate limit (429) or a server error the client retries (503).
        return bytes_response(
            vendor_failure_status(&upstream_body),
            "application/json",
            upstream_body,
        );
    }
    bytes_response(status_from_reqwest(status), &content_type, upstream_body)
}

fn models_list(state: &ProxyState) -> Response<ProxyBody> {
    let id = state
        .model_override
        .as_deref()
        .filter(|model| !model.is_empty())
        .unwrap_or(state.profile.id.as_str());
    let body = serde_json::json!({
        "object": "list",
        "data": [{
            "id": id,
            "object": "model",
            "owned_by": "wiremux"
        }]
    });
    bytes_response(
        StatusCode::OK,
        "application/json",
        Bytes::from(body.to_string()),
    )
}

fn forward_inbound_headers(
    profile: &mut ResolvedProfile,
    loss: &mut LossReport,
    target: Wire,
    headers: &hyper::HeaderMap,
) -> Option<String> {
    let messages = target == Wire::Messages;
    let profile_has_version = profile
        .http
        .headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("anthropic-version"));
    let mut extra_betas = Vec::new();
    let mut version = None;
    for (name, value) in headers.iter() {
        let name = name.as_str();
        if matches!(
            name,
            "host" | "content-type" | "content-length" | "accept" | "connection" | "authorization"
        ) {
            continue;
        }
        if messages && name.eq_ignore_ascii_case("anthropic-beta") {
            let mut took = false;
            if let Ok(raw) = value.to_str() {
                for token in raw.split(',') {
                    let token = token.trim();
                    if !token.is_empty() {
                        extra_betas.push(token.to_string());
                        took = true;
                    }
                }
            }
            if took {
                continue;
            }
        }
        if messages
            && name.eq_ignore_ascii_case("anthropic-version")
            && !profile_has_version
            && version.is_none()
            && let Ok(raw) = value.to_str()
        {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                version = Some(trimmed.to_string());
                continue;
            }
        }
        loss.record(
            format!("header.{}", name.to_ascii_lowercase()),
            LossAction::Drop,
            "not forwarded",
        );
    }
    if messages && !extra_betas.is_empty() {
        if profile.betas.header.trim().is_empty() {
            profile.betas.header = "anthropic-beta".to_string();
        }
        // A profile that only sets [headers] anthropic-beta must keep
        // that token when the client sends its own beta list.
        if profile.betas.values.is_empty() {
            let header_name = profile.betas.header.clone();
            let seeded: Vec<String> = profile
                .http
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&header_name))
                .map(|(_, value)| {
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|token| !token.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            profile.betas.values.extend(seeded);
        }
        for token in extra_betas {
            if !profile
                .betas
                .values
                .iter()
                .any(|existing| existing == &token)
            {
                profile.betas.values.push(token);
            }
        }
    }
    version
}

async fn read_capped_body<B>(
    body: B,
    cap: usize,
) -> Result<Bytes, Box<dyn std::error::Error + Send + Sync>>
where
    B: hyper::body::Body,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let limited = http_body_util::Limited::new(body, cap);
    Ok(limited.collect().await?.to_bytes())
}

async fn read_capped_upstream(resp: reqwest::Response, cap: usize) -> Result<Bytes, String> {
    let url = resp.url().to_string();
    if let Some(len) = resp.content_length()
        && len > cap as u64
    {
        return Err(format!(
            "upstream body too large (Content-Length: {len} bytes)"
        ));
    }
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    while let Some(item) = stream.next().await {
        let chunk =
            item.map_err(|err| format_oauth_transport_error("upstream body", &err, &url))?;
        if buf.len().saturating_add(chunk.len()) > cap {
            return Err(format!("upstream body exceeds {cap} bytes"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buf))
}

/// Grok (and other always-SSE clients) still get SSE when the upstream
/// ignored `stream: true` and returned a JSON completion.
fn json_completion_to_sse(
    from: Wire,
    target: Wire,
    body: &Bytes,
    profile: &ResolvedProfile,
    model: &str,
) -> Option<Bytes> {
    let events = decode_response(target, body, profile).ok()?;
    if events.is_empty() {
        return None;
    }
    let mut encoder = StreamEncoder::new(from).with_model(model);
    let mut out = Vec::new();
    let mut wrote = false;
    for ev in events {
        if !event_has_slot(from, &ev) {
            continue;
        }
        // Skipping the error still lets finish() emit a stop.
        let Ok(frames) = encoder.push(ev) else {
            return None;
        };
        for raw in frames {
            out.extend_from_slice(&dest_frame_bytes(from, &raw));
            wrote = true;
        }
    }
    if let Ok(frames) = encoder.finish() {
        for raw in frames {
            out.extend_from_slice(&dest_frame_bytes(from, &raw));
            wrote = true;
        }
    }
    wrote.then(|| Bytes::from(out))
}

// A same-wire body with no frame must not look like a finished stream.
struct SameWireGate {
    from: Wire,
    profile: ResolvedProfile,
    reader: UpstreamFrames,
    saw_frame: bool,
    saw_terminal: bool,
    saw_vendor_error: bool,
    /// A dropped-leaf `response.failed` already became the vendor error.
    /// Later bytes in this stream are not frames.
    drop_rest: bool,
    held: Vec<u8>,
}

enum SameWirePush {
    Hold,
    Forward(Vec<u8>),
}

enum SameWireEnd {
    Done {
        tail: Vec<u8>,
    },
    Replace {
        message: String,
    },
    Append {
        tail: Vec<u8>,
        message: String,
    },
    /// A JSON completion arrived with an event-stream label.
    Promote {
        bytes: Vec<u8>,
    },
}

impl SameWireGate {
    fn new(from: Wire, profile: ResolvedProfile) -> Self {
        Self {
            from,
            profile,
            reader: UpstreamFrames::for_wire(from),
            saw_frame: false,
            saw_terminal: false,
            saw_vendor_error: false,
            drop_rest: false,
            held: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<SameWirePush, String> {
        if self.drop_rest {
            return Ok(SameWirePush::Hold);
        }
        if !self.saw_frame && self.held.len().saturating_add(bytes.len()) > MAX_UPSTREAM_BODY {
            return Err(INCOMPLETE_STREAM_MESSAGE.to_string());
        }
        let (frames, terminal) = match self.reader.feed(bytes) {
            Ok(parsed) => parsed,
            Err(err) => {
                if self.saw_frame {
                    return Err(err);
                }
                let mut body = self.held.clone();
                body.extend_from_slice(bytes);
                let message = self.no_frame_message(&body);
                if message != INCOMPLETE_STREAM_MESSAGE {
                    return Err(message);
                }
                // A JSON completion is not an Event Stream frame. Hold it
                // so finish() can promote the body instead of a CRC error.
                self.held = body;
                return Ok(SameWirePush::Hold);
            }
        };
        if let Some((index, msg)) = frames.iter().enumerate().find_map(|(index, raw)| {
            responses_failed_vendor_error(self.from, raw, &self.profile).map(|msg| (index, msg))
        }) {
            // Earlier frames in this read stay. The failed frame and
            // anything after it, including [DONE], do not.
            let mut out = Vec::new();
            for raw in frames.iter().take(index) {
                if sse_done_frame(raw) {
                    continue;
                }
                self.note_terminal(raw);
                out.extend(format_sse(raw).into_bytes());
            }
            out.extend(dest_error_bytes(self.from, msg));
            self.saw_frame = true;
            self.saw_terminal = true;
            self.saw_vendor_error = true;
            self.drop_rest = true;
            let _ = std::mem::take(&mut self.held);
            // The open tail is part of this chunk, after the failed frame.
            let _ = self.reader.finish();
            return Ok(SameWirePush::Forward(out));
        }
        if self.from == Wire::Responses
            && !self.saw_vendor_error
            && self.reader.has_open_frame()
            && !frames.is_empty()
            && !frames
                .iter()
                .any(|raw| sse_wrapped_error_message(&raw.data).is_some())
        {
            let mut out = Vec::new();
            for raw in &frames {
                if sse_done_frame(raw) {
                    continue;
                }
                self.note_terminal(raw);
                out.extend(format_sse(raw).into_bytes());
            }
            self.saw_frame = true;
            self.held = self.reader.pending_wire_bytes();
            return Ok(SameWirePush::Forward(out));
        }
        if terminal.is_some() {
            self.saw_frame = true;
            self.saw_terminal = true;
            return Ok(SameWirePush::Forward(self.held_plus(bytes)));
        }
        if frames.is_empty() {
            if !self.saw_frame {
                self.held.extend_from_slice(bytes);
                return Ok(SameWirePush::Hold);
            }
            // After a vendor error, complete frames are rewritten below.
            // Forwarding this partial chunk would leak a split `[DONE]`.
            if self.saw_vendor_error {
                return Ok(SameWirePush::Hold);
            }
            if self.from == Wire::Responses && self.reader.has_open_frame() {
                self.held.extend_from_slice(bytes);
                return Ok(SameWirePush::Hold);
            }
            return Ok(SameWirePush::Forward(bytes.to_vec()));
        }
        if frames
            .iter()
            .any(|raw| sse_wrapped_error_message(&raw.data).is_some())
        {
            self.saw_vendor_error = true;
        }
        if self.saw_vendor_error {
            self.saw_frame = true;
            let _ = std::mem::take(&mut self.held);
            let mut out = Vec::new();
            for raw in &frames {
                if sse_done_frame(raw) {
                    continue;
                }
                self.note_terminal(raw);
                out.extend(format_sse(raw).into_bytes());
            }
            return Ok(SameWirePush::Forward(out));
        }
        self.saw_frame = true;
        for raw in &frames {
            self.note_terminal(raw);
        }
        Ok(SameWirePush::Forward(self.held_plus(bytes)))
    }

    fn finish(mut self) -> SameWireEnd {
        if self.drop_rest {
            return SameWireEnd::Done { tail: Vec::new() };
        }
        match self.reader.finish() {
            Err(_) if !self.saw_frame => {
                let body = std::mem::take(&mut self.held);
                self.no_frame_end(&body)
            }
            Err(err) => SameWireEnd::Append {
                tail: std::mem::take(&mut self.held),
                message: err,
            },
            Ok(frame) => {
                let mut synthesized = Vec::new();
                if let Some(raw) = frame {
                    self.saw_frame = true;
                    if let Some(msg) = responses_failed_vendor_error(self.from, &raw, &self.profile)
                    {
                        let _ = std::mem::take(&mut self.held);
                        return SameWireEnd::Replace { message: msg };
                    }
                    if self.saw_vendor_error && !done_frame_prefix(&raw) {
                        synthesized.extend(format_sse(&raw).into_bytes());
                    }
                    self.note_terminal(&raw);
                }
                let mut tail = std::mem::take(&mut self.held);
                tail.extend(synthesized);
                if !self.saw_frame {
                    self.no_frame_end(&tail)
                } else if !self.saw_terminal {
                    SameWireEnd::Append {
                        tail,
                        message: INCOMPLETE_STREAM_MESSAGE.to_string(),
                    }
                } else {
                    SameWireEnd::Done { tail }
                }
            }
        }
    }

    fn held_plus(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.held);
        out.extend_from_slice(bytes);
        out
    }

    fn note_terminal(&mut self, raw: &RawSse) {
        if frame_is_terminal(self.from, raw, &self.profile)
            || sse_wrapped_error_message(&raw.data).is_some()
        {
            self.saw_terminal = true;
        }
    }

    fn no_frame_message(&self, body: &[u8]) -> String {
        if let Some(detail) = responses_complete_vendor_failure(self.from, body) {
            return detail;
        }
        if let Some(detail) = chat_complete_vendor_failure(self.from, body) {
            return detail;
        }
        if let Some(detail) = messages_complete_vendor_failure(self.from, body) {
            return detail;
        }
        if let Some(detail) = gemini_complete_vendor_failure(self.from, body) {
            return detail;
        }
        INCOMPLETE_STREAM_MESSAGE.to_string()
    }

    /// Vendor failures stay errors. A real completion is SSE, not a drop.
    fn no_frame_end(&self, body: &[u8]) -> SameWireEnd {
        let message = self.no_frame_message(body);
        if message != INCOMPLETE_STREAM_MESSAGE {
            return SameWireEnd::Replace { message };
        }
        if let Some(sse) = json_completion_to_sse(
            self.from,
            self.from,
            &Bytes::copy_from_slice(body),
            &self.profile,
            "",
        ) {
            return SameWireEnd::Promote {
                bytes: sse.to_vec(),
            };
        }
        SameWireEnd::Replace { message }
    }
}

fn passthrough_sse(
    from: Wire,
    profile: ResolvedProfile,
    method: &str,
    path: &str,
    status: StatusCode,
    resp: reqwest::Response,
    content_type: &str,
) -> Response<ProxyBody> {
    let url = resp.url().to_string();
    let eventstream = content_type.contains("eventstream");
    let method = method.to_string();
    let path = path.to_string();
    let profile_id = profile.id.clone();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Frame<Bytes>, Infallible>>(16);
    tokio::spawn(async move {
        let mut stream = resp.bytes_stream();
        let mut gate = SameWireGate::new(from, profile);
        while let Some(item) = stream.next().await {
            match item {
                Ok(bytes) => match gate.push(&bytes) {
                    Ok(SameWirePush::Hold) => {}
                    Ok(SameWirePush::Forward(chunk)) => {
                        if tx.send(Ok(Frame::data(Bytes::from(chunk)))).await.is_err() {
                            return;
                        }
                    }
                    Err(msg) => {
                        log_upstream_send_error(&method, &path, &profile_id, &msg);
                        let _ = tx.send(Ok(Frame::data(dest_error_bytes(from, msg)))).await;
                        return;
                    }
                },
                Err(err) => {
                    let msg = format_oauth_transport_error("upstream stream", &err, &url);
                    log_upstream_send_error(&method, &path, &profile_id, &msg);
                    // An SSE error line would corrupt an Event Stream body.
                    let frame = if eventstream && !matches!(from, Wire::Converse) {
                        let payload = serde_json::json!({"message": msg}).to_string();
                        Bytes::from(encode_eventstream_exception(
                            "internalServerException",
                            payload.as_bytes(),
                        ))
                    } else {
                        dest_error_bytes(from, msg)
                    };
                    let _ = tx.send(Ok(Frame::data(frame))).await;
                    return;
                }
            }
        }
        match gate.finish() {
            SameWireEnd::Done { tail } => {
                if !tail.is_empty() {
                    let _ = tx.send(Ok(Frame::data(Bytes::from(tail)))).await;
                }
            }
            SameWireEnd::Replace { message } => {
                log_upstream_send_error(&method, &path, &profile_id, &message);
                let _ = tx
                    .send(Ok(Frame::data(dest_error_bytes(from, message))))
                    .await;
            }
            SameWireEnd::Append { tail, message } => {
                log_upstream_send_error(&method, &path, &profile_id, &message);
                if !tail.is_empty() && tx.send(Ok(Frame::data(Bytes::from(tail)))).await.is_err() {
                    return;
                }
                let _ = tx
                    .send(Ok(Frame::data(dest_error_bytes(from, message))))
                    .await;
            }
            SameWireEnd::Promote { bytes } => {
                let _ = tx.send(Ok(Frame::data(Bytes::from(bytes)))).await;
            }
        }
    });
    let body_stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(status)
        .header(
            "content-type",
            if content_type.is_empty() {
                "text/event-stream"
            } else {
                content_type
            },
        )
        .body(StreamBody::new(body_stream).boxed_unsync())
        .unwrap_or_else(|_| Response::new(boxed_full("{}\n")))
}

struct MappedStream {
    from: Wire,
    target: Wire,
    profile: wiremux_auth::ResolvedProfile,
    decoder: StreamDecoder,
    assembler: ToolCallAssembler,
    encoder: StreamEncoder,
    saw_frame: bool,
    saw_terminal: bool,
}

impl MappedStream {
    fn new(
        from: Wire,
        target: Wire,
        profile: wiremux_auth::ResolvedProfile,
        model: String,
    ) -> Self {
        Self {
            from,
            target,
            profile,
            decoder: StreamDecoder::new(),
            assembler: ToolCallAssembler::new(),
            encoder: StreamEncoder::new(from).with_model(model),
            saw_frame: false,
            saw_terminal: false,
        }
    }

    /// Encoded frames, then an error from a later frame in this batch.
    ///
    /// Earlier frames stay in the `Vec` so a vendor `error` event does
    /// not drop text that arrived in the same read.
    fn push_frames(&mut self, frames: Vec<RawSse>) -> (Vec<RawSse>, Option<String>) {
        let mut out = Vec::new();
        for raw in frames {
            self.saw_frame = true;
            if frame_is_terminal(self.target, &raw, &self.profile) {
                self.saw_terminal = true;
            }
            if let Some(msg) = sse_wrapped_error_message(&raw.data) {
                return (out, Some(msg));
            }
            let events = match self.decoder.decode(self.target, &raw, &self.profile) {
                Ok(events) => events,
                Err(err) => {
                    // `response.failed` is already `code: message`. A
                    // `decode stream:` prefix hides that code from
                    // `dest_error_bytes`, so Chat sees `server_error`.
                    let shown = if self.target == Wire::Responses
                        && frame_event_name(self.target, &raw) == "response.failed"
                    {
                        err.to_string()
                    } else {
                        format!("decode stream: {err}")
                    };
                    return (out, Some(shown));
                }
            };
            for ev in events.into_iter().flat_map(|ev| self.assembler.push(ev)) {
                if !event_has_slot(self.from, &ev) {
                    continue;
                }
                match self.encoder.push(ev) {
                    Ok(frames) => out.extend(frames),
                    Err(err) => return (out, Some(format!("encode stream: {err}"))),
                }
            }
        }
        (out, None)
    }

    fn take_assembler_tail(&mut self) -> Result<Vec<RawSse>, String> {
        let mut out = Vec::new();
        for ev in self.assembler.flush() {
            if !event_has_slot(self.from, &ev) {
                continue;
            }
            out.extend(
                self.encoder
                    .push(ev)
                    .map_err(|err| format!("encode stream: {err}"))?,
            );
        }
        Ok(out)
    }

    fn finish_encoder(&mut self) -> Result<Vec<RawSse>, String> {
        // No terminal event includes an empty body and HTML labeled as
        // event-stream. finish() would otherwise emit [DONE].
        if !self.saw_terminal {
            return Err(INCOMPLETE_STREAM_MESSAGE.to_string());
        }
        self.encoder
            .finish()
            .map_err(|err| format!("encode stream: {err}"))
    }
}

fn map_sse_stream(
    state: Arc<ProxyState>,
    target: Wire,
    status: StatusCode,
    resp: reqwest::Response,
    model: String,
) -> Response<ProxyBody> {
    let url = resp.url().to_string();
    let dest_ct = dest_stream_content_type(state.from);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Frame<Bytes>, Infallible>>(16);
    tokio::spawn(async move {
        let mut stream = resp.bytes_stream();
        let mut reader = UpstreamFrames::for_wire(target);
        let mut mapped = MappedStream::new(state.from, target, state.profile.clone(), model);
        while let Some(item) = stream.next().await {
            let bytes = match item {
                Ok(b) => b,
                Err(err) => {
                    let _ = tx
                        .send(Ok(Frame::data(dest_error_bytes(
                            state.from,
                            format_oauth_transport_error("upstream stream", &err, &url),
                        ))))
                        .await;
                    return;
                }
            };
            let (frames, terminal) = match reader.feed(&bytes) {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = tx
                        .send(Ok(Frame::data(dest_error_bytes(state.from, err))))
                        .await;
                    return;
                }
            };
            if !emit_mapped(&state, &tx, &mut mapped, frames).await {
                return;
            }
            if let Some(err) = terminal {
                let _ = tx
                    .send(Ok(Frame::data(dest_error_bytes(state.from, err))))
                    .await;
                return;
            }
        }
        match reader.finish() {
            Ok(Some(last)) => {
                if !emit_mapped(&state, &tx, &mut mapped, vec![last]).await {
                    return;
                }
            }
            Ok(None) => {}
            Err(err) => {
                let _ = tx
                    .send(Ok(Frame::data(dest_error_bytes(state.from, err))))
                    .await;
                return;
            }
        }
        match mapped.take_assembler_tail() {
            Ok(frames) => {
                if !send_frames(&state, &tx, frames).await {
                    return;
                }
            }
            Err(err) => {
                let _ = tx
                    .send(Ok(Frame::data(dest_error_bytes(state.from, err))))
                    .await;
                return;
            }
        }
        match mapped.finish_encoder() {
            Ok(frames) => {
                let _ = send_frames(&state, &tx, frames).await;
            }
            Err(err) => {
                let _ = tx
                    .send(Ok(Frame::data(dest_error_bytes(state.from, err))))
                    .await;
            }
        }
    });
    let body_stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(status)
        .header("content-type", dest_ct)
        .body(StreamBody::new(body_stream).boxed_unsync())
        .unwrap_or_else(|_| Response::new(boxed_full("{}\n")))
}

async fn emit_mapped(
    state: &ProxyState,
    tx: &tokio::sync::mpsc::Sender<Result<Frame<Bytes>, Infallible>>,
    mapped: &mut MappedStream,
    frames: Vec<RawSse>,
) -> bool {
    let (out, err) = mapped.push_frames(frames);
    if !send_frames(state, tx, out).await {
        return false;
    }
    if let Some(err) = err {
        let _ = tx
            .send(Ok(Frame::data(dest_error_bytes(state.from, err))))
            .await;
        return false;
    }
    true
}

async fn send_frames(
    state: &ProxyState,
    tx: &tokio::sync::mpsc::Sender<Result<Frame<Bytes>, Infallible>>,
    frames: Vec<RawSse>,
) -> bool {
    for frame in frames {
        if tx
            .send(Ok(Frame::data(dest_frame_bytes(state.from, &frame))))
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
fn map_sse_bytes(
    from: Wire,
    target: Wire,
    profile: &wiremux_auth::ResolvedProfile,
    model: &str,
    bytes: &[u8],
) -> Vec<u8> {
    let mut reader = UpstreamFrames::for_wire(target);
    let mut mapped = MappedStream::new(from, target, profile.clone(), model.to_string());
    let mut out = Vec::new();
    let push_one = |mapped: &mut MappedStream, frames: Vec<RawSse>, out: &mut Vec<u8>| {
        let (encoded, err) = mapped.push_frames(frames);
        for frame in encoded {
            out.extend(dest_frame_bytes(from, &frame));
        }
        if let Some(err) = err {
            out.extend(dest_error_bytes(from, err));
            return Err(());
        }
        Ok(())
    };
    match reader.feed(bytes) {
        Ok((frames, terminal)) => {
            if push_one(&mut mapped, frames, &mut out).is_err() {
                return out;
            }
            if let Some(err) = terminal {
                out.extend(dest_error_bytes(from, err));
                return out;
            }
        }
        Err(err) => {
            out.extend(dest_error_bytes(from, err));
            return out;
        }
    }
    match reader.finish() {
        Ok(Some(last)) => {
            if push_one(&mut mapped, vec![last], &mut out).is_err() {
                return out;
            }
        }
        Ok(None) => {}
        Err(err) => {
            out.extend(dest_error_bytes(from, err));
            return out;
        }
    }
    match mapped.take_assembler_tail() {
        Ok(frames) => {
            for frame in frames {
                out.extend(dest_frame_bytes(from, &frame));
            }
        }
        Err(err) => {
            out.extend(dest_error_bytes(from, err));
            return out;
        }
    }
    match mapped.finish_encoder() {
        Ok(frames) => {
            for frame in frames {
                out.extend(dest_frame_bytes(from, &frame));
            }
        }
        Err(err) => out.extend(dest_error_bytes(from, err)),
    }
    out
}

#[cfg(test)]
fn same_wire_passthrough_bytes(from: Wire, body: &[u8]) -> Vec<u8> {
    let profile = crate::parse_profile_str(&format!(
        "schema_version = 1\nid = \"m\"\nwire = \"{}\"\n",
        from.as_str()
    ))
    .expect("profile");
    let mut gate = SameWireGate::new(from, profile);
    let mut out = Vec::new();
    match gate.push(body) {
        Ok(SameWirePush::Hold) => {}
        Ok(SameWirePush::Forward(bytes)) => out.extend(bytes),
        Err(msg) => {
            out.extend(dest_error_bytes(from, msg));
            return out;
        }
    }
    match gate.finish() {
        SameWireEnd::Done { tail } => {
            if !tail.is_empty() {
                out.extend(tail);
            }
        }
        SameWireEnd::Replace { message } => out.extend(dest_error_bytes(from, message)),
        SameWireEnd::Append { tail, message } => {
            if !tail.is_empty() {
                out.extend(tail);
            }
            out.extend(dest_error_bytes(from, message));
        }
        SameWireEnd::Promote { bytes } => out.extend(bytes),
    }
    out
}

fn boxed_full(bytes: impl Into<Bytes>) -> ProxyBody {
    Full::new(bytes.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn model_from_dest_path(from: Wire, path: &str) -> Option<String> {
    match from {
        Wire::Gemini => {
            let rest = path.split("/models/").nth(1)?;
            let model = rest
                .strip_suffix(":streamGenerateContent")
                .or_else(|| rest.strip_suffix(":generateContent"))
                .unwrap_or(rest);
            let model = model.split('?').next().unwrap_or(model);
            (!model.is_empty()).then(|| model.to_string())
        }
        Wire::Converse => {
            let rest = path.strip_prefix("/model/")?;
            let model = rest
                .strip_suffix("/converse-stream")
                .or_else(|| rest.strip_suffix("/converse"))?;
            (!model.is_empty()).then(|| model.to_string())
        }
        Wire::Messages => {
            let rest = path.split("/models/").nth(1)?;
            let model = rest
                .strip_suffix(":streamRawPredict")
                .or_else(|| rest.strip_suffix(":rawPredict"))
                .unwrap_or(rest);
            let model = model.split('?').next().unwrap_or(model);
            (!model.is_empty()).then(|| model.to_string())
        }
        Wire::ChatCompletions => {
            let rest = path.strip_prefix("/openai/deployments/")?;
            let model = rest.strip_suffix("/chat/completions")?;
            let model = model.split('?').next().unwrap_or(model);
            (!model.is_empty() && !model.contains('/')).then(|| model.to_string())
        }
        _ => None,
    }
}

fn record_unused_query(loss: &mut LossReport, from: Wire, query: &str) {
    for part in query.split('&') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        // Gemini uses this one parameter to select a stream. The rest of
        // the query is not copied onto the profile URL.
        if from == Wire::Gemini && part == "alt=sse" {
            continue;
        }
        let name = part.split('=').next().unwrap_or(part);
        loss.record(format!("query.{name}"), LossAction::Drop, "not forwarded");
    }
}

fn dest_stream_from_request(from: Wire, path: &str, query: &str) -> bool {
    match from {
        Wire::Converse => path.ends_with("/converse-stream"),
        Wire::Gemini => {
            path.ends_with(":streamGenerateContent")
                || query.split('&').any(|part| part == "alt=sse")
        }
        Wire::Messages => path.ends_with(":streamRawPredict"),
        _ => false,
    }
}

fn dest_stream_content_type(from: Wire) -> &'static str {
    if matches!(from, Wire::Converse) {
        "application/vnd.amazon.eventstream"
    } else {
        "text/event-stream"
    }
}

fn dest_frame_bytes(from: Wire, raw: &RawSse) -> Bytes {
    if matches!(from, Wire::Converse) {
        let event = frame_event_name(from, raw);
        Bytes::from(encode_eventstream_message(
            &event,
            &unwrap_event_payload(&event, &raw.data),
        ))
    } else {
        Bytes::from(format_sse(raw))
    }
}

fn rate_limit_dest_code(from: Wire, code: &str) -> &str {
    // A numeric 429 is not a destination error type. Named codes,
    // including RESOURCE_EXHAUSTED and rate_limit_error, stay as written.
    if code == "429" {
        return if matches!(from, Wire::Gemini) {
            "RESOURCE_EXHAUSTED"
        } else {
            "rate_limit_exceeded"
        };
    }
    code
}

fn is_rate_limit_token(code: &str) -> bool {
    code == "429"
        || code.eq_ignore_ascii_case("RESOURCE_EXHAUSTED")
        || code.eq_ignore_ascii_case("rate_limit_exceeded")
        || code.eq_ignore_ascii_case("rate_limit_error")
        || code.eq_ignore_ascii_case("slow_down")
}

/// True when the JSON `error` object is a rate limit. Numeric `code`
/// 429 and `RESOURCE_EXHAUSTED` count. A billing 400 does not.
fn vendor_failure_status(body: &[u8]) -> StatusCode {
    // A bad key wins over a numeric 5xx, same as the client.
    if body_looks_like_bad_key(body) {
        return StatusCode::UNAUTHORIZED;
    }
    if body_is_rate_limit(body) {
        StatusCode::TOO_MANY_REQUESTS
    } else if body_is_retryable_server(body) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::BAD_REQUEST
    }
}

fn body_looks_like_bad_key(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    lower.contains("incorrect api key")
        || lower.contains("invalid api key")
        || lower.contains("api key not valid")
        || lower.contains("invalid key")
        || lower.contains("unauthorized")
        || lower.contains("not authorized")
}

fn json_code_number(code: &serde_json::Value) -> Option<i64> {
    code.as_i64()
        .or_else(|| code.as_str().and_then(|text| text.parse().ok()))
}

fn is_permanent_request_class(name: &str) -> bool {
    name.eq_ignore_ascii_case("invalid_request_error")
        || name.eq_ignore_ascii_case("invalid_argument")
}

fn name_says_overloaded(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.contains("not_overloaded") && lower.contains("overloaded")
}

fn is_retryable_server_name(name: &str) -> bool {
    matches!(
        name,
        "server_error"
            | "internal_error"
            | "connection_failed"
            | "request_timeout"
            | "server_is_overloaded"
            | "server_overloaded"
            | "api_error"
            | "overloaded_error"
    ) || name.eq_ignore_ascii_case("UNAVAILABLE")
}

/// True when the JSON error is one the client retries. An
/// `invalid_request_error` that merely says "overloaded" is not.
fn body_is_retryable_server(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let Some(err) = value.get("error").filter(|item| item.is_object()) else {
        return false;
    };
    if let Some(code) = err.get("code").and_then(json_code_number)
        && (code == 408 || (500..600).contains(&code))
    {
        return true;
    }
    // Gemini puts INVALID_ARGUMENT in status, not type. That class
    // wins over the word overloaded in the message, same as the client.
    for key in ["type", "code", "status"] {
        if err
            .get(key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(is_permanent_request_class)
        {
            return false;
        }
    }
    for key in ["type", "code", "status"] {
        if let Some(name) = err.get(key).and_then(serde_json::Value::as_str)
            && (is_retryable_server_name(name) || name_says_overloaded(name))
        {
            return true;
        }
    }
    err.get("message")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|text| {
            let lower = text.to_ascii_lowercase();
            !lower.contains("not_overloaded")
                && !lower.contains("not overloaded")
                && (lower.contains("upstream overload") || lower.contains("overloaded"))
        })
}

fn body_is_rate_limit(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let Some(err) = value.get("error").filter(|item| item.is_object()) else {
        return false;
    };
    if let Some(code) = err.get("code") {
        if code.as_str().is_some_and(is_rate_limit_token) {
            return true;
        }
        if let Some(number) = json_code_number(code) {
            if number == 429 {
                return true;
            }
            // 400-499 except 408 and 429 beat a rate-limit phrase.
            // 408 is a timeout, so the phrase still counts.
            if (400..500).contains(&number) && number != 408 {
                return false;
            }
        }
    }
    for key in ["status", "type"] {
        if err
            .get(key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(is_rate_limit_token)
        {
            return true;
        }
    }
    if err
        .get("type")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|name| name.eq_ignore_ascii_case("invalid_request_error"))
    {
        return false;
    }
    for key in ["message", "detail"] {
        if err
            .get(key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(text_is_rate_limit)
        {
            return true;
        }
    }
    false
}

fn text_is_rate_limit(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
}

fn split_error_prefix(msg: &str) -> (Option<&str>, &str) {
    match msg.split_once(": ") {
        Some((code, rest))
            if !code.is_empty()
                && !rest.is_empty()
                && code
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_') =>
        {
            (Some(code), rest)
        }
        _ => (None, msg),
    }
}

fn dest_error_json(from: Wire, msg: &str) -> serde_json::Value {
    if matches!(from, Wire::Converse) {
        return serde_json::json!({ "message": msg });
    }
    let (code, text) = split_error_prefix(msg);
    let code = code.map(|code| rate_limit_dest_code(from, code));
    match from {
        Wire::Messages => {
            let ty = code.unwrap_or("api_error");
            serde_json::json!({
                "type": "error",
                "error": { "type": ty, "message": text }
            })
        }
        Wire::Responses => {
            let ty = code.unwrap_or("server_error");
            serde_json::json!({
                "type": "error",
                "message": text,
                "code": ty
            })
        }
        Wire::Gemini => {
            let status = code.unwrap_or("INTERNAL");
            serde_json::json!({
                "error": { "message": text, "status": status }
            })
        }
        _ => {
            let ty = code.unwrap_or("server_error");
            serde_json::json!({
                "error": { "type": ty, "message": text }
            })
        }
    }
}

/// `event: error` whose `data` is the vendor JSON, compacted to one line.
fn same_wire_stream_error_event(body: &[u8]) -> Bytes {
    let data = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .map(|value| value.to_string())
        .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned());
    Bytes::from(format_sse(&RawSse {
        event: Some("error".into()),
        data,
    }))
}

fn dest_error_bytes(from: Wire, msg: String) -> Bytes {
    if matches!(from, Wire::Converse) {
        let payload = dest_error_json(from, &msg).to_string();
        return Bytes::from(encode_eventstream_exception(
            "internalServerException",
            payload.as_bytes(),
        ));
    }
    Bytes::from(format_sse(&RawSse {
        event: Some("error".into()),
        data: dest_error_json(from, &msg).to_string(),
    }))
}

/// JSON success body that is only a vendor failure.
///
/// Responses uses an `error` string or object when no output leaf is
/// present. A message id, an empty `content` array, empty
/// `encrypted_content`, and a type-only hosted item are not leaves.
/// Non-empty `encrypted_content`, reasoning text, and a hosted payload
/// are.
/// `last_error` counts when `status` is `failed` and `output` is an
/// array, null, or absent. Chat uses an `error` object and no
/// visible choice. An empty string is not a choice.
/// Messages uses `type: error` and no content blocks, or a string
/// `error` when those blocks are absent. An empty `text` or `thinking`
/// block does not count. A non-empty text, a citation object with a
/// type, a thinking string, or a signature still does. An empty
/// `tool_use` or `image` does not. Gemini uses an
/// `error` object, or a `promptFeedback.blockReason`, when no candidate
/// text, tool call, or inline data is present. A non-empty candidate
/// list with no `error` object stays on the decode path. A non-stream
/// same-wire match keeps the vendor bytes. The proxy returns those bytes
/// as HTTP 400. A stream match is an SSE error on the upstream status.
fn cross_wire_vendor_failure(from: Wire, target: Wire, stream: bool, body: &[u8]) -> Option<Bytes> {
    let detail = responses_complete_vendor_failure(target, body)
        .or_else(|| chat_complete_vendor_failure(target, body))
        .or_else(|| messages_complete_vendor_failure(target, body))
        .or_else(|| gemini_complete_vendor_failure(target, body))
        .or_else(|| converse_complete_vendor_failure(target, body))?;
    if stream {
        // Chat's vendor object already has `type` and `code`. Rebuilding
        // the event from `code: message` stores `code` in `type`. Responses
        // keeps the flat `event: error` object its reader expects.
        if target == from && matches!(from, Wire::ChatCompletions) {
            return Some(same_wire_stream_error_event(body));
        }
        Some(dest_error_bytes(from, detail))
    } else if target == from {
        Some(Bytes::copy_from_slice(body))
    } else {
        Some(Bytes::from(dest_error_json(from, &detail).to_string()))
    }
}

fn converse_complete_vendor_failure(target: Wire, body: &[u8]) -> Option<String> {
    if target != Wire::Converse {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    crate::stream::complete_exception_detail(&value)
}

fn gemini_complete_vendor_failure(target: Wire, body: &[u8]) -> Option<String> {
    if target != Wire::Gemini {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    if crate::completion::json_has_completion(&value) {
        return None;
    }
    if let Some(text) = crate::completion::json_string_error(&value) {
        return Some(text.to_string());
    }
    if let Some(err) = value.get("error").filter(|item| item.is_object())
        && let Some(detail) = vendor_error_detail(err)
    {
        return Some(detail);
    }
    // A non-empty candidate list stays on the decode path when the error
    // object has nothing to say. blockReason wins when that list is
    // missing or empty. An error object with no message is still a
    // failure in that same case.
    if value
        .get("candidates")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        return None;
    }
    if let Some(detail) = gemini_block_detail(&value) {
        return Some(detail);
    }
    if let Some(err) = value.get("error").filter(|item| item.is_object()) {
        return Some(crate::completion::bare_object_detail(err));
    }
    None
}

fn gemini_block_detail(value: &serde_json::Value) -> Option<String> {
    let reason = value
        .pointer("/promptFeedback/blockReason")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty())?;
    let message = value
        .pointer("/promptFeedback/blockReasonMessage")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty());
    Some(match message {
        Some(message) => format!("{reason}: {message}"),
        None => reason.to_string(),
    })
}

fn chat_complete_vendor_failure(target: Wire, body: &[u8]) -> Option<String> {
    if target != Wire::ChatCompletions {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    if crate::completion::json_has_completion(&value) {
        return None;
    }
    crate::completion::bare_error_detail(&value)
}

fn messages_complete_vendor_failure(target: Wire, body: &[u8]) -> Option<String> {
    if target != Wire::Messages {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    if crate::completion::messages_content_visible(&value) {
        return None;
    }
    if let Some(text) = crate::completion::json_string_error(&value) {
        return Some(text.to_string());
    }
    let err = value.get("error").filter(|item| item.is_object());
    if value.get("type").and_then(serde_json::Value::as_str) != Some("error") && err.is_none() {
        return None;
    }
    // `{"type":"error"}` has no error object. An empty object has no
    // message, so the detail is the same fallback as Gemini and Converse.
    let Some(err) = err else {
        return Some("messages error".to_string());
    };
    Some(crate::completion::bare_object_detail(err))
}

fn vendor_error_detail(err: &serde_json::Value) -> Option<String> {
    crate::completion::error_object_detail(err)
}

fn responses_complete_vendor_failure(target: Wire, body: &[u8]) -> Option<String> {
    if target != Wire::Responses {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    if let Some(detail) = responses_object_vendor_failure(&value) {
        return Some(detail);
    }
    let real_outer = value
        .get("status")
        .and_then(serde_json::Value::as_str)
        .is_some()
        || value.get("object").and_then(serde_json::Value::as_str) == Some("response");
    if real_outer {
        return None;
    }
    value
        .get("response")
        .filter(|inner| inner.is_object())
        .and_then(responses_object_vendor_failure)
}

fn responses_object_vendor_failure(response: &serde_json::Value) -> Option<String> {
    if crate::stream::responses_has_visible_output(response) {
        return None;
    }
    if let Some(text) = crate::completion::json_string_error(response) {
        return Some(text.to_string());
    }
    if let Some(err) = response.get("error").filter(|item| item.is_object())
        && let Some(detail) = crate::completion::error_object_detail(err)
    {
        return Some(detail);
    }
    let status = response.get("status").and_then(serde_json::Value::as_str);
    let real_response = status.is_some()
        || response.get("object").and_then(serde_json::Value::as_str) == Some("response");
    if real_response {
        if status != Some("failed") {
            return None;
        }
        // Non-array, non-null output stays on the decode path.
        if response
            .get("output")
            .is_some_and(|output| !output.is_array() && !output.is_null())
        {
            return None;
        }
        // First object wins. An empty `error` shadows a printable `last_error`.
        let err = ["error", "last_error"]
            .iter()
            .find_map(|key| response.get(*key).filter(|item| item.is_object()))?;
        return vendor_error_detail(err);
    }
    let err = response.get("error").filter(|item| item.is_object())?;
    Some(crate::completion::bare_object_detail(err))
}

/// Same-wire passthrough would forward `response.failed` unchanged.
/// A leaf the terminal walk does not emit must become the vendor error
/// instead of that original frame.
fn responses_failed_vendor_error(
    from: Wire,
    raw: &RawSse,
    profile: &ResolvedProfile,
) -> Option<String> {
    if from != Wire::Responses || frame_event_name(from, raw) != "response.failed" {
        return None;
    }
    match crate::stream::decode_stream_events(from, raw, profile) {
        Err(err) => Some(err.to_string()),
        Ok(_) => None,
    }
}

fn sse_done_frame(raw: &RawSse) -> bool {
    raw.data.trim() == "[DONE]"
}

/// `[D` or `[DONE]` so a split terminator is not forwarded after an error.
fn done_frame_prefix(raw: &RawSse) -> bool {
    let data = raw.data.trim();
    !data.is_empty() && "[DONE]".starts_with(data)
}

fn format_sse(raw: &RawSse) -> String {
    let mut out = String::new();
    if let Some(event) = &raw.event {
        out.push_str("event: ");
        out.push_str(event);
        out.push('\n');
    }
    for line in raw.data.split('\n') {
        out.push_str("data: ");
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
    out
}

fn loss_summary(decode: &LossReport, encode: &LossReport) -> String {
    format!("dec={} enc={}", decode.events.len(), encode.events.len())
}

fn text(status: StatusCode, body: impl Into<String>) -> Response<ProxyBody> {
    let body = body.into();
    Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .body(boxed_full(body))
        .unwrap_or_else(|_| Response::new(boxed_full("error\n")))
}

fn bytes_response(status: StatusCode, content_type: &str, body: Bytes) -> Response<ProxyBody> {
    let ct = if content_type.is_empty() {
        "application/json"
    } else {
        content_type
    };
    Response::builder()
        .status(status)
        .header("content-type", ct)
        .body(boxed_full(body))
        .unwrap_or_else(|_| Response::new(boxed_full("{}\n")))
}

fn status_from_reqwest(status: reqwest::StatusCode) -> StatusCode {
    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY)
}

#[cfg(test)]
mod tests {
    use super::{
        CountRoute, CountUrlError, chat_complete_vendor_failure, converse_complete_vendor_failure,
        count_body_hides_vendor_error, count_dialect_rejection, count_model, count_route,
        count_upstream_url, gemini_complete_vendor_failure, host_is_loopback, is_json_content_type,
        messages_complete_vendor_failure, origin_is_loopback, read_capped_body,
        responses_complete_vendor_failure, rewrite_count_body_model, same_wire_success_is_json,
        same_wire_success_rejection,
    };
    use crate::Wire;

    #[test]
    fn converse_exception_without_output_is_a_vendor_failure() {
        let body = br#"{"__type":"ValidationException","message":"The provided model identifier is invalid."}"#;
        assert_eq!(
            converse_complete_vendor_failure(Wire::Converse, body).as_deref(),
            Some("ValidationException: The provided model identifier is invalid.")
        );
        assert!(
            converse_complete_vendor_failure(
                Wire::Converse,
                br#"{"output":{"message":{"role":"assistant","content":[{"text":"Hi"}]}},"stopReason":"end_turn"}"#,
            )
            .is_none(),
            "a completion stays on the map path"
        );
        assert!(converse_complete_vendor_failure(Wire::ChatCompletions, body).is_none());
    }

    #[test]
    fn converse_error_object_without_detail_is_vendor_error() {
        assert_eq!(
            converse_complete_vendor_failure(Wire::Converse, br#"{"error":{}}"#).as_deref(),
            Some("vendor error")
        );
        assert_eq!(
            converse_complete_vendor_failure(Wire::Converse, br#"{"error":{"type":"error"}}"#)
                .as_deref(),
            Some("vendor error")
        );
        assert!(
            converse_complete_vendor_failure(
                Wire::Converse,
                br#"{"stopReason":"end_turn","error":{}}"#,
            )
            .is_none(),
            "stopReason stays a completion"
        );
    }

    #[test]
    fn gemini_complete_empty_error_object_is_vendor_error() {
        assert_eq!(
            gemini_complete_vendor_failure(Wire::Gemini, br#"{"error":{}}"#).as_deref(),
            Some("vendor error")
        );
        assert_eq!(
            gemini_complete_vendor_failure(Wire::Gemini, br#"{"candidates":[],"error":{}}"#)
                .as_deref(),
            Some("vendor error")
        );
        assert_eq!(
            gemini_complete_vendor_failure(Wire::Gemini, br#"{"error":{"type":"error"}}"#)
                .as_deref(),
            Some("vendor error")
        );
        assert!(
            gemini_complete_vendor_failure(
                Wire::Gemini,
                br#"{"candidates":[{"content":{"parts":[{"text":""}]}}],"error":{}}"#,
            )
            .is_none(),
            "a non-empty candidate list with an empty error stays on the decode path"
        );
    }

    #[test]
    fn chat_and_messages_empty_error_objects_are_vendor_errors() {
        assert_eq!(
            chat_complete_vendor_failure(Wire::ChatCompletions, br#"{"error":{}}"#).as_deref(),
            Some("vendor error")
        );
        assert!(
            chat_complete_vendor_failure(
                Wire::ChatCompletions,
                br#"{"choices":[{"message":{"role":"assistant","content":"Hi"}}],"error":{}}"#,
            )
            .is_none(),
            "a visible choice stays on the map path"
        );
        assert_eq!(
            messages_complete_vendor_failure(Wire::Messages, br#"{"error":{}}"#).as_deref(),
            Some("vendor error")
        );
        assert_eq!(
            messages_complete_vendor_failure(Wire::Messages, br#"{"type":"error","error":{}}"#)
                .as_deref(),
            Some("vendor error")
        );
        assert!(
            messages_complete_vendor_failure(
                Wire::Messages,
                br#"{"type":"message","content":[{"type":"text","text":"Hi"}],"error":{}}"#,
            )
            .is_none(),
            "visible text stays a completion"
        );
    }

    #[test]
    fn responses_bare_error_object_is_vendor_error() {
        for body in [
            br#"{"error":{}}"#.as_slice(),
            br#"{"error":{"type":"error"}}"#.as_slice(),
            br#"{"id":"resp_1","error":{}}"#,
            br#"{"type":"response.failed","error":{}}"#,
            br#"{"type":"response.completed","response":{"id":"resp_1","error":{}}}"#,
        ] {
            assert_eq!(
                responses_complete_vendor_failure(Wire::Responses, body).as_deref(),
                Some("vendor error"),
                "{body:?}"
            );
        }
        assert_eq!(
            responses_complete_vendor_failure(
                Wire::Responses,
                br#"{"type":"response.completed","response":{"error":{"code":"server_error","message":"overloaded"}}}"#,
            )
            .as_deref(),
            Some("server_error: overloaded")
        );
        for body in [
            br#"{"status":"failed","error":{},"output":[]}"#.as_slice(),
            br#"{"status":"failed","error":{},"last_error":{"message":"please wait"},"output":[]}"#,
            br#"{"id":"resp_1","object":"response","error":{}}"#,
            br#"{"id":"resp_1","object":"response","error":{},"response":{"error":{"message":"overloaded"}}}"#,
            br#"{"status":"completed","error":{}}"#,
            br#"{"status":"completed","response":{"error":{}}}"#,
            br#"{"type":"response.failed","response":{"status":"failed","error":{}}}"#,
        ] {
            assert!(
                responses_complete_vendor_failure(Wire::Responses, body).is_none(),
                "{body:?}"
            );
        }
        assert_eq!(
            responses_complete_vendor_failure(
                Wire::Responses,
                br#"{"status":"failed","last_error":{"code":"rate_limit_exceeded","message":"please wait"}}"#,
            )
            .as_deref(),
            Some("rate_limit_exceeded: please wait")
        );
    }

    fn count_profile(wire: &str, chat_path: Option<&str>) -> wiremux_auth::ResolvedProfile {
        let path = chat_path
            .map(|value| format!("\nchat_path = \"{value}\"\n"))
            .unwrap_or_default();
        crate::parse_profile_str(&format!(
            "schema_version = 1\nid = \"c\"\nwire = \"{wire}\"\nbase_url = \"http://127.0.0.1:9\"{path}"
        ))
        .expect("profile")
    }

    #[test]
    fn count_upstream_messages_appends_count_tokens() {
        let profile = count_profile("messages", Some("/v1/messages"));
        let url = count_upstream_url(&profile, Some("m"), CountRoute::Messages).expect("url");
        assert_eq!(url, "http://127.0.0.1:9/v1/messages/count_tokens");
    }

    #[test]
    fn count_upstream_messages_trailing_slash_appends_once() {
        let profile = count_profile("messages", Some("/v1/messages/"));
        let url = count_upstream_url(&profile, Some("m"), CountRoute::Messages).expect("url");
        assert_eq!(url, "http://127.0.0.1:9/v1/messages/count_tokens");
    }

    #[test]
    fn count_upstream_gemini_replaces_generate_content() {
        let profile = count_profile("gemini", None);
        let url = count_upstream_url(&profile, Some("gemini-2.0-flash"), CountRoute::Gemini)
            .expect("url");
        assert_eq!(
            url,
            "http://127.0.0.1:9/v1beta/models/gemini-2.0-flash:countTokens"
        );
    }

    #[test]
    fn count_upstream_raw_predict_has_no_endpoint() {
        let profile = count_profile(
            "messages",
            Some("/v1/projects/p/locations/l/publishers/anthropic/models/m:rawPredict"),
        );
        let err = count_upstream_url(&profile, None, CountRoute::Messages).expect_err("endpoint");
        assert!(matches!(err, CountUrlError::NoEndpoint));
    }

    #[test]
    fn count_route_ignores_generation_paths() {
        assert!(count_route("/v1/messages").is_none());
        assert!(count_route("/v1beta/models/m:generateContent").is_none());
        assert!(matches!(
            count_route("/v1/messages/count_tokens/"),
            Some(CountRoute::Messages)
        ));
        assert!(matches!(
            count_route("/v1beta/models/m:countTokens"),
            Some(CountRoute::Gemini)
        ));
    }

    #[test]
    fn count_model_override_wins_over_body_and_path() {
        let body = br#"{"model":"from-body","messages":[]}"#;
        let chosen = count_model(
            wiremux_auth::Wire::Messages,
            "/v1/messages/count_tokens",
            body,
            Some("from-flag"),
        );
        assert_eq!(chosen.as_deref(), Some("from-flag"));
        let rewritten = rewrite_count_body_model(body, "from-flag", true).expect("rewrite");
        let value: serde_json::Value = serde_json::from_slice(&rewritten).expect("json");
        assert_eq!(value["model"], "from-flag");
        assert!(value.get("max_tokens").is_none());
        let gemini = br#"{"contents":[]}"#;
        assert!(rewrite_count_body_model(gemini, "from-flag", false).is_none());
        let missing = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
        let inserted = rewrite_count_body_model(missing, "from-flag", true).expect("insert model");
        let value: serde_json::Value = serde_json::from_slice(&inserted).expect("json");
        assert_eq!(value["model"], "from-flag");
        assert_eq!(value["messages"][0]["content"], "hi");
        assert!(value.get("max_tokens").is_none());
        let numeric = br#"{"model":1,"messages":[]}"#;
        let replaced =
            rewrite_count_body_model(numeric, "from-flag", true).expect("replace number");
        let value: serde_json::Value = serde_json::from_slice(&replaced).expect("json");
        assert_eq!(value["model"], "from-flag");
        let same = br#"{"model":"from-flag","messages":[]}"#;
        assert!(rewrite_count_body_model(same, "from-flag", true).is_none());
        assert!(rewrite_count_body_model(numeric, "from-flag", false).is_none());
        let path_model = count_model(
            wiremux_auth::Wire::Gemini,
            "/v1beta/models/gemini-2.0-flash:countTokens",
            gemini,
            Some("from-flag"),
        );
        assert_eq!(path_model.as_deref(), Some("from-flag"));
    }

    #[test]
    fn messages_document_citation_reaches_messages_not_chat() {
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"m\"\nwire = \"messages\"\n")
                .expect("profile");
        let sse = concat!(
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"citations_delta\",\"citation\":{\"type\":\"char_location\",\"cited_text\":\"The grass is green.\",\"document_index\":0,\"document_title\":\"My Document\",\"start_char_index\":0,\"end_char_index\":20}}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let same = super::map_sse_bytes(
            wiremux_auth::Wire::Messages,
            wiremux_auth::Wire::Messages,
            &profile,
            "claude",
            sse.as_bytes(),
        );
        let same_text = String::from_utf8(same).expect("utf8");
        assert!(
            same_text.contains("The grass is green."),
            "same-wire proxy must keep the document citation, got {same_text}"
        );
        assert!(
            same_text.contains("char_location"),
            "citation type must survive, got {same_text}"
        );

        let chat = super::map_sse_bytes(
            wiremux_auth::Wire::ChatCompletions,
            wiremux_auth::Wire::Messages,
            &profile,
            "gpt-4o",
            sse.as_bytes(),
        );
        let chat_text = String::from_utf8(chat).expect("utf8");
        assert!(
            !chat_text.contains("char_location") && !chat_text.contains("content_block_delta"),
            "Chat must not receive a Messages protocol frame, got {chat_text}"
        );
    }

    #[test]
    fn messages_text_stream_is_not_responses_output_items() {
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"m\"\nwire = \"messages\"\n")
                .expect("profile");
        let sse = concat!(
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let mapped = super::map_sse_bytes(
            wiremux_auth::Wire::Responses,
            wiremux_auth::Wire::Messages,
            &profile,
            "gpt-5",
            sse.as_bytes(),
        );
        let text = String::from_utf8(mapped).expect("utf8");
        let bodies = sse_json_bodies(&text);
        let delta = bodies
            .iter()
            .find(|value| value["type"] == "response.output_text.delta")
            .unwrap_or_else(|| panic!("missing output text delta in {text}"));
        assert_eq!(delta["delta"], "hi", "{text}");
        let item = bodies
            .iter()
            .find(|value| value["type"] == "response.output_item.added")
            .unwrap_or_else(|| panic!("missing output item in {text}"));
        assert_eq!(item["item"]["type"], "message", "{text}");
        assert_eq!(item["item"]["role"], "assistant", "{text}");
        assert!(
            bodies
                .iter()
                .any(|value| value["type"] == "response.created"),
            "{text}"
        );
        assert!(
            !text.contains("content_block_start")
                && !text.contains("content_block_delta")
                && !text.contains("content_block_stop")
                && !text.contains("server_tool_use")
                && !text.contains("message_stop"),
            "Responses client must not see Messages frames, got {text}"
        );
    }

    #[test]
    fn inbound_beta_keeps_profile_header_beta() {
        let mut profile = crate::parse_profile_str(
            r#"
schema_version = 1
id = "m"
wire = "messages"
base_url = "http://127.0.0.1"
auth_scheme = "none"
[headers]
anthropic-beta = "context-1m-2025-08-07"
"#,
        )
        .expect("profile");
        let mut headers = hyper::HeaderMap::new();
        headers.insert(
            "anthropic-beta",
            "fine-grained-tool-streaming-2025-05-14"
                .parse()
                .expect("header"),
        );
        let mut loss = crate::ir::LossReport::default();
        super::forward_inbound_headers(
            &mut profile,
            &mut loss,
            wiremux_auth::Wire::Messages,
            &headers,
        );
        let req = crate::headers::apply_profile_headers(
            reqwest::Client::new().request(reqwest::Method::POST, "http://127.0.0.1/v1/messages"),
            &profile,
            None,
        )
        .build()
        .expect("request");
        let value = req
            .headers()
            .get("anthropic-beta")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        assert!(
            value.contains("context-1m-2025-08-07"),
            "profile beta must survive the client beta, got {value}"
        );
        assert!(
            value.contains("fine-grained-tool-streaming-2025-05-14"),
            "client beta must be forwarded, got {value}"
        );
        assert_eq!(
            req.headers().get_all("anthropic-beta").iter().count(),
            1,
            "betas must be one header, got {:?}",
            req.headers().get_all("anthropic-beta")
        );
    }

    #[tokio::test]
    async fn capped_body_stops_when_the_next_chunk_crosses_the_cap() {
        use bytes::Bytes;
        use http_body_util::StreamBody;
        use hyper::body::Frame;

        let frames = futures_util::stream::iter(vec![
            Ok::<_, std::convert::Infallible>(Frame::data(Bytes::from(vec![1; 3]))),
            Ok(Frame::data(Bytes::from(vec![2; 8]))),
        ]);
        let err = read_capped_body(StreamBody::new(frames), 4)
            .await
            .expect_err("over cap");
        assert!(
            err.downcast_ref::<http_body_util::LengthLimitError>()
                .is_some(),
            "{err}"
        );
    }

    #[tokio::test]
    async fn request_body_too_large_names_the_cap() {
        use http_body_util::BodyExt;

        let response = super::request_body_too_large();
        assert_eq!(response.status(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let text = String::from_utf8(bytes.to_vec()).expect("utf8");
        assert_eq!(
            text,
            format!("request body too large (max {} bytes)\n", super::MAX_BODY)
        );

        let response = super::request_body_too_large_len(16_000_000);
        assert_eq!(response.status(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let text = String::from_utf8(bytes.to_vec()).expect("utf8");
        assert_eq!(
            text,
            format!(
                "request body too large (Content-Length: 16000000 bytes, max {} bytes)\n",
                super::MAX_BODY
            )
        );
    }

    #[test]
    fn html_success_is_not_a_same_wire_completion() {
        assert!(!same_wire_success_is_json(
            "text/html",
            b"<html><body>bad gateway page</body></html>"
        ));
        assert!(!same_wire_success_is_json(
            "application/json",
            b"<html></html>"
        ));
        assert!(same_wire_success_is_json(
            "application/json; charset=utf-8",
            b" {\"id\":\"x\"}"
        ));
        assert!(same_wire_success_is_json("", b"[1]"));
        assert_eq!(
            same_wire_success_rejection("text/html", b"{\"totalTokens\":3}"),
            Some("upstream success content type is not application/json\n")
        );
        assert_eq!(
            same_wire_success_rejection("application/json", b"<html></html>"),
            Some("upstream success body is not a JSON object or array\n")
        );
        assert_eq!(
            same_wire_success_rejection("application/json", b"{\"totalTokens\":3}"),
            None
        );
        assert!(!same_wire_success_is_json("application/json", b"{hello"));
        assert_eq!(
            same_wire_success_rejection("application/json", b"{hello"),
            Some("upstream success body is not a JSON object or array\n")
        );
    }

    #[test]
    fn count_url_on_the_same_wire_is_not_a_cross_dialect_gap() {
        assert_eq!(
            count_dialect_rejection(Wire::Messages, Wire::Messages, Wire::Gemini),
            Some("this count URL does not match the profile wire\n")
        );
        assert_eq!(
            count_dialect_rejection(Wire::Messages, Wire::Gemini, Wire::Gemini),
            Some("token count is not mapped across dialects\n")
        );
        assert_eq!(
            count_dialect_rejection(Wire::Messages, Wire::Messages, Wire::Messages),
            None
        );
    }

    #[test]
    fn string_error_without_completion_is_a_vendor_failure() {
        let body = br#"{"error":"model catalog unavailable"}"#;
        let detail =
            chat_complete_vendor_failure(Wire::ChatCompletions, body).expect("chat string");
        assert_eq!(detail, "model catalog unavailable");
        let kept = chat_complete_vendor_failure(
            Wire::ChatCompletions,
            br#"{"choices":[{"message":{"role":"assistant","content":"Hi"}}],"error":"please wait"}"#,
        );
        assert!(kept.is_none(), "{kept:?}");
        assert!(count_body_hides_vendor_error(CountRoute::Gemini, body));
        assert_eq!(
            gemini_complete_vendor_failure(Wire::Gemini, body).as_deref(),
            Some("model catalog unavailable")
        );
        assert_eq!(
            responses_complete_vendor_failure(Wire::Responses, body).as_deref(),
            Some("model catalog unavailable")
        );
        assert_eq!(
            responses_complete_vendor_failure(
                Wire::Responses,
                br#"{"error":{"message":"model catalog unavailable","type":"server_error"}}"#,
            )
            .as_deref(),
            Some("server_error: model catalog unavailable")
        );
        assert!(
            responses_complete_vendor_failure(
                Wire::Responses,
                br#"{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"Hi"}]}],"error":"please wait"}"#,
            )
            .is_none(),
            "responses output stays on the map path"
        );
        assert_eq!(
            messages_complete_vendor_failure(Wire::Messages, body).as_deref(),
            Some("model catalog unavailable")
        );
        assert_eq!(
            messages_complete_vendor_failure(
                Wire::Messages,
                br#"{"type":"error","error":"model catalog unavailable"}"#,
            )
            .as_deref(),
            Some("model catalog unavailable")
        );
        assert_eq!(
            messages_complete_vendor_failure(
                Wire::Messages,
                br#"{"error":{"message":"model not found"}}"#,
            )
            .as_deref(),
            Some("model not found")
        );
        assert!(
            messages_complete_vendor_failure(
                Wire::Messages,
                br#"{"content":[{"type":"text","text":"Hi"}],"error":{"message":"model not found"}}"#,
            )
            .is_none(),
            "content blocks stay a completion"
        );
    }

    #[test]
    fn messages_error_without_an_error_object_is_a_vendor_failure() {
        assert_eq!(
            messages_complete_vendor_failure(Wire::Messages, br#"{"type":"error"}"#).as_deref(),
            Some("messages error")
        );
        assert!(
            messages_complete_vendor_failure(
                Wire::Messages,
                br#"{"type":"message","content":[{"type":"text","text":"Hi"}]}"#,
            )
            .is_none(),
            "a message body stays a completion"
        );
        assert!(
            messages_complete_vendor_failure(
                Wire::Messages,
                br#"{"type":"error","content":[{"type":"text","text":"Hi"}]}"#,
            )
            .is_none(),
            "visible text stays a completion"
        );
        assert_eq!(
            messages_complete_vendor_failure(
                Wire::Messages,
                br#"{"type":"error","error":{"type":"api_error","message":"model catalog unavailable"}}"#,
            )
            .as_deref(),
            Some("api_error: model catalog unavailable")
        );
        let mapped = super::cross_wire_vendor_failure(
            Wire::ChatCompletions,
            Wire::Messages,
            false,
            br#"{"type":"error"}"#,
        )
        .expect("type error is not an empty chat completion");
        let value: serde_json::Value = serde_json::from_slice(&mapped).expect("json");
        assert!(value.get("choices").is_none(), "{value}");
        assert!(
            value["error"]["message"]
                .as_str()
                .is_some_and(|text| text.contains("messages error")),
            "{value}"
        );
    }

    #[test]
    fn count_error_without_a_token_number_is_a_vendor_failure() {
        let cases = [
            (
                CountRoute::Messages,
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"model not found"}}"#,
                true,
                "messages type and message",
            ),
            (
                CountRoute::Messages,
                r#"{"type":"error","error":{"type":"invalid_request_error"}}"#,
                true,
                "messages code only",
            ),
            (
                CountRoute::Messages,
                r#"{"input_tokens":"3","type":"error","error":{"message":"model not found"}}"#,
                true,
                "messages string token",
            ),
            (
                CountRoute::Messages,
                r#"{"input_tokens":null,"type":"error","error":{"message":"model not found"}}"#,
                true,
                "messages null token",
            ),
            (
                CountRoute::Messages,
                r#"{"input_tokens":3}"#,
                false,
                "messages token count",
            ),
            (
                CountRoute::Messages,
                r#"{"input_tokens":0}"#,
                false,
                "messages zero tokens",
            ),
            (
                CountRoute::Messages,
                r#"{"input_tokens":0,"type":"error","error":{"message":"model not found"}}"#,
                false,
                "messages zero beside error",
            ),
            (
                CountRoute::Messages,
                r#"{"type":"error","error":{}}"#,
                false,
                "messages empty error",
            ),
            (
                CountRoute::Messages,
                r#"{"type":"error","error":{"message":"  "}}"#,
                false,
                "messages blank message",
            ),
            (
                CountRoute::Messages,
                r#"{"error":{"message":"model not found"}}"#,
                true,
                "messages object without type",
            ),
            (
                CountRoute::Messages,
                r#"{"error":"model catalog unavailable"}"#,
                true,
                "messages string error",
            ),
            (CountRoute::Messages, "not-json", false, "messages not json"),
            (
                CountRoute::Gemini,
                r#"{"error":{"message":"model not found","status":"INVALID_ARGUMENT"}}"#,
                true,
                "gemini status and message",
            ),
            (
                CountRoute::Gemini,
                r#"{"error":{"message":"model not found"}}"#,
                true,
                "gemini message only",
            ),
            (
                CountRoute::Gemini,
                r#"{"totalTokens":4}"#,
                false,
                "gemini token count",
            ),
            (
                CountRoute::Gemini,
                r#"{"totalTokens":0}"#,
                false,
                "gemini zero tokens",
            ),
            (
                CountRoute::Gemini,
                r#"{"totalTokens":0,"error":{"message":"model not found","status":"INVALID_ARGUMENT"}}"#,
                false,
                "gemini zero beside error",
            ),
            (
                CountRoute::Gemini,
                r#"{"error":{}}"#,
                false,
                "gemini empty error",
            ),
            (
                CountRoute::Gemini,
                r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#,
                false,
                "gemini prompt feedback",
            ),
        ];
        for (route, body, want, name) in cases {
            assert_eq!(
                count_body_hides_vendor_error(route, body.as_bytes()),
                want,
                "{name}"
            );
        }
    }

    #[test]
    fn loopback_hosts_accepted() {
        for host in [
            "127.0.0.1",
            "127.0.0.1:0",
            "127.0.0.1:18789",
            "localhost",
            "LOCALHOST",
            "localhost:9",
            "[::1]",
            "[::1]:8080",
            "::1",
        ] {
            assert!(host_is_loopback(host), "{host}");
        }
    }

    #[test]
    fn non_loopback_hosts_rejected() {
        for host in [
            "",
            "evil.example",
            "127.0.0.1.evil.example",
            "localhost.",
            "127.0.0.1.",
            "0.0.0.0",
            "2130706433",
            "[fe80::1]",
            "127.0.0.1:abc",
            "user@127.0.0.1",
            "127.0.0.1:80:80",
        ] {
            assert!(!host_is_loopback(host), "{host}");
        }
    }

    #[test]
    fn loopback_origins_accepted() {
        for origin in [
            "http://127.0.0.1",
            "http://127.0.0.1:18789",
            "https://127.0.0.1:443",
            "http://localhost",
            "http://LOCALHOST:9",
            "http://[::1]",
            "http://[::1]:8080",
        ] {
            assert!(origin_is_loopback(origin), "{origin}");
        }
    }

    #[test]
    fn non_loopback_origins_rejected() {
        for origin in [
            "",
            "null",
            "https://evil.example",
            "http://127.0.0.1.evil.example",
            "http://127.0.0.1/",
            "file://127.0.0.1",
            "127.0.0.1",
            "http://user@127.0.0.1",
            "http://127.0.0.1?q=1",
            "http://127.0.0.1#frag",
        ] {
            assert!(!origin_is_loopback(origin), "{origin}");
        }
    }

    fn first_eventstream_payload(bytes: &[u8]) -> &[u8] {
        let total = u32::from_be_bytes(bytes[0..4].try_into().expect("total")) as usize;
        let headers_len = u32::from_be_bytes(bytes[4..8].try_into().expect("headers")) as usize;
        &bytes[12 + headers_len..total - 4]
    }

    #[test]
    fn count_url_keeps_query_and_fragment() {
        let url = super::rewrite_count_url(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent?key=test#frag",
            CountRoute::Gemini,
        )
        .expect("count url");
        assert!(url.ends_with(":countTokens?key=test#frag"), "{url}");
        let fragment_only = super::rewrite_count_url(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent#section",
            CountRoute::Gemini,
        )
        .expect("fragment");
        assert!(
            fragment_only.ends_with(":countTokens#section"),
            "{fragment_only}"
        );
    }

    #[test]
    fn dest_path_supplies_gemini_and_converse_model() {
        assert_eq!(
            super::model_from_dest_path(
                wiremux_auth::Wire::Gemini,
                "/v1beta/models/llama3.2:3b:generateContent"
            )
            .as_deref(),
            Some("llama3.2:3b")
        );
        assert_eq!(
            super::model_from_dest_path(
                wiremux_auth::Wire::Gemini,
                "/v1beta/models/gemini-2.5-flash:streamGenerateContent"
            )
            .as_deref(),
            Some("gemini-2.5-flash")
        );
        assert_eq!(
            super::model_from_dest_path(
                wiremux_auth::Wire::Converse,
                "/model/amazon.nova-lite-v1:0/converse"
            )
            .as_deref(),
            Some("amazon.nova-lite-v1:0")
        );
        assert_eq!(
            super::model_from_dest_path(
                wiremux_auth::Wire::Converse,
                "/model/amazon.nova-lite-v1:0/converse-stream"
            )
            .as_deref(),
            Some("amazon.nova-lite-v1:0")
        );
        assert_eq!(
            super::model_from_dest_path(
                wiremux_auth::Wire::ChatCompletions,
                "/v1/chat/completions"
            ),
            None
        );
        assert_eq!(
            super::model_from_dest_path(
                wiremux_auth::Wire::ChatCompletions,
                "/openai/deployments/gpt-4o/chat/completions"
            )
            .as_deref(),
            Some("gpt-4o")
        );
        assert_eq!(
            super::model_from_dest_path(
                wiremux_auth::Wire::Messages,
                "/v1/projects/p/locations/us-east5/publishers/anthropic/models/claude-sonnet-4:rawPredict"
            )
            .as_deref(),
            Some("claude-sonnet-4")
        );
        assert!(super::dest_stream_from_request(
            wiremux_auth::Wire::Gemini,
            "/v1beta/models/gemini-2.5-flash:streamGenerateContent",
            ""
        ));
        assert!(super::dest_stream_from_request(
            wiremux_auth::Wire::Gemini,
            "/v1beta/models/gemini-2.5-flash:generateContent",
            "alt=sse"
        ));
        assert!(!super::dest_stream_from_request(
            wiremux_auth::Wire::Gemini,
            "/v1beta/models/gemini-2.5-flash:generateContent",
            ""
        ));
        assert!(!super::dest_stream_from_request(
            wiremux_auth::Wire::Gemini,
            "/v1beta/models/gemini-2.5-flash:generateContent",
            "alt=sseNOT"
        ));
        let mut prefix = crate::LossReport::default();
        super::record_unused_query(&mut prefix, wiremux_auth::Wire::Gemini, "alt=sseNOT");
        assert!(
            prefix
                .events
                .iter()
                .any(|event| event.path == "query.alt" && event.action == crate::LossAction::Drop),
            "alt=sseNOT is not the stream switch, got {prefix:?}"
        );
        let mut loss = crate::LossReport::default();
        super::record_unused_query(&mut loss, wiremux_auth::Wire::Gemini, "alt=sse");
        assert!(loss.events.is_empty(), "alt=sse is used, got {loss:?}");
        super::record_unused_query(
            &mut loss,
            wiremux_auth::Wire::Gemini,
            "alt=sse&fields=candidates(content)",
        );
        assert!(
            loss.events.iter().any(|event| {
                event.path == "query.fields" && event.action == crate::LossAction::Drop
            }),
            "unused query must Drop, got {loss:?}"
        );
        super::record_unused_query(
            &mut loss,
            wiremux_auth::Wire::ChatCompletions,
            "api-version=2024-10-21",
        );
        assert!(
            loss.events
                .iter()
                .any(|event| event.path == "query.api-version"),
            "chat query must Drop, got {loss:?}"
        );
        assert!(super::dest_stream_from_request(
            wiremux_auth::Wire::Messages,
            "/v1/projects/p/locations/us-east5/publishers/anthropic/models/claude-sonnet-4:streamRawPredict",
            ""
        ));
    }

    #[test]
    fn dest_converse_frame_is_eventstream_not_sse() {
        let raw = crate::stream::RawSse {
            event: None,
            data: r#"{"contentBlockDelta":{"delta":{"text":"hi"}}}"#.into(),
        };
        let bytes = super::dest_frame_bytes(wiremux_auth::Wire::Converse, &raw);
        assert!(
            !bytes.starts_with(b"data:"),
            "dest Converse must not emit SSE, got {}",
            String::from_utf8_lossy(&bytes)
        );
        let payload = first_eventstream_payload(&bytes);
        let value: serde_json::Value = serde_json::from_slice(payload).expect("payload");
        assert!(
            value.get("contentBlockDelta").is_none(),
            "dest Event Stream payload must be the AWS member struct, got {value}"
        );
        assert_eq!(
            value
                .pointer("/delta/text")
                .and_then(serde_json::Value::as_str),
            Some("hi")
        );
        let mut reader = crate::stream::EventStreamReader::new();
        let (frames, err) = reader.feed(&bytes).expect("feed");
        assert!(err.is_none(), "{err:?}");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].event.as_deref(), Some("contentBlockDelta"));
        assert!(frames[0].data.contains("hi"), "{}", frames[0].data);
        assert_eq!(
            super::dest_stream_content_type(wiremux_auth::Wire::Converse),
            "application/vnd.amazon.eventstream"
        );
        assert_eq!(
            super::dest_stream_content_type(wiremux_auth::Wire::ChatCompletions),
            "text/event-stream"
        );
    }

    #[test]
    fn json_content_type_allows_charset() {
        assert!(is_json_content_type("application/json"));
        assert!(is_json_content_type("Application/JSON; charset=utf-8"));
        assert!(!is_json_content_type("text/plain"));
        assert!(!is_json_content_type("application/jsonp"));
        assert!(!is_json_content_type(""));
    }

    #[test]
    fn proxy_error_frame_keeps_upstream_type() {
        let messages = super::dest_error_bytes(
            wiremux_auth::Wire::Messages,
            "overloaded_error: slow down".into(),
        );
        let text = String::from_utf8(messages.to_vec()).unwrap();
        let data = text
            .lines()
            .find(|line| line.starts_with("data:"))
            .expect("data line")
            .trim_start_matches("data:")
            .trim();
        let value: serde_json::Value = serde_json::from_str(data).expect("error data is JSON");
        assert_eq!(value["type"], "error", "{value}");
        assert_eq!(value["error"]["type"], "overloaded_error", "{value}");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("slow"),
            "{value}"
        );

        let chat = super::dest_error_bytes(
            wiremux_auth::Wire::ChatCompletions,
            "overloaded_error: slow down".into(),
        );
        let chat_text = String::from_utf8(chat.to_vec()).unwrap();
        let chat_data = chat_text
            .lines()
            .find(|line| line.starts_with("data:"))
            .expect("chat data")
            .trim_start_matches("data:")
            .trim();
        let chat_value: serde_json::Value =
            serde_json::from_str(chat_data).expect("chat error JSON");
        assert_eq!(
            chat_value["error"]["type"], "overloaded_error",
            "{chat_value}"
        );

        let responses = super::dest_error_bytes(
            wiremux_auth::Wire::Responses,
            "overloaded_error: slow down".into(),
        );
        let responses_text = String::from_utf8(responses.to_vec()).unwrap();
        let responses_data = responses_text
            .lines()
            .find(|line| line.starts_with("data:"))
            .expect("responses data")
            .trim_start_matches("data:")
            .trim();
        let responses_value: serde_json::Value =
            serde_json::from_str(responses_data).expect("responses error JSON");
        assert_eq!(responses_value["type"], "error", "{responses_value}");
        assert_eq!(
            responses_value["code"], "overloaded_error",
            "{responses_value}"
        );
        assert!(
            responses_value["message"]
                .as_str()
                .unwrap_or("")
                .contains("slow"),
            "{responses_value}"
        );

        let gemini = super::dest_error_bytes(
            wiremux_auth::Wire::Gemini,
            "overloaded_error: slow down".into(),
        );
        let gemini_text = String::from_utf8(gemini.to_vec()).unwrap();
        let gemini_data = gemini_text
            .lines()
            .find(|line| line.starts_with("data:"))
            .expect("gemini data")
            .trim_start_matches("data:")
            .trim();
        let gemini_value: serde_json::Value =
            serde_json::from_str(gemini_data).expect("gemini error JSON");
        assert_eq!(
            gemini_value["error"]["status"], "overloaded_error",
            "{gemini_value}"
        );
        assert!(
            gemini_value["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("slow"),
            "{gemini_value}"
        );

        let chat_plain =
            super::dest_error_bytes(wiremux_auth::Wire::ChatCompletions, "boom".into());
        let chat_plain_value = error_data(&chat_plain);
        assert_eq!(
            chat_plain_value["error"]["type"], "server_error",
            "{chat_plain_value}"
        );
        let responses_plain = super::dest_error_bytes(wiremux_auth::Wire::Responses, "boom".into());
        let responses_plain_value = error_data(&responses_plain);
        assert_eq!(
            responses_plain_value["code"], "server_error",
            "{responses_plain_value}"
        );
        let messages_plain = super::dest_error_bytes(wiremux_auth::Wire::Messages, "boom".into());
        let messages_plain_value = error_data(&messages_plain);
        assert_eq!(
            messages_plain_value["error"]["type"], "api_error",
            "{messages_plain_value}"
        );
        let gemini_plain = super::dest_error_bytes(wiremux_auth::Wire::Gemini, "boom".into());
        let gemini_plain_value = error_data(&gemini_plain);
        assert_eq!(
            gemini_plain_value["error"]["status"], "INTERNAL",
            "{gemini_plain_value}"
        );

        let converse = super::dest_error_bytes(wiremux_auth::Wire::Converse, "boom".into());
        assert!(
            !converse.starts_with(b"data:"),
            "dest Converse errors stay Event Stream, got {}",
            String::from_utf8_lossy(&converse)
        );
    }

    fn error_data(bytes: &bytes::Bytes) -> serde_json::Value {
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        let data = text
            .lines()
            .find(|line| line.starts_with("data:"))
            .expect("data line")
            .trim_start_matches("data:")
            .trim();
        serde_json::from_str(data).expect("error JSON")
    }

    fn sse_json_bodies(text: &str) -> Vec<serde_json::Value> {
        text.lines()
            .filter(|line| line.starts_with("data:"))
            .filter_map(|line| {
                let data = line.trim_start_matches("data:").trim();
                if data == "[DONE]" {
                    return None;
                }
                Some(
                    serde_json::from_str(data)
                        .unwrap_or_else(|err| panic!("sse json: {err} in {text}")),
                )
            })
            .collect()
    }

    #[test]
    fn chat_error_object_proxied_to_messages_keeps_type() {
        let profile = crate::parse_profile_str(
            "schema_version = 1\nid = \"err\"\nwire = \"chat-completions\"\n",
        )
        .expect("profile");
        let sse =
            "data: {\"error\":{\"message\":\"overloaded\",\"type\":\"overloaded_error\"}}\n\n";
        let bytes = super::map_sse_bytes(
            wiremux_auth::Wire::Messages,
            wiremux_auth::Wire::ChatCompletions,
            &profile,
            "claude",
            sse.as_bytes(),
        );
        let text = String::from_utf8(bytes).expect("utf8");
        let value = error_data(&bytes::Bytes::from(text.clone()));
        assert_eq!(value["error"]["type"], "overloaded_error", "{text}");
        assert_eq!(value["error"]["message"], "overloaded", "{text}");

        let chat = super::map_sse_bytes(
            wiremux_auth::Wire::ChatCompletions,
            wiremux_auth::Wire::ChatCompletions,
            &profile,
            "gpt-4o",
            sse.as_bytes(),
        );
        let chat_text = String::from_utf8(chat.clone()).expect("utf8");
        let chat_value = error_data(&bytes::Bytes::from(chat));
        assert_eq!(
            chat_value["error"]["type"], "overloaded_error",
            "{chat_text}"
        );
        assert!(chat_text.contains("data: {"), "{chat_text}");
    }

    #[test]
    fn incomplete_chat_sse_does_not_emit_finish_reason() {
        let profile = crate::parse_profile_str(
            "schema_version = 1\nid = \"chat-eof\"\nwire = \"chat-completions\"\n",
        )
        .expect("profile");
        let sse = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n";
        let bytes = super::map_sse_bytes(
            wiremux_auth::Wire::ChatCompletions,
            wiremux_auth::Wire::ChatCompletions,
            &profile,
            "gpt-4o",
            sse.as_bytes(),
        );
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(text.contains("hi"), "{text}");
        assert!(
            !text.contains("finish_reason"),
            "incomplete chat SSE must not become a successful finish, got {text}"
        );
        assert!(!text.contains("[DONE]"), "{text}");
    }

    #[test]
    fn empty_mapped_event_stream_is_not_a_done_frame() {
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"m\"\nwire = \"messages\"\n")
                .expect("profile");
        for body in [b"<html>login</html>".as_slice(), b"".as_slice()] {
            let bytes = super::map_sse_bytes(
                wiremux_auth::Wire::ChatCompletions,
                wiremux_auth::Wire::Messages,
                &profile,
                "gpt-4o",
                body,
            );
            let text = String::from_utf8(bytes).expect("utf8");
            assert!(
                text.contains("upstream stream ended before a terminal event"),
                "empty or non-SSE event-stream must not look finished, got {text}"
            );
            assert!(!text.contains("[DONE]"), "{text}");
        }
    }

    #[test]
    fn same_wire_html_or_empty_is_an_error() {
        for body in [b"<html>login</html>".as_slice(), b"".as_slice()] {
            let bytes =
                super::same_wire_passthrough_bytes(wiremux_auth::Wire::ChatCompletions, body);
            let text = String::from_utf8(bytes).expect("utf8");
            assert!(text.contains(super::INCOMPLETE_STREAM_MESSAGE), "{text}");
            assert!(!text.contains("<html>"), "{text}");
        }
    }

    #[test]
    fn same_wire_vendor_json_names_the_error() {
        let body = br#"{"error":{"message":"model not found","type":"invalid_request_error"}}"#;
        let bytes = super::same_wire_passthrough_bytes(wiremux_auth::Wire::ChatCompletions, body);
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(text.contains("model not found"), "{text}");
        assert!(
            text.contains("invalid_request_error"),
            "vendor type must survive, got {text}"
        );
        assert!(!text.contains("<html>"), "{text}");
    }

    #[test]
    fn same_wire_error_sse_is_not_a_finished_stream() {
        let body = concat!(
            "data: {\"choices\":[],\"error\":{\"message\":\"nope\"}}\n\n",
            "data: {\"error\":\"model catalog unavailable\"}\n\n",
            "data: [DONE]\n\n"
        );
        let bytes = super::same_wire_passthrough_bytes(
            wiremux_auth::Wire::ChatCompletions,
            body.as_bytes(),
        );
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(text.contains("nope"), "{text}");
        assert!(text.contains("model catalog unavailable"), "{text}");
        assert!(!text.contains("[DONE]"), "{text}");
    }

    #[test]
    fn same_wire_split_done_after_error_is_not_forwarded() {
        let profile = crate::parse_profile_str(
            "schema_version = 1\nid = \"m\"\nwire = \"chat-completions\"\n",
        )
        .expect("profile");
        let mut gate = super::SameWireGate::new(wiremux_auth::Wire::ChatCompletions, profile);
        let first = gate
            .push(b"data: {\"choices\":[],\"error\":{\"message\":\"nope\"}}\n\n")
            .expect("error frame");
        let second = gate.push(b"data: [DO").expect("partial done");
        let third = gate.push(b"NE]\n\n").expect("rest of done");
        let mut out = Vec::new();
        for push in [first, second, third] {
            if let super::SameWirePush::Forward(bytes) = push {
                out.extend(bytes);
            }
        }
        match gate.finish() {
            super::SameWireEnd::Done { tail } | super::SameWireEnd::Append { tail, .. } => {
                out.extend(tail);
            }
            super::SameWireEnd::Promote { bytes } => out.extend(bytes),
            super::SameWireEnd::Replace { message } => out.extend(message.into_bytes()),
        }
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("nope"), "{text}");
        assert!(!text.contains("[DO"), "{text}");
        assert!(!text.contains("[DONE]"), "{text}");
    }

    #[test]
    fn same_wire_converse_json_completion_is_promoted() {
        let body = br#"{"output":{"message":{"role":"assistant","content":[{"text":"Hi"}]}},"stopReason":"end_turn"}"#;
        let bytes = super::same_wire_passthrough_bytes(wiremux_auth::Wire::Converse, body);
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains("Hi"),
            "JSON completion must be promoted, got {text}"
        );
        assert!(!text.contains(super::INCOMPLETE_STREAM_MESSAGE), "{text}");
    }

    #[test]
    fn same_wire_finished_chat_stream_is_unchanged() {
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let out = super::same_wire_passthrough_bytes(
            wiremux_auth::Wire::ChatCompletions,
            body.as_bytes(),
        );
        assert_eq!(out, body.as_bytes());
    }

    #[test]
    fn same_wire_in_band_sse_error_is_unchanged() {
        let body = "data: {\"error\":{\"message\":\"model not found\",\"type\":\"invalid_request_error\"}}\n\n";
        let out = super::same_wire_passthrough_bytes(
            wiremux_auth::Wire::ChatCompletions,
            body.as_bytes(),
        );
        assert_eq!(out, body.as_bytes());
    }

    #[test]
    fn same_wire_html_split_across_chunks_is_an_error() {
        let profile = crate::parse_profile_str(
            "schema_version = 1\nid = \"m\"\nwire = \"chat-completions\"\n",
        )
        .expect("profile");
        let mut gate = super::SameWireGate::new(wiremux_auth::Wire::ChatCompletions, profile);
        assert!(matches!(gate.push(b"<ht"), Ok(super::SameWirePush::Hold)));
        assert!(matches!(
            gate.push(b"ml>login</html>"),
            Ok(super::SameWirePush::Hold)
        ));
        let message = match gate.finish() {
            super::SameWireEnd::Replace { message } => message,
            _ => panic!("html split across chunks must not be forwarded"),
        };
        assert_eq!(message, super::INCOMPLETE_STREAM_MESSAGE);
    }

    #[test]
    fn same_wire_long_json_completion_is_promoted() {
        let mut body =
            br#"{"choices":[{"message":{"role":"assistant","content":"PROMOTED-TAIL-"#.to_vec();
        body.extend(std::iter::repeat_n(b'a', 70_000));
        body.extend(br#"","finish_reason":"stop"}}]}"#);
        let bytes = super::same_wire_passthrough_bytes(wiremux_auth::Wire::ChatCompletions, &body);
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(
            text.contains("PROMOTED-TAIL-"),
            "a completion larger than the 64KiB note cap must still be promoted, got {} bytes",
            text.len()
        );
        assert!(!text.contains(super::INCOMPLETE_STREAM_MESSAGE), "{text}");
    }

    #[test]
    fn same_wire_json_completion_is_promoted() {
        let body = br#"{"choices":[{"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}"#;
        let bytes = super::same_wire_passthrough_bytes(wiremux_auth::Wire::ChatCompletions, body);
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(text.contains("hi"), "{text}");
        assert!(
            !text.contains(super::INCOMPLETE_STREAM_MESSAGE),
            "a JSON completion must not be reported as an unfinished stream, got {text}"
        );
    }

    #[test]
    fn same_wire_delta_without_terminal_appends_incomplete() {
        let body = b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n";
        let bytes = super::same_wire_passthrough_bytes(wiremux_auth::Wire::ChatCompletions, body);
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(text.contains("hi"), "{text}");
        assert!(text.contains(super::INCOMPLETE_STREAM_MESSAGE), "{text}");
        assert!(!text.contains("[DONE]"), "{text}");
    }

    #[test]
    fn responses_error_after_text_reaches_chat() {
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"resp\"\nwire = \"responses\"\n")
                .expect("profile");
        let sse = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n",
            "event: error\n",
            "data: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"The server had an error\",\"param\":null}\n\n",
        );
        let bytes = super::map_sse_bytes(
            wiremux_auth::Wire::ChatCompletions,
            wiremux_auth::Wire::Responses,
            &profile,
            "gpt-4o",
            sse.as_bytes(),
        );
        let text = String::from_utf8(bytes).expect("utf8");
        let bodies = sse_json_bodies(&text);
        let content = bodies
            .iter()
            .find(|value| value.pointer("/choices/0/delta/content").is_some())
            .unwrap_or_else(|| panic!("missing chat content delta in {text}"));
        assert_eq!(
            content
                .pointer("/choices/0/delta/content")
                .and_then(|v| v.as_str()),
            Some("Hi"),
            "{text}"
        );
        assert_eq!(content["object"], "chat.completion.chunk", "{text}");
        let err = bodies
            .iter()
            .find(|value| value.get("error").is_some())
            .unwrap_or_else(|| panic!("missing chat error in {text}"));
        assert_eq!(err["error"]["type"], "server_error", "{text}");
        assert_eq!(err["error"]["message"], "The server had an error", "{text}");
        assert!(
            bodies
                .iter()
                .all(|value| value["type"] != "response.output_text.delta"),
            "chat client must not see the Responses event, got {text}"
        );
        assert!(!text.contains("unknown stream event"), "{text}");
    }

    #[test]
    fn responses_failed_after_text_keeps_vendor_code() {
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"resp\"\nwire = \"responses\"\n")
                .expect("profile");
        let official = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n",
            "event: response.failed\n",
            "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"please wait\"}}}\n\n",
        );
        assert_failed_vendor_code(&profile, official);
        let older = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n",
            "event: response.failed\n",
            "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"last_error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"please wait\"}}}\n\n",
        );
        assert_failed_vendor_code(&profile, older);
        let message_only = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n",
            "event: response.failed\n",
            "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"last_error\":{\"message\":\"The model is currently at capacity due to high demand.\"}}}\n\n",
        );
        let bytes = super::map_sse_bytes(
            wiremux_auth::Wire::ChatCompletions,
            wiremux_auth::Wire::Responses,
            &profile,
            "gpt-4o",
            message_only.as_bytes(),
        );
        let text = String::from_utf8(bytes).expect("utf8");
        let bodies = sse_json_bodies(&text);
        let content = bodies
            .iter()
            .find(|value| value.pointer("/choices/0/delta/content").is_some())
            .unwrap_or_else(|| panic!("missing chat content delta in {text}"));
        assert_eq!(
            content
                .pointer("/choices/0/delta/content")
                .and_then(|v| v.as_str()),
            Some("Hi"),
            "{text}"
        );
        let err = bodies
            .iter()
            .find(|value| value.get("error").is_some())
            .unwrap_or_else(|| panic!("missing chat error in {text}"));
        assert_eq!(err["error"]["type"], "server_error", "{text}");
        assert_eq!(
            err["error"]["message"], "The model is currently at capacity due to high demand.",
            "{text}"
        );
        assert!(
            bodies.iter().all(|value| {
                value["type"] != "response.output_text.delta" && value["type"] != "response.failed"
            }),
            "chat client must not see the Responses event, got {text}"
        );
        assert!(!text.contains("decode stream"), "{text}");
    }

    fn assert_failed_vendor_code(profile: &wiremux_auth::ResolvedProfile, sse: &str) {
        let bytes = super::map_sse_bytes(
            wiremux_auth::Wire::ChatCompletions,
            wiremux_auth::Wire::Responses,
            profile,
            "gpt-4o",
            sse.as_bytes(),
        );
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(text.contains("Hi"), "{text}");
        assert!(
            !text.contains("decode stream"),
            "vendor failure must not look like a decode bug, got {text}"
        );
        assert!(!text.contains("[DONE]"), "{text}");
        let data = text
            .lines()
            .find(|line| line.starts_with("data:") && line.contains("\"error\""))
            .expect("error data")
            .trim_start_matches("data:")
            .trim();
        let value: serde_json::Value = serde_json::from_str(data).expect("error json");
        assert_eq!(value["error"]["type"], "rate_limit_exceeded", "{text}");
        assert_eq!(value["error"]["message"], "please wait", "{text}");
    }

    #[test]
    fn gemini_rate_limit_inside_http_200_is_chat_429() {
        let body = br#"{"error":{"code":429,"message":"Resource exhausted","status":"RESOURCE_EXHAUSTED"}}"#;
        assert!(super::body_is_rate_limit(body));
        let billing = br#"{"error":{"code":400,"message":"billing","status":"INVALID_ARGUMENT"}}"#;
        assert!(!super::body_is_rate_limit(billing));
        let field = br#"{"error":{"type":"invalid_request_error","code":400,"message":"rate_limit must be a positive integer"}}"#;
        assert!(!super::body_is_rate_limit(field));
        let too_many = br#"{"error":{"message":"too many requests"}}"#;
        assert!(super::body_is_rate_limit(too_many));
        let too_many_field = br#"{"error":{"type":"invalid_request_error","message":"too many requests must be an integer"}}"#;
        assert!(!super::body_is_rate_limit(too_many_field));
        let api_error = br#"{"type":"error","content":[{"type":"text","text":""}],"error":{"type":"api_error","message":"nope"}}"#;
        assert_eq!(super::vendor_failure_status(api_error).as_u16(), 503);
        let overloaded_field = br#"{"error":{"type":"invalid_request_error","message":"parameter overloaded must be an object"}}"#;
        assert_eq!(super::vendor_failure_status(overloaded_field).as_u16(), 400);
        let code_503 = br#"{"error":{"code":503,"message":"unavailable","status":"UNAVAILABLE"}}"#;
        assert_eq!(super::vendor_failure_status(code_503).as_u16(), 503);
        let unavailable = br#"{"error":{"status":"UNAVAILABLE","message":"unavailable"}}"#;
        assert_eq!(super::vendor_failure_status(unavailable).as_u16(), 503);
        let not_overloaded = br#"{"error":{"type":"permission_error","code":"quota_not_overloaded","message":"payment required"}}"#;
        assert_eq!(super::vendor_failure_status(not_overloaded).as_u16(), 400);
        let code_503_string = br#"{"error":{"code":"503","message":"unavailable"}}"#;
        assert_eq!(super::vendor_failure_status(code_503_string).as_u16(), 503);
        let argument = br#"{"error":{"status":"INVALID_ARGUMENT","message":"parameter overloaded must be an object"}}"#;
        assert_eq!(super::vendor_failure_status(argument).as_u16(), 400);
        let coded_phrase = br#"{"error":{"code":400,"message":"rate limit exceeded"}}"#;
        assert_eq!(super::vendor_failure_status(coded_phrase).as_u16(), 400);
        let bad_key_500 = br#"{"error":{"code":500,"message":"invalid api key"}}"#;
        assert_eq!(super::vendor_failure_status(bad_key_500).as_u16(), 401);
        let detail = br#"{"error":{"message":"please wait","detail":"rate limit reached"}}"#;
        assert_eq!(super::vendor_failure_status(detail).as_u16(), 429);
        let timeout_limit = br#"{"error":{"code":408,"message":"rate limit exceeded"}}"#;
        assert_eq!(super::vendor_failure_status(timeout_limit).as_u16(), 429);
        let timeout_plain = br#"{"error":{"code":408,"message":"timed out"}}"#;
        assert_eq!(super::vendor_failure_status(timeout_plain).as_u16(), 503);
        let mapped = super::cross_wire_vendor_failure(
            wiremux_auth::Wire::ChatCompletions,
            wiremux_auth::Wire::Gemini,
            false,
            body,
        )
        .expect("rate limit maps");
        let value: serde_json::Value = serde_json::from_slice(&mapped).expect("json");
        assert_eq!(
            value
                .pointer("/error/type")
                .and_then(serde_json::Value::as_str),
            Some("rate_limit_exceeded"),
            "{value}"
        );
        assert_eq!(
            value
                .pointer("/error/message")
                .and_then(serde_json::Value::as_str),
            Some("Resource exhausted"),
            "{value}"
        );
    }

    #[test]
    fn cross_wire_failed_response_is_dest_error() {
        let body = br#"{"id":"resp_1","object":"response","status":"failed","error":{"code":"rate_limit_exceeded","message":"please wait"},"output":[]}"#;
        let chat = wiremux_auth::Wire::ChatCompletions;
        let responses = wiremux_auth::Wire::Responses;
        let bytes = super::cross_wire_vendor_failure(chat, responses, false, body)
            .expect("empty failed response is an error");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["error"]["type"], "rate_limit_exceeded");
        assert_eq!(value["error"]["message"], "please wait");
        assert!(value.get("choices").is_none());

        let older = br#"{"status":"failed","last_error":{"code":"rate_limit_exceeded","message":"please wait"}}"#;
        let value: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(chat, responses, false, older).expect("last_error"),
        )
        .expect("json");
        assert_eq!(value["error"]["type"], "rate_limit_exceeded");
        assert_eq!(value["error"]["message"], "please wait");

        let message_only = br#"{"status":"failed","error":{"message":"The model is currently at capacity due to high demand."},"output":[]}"#;
        let text = String::from_utf8(
            super::cross_wire_vendor_failure(chat, responses, false, message_only)
                .expect("message only")
                .to_vec(),
        )
        .expect("utf8");
        assert!(text.contains("at capacity due to high demand"), "{text}");
        assert!(!text.contains("decode"), "{text}");

        let partial = br#"{"status":"failed","error":{"code":"server_error","message":"nope"},"output":[{"type":"message","content":[{"type":"output_text","text":"Hi"}]}]}"#;
        assert!(
            super::cross_wire_vendor_failure(chat, responses, false, partial).is_none(),
            "partial text stays on the map path"
        );
        let same: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(responses, responses, false, body)
                .expect("same-wire empty failure is still a failure"),
        )
        .expect("json");
        assert_eq!(same["status"], "failed");
        assert_eq!(same["error"]["code"], "rate_limit_exceeded");
        assert_eq!(same["error"]["message"], "please wait");
        assert_eq!(same["id"], "resp_1");
        let empty_err = br#"{"status":"failed","error":{},"output":[]}"#;
        assert!(super::cross_wire_vendor_failure(chat, responses, false, empty_err).is_none());
        let null_output = br#"{"status":"failed","error":{"code":"rate_limit_exceeded","message":"please wait"},"output":null}"#;
        let value: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(chat, responses, false, null_output)
                .expect("null output is still no text"),
        )
        .expect("json");
        assert_eq!(value["error"]["type"], "rate_limit_exceeded");
        assert_eq!(value["error"]["message"], "please wait");

        let text = String::from_utf8(
            super::cross_wire_vendor_failure(chat, responses, true, body)
                .expect("stream framing")
                .to_vec(),
        )
        .expect("utf8");
        assert!(text.starts_with("event: error\n"), "{text}");
        assert!(text.contains("rate_limit_exceeded"), "{text}");
        assert!(!text.contains("[DONE]"), "{text}");
        let same_stream = String::from_utf8(
            super::cross_wire_vendor_failure(responses, responses, true, body)
                .expect("same-wire responses stream")
                .to_vec(),
        )
        .expect("utf8");
        let data = same_stream
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("responses data");
        let value: serde_json::Value = serde_json::from_str(data).expect("responses json");
        assert_eq!(value["message"], "please wait", "{same_stream}");
        assert_eq!(value["code"], "rate_limit_exceeded", "{same_stream}");

        let wrapped = br#"{"type":"response.failed","response":{"status":"failed","error":{"code":"rate_limit_exceeded","message":"please wait"},"output":[]}}"#;
        let value: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(
                wiremux_auth::Wire::Messages,
                responses,
                false,
                wrapped,
            )
            .expect("wrapped event"),
        )
        .expect("json");
        assert_eq!(value["type"], "error");
        assert_eq!(value["error"]["type"], "rate_limit_exceeded");
        assert_eq!(value["error"]["message"], "please wait");
    }

    #[test]
    fn cross_wire_chat_and_messages_error_objects_are_dest_errors() {
        let chat = wiremux_auth::Wire::ChatCompletions;
        let messages = wiremux_auth::Wire::Messages;
        let gemini = wiremux_auth::Wire::Gemini;
        let chat_error = br#"{"error":{"message":"please wait","type":"rate_limit_error","code":"rate_limit_exceeded"}}"#;
        let value: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(messages, chat, false, chat_error)
                .expect("chat error object is not a completion"),
        )
        .expect("json");
        assert_eq!(value["type"], "error");
        assert_eq!(value["error"]["type"], "rate_limit_exceeded");
        assert_eq!(value["error"]["message"], "please wait");
        assert!(value.get("content").is_none());

        let empty_choices =
            br#"{"choices":[],"error":{"message":"please wait","type":"rate_limit_error"}}"#;
        let value: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(messages, chat, false, empty_choices)
                .expect("empty choices are not completion text"),
        )
        .expect("json");
        assert_eq!(value["error"]["type"], "rate_limit_error");
        assert_eq!(value["error"]["message"], "please wait");

        let kept = br#"{"choices":[{"message":{"role":"assistant","content":"Hi"},"finish_reason":"stop"}],"error":{"message":"please wait","type":"rate_limit_error"}}"#;
        assert!(
            super::cross_wire_vendor_failure(messages, chat, false, kept).is_none(),
            "a choice stays on the map path"
        );
        let same: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(chat, chat, false, chat_error)
                .expect("same-wire error-only body is still a failure"),
        )
        .expect("json");
        assert_eq!(same["error"]["type"], "rate_limit_error");
        assert_eq!(same["error"]["code"], "rate_limit_exceeded");
        assert_eq!(same["error"]["message"], "please wait");
        assert!(same.get("choices").is_none());
        let same_stream = String::from_utf8(
            super::cross_wire_vendor_failure(chat, chat, true, chat_error)
                .expect("same-wire stream stays an event")
                .to_vec(),
        )
        .expect("utf8");
        assert!(same_stream.starts_with("event: error\n"), "{same_stream}");
        assert!(same_stream.contains("please wait"), "{same_stream}");
        let stream_value: serde_json::Value = serde_json::from_str(
            same_stream
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .expect("data line"),
        )
        .expect("stream data json");
        assert_eq!(stream_value["error"]["type"], "rate_limit_error");
        assert_eq!(stream_value["error"]["code"], "rate_limit_exceeded");
        assert_eq!(stream_value["error"]["message"], "please wait");

        let messages_error =
            br#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
        let value: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(chat, messages, false, messages_error)
                .expect("messages error is not a message"),
        )
        .expect("json");
        assert_eq!(value["error"]["type"], "overloaded_error");
        assert_eq!(value["error"]["message"], "Overloaded");
        assert!(value.get("choices").is_none());
        let same_messages: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(messages, messages, false, messages_error)
                .expect("same-wire messages error"),
        )
        .expect("json");
        assert_eq!(same_messages["type"], "error");
        assert_eq!(same_messages["error"]["type"], "overloaded_error");
        assert_eq!(same_messages["error"]["message"], "Overloaded");

        let with_text = br#"{"type":"error","content":[{"type":"text","text":"Hi"}],"error":{"type":"api_error","message":"nope"}}"#;
        assert!(
            super::cross_wire_vendor_failure(chat, messages, false, with_text).is_none(),
            "content text stays on the map path"
        );

        let gemini_error = br#"{"error":{"status":"RESOURCE_EXHAUSTED","message":"please wait"}}"#;
        let value: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(chat, gemini, false, gemini_error)
                .expect("gemini error object is not a completion"),
        )
        .expect("json");
        assert_eq!(value["error"]["type"], "RESOURCE_EXHAUSTED");
        assert_eq!(value["error"]["message"], "please wait");
        assert!(value.get("choices").is_none());
        let with_candidates = br#"{"candidates":[{"content":{"parts":[{"text":"Hi"}]}}],"error":{"status":"RESOURCE_EXHAUSTED","message":"please wait"}}"#;
        assert!(
            super::cross_wire_vendor_failure(chat, gemini, false, with_candidates).is_none(),
            "candidates stay on the map path"
        );
        let empty_candidates =
            br#"{"candidates":[],"error":{"status":"RESOURCE_EXHAUSTED","message":"please wait"}}"#;
        let value: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(chat, gemini, false, empty_candidates)
                .expect("empty candidates are not completion text"),
        )
        .expect("json");
        assert_eq!(value["error"]["message"], "please wait");
        let prompt_only = br#"{"promptFeedback":{"blockReason":"SAFETY"}}"#;
        let text = String::from_utf8(
            super::cross_wire_vendor_failure(chat, gemini, false, prompt_only)
                .expect("blockReason without an error object is still a failure")
                .to_vec(),
        )
        .expect("utf8");
        assert!(text.contains("SAFETY"), "{text}");
        let same_gemini: serde_json::Value = serde_json::from_slice(
            &super::cross_wire_vendor_failure(gemini, gemini, false, gemini_error)
                .expect("same-wire gemini error"),
        )
        .expect("json");
        assert_eq!(same_gemini["error"]["status"], "RESOURCE_EXHAUSTED");
        assert_eq!(same_gemini["error"]["message"], "please wait");

        let text = String::from_utf8(
            super::cross_wire_vendor_failure(chat, messages, true, messages_error)
                .expect("stream framing")
                .to_vec(),
        )
        .expect("utf8");
        assert!(text.starts_with("event: error\n"), "{text}");
        assert!(text.contains("overloaded_error"), "{text}");
        assert!(!text.contains("[DONE]"), "{text}");
    }

    /// Empty arrays were tested. Empty strings inside a non-empty array
    /// were not, and neither was a safety block that has no `error` object.
    #[test]
    fn disguised_vendor_success_is_still_a_failure() {
        let chat = wiremux_auth::Wire::ChatCompletions;
        let gemini = wiremux_auth::Wire::Gemini;
        let messages = wiremux_auth::Wire::Messages;

        let chat_cases = [
            (
                "empty choice text",
                &br#"{"choices":[{"message":{"role":"assistant","content":""},"finish_reason":"stop"}],"error":{"message":"Provider returned error","code":502}}"#[..],
                Some("502: Provider returned error"),
            ),
            (
                "null content",
                &br#"{"choices":[{"message":{"role":"assistant","content":null}}],"error":{"message":"Provider returned error","code":502}}"#[..],
                Some("502: Provider returned error"),
            ),
            (
                "empty text part",
                &br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"text","text":""}]}}],"error":{"message":"Provider returned error","code":502}}"#[..],
                Some("502: Provider returned error"),
            ),
            (
                "empty refusal and empty tools",
                &br#"{"choices":[{"message":{"role":"assistant","content":"","refusal":"","tool_calls":[]}}],"error":{"message":"Provider returned error","code":502}}"#[..],
                Some("502: Provider returned error"),
            ),
            (
                "choice text wins",
                &br#"{"choices":[{"message":{"role":"assistant","content":"Hi"}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
            (
                "whitespace is still text",
                &br#"{"choices":[{"message":{"role":"assistant","content":" "}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
            (
                "refusal wins",
                &br#"{"choices":[{"message":{"role":"assistant","content":"","refusal":"no"}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
            (
                "tool call wins",
                &br#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"ping","arguments":"{}"}}]}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
            (
                "legacy function_call wins",
                &br#"{"choices":[{"message":{"role":"assistant","content":"","function_call":{"name":"ping","arguments":"{}"}}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
            (
                "reasoning wins",
                &br#"{"choices":[{"message":{"role":"assistant","content":"","reasoning_content":"because"}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
            (
                "audio wins",
                &br#"{"choices":[{"message":{"role":"assistant","content":null,"audio":{"data":"aGk=","transcript":""}}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
            (
                "empty audio is not a completion",
                &br#"{"choices":[{"message":{"role":"assistant","content":null,"audio":{"data":""}}}],"error":{"message":"Provider returned error","code":502}}"#[..],
                Some("502: Provider returned error"),
            ),
            (
                "image part wins",
                &br#"{"choices":[{"message":{"content":[{"type":"image_url","image_url":{"url":"https://example.test/a.png"}}]}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
            (
                "text part wins",
                &br#"{"choices":[{"message":{"content":[{"type":"text","text":"Hi"}]}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
            (
                "one real choice wins",
                &br#"{"choices":[{"message":{"content":""}},{"message":{"content":"Hi"}}],"error":{"message":"please wait"}}"#[..],
                None,
            ),
        ];
        for (name, body, detail) in chat_cases {
            assert_eq!(
                super::chat_complete_vendor_failure(chat, body).as_deref(),
                detail,
                "{name}"
            );
            let mapped = super::cross_wire_vendor_failure(messages, chat, false, body);
            if let Some(detail) = detail {
                let text = String::from_utf8(mapped.expect(name).to_vec()).expect("utf8");
                let message = detail
                    .rsplit_once(": ")
                    .map(|(_, msg)| msg)
                    .unwrap_or(detail);
                assert!(text.contains(message), "{name}: {text}");
            } else {
                assert!(mapped.is_none(), "{name} must stay on the map path");
            }
        }

        let gemini_cases = [
            (
                "empty gemini part",
                &br#"{"candidates":[{"content":{"parts":[{"text":""}]}}],"error":{"message":"blocked"}}"#[..],
                Some("blocked"),
            ),
            (
                "missing parts",
                &br#"{"candidates":[{"content":{}}],"error":{"message":"blocked"}}"#[..],
                Some("blocked"),
            ),
            (
                "candidate text wins",
                &br#"{"candidates":[{"content":{"parts":[{"text":"Hi"}]}}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "function call wins",
                &br#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"ping","args":{}}}]}}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "inline data wins",
                &br#"{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png","data":"aGk="}}]}}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "file data wins",
                &br#"{"candidates":[{"content":{"parts":[{"fileData":{"mimeType":"text/plain","fileUri":"https://example.test/a"}}]}}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "executable code wins",
                &br#"{"candidates":[{"content":{"parts":[{"executableCode":{"language":"PYTHON","code":"print(1)"}}]}}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "code result wins",
                &br#"{"candidates":[{"content":{"parts":[{"codeExecutionResult":{"outcome":"OUTCOME_OK","output":"1"}}]}}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "function response wins",
                &br#"{"candidates":[{"content":{"parts":[{"functionResponse":{"name":"ping","response":{"ok":true}}}]}}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "tool call part wins",
                &br#"{"candidates":[{"content":{"parts":[{"toolCall":{"name":"ping"}}]}}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "tool response wins",
                &br#"{"candidates":[{"content":{"parts":[{"toolResponse":{"name":"ping"}}]}}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "empty function call does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"functionCall":{}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "empty inline data does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"inlineData":{}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "mime-only inline data does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png"}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "empty file data does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"fileData":{}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "mime-only file data does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"fileData":{"mimeType":"text/plain"}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "empty executable code does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"executableCode":{}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "empty code result does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"codeExecutionResult":{}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "empty function response does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"functionResponse":{}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "empty tool call does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"toolCall":{}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "empty tool response does not hide the error",
                &br#"{"candidates":[{"content":{"parts":[{"toolResponse":{}}]}}],"error":{"message":"backend failed"}}"#[..],
                Some("backend failed"),
            ),
            (
                "finish message wins",
                &br#"{"candidates":[{"content":{"parts":[{"text":""}]},"finishMessage":"blocked by safety"}],"error":{"message":"blocked"}}"#[..],
                None,
            ),
            (
                "safety block with no candidates",
                &br#"{"promptFeedback":{"blockReason":"SAFETY"}}"#[..],
                Some("SAFETY"),
            ),
            (
                "safety block with empty candidates",
                &br#"{"promptFeedback":{"blockReason":"SAFETY"},"candidates":[]}"#[..],
                Some("SAFETY"),
            ),
            (
                "safety block with null candidates",
                &br#"{"promptFeedback":{"blockReason":"SAFETY"},"candidates":null}"#[..],
                Some("SAFETY"),
            ),
            (
                "safety block keeps the message",
                &br#"{"promptFeedback":{"blockReason":"SAFETY","blockReasonMessage":"The prompt was blocked."},"candidates":[]}"#[..],
                Some("SAFETY: The prompt was blocked."),
            ),
            (
                "empty error object keeps the block reason",
                &br#"{"promptFeedback":{"blockReason":"SAFETY"},"candidates":[],"error":{}}"#[..],
                Some("SAFETY"),
            ),
            (
                "empty block reason is not a block",
                &br#"{"promptFeedback":{"blockReason":""},"candidates":[]}"#[..],
                None,
            ),
            (
                "blank block reason is not a block",
                &br#"{"promptFeedback":{"blockReason":"  "},"candidates":[]}"#[..],
                None,
            ),
            (
                "padded block reason keeps the token",
                &br#"{"promptFeedback":{"blockReason":" SAFETY "},"candidates":[]}"#[..],
                Some("SAFETY"),
            ),
            (
                "candidates keep the body",
                &br#"{"candidates":[{"content":{"parts":[{"text":"Hi"}]}}],"promptFeedback":{"blockReason":"SAFETY"}}"#[..],
                None,
            ),
            (
                "empty part with a block and no error stays",
                &br#"{"candidates":[{"content":{"parts":[{"text":""}]}}],"promptFeedback":{"blockReason":"SAFETY"}}"#[..],
                None,
            ),
            (
                "empty part with an error object fails",
                &br#"{"candidates":[{"content":{"parts":[{"text":""}]}}],"promptFeedback":{"blockReason":"SAFETY"},"error":{"message":"blocked"}}"#[..],
                Some("blocked"),
            ),
        ];
        for (name, body, detail) in gemini_cases {
            assert_eq!(
                super::gemini_complete_vendor_failure(gemini, body).as_deref(),
                detail,
                "{name}"
            );
            let mapped = super::cross_wire_vendor_failure(chat, gemini, false, body);
            if let Some(detail) = detail {
                let text = String::from_utf8(mapped.expect(name).to_vec()).expect("utf8");
                let needle = detail.split(": ").next().unwrap_or(detail);
                assert!(text.contains(needle), "{name}: {text}");
            } else {
                assert!(mapped.is_none(), "{name} must stay on the map path");
            }
        }

        let tool_shell = br#"{"content":[{"type":"tool_use"}],"error":{"message":"overloaded"}}"#;
        assert_eq!(
            super::messages_complete_vendor_failure(messages, tool_shell).as_deref(),
            Some("overloaded"),
            "an empty tool_use must not hide the error"
        );
        let image_shell = br#"{"content":[{"type":"image"}],"error":{"message":"overloaded"}}"#;
        assert_eq!(
            super::messages_complete_vendor_failure(messages, image_shell).as_deref(),
            Some("overloaded"),
            "an empty image must not hide the error"
        );
        let named_tool = br#"{"content":[{"type":"tool_use","id":"toolu_1","name":"ping","input":{}}],"error":{"message":"overloaded"}}"#;
        assert!(
            super::messages_complete_vendor_failure(messages, named_tool).is_none(),
            "a named tool_use stays a completion"
        );
        let file_doc = br#"{"content":[{"type":"document","source":{"type":"file","file_id":"file_abc"}}],"error":{"message":"overloaded"}}"#;
        assert!(
            super::messages_complete_vendor_failure(messages, file_doc).is_none(),
            "a file document stays a completion"
        );
        let converse_shell = br#"{"output":{"message":{"content":[{"toolUse":{}}]}},"error":{"message":"backend failed","type":"server_error"}}"#;
        assert_eq!(
            super::converse_complete_vendor_failure(wiremux_auth::Wire::Converse, converse_shell)
                .as_deref(),
            Some("server_error: backend failed"),
            "an empty toolUse must not hide the error"
        );
        let converse_text = br#"{"output":{"message":{"content":[{"text":"Hi"}]}},"stopReason":"end_turn","error":{"message":"backend failed"}}"#;
        assert!(
            super::converse_complete_vendor_failure(wiremux_auth::Wire::Converse, converse_text)
                .is_none(),
            "converse text stays a completion"
        );
        let same = super::cross_wire_vendor_failure(
            gemini,
            gemini,
            false,
            br#"{"promptFeedback":{"blockReason":"SAFETY"},"candidates":[]}"#,
        )
        .expect("same-wire safety block is still a failure");
        let text = String::from_utf8(same.to_vec()).expect("utf8");
        assert!(text.contains("SAFETY"), "{text}");
    }

    /// An empty text or thinking block is not a completion. A real
    /// string, a typed citation, or a signature still is.
    #[test]
    fn messages_empty_text_is_a_vendor_failure() {
        let messages = wiremux_auth::Wire::Messages;
        let chat = wiremux_auth::Wire::ChatCompletions;
        let empty_text = br#"{"type":"error","content":[{"type":"text","text":""}],"error":{"type":"api_error","message":"nope"}}"#;
        let cases: &[(&str, &[u8], Option<&str>)] = &[
            ("empty text", empty_text, Some("api_error: nope")),
            (
                "empty thinking",
                br#"{"content":[{"type":"thinking","thinking":""}],"error":{"message":"please wait"}}"#,
                Some("please wait"),
            ),
            (
                "text beside an error",
                br#"{"type":"error","content":[{"type":"text","text":"Hi"}],"error":{"type":"api_error","message":"nope"}}"#,
                None,
            ),
            (
                "empty text plus a citation",
                br#"{"type":"error","content":[{"type":"text","text":"","citations":[{"type":"web_search_result_location","url":"https://example.test"}]}],"error":{"type":"api_error","message":"nope"}}"#,
                None,
            ),
            (
                "thinking signature",
                br#"{"content":[{"type":"thinking","thinking":"","signature":"sig"}],"error":{"message":"please wait"}}"#,
                None,
            ),
        ];
        for (name, body, detail) in cases {
            assert_eq!(
                super::messages_complete_vendor_failure(messages, body).as_deref(),
                *detail,
                "{name}"
            );
        }

        let mapped = String::from_utf8(
            super::cross_wire_vendor_failure(chat, messages, false, empty_text)
                .expect("empty text is a vendor failure")
                .to_vec(),
        )
        .expect("utf8");
        assert!(!mapped.contains("decode upstream"), "{mapped}");
        let value: serde_json::Value = serde_json::from_str(&mapped).expect("json");
        assert_eq!(value["error"]["message"], "nope", "{mapped}");

        let same = String::from_utf8(super::same_wire_passthrough_bytes(messages, empty_text))
            .expect("utf8");
        assert!(same.contains("event: error"), "{same}");
        assert!(same.contains("nope"), "{same}");
        assert!(!same.contains(super::INCOMPLETE_STREAM_MESSAGE), "{same}");
    }

    /// An output array with no text, refusal, audio, or named tool call
    /// is not a completion. The vendor message stays on the dest error.
    #[test]
    fn responses_output_shell_is_a_vendor_failure() {
        let responses = wiremux_auth::Wire::Responses;
        let chat = wiremux_auth::Wire::ChatCompletions;
        let shells = [
            (
                "message shell",
                &br#"{"status":"failed","output":[{"type":"message"}],"error":{"message":"please wait"}}"#[..],
                "please wait",
            ),
            (
                "empty content array",
                &br#"{"id":"resp_1","object":"response","status":"failed","error":{"code":"server_error","message":"please wait"},"output":[{"id":"msg_1","type":"message","status":"incomplete","role":"assistant","content":[]}]}"#[..],
                "server_error: please wait",
            ),
            (
                "empty output_text",
                &br#"{"status":"failed","output":[{"type":"message","content":[{"type":"output_text","text":""}]}],"error":{"message":"please wait"}}"#[..],
                "please wait",
            ),
            (
                "empty audio shell",
                &br#"{"status":"failed","output":[{"type":"output_audio"}],"error":{"message":"please wait"}}"#[..],
                "please wait",
            ),
            (
                "last_error on a message shell",
                &br#"{"status":"failed","output":[{"type":"message"}],"last_error":{"code":"server_error","message":"please wait"}}"#[..],
                "server_error: please wait",
            ),
            (
                "empty encrypted reasoning",
                &br#"{"status":"failed","output":[{"type":"reasoning","encrypted_content":""}],"error":{"message":"please wait"}}"#[..],
                "please wait",
            ),
            (
                "hosted type shell",
                &br#"{"status":"failed","output":[{"type":"web_search_call"}],"error":{"message":"please wait"}}"#[..],
                "please wait",
            ),
        ];
        for (name, body, detail) in shells {
            assert_eq!(
                super::responses_complete_vendor_failure(responses, body).as_deref(),
                Some(detail),
                "{name}"
            );
            let text = String::from_utf8(
                super::cross_wire_vendor_failure(chat, responses, false, body)
                    .expect(name)
                    .to_vec(),
            )
            .expect("utf8");
            assert!(text.contains("please wait"), "{name}: {text}");
            assert!(!text.contains("decode upstream"), "{name}: {text}");
            let value: serde_json::Value = serde_json::from_str(&text).expect("json");
            assert_eq!(value["error"]["message"], "please wait", "{name}: {text}");
        }

        let kept = [
            (
                "encrypted reasoning",
                &br#"{"status":"failed","output":[{"type":"reasoning","id":"rs_1","encrypted_content":"enc-xyz"}],"error":{"message":"please wait"}}"#[..],
            ),
            (
                "reasoning text",
                &br#"{"status":"failed","output":[{"type":"reasoning","content":[{"type":"reasoning_text","text":"plan"}]}],"error":{"message":"please wait"}}"#[..],
            ),
            (
                "hosted search",
                &br#"{"status":"completed","output":[{"type":"web_search_call","id":"ws_1","action":{"query":"scores"}}],"error":{"message":"please wait"}}"#[..],
            ),
            (
                "output text",
                &br#"{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"Hi"}]}],"error":{"message":"please wait"}}"#[..],
            ),
        ];
        for (name, body) in kept {
            assert!(
                super::responses_complete_vendor_failure(responses, body).is_none(),
                "{name} stays a completion"
            );
        }

        let shell =
            br#"{"status":"failed","output":[{"type":"message"}],"error":{"message":"please wait"}}"#;
        let streamed = String::from_utf8(
            super::cross_wire_vendor_failure(chat, responses, true, shell)
                .expect("stream shell is an error")
                .to_vec(),
        )
        .expect("utf8");
        assert!(streamed.starts_with("event: error\n"), "{streamed}");
        assert!(streamed.contains("please wait"), "{streamed}");
        assert!(!streamed.contains("[DONE]"), "{streamed}");

        let failed_text = b"data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hi\"}]}],\"error\":{\"code\":\"server_error\",\"message\":\"please wait\"}}}\n\n";
        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"resp\"\nwire = \"responses\"\n")
                .expect("profile");
        let mapped = super::map_sse_bytes(responses, responses, &profile, "gpt-4o", failed_text);
        let mapped_text = String::from_utf8(mapped).expect("utf8");
        assert!(
            mapped_text.contains("please wait"),
            "stream map must return the vendor message"
        );
        assert!(
            !mapped_text.contains("Hi"),
            "stream map must not forward the dropped message text"
        );

        let delta_then_failed = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"kept\"}\n\n",
            "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hi\"}]}],\"error\":{\"code\":\"server_error\",\"message\":\"please wait\"}}}\n\n",
        );
        let passed = String::from_utf8(super::same_wire_passthrough_bytes(
            responses,
            delta_then_failed.as_bytes(),
        ))
        .expect("utf8");
        assert!(
            passed.contains("kept"),
            "same-wire must keep an earlier delta in the read"
        );
        assert!(
            passed.contains("please wait"),
            "same-wire must return the vendor message"
        );
        assert!(
            !passed.contains("Hi"),
            "same-wire must not forward the dropped message text"
        );

        let eof = "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"output\":[{\"type\":\"function_call\",\"name\":\"lookup\",\"arguments\":\"{}\"}],\"error\":{\"code\":\"server_error\",\"message\":\"please wait\"}}}";
        let flushed = String::from_utf8(super::same_wire_passthrough_bytes(
            responses,
            eof.as_bytes(),
        ))
        .expect("utf8");
        assert!(
            flushed.contains("please wait"),
            "eof flush must return the vendor message"
        );
        assert!(
            !flushed.contains("lookup"),
            "eof flush must not forward the dropped tool call"
        );

        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"resp\"\nwire = \"responses\"\n")
                .expect("profile");
        let mut gate = super::SameWireGate::new(responses, profile);
        let mut split = Vec::new();
        let push_gate = |gate: &mut super::SameWireGate, chunk: &str, out: &mut Vec<u8>| match gate
            .push(chunk.as_bytes())
        {
            Ok(super::SameWirePush::Hold) => {}
            Ok(super::SameWirePush::Forward(bytes)) => out.extend(bytes),
            Err(msg) => out.extend(super::dest_error_bytes(responses, msg)),
        };
        push_gate(
            &mut gate,
            concat!(
                "event: response.output_text.delta\n",
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"kept\"}\n\n",
                "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"output\":[{\"type\":\"output_audio\",\"data\":\"SUQz\"}]"
            ),
            &mut split,
        );
        let midway = String::from_utf8(split.clone()).expect("utf8");
        assert!(
            midway.contains("kept"),
            "a closed delta before a split failed frame must be sent"
        );
        assert!(
            !midway.contains("SUQz"),
            "an open failed frame must not be forwarded"
        );
        push_gate(
            &mut gate,
            ",\"error\":{\"code\":\"server_error\",\"message\":\"please wait\"}}}\n\n",
            &mut split,
        );
        match gate.finish() {
            super::SameWireEnd::Done { tail } => split.extend(tail),
            super::SameWireEnd::Replace { message } => {
                split.extend(super::dest_error_bytes(responses, message));
            }
            super::SameWireEnd::Append { tail, message } => {
                split.extend(tail);
                split.extend(super::dest_error_bytes(responses, message));
            }
            super::SameWireEnd::Promote { bytes } => split.extend(bytes),
        }
        let split_text = String::from_utf8(split).expect("utf8");
        assert!(
            split_text.contains("please wait"),
            "the closed failed frame must become the vendor message"
        );
        assert!(
            !split_text.contains("SUQz"),
            "the split failed frame must not forward audio"
        );

        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"resp\"\nwire = \"responses\"\n")
                .expect("profile");
        let mut gate = super::SameWireGate::new(responses, profile);
        let mut done_bytes = Vec::new();
        let push_gate = |gate: &mut super::SameWireGate, chunk: &str, out: &mut Vec<u8>| match gate
            .push(chunk.as_bytes())
        {
            Ok(super::SameWirePush::Hold) => {}
            Ok(super::SameWirePush::Forward(bytes)) => out.extend(bytes),
            Err(msg) => out.extend(super::dest_error_bytes(responses, msg)),
        };
        push_gate(
            &mut gate,
            "event: error\ndata: {\"type\":\"error\",\"message\":\"please wait\"}\n\ndata: [DO",
            &mut done_bytes,
        );
        push_gate(&mut gate, "NE]\n\n", &mut done_bytes);
        match gate.finish() {
            super::SameWireEnd::Done { tail } => done_bytes.extend(tail),
            super::SameWireEnd::Replace { message } => {
                done_bytes.extend(super::dest_error_bytes(responses, message));
            }
            super::SameWireEnd::Append { tail, message } => {
                done_bytes.extend(tail);
                done_bytes.extend(super::dest_error_bytes(responses, message));
            }
            super::SameWireEnd::Promote { bytes } => done_bytes.extend(bytes),
        }
        let done_text = String::from_utf8(done_bytes).expect("utf8");
        assert!(
            done_text.contains("please wait"),
            "a responses error frame must stay"
        );
        assert!(
            !done_text.contains("[DONE]"),
            "a split DONE after a responses error must not be forwarded"
        );

        let profile =
            crate::parse_profile_str("schema_version = 1\nid = \"resp\"\nwire = \"responses\"\n")
                .expect("profile");
        let mut gate = super::SameWireGate::new(responses, profile);
        let mut tail_bytes = Vec::new();
        push_gate(
            &mut gate,
            "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hi\"}]}],\"error\":{\"message\":\"please wait\"}}}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"later\"}",
            &mut tail_bytes,
        );
        match gate.finish() {
            super::SameWireEnd::Done { tail } => tail_bytes.extend(tail),
            super::SameWireEnd::Replace { message } => {
                tail_bytes.extend(super::dest_error_bytes(responses, message));
            }
            super::SameWireEnd::Append { tail, message } => {
                tail_bytes.extend(tail);
                tail_bytes.extend(super::dest_error_bytes(responses, message));
            }
            super::SameWireEnd::Promote { bytes } => tail_bytes.extend(bytes),
        }
        let tail_text = String::from_utf8(tail_bytes).expect("utf8");
        assert!(
            tail_text.contains("please wait"),
            "the failed frame must become the vendor message"
        );
        assert!(
            !tail_text.contains("later"),
            "bytes after response.failed must not be forwarded"
        );
        assert!(
            !tail_text.contains("Hi"),
            "the dropped message text must not be forwarded"
        );

        let same = super::same_wire_passthrough_bytes(responses, shell);
        let text = String::from_utf8(same).expect("utf8");
        assert!(text.contains("event: error\n"), "{text}");
        assert!(text.contains("please wait"), "{text}");
        assert!(!text.contains("\"type\":\"message\""), "{text}");
        assert!(!text.contains(super::INCOMPLETE_STREAM_MESSAGE), "{text}");
    }
}
