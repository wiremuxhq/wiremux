//! Google Cloud TokenProvider.
//!
//! Accepts `service_account` (a missing `type` counts as that),
//! `authorized_user`, `external_account`, and
//! `impersonated_service_account`. Any other type fails and the error
//! contains that type. An `executable` credential source fails closed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tokio::sync::RwLock;

use crate::TokenProvider;
use crate::error::AuthError;
use crate::helpers::{
    InFlight, MAX_CREDS_BYTES, UrlAllow, duration_from_expires_in_secs, get_with_headers,
    lead_or_follow, oauth_http_client, parse_rfc3339, post_form_url, post_json_bearer,
    redact_url_origin, vendor_rejected_summary,
};

const DEFAULT_LIFETIME_SECS: u64 = 3600;
const DEFAULT_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const DEFAULT_STS_TOKEN_URL: &str = "https://sts.googleapis.com/v1/token";
const JWT_BEARER: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const REFRESH_TOKEN: &str = "refresh_token";
const ADC_FILE: &str = "application_default_credentials.json";

struct CachedToken {
    access_token: String,
    acquired_at: Instant,
    lifetime: Duration,
}

impl CachedToken {
    fn needs_refresh(&self) -> bool {
        self.acquired_at.elapsed() >= self.lifetime.mul_f64(0.8)
    }
}

/// GCP access tokens from a service-account key or an ADC file.
///
/// Accepts `service_account` (including a missing `type`), `authorized_user`,
/// `external_account`, and `impersonated_service_account`.
/// Any other type fails and the error contains that type.
/// An `executable` credential source fails closed.
#[derive(Clone)]
pub struct GcpTokenProvider {
    inner: Arc<Inner>,
}

enum GcpGrant {
    ServiceAccount {
        client_email: String,
        private_key_pem: String,
        scope: String,
        token_uri: String,
    },
    AuthorizedUser {
        client_id: String,
        client_secret: String,
        refresh_token: String,
        quota_project_id: Option<String>,
        token_uri: String,
    },
    ExternalAccount {
        audience: String,
        subject_token_type: String,
        credential_source: CredentialSource,
        impersonation_url: Option<String>,
        delegates: Vec<String>,
        scopes: Vec<String>,
        quota_project_id: Option<String>,
        token_url: String,
    },
    ImpersonatedServiceAccount {
        source: Box<GcpGrant>,
        impersonation_url: String,
        delegates: Vec<String>,
        scopes: Vec<String>,
        quota_project_id: Option<String>,
    },
}

enum CredentialSource {
    File {
        path: PathBuf,
        format: SubjectFormat,
    },
    Url {
        url: String,
        headers: Vec<(String, String)>,
        format: SubjectFormat,
    },
}

enum SubjectFormat {
    Text,
    Json { field: String },
}

struct Inner {
    grant: GcpGrant,
    http: reqwest::Client,
    force_refresh: AtomicBool,
    state: RwLock<Option<CachedToken>>,
    inflight: InFlight,
}

impl std::fmt::Debug for GcpTokenProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut dbg = f.debug_struct("GcpTokenProvider");
        match &self.inner.grant {
            GcpGrant::ServiceAccount {
                client_email,
                token_uri,
                ..
            } => {
                dbg.field("grant", &"service_account")
                    .field("client_email", client_email)
                    .field("private_key", &"[REDACTED]")
                    .field("token_uri", &redact_url_origin(token_uri));
            }
            GcpGrant::AuthorizedUser {
                client_id,
                quota_project_id,
                token_uri,
                ..
            } => {
                dbg.field("grant", &"authorized_user")
                    .field("client_id", client_id)
                    .field("client_secret", &"[REDACTED]")
                    .field("refresh_token", &"[REDACTED]")
                    .field("token_uri", &redact_url_origin(token_uri));
                if let Some(quota) = quota_project_id {
                    dbg.field("quota_project_id", quota);
                }
            }
            GcpGrant::ExternalAccount {
                audience,
                quota_project_id,
                ..
            } => {
                dbg.field("grant", &"external_account")
                    .field("audience", audience)
                    .field("subject_token", &"[REDACTED]");
                if let Some(quota) = quota_project_id {
                    dbg.field("quota_project_id", quota);
                }
            }
            GcpGrant::ImpersonatedServiceAccount {
                quota_project_id, ..
            } => {
                dbg.field("grant", &"impersonated_service_account")
                    .field("source_secret", &"[REDACTED]");
                if let Some(quota) = quota_project_id {
                    dbg.field("quota_project_id", quota);
                }
            }
        }
        dbg.finish()
    }
}

#[derive(Debug, Deserialize)]
struct AdcFile {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    client_email: Option<String>,
    #[serde(default)]
    private_key: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    token_uri: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    quota_project_id: Option<String>,
    #[serde(default)]
    audience: Option<String>,
    #[serde(default)]
    subject_token_type: Option<String>,
    #[serde(default)]
    token_url: Option<String>,
    #[serde(default)]
    credential_source: Option<serde_json::Value>,
    #[serde(default)]
    service_account_impersonation_url: Option<String>,
    #[serde(default)]
    scopes: Option<ScopesField>,
    #[serde(default)]
    source_credentials: Option<serde_json::Value>,
    #[serde(default)]
    delegates: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ScopesField {
    One(String),
    Many(Vec<String>),
}

/// Well-known `gcloud` ADC path (`CLOUDSDK_CONFIG`, else `~/.config/gcloud`).
pub fn default_adc_path() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CLOUDSDK_CONFIG")
        && !dir.trim().is_empty()
    {
        return Some(PathBuf::from(dir).join(ADC_FILE));
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA")
        && !appdata.is_empty()
    {
        return Some(PathBuf::from(appdata).join("gcloud").join(ADC_FILE));
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    if home.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("gcloud")
            .join(ADC_FILE),
    )
}

impl GcpTokenProvider {
    /// Build from a service-account key or ADC JSON file.
    pub fn from_key_file(path: impl AsRef<Path>) -> Result<Self, AuthError> {
        let path = path.as_ref();
        let meta =
            std::fs::metadata(path).map_err(|e| AuthError::io(Some(path.to_path_buf()), e))?;
        if meta.len() > MAX_CREDS_BYTES {
            return Err(AuthError::TokenProvider(format!(
                "GCP key file too large ({} bytes)",
                meta.len()
            )));
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| AuthError::io(Some(path.to_path_buf()), e))?;
        Self::from_key(&text)
    }

    /// ADC `quota_project_id` for `authorized_user`, `external_account`,
    /// and `impersonated_service_account`. `service_account` is `None`.
    #[must_use]
    pub fn quota_project_id(&self) -> Option<&str> {
        quota_of(&self.inner.grant)
    }

    /// Build from service-account JSON or ADC JSON.
    pub fn from_key(json: &str) -> Result<Self, AuthError> {
        let file: AdcFile = serde_json::from_str(json)
            .map_err(|e| AuthError::TokenProvider(format!("GCP credentials: {e}")))?;
        let grant = grant_from_adc(file)?;
        Ok(Self {
            inner: Arc::new(Inner {
                grant,
                http: oauth_http_client()?,
                force_refresh: AtomicBool::new(false),
                state: RwLock::new(None),
                inflight: InFlight::new(),
            }),
        })
    }

    fn signed_jwt(grant: &GcpGrant) -> Result<String, AuthError> {
        let GcpGrant::ServiceAccount {
            client_email,
            private_key_pem,
            scope,
            token_uri,
        } = grant
        else {
            return Err(AuthError::TokenProvider(
                "GCP authorized_user has no JWT key".into(),
            ));
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let claims = GcpJwtClaims {
            iss: client_email.clone(),
            sub: client_email.clone(),
            aud: token_uri.clone(),
            iat: now,
            exp: now + 3600,
            scope: scope.clone(),
        };
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.typ = Some("JWT".into());
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(private_key_pem.as_bytes())
            .map_err(|e| AuthError::TokenProvider(format!("GCP private_key PEM: {e}")))?;
        jsonwebtoken::encode(&header, &claims, &key)
            .map_err(|e| AuthError::TokenProvider(format!("GCP JWT sign: {e}")))
    }

    async fn refresh(&self, force: bool) -> Result<String, AuthError> {
        {
            let state = self.inner.state.read().await;
            if !force
                && let Some(tok) = state.as_ref()
                && !tok.needs_refresh()
            {
                return Ok(tok.access_token.clone());
            }
        }
        let parsed = exchange(&self.inner.http, &self.inner.grant).await?;
        if parsed.access_token.trim().is_empty() {
            return Err(AuthError::EmptyWriteRefused);
        }
        let lifetime =
            duration_from_expires_in_secs(parsed.expires_in.unwrap_or(DEFAULT_LIFETIME_SECS));
        let token = parsed.access_token.clone();
        *self.inner.state.write().await = Some(CachedToken {
            access_token: parsed.access_token,
            acquired_at: Instant::now(),
            lifetime,
        });
        Ok(token)
    }
}

#[derive(serde::Serialize)]
struct GcpJwtClaims {
    iss: String,
    sub: String,
    aud: String,
    iat: u64,
    exp: u64,
    scope: String,
}

struct ParsedGcpToken {
    access_token: String,
    expires_in: Option<u64>,
}

fn grant_from_adc(file: AdcFile) -> Result<GcpGrant, AuthError> {
    let token_uri =
        nonempty(file.token_uri.clone()).unwrap_or_else(|| DEFAULT_TOKEN_URI.to_string());
    let kind = file.kind.as_deref().unwrap_or("").trim();
    match kind {
        "authorized_user" => {
            let client_id = file.client_id.unwrap_or_default();
            let client_secret = file.client_secret.unwrap_or_default();
            let refresh_token = file.refresh_token.unwrap_or_default();
            if client_id.trim().is_empty() {
                return Err(AuthError::MissingField("GCP client_id".into()));
            }
            if client_secret.trim().is_empty() {
                return Err(AuthError::MissingField("GCP client_secret".into()));
            }
            if refresh_token.trim().is_empty() {
                return Err(AuthError::MissingField("GCP refresh_token".into()));
            }
            Ok(GcpGrant::AuthorizedUser {
                client_id,
                client_secret,
                refresh_token,
                quota_project_id: nonempty(file.quota_project_id),
                token_uri,
            })
        }
        "service_account" | "" => {
            let client_email = file.client_email.unwrap_or_default();
            let private_key = file.private_key.unwrap_or_default();
            if client_email.trim().is_empty() {
                return Err(AuthError::MissingField("GCP client_email".into()));
            }
            if private_key.trim().is_empty() {
                return Err(AuthError::MissingField("GCP private_key".into()));
            }
            let scope = file
                .scope
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_SCOPE.to_string());
            Ok(GcpGrant::ServiceAccount {
                client_email,
                private_key_pem: private_key,
                scope,
                token_uri,
            })
        }
        "external_account" => external_grant(file),
        "impersonated_service_account" => impersonated_grant(file),
        other => Err(AuthError::TokenProvider(format!(
            "GCP ADC type `{other}` is not supported (service_account, authorized_user, external_account, or impersonated_service_account)"
        ))),
    }
}

fn external_grant(file: AdcFile) -> Result<GcpGrant, AuthError> {
    let audience = required(file.audience, "GCP audience")?;
    let subject_token_type = required(file.subject_token_type, "GCP subject_token_type")?;
    let source = file
        .credential_source
        .ok_or_else(|| AuthError::MissingField("GCP credential_source".into()))?;
    let credential_source = parse_credential_source(&source)?;
    let token_url = nonempty(file.token_url).unwrap_or_else(|| DEFAULT_STS_TOKEN_URL.to_string());
    Ok(GcpGrant::ExternalAccount {
        audience,
        subject_token_type,
        credential_source,
        impersonation_url: nonempty(file.service_account_impersonation_url),
        delegates: clean_delegates(file.delegates),
        scopes: parse_scopes(file.scopes),
        quota_project_id: nonempty(file.quota_project_id),
        token_url,
    })
}

fn impersonated_grant(file: AdcFile) -> Result<GcpGrant, AuthError> {
    let impersonation_url = required(
        file.service_account_impersonation_url,
        "GCP service_account_impersonation_url",
    )?;
    let source_value = file
        .source_credentials
        .ok_or_else(|| AuthError::MissingField("GCP source_credentials".into()))?;
    let kind = source_value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    if !matches!(kind, "" | "service_account" | "authorized_user") {
        return Err(AuthError::TokenProvider(format!(
            "GCP ADC source type `{kind}` is not supported (service_account or authorized_user)"
        )));
    }
    let source_file: AdcFile = serde_json::from_value(source_value)
        .map_err(|e| AuthError::TokenProvider(format!("GCP source_credentials: {e}")))?;
    let source = grant_from_adc(source_file)?;
    if !matches!(
        source,
        GcpGrant::ServiceAccount { .. } | GcpGrant::AuthorizedUser { .. }
    ) {
        return Err(AuthError::TokenProvider(
            "GCP impersonation source must be service_account or authorized_user".into(),
        ));
    }
    let quota_project_id =
        nonempty(file.quota_project_id).or_else(|| quota_of(&source).map(str::to_owned));
    Ok(GcpGrant::ImpersonatedServiceAccount {
        source: Box::new(source),
        impersonation_url,
        delegates: clean_delegates(file.delegates),
        scopes: parse_scopes(file.scopes),
        quota_project_id,
    })
}

fn quota_of(grant: &GcpGrant) -> Option<&str> {
    match grant {
        GcpGrant::AuthorizedUser {
            quota_project_id, ..
        }
        | GcpGrant::ExternalAccount {
            quota_project_id, ..
        }
        | GcpGrant::ImpersonatedServiceAccount {
            quota_project_id, ..
        } => quota_project_id.as_deref(),
        GcpGrant::ServiceAccount { .. } => None,
    }
}

fn required(value: Option<String>, label: &str) -> Result<String, AuthError> {
    nonempty(value).ok_or_else(|| AuthError::MissingField(label.into()))
}

fn nonempty(value: Option<String>) -> Option<String> {
    value
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
}

fn clean_delegates(delegates: Option<Vec<String>>) -> Vec<String> {
    delegates
        .unwrap_or_default()
        .into_iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

fn parse_scopes(scopes: Option<ScopesField>) -> Vec<String> {
    let parsed = match scopes {
        None => Vec::new(),
        Some(ScopesField::One(text)) => text.split_whitespace().map(str::to_string).collect(),
        Some(ScopesField::Many(items)) => items
            .into_iter()
            .map(|item| item.trim().to_string())
            .filter(|item| !item.is_empty())
            .collect(),
    };
    if parsed.is_empty() {
        vec![DEFAULT_SCOPE.to_string()]
    } else {
        parsed
    }
}

fn parse_credential_source(value: &serde_json::Value) -> Result<CredentialSource, AuthError> {
    let Some(obj) = value.as_object() else {
        return Err(AuthError::TokenProvider(
            "GCP credential_source must be an object".into(),
        ));
    };
    // `environment_id` means a signed AWS GetCallerIdentity, not the url body.
    if obj.contains_key("environment_id") {
        return Err(AuthError::TokenProvider(
            "GCP credential_source environment_id is not supported".into(),
        ));
    }
    if obj.contains_key("executable") {
        return Err(AuthError::TokenProvider(
            "GCP credential_source executable is not supported".into(),
        ));
    }
    if obj.contains_key("regional_cred_verification_url") {
        return Err(AuthError::TokenProvider(
            "GCP credential_source regional_cred_verification_url is not supported".into(),
        ));
    }
    if obj.contains_key("region_url") {
        return Err(AuthError::TokenProvider(
            "GCP credential_source region_url is not supported".into(),
        ));
    }
    let format = parse_subject_format(obj.get("format"))?;
    if let Some(path) = obj.get("file") {
        let path = path.as_str().unwrap_or("").trim();
        if path.is_empty() {
            return Err(AuthError::MissingField("GCP credential_source file".into()));
        }
        return Ok(CredentialSource::File {
            path: PathBuf::from(path),
            format,
        });
    }
    if let Some(url) = obj.get("url") {
        let url = url.as_str().unwrap_or("").trim();
        if url.is_empty() {
            return Err(AuthError::MissingField("GCP credential_source url".into()));
        }
        let headers = parse_source_headers(obj.get("headers"))?;
        return Ok(CredentialSource::Url {
            url: url.to_string(),
            headers,
            format,
        });
    }
    Err(AuthError::TokenProvider(
        "GCP credential_source is not a file or url".into(),
    ))
}

fn parse_subject_format(value: Option<&serde_json::Value>) -> Result<SubjectFormat, AuthError> {
    let Some(value) = value else {
        return Ok(SubjectFormat::Text);
    };
    let ty = value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("text")
        .trim();
    match ty {
        "" | "text" => Ok(SubjectFormat::Text),
        "json" => {
            let field = value
                .get("subject_token_field_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            if field.is_empty() {
                return Err(AuthError::MissingField(
                    "GCP subject_token_field_name".into(),
                ));
            }
            Ok(SubjectFormat::Json {
                field: field.to_string(),
            })
        }
        other => Err(AuthError::TokenProvider(format!(
            "GCP credential_source format `{other}` is not supported"
        ))),
    }
}

fn parse_source_headers(
    value: Option<&serde_json::Value>,
) -> Result<Vec<(String, String)>, AuthError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(obj) = value.as_object() else {
        return Err(AuthError::TokenProvider(
            "GCP credential_source headers must be an object".into(),
        ));
    };
    let mut headers = Vec::with_capacity(obj.len());
    for (name, item) in obj {
        let Some(text) = item.as_str() else {
            return Err(AuthError::TokenProvider(
                "GCP credential_source header values must be strings".into(),
            ));
        };
        headers.push((name.clone(), text.to_string()));
    }
    Ok(headers)
}

fn parse_gcp_token(body: &str) -> Result<ParsedGcpToken, AuthError> {
    let doc: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| AuthError::TokenProvider(format!("GCP token: invalid JSON: {e}")))?;
    let access_token = doc
        .get("access_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Err(AuthError::TokenProvider(
            "GCP token response has no access_token".into(),
        ));
    }
    let expires_in = doc.get("expires_in").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    });
    Ok(ParsedGcpToken {
        access_token,
        expires_in,
    })
}

async fn exchange(http: &reqwest::Client, grant: &GcpGrant) -> Result<ParsedGcpToken, AuthError> {
    match grant {
        GcpGrant::ServiceAccount { .. } | GcpGrant::AuthorizedUser { .. } => {
            exchange_direct(http, grant).await
        }
        GcpGrant::ExternalAccount {
            audience,
            subject_token_type,
            credential_source,
            impersonation_url,
            delegates,
            scopes,
            quota_project_id,
            token_url,
        } => {
            let subject = subject_token(http, credential_source).await?;
            let sts = sts_exchange(
                http,
                token_url,
                audience,
                subject_token_type,
                &subject,
                scopes,
                quota_project_id.as_deref(),
            )
            .await?;
            match impersonation_url {
                Some(url) => {
                    impersonate(
                        http,
                        url,
                        &sts.access_token,
                        scopes,
                        delegates,
                        quota_project_id.as_deref(),
                    )
                    .await
                }
                None => Ok(sts),
            }
        }
        GcpGrant::ImpersonatedServiceAccount {
            source,
            impersonation_url,
            delegates,
            scopes,
            quota_project_id,
        } => {
            let source_token = exchange_direct(http, source).await?;
            impersonate(
                http,
                impersonation_url,
                &source_token.access_token,
                scopes,
                delegates,
                quota_project_id.as_deref(),
            )
            .await
        }
    }
}

async fn exchange_direct(
    http: &reqwest::Client,
    grant: &GcpGrant,
) -> Result<ParsedGcpToken, AuthError> {
    match grant {
        GcpGrant::ServiceAccount { token_uri, .. } => {
            let assertion = GcpTokenProvider::signed_jwt(grant)?;
            let form = [
                ("grant_type", JWT_BEARER),
                ("assertion", assertion.as_str()),
            ];
            token_from_form(http, token_uri, &form).await
        }
        GcpGrant::AuthorizedUser {
            client_id,
            client_secret,
            refresh_token,
            token_uri,
            ..
        } => {
            let form = [
                ("grant_type", REFRESH_TOKEN),
                ("client_id", client_id.as_str()),
                ("client_secret", client_secret.as_str()),
                ("refresh_token", refresh_token.as_str()),
            ];
            token_from_form(http, token_uri, &form).await
        }
        GcpGrant::ExternalAccount { .. } | GcpGrant::ImpersonatedServiceAccount { .. } => {
            Err(AuthError::TokenProvider(
                "GCP impersonation source must be service_account or authorized_user".into(),
            ))
        }
    }
}

async fn token_from_form(
    http: &reqwest::Client,
    url: &str,
    form: &[(&str, &str)],
) -> Result<ParsedGcpToken, AuthError> {
    let (status, body) = post_form_url(http, url, form).await?;
    if !(200..300).contains(&status) {
        return Err(AuthError::VendorRejected {
            status,
            summary: vendor_rejected_summary("GCP token request failed", &body, url),
        });
    }
    parse_gcp_token(&body)
}

async fn sts_exchange(
    http: &reqwest::Client,
    token_url: &str,
    audience: &str,
    subject_token_type: &str,
    subject_token: &str,
    scopes: &[String],
    quota_project_id: Option<&str>,
) -> Result<ParsedGcpToken, AuthError> {
    let scope = scopes.join(" ");
    let options = quota_project_id.map(|id| serde_json::json!({ "userProject": id }).to_string());
    let mut form = vec![
        ("grant_type", TOKEN_EXCHANGE),
        ("audience", audience),
        ("requested_token_type", ACCESS_TOKEN_TYPE),
        ("subject_token", subject_token),
        ("subject_token_type", subject_token_type),
        ("scope", scope.as_str()),
    ];
    if let Some(options) = options.as_deref() {
        form.push(("options", options));
    }
    token_from_form(http, token_url, &form).await
}

async fn impersonate(
    http: &reqwest::Client,
    url: &str,
    bearer: &str,
    scopes: &[String],
    delegates: &[String],
    quota_project_id: Option<&str>,
) -> Result<ParsedGcpToken, AuthError> {
    let mut body = serde_json::json!({
        "scope": scopes,
        "lifetime": "3600s",
    });
    if !delegates.is_empty() {
        body["delegates"] = serde_json::json!(delegates);
    }
    let headers: Vec<(&str, &str)> = quota_project_id
        .map(|quota| vec![("x-goog-user-project", quota)])
        .unwrap_or_default();
    let (status, text) = post_json_bearer(http, url, bearer, &headers, &body).await?;
    if !(200..300).contains(&status) {
        return Err(AuthError::VendorRejected {
            status,
            summary: vendor_rejected_summary("GCP impersonation request failed", &text, url),
        });
    }
    parse_impersonation_token(&text)
}

fn parse_impersonation_token(body: &str) -> Result<ParsedGcpToken, AuthError> {
    let doc: serde_json::Value = serde_json::from_str(body).map_err(|e| {
        AuthError::TokenProvider(format!("GCP impersonation response is not JSON: {e}"))
    })?;
    let access_token = doc
        .get("accessToken")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if access_token.is_empty() {
        return Err(AuthError::TokenProvider(
            "GCP impersonation response has no accessToken".into(),
        ));
    }
    let expires_in = match doc
        .get("expireTime")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        Some(text) => Some(lifetime_secs_until(text)),
        None => Some(DEFAULT_LIFETIME_SECS),
    };
    Ok(ParsedGcpToken {
        access_token,
        expires_in,
    })
}

fn lifetime_secs_until(expire_time: &str) -> u64 {
    let Ok(when) = parse_rfc3339(expire_time) else {
        return DEFAULT_LIFETIME_SECS;
    };
    when.duration_since(SystemTime::now())
        .map(|wait| wait.as_secs())
        .unwrap_or(0)
}

async fn subject_token(
    http: &reqwest::Client,
    source: &CredentialSource,
) -> Result<String, AuthError> {
    match source {
        CredentialSource::File { path, format } => {
            let text = read_subject_file(path)?;
            token_from_format(&text, format)
        }
        CredentialSource::Url {
            url,
            headers,
            format,
        } => {
            let header_refs: Vec<(&str, &str)> = headers
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            let (status, body) =
                get_with_headers(http, url, &header_refs, UrlAllow::GcpCredentialSource).await?;
            if !(200..300).contains(&status) {
                return Err(AuthError::VendorRejected {
                    status,
                    summary: vendor_rejected_summary(
                        "GCP credential_source request failed",
                        &body,
                        url,
                    ),
                });
            }
            token_from_format(&body, format)
        }
    }
}

fn read_subject_file(path: &Path) -> Result<String, AuthError> {
    let meta =
        std::fs::metadata(path).map_err(|err| AuthError::io(Some(path.to_path_buf()), err))?;
    if meta.len() > MAX_CREDS_BYTES {
        return Err(AuthError::TokenProvider(format!(
            "GCP credential_source file too large ({} bytes)",
            meta.len()
        )));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|err| AuthError::io(Some(path.to_path_buf()), err))?;
    if text.len() as u64 > MAX_CREDS_BYTES {
        return Err(AuthError::TokenProvider(format!(
            "GCP credential_source file too large ({} bytes)",
            text.len()
        )));
    }
    Ok(text)
}

fn token_from_format(text: &str, format: &SubjectFormat) -> Result<String, AuthError> {
    let token = match format {
        SubjectFormat::Text => text.trim().to_string(),
        SubjectFormat::Json { field } => {
            let doc: serde_json::Value = serde_json::from_str(text).map_err(|err| {
                AuthError::TokenProvider(format!("GCP subject token is not JSON: {err}"))
            })?;
            doc.get(field)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        }
    };
    if token.is_empty() {
        return Err(AuthError::TokenProvider(
            "GCP subject token is empty".into(),
        ));
    }
    Ok(token)
}

impl TokenProvider for GcpTokenProvider {
    fn mark_stale(&self) {
        self.inner.force_refresh.store(true, Ordering::SeqCst);
    }

    async fn get_token(&self) -> Result<String, AuthError> {
        // load() not swap: a concurrent get_token must not see a cleared force
        // flag before the InFlight claim.
        {
            let state = self.inner.state.read().await;
            if !self.inner.force_refresh.load(Ordering::SeqCst)
                && let Some(tok) = state.as_ref()
                && !tok.needs_refresh()
                && !self.inner.inflight.is_busy()
            {
                return Ok(tok.access_token.clone());
            }
        }
        lead_or_follow(&self.inner.inflight, || async {
            let force = self.inner.force_refresh.swap(false, Ordering::SeqCst);
            let result = self.refresh(force).await;
            if result.is_err() && force {
                self.inner.force_refresh.store(true, Ordering::SeqCst);
            }
            result
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    // Test-only PKCS8 RSA key (openssl genpkey). Not a production secret.
    const TEST_PKCS8: &str = "-----BEGIN PRIVATE KEY-----
MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQC8amrIB7iFClhT
MSWHQWnUlrBAL7amaNd1+LS1ja7l8o4LVhviO8i1odLnLKnwqEpDqlSenNwY4Fkx
Zb3y8IKkZ2Iy6wahHyeLNXyC7BJnGX1pm2XVRWnQB5PjGBr1Gm3ySmXf3Pq5iOyQ
NyykJtPT3Lmh7u5Nx4LkF/FLP++NRoWT31MpGHz9I0nWjyWOaDDB2Tu31+fU9p1H
bVN4WT3GAimy3c4yLMZeP6sirEBr7MPPSPcpJSNDSrQcul+wEjPeJzgv0yKYAoZD
gVCrc1eKchV3FzPwO30XBNeTS0Hg0pGb7/JbSpAU9OnyEJVMAB7TMJBqdBEIrCLj
6lEEgen1AgMBAAECggEAAIIL+UrhIKG69pEf3s8IEX/315AY4pu7ZGC7QRbJCYoa
FujyfnsFY8kwXPT0z33fVSTi/2X+3qXQzwUikXT2bXO24BhUfR/fYQcKGiS/hp7Z
EGlfqmYN2GeHfhdYCBx6OM3UqxdkfoMFTJ/RN0SR9LqcA7M9jHRRdwaTj4P8Cd/s
QAftCe7ZNgZU7Mf6F3DV7pgPwfvA0vUADKWuyawCq1Yp+9BHlMn9H39fMchW2bNR
V8Qo5dp+FUEOQM41gcHVHtyelaU/efy/GoHTOCPFgxykR3CdMB1s0ShvbfDUZDia
R03IY3cByHQJ/UDO6SeiY0Hxyycigc0pPjLJNkvldQKBgQDrxb4OKjuxuePFMHiB
G3VhoWVa8i8OhcKD4q7XoBnnItdsjFIGi6l2Mxn+yHFTTwt/6DeiTcw93kUYkG7S
XhqQEb+5Kks1E3SX4YH+s0m0W7skyR4aZZLwar6WnbHk+g+5zdWG4i1zQ+thjiiB
wZAJOTiR81q/alR9iSvmSZkKnwKBgQDMlJTECVfSYhJ1YerKssHud0I9mzYOrTEP
f9NHQvYYq4fVMriPWtUDSrL2D9TEqgx9u7WfCL+XCwnr6qHaMy6yM92m2mWunWNN
HB5y52emd/EdyB5i0FKkPQ2aBWyKDFnOD/UFWLX50UBMK7JG35Eall7JBowBBEic
UP/PD7SW6wKBgQCyhWTV5uaSONWdHolwALGNfh53kX9N+LwDDqYiwKg8WiZRm6IU
MLXcuO7K+0zLrsNfUx6k91FZ2y3oXpx7DyP/yGCqPLr7ckLLKcY7a9e4B+kY/mub
wyNShRDQjJEBdtJndtJiMmoFp/zXPkOvlDeStFAAOwqQe1uEPlQOJ9YIswKBgQCZ
z4f9z6x4n4WTPVgip71Ixd9GpEBDTpFZPtihdkXCjIxmjWjXVwpaHDpq58InTlZv
3cYSWKh7LjB6cADaJasRDg+y1/alDu3O1rpJ15NFRF5C7udxkYDgvIpSZ4uQSvLm
C3dDWswOk/WMjznNMV9OJwoCh+qRBSB2biu2CO/UmwKBgQCrLsCyMAnrB8kPtUUv
gdmsOkF73DglCWe2TXjDGVGkKe81D1SwTD+AphwKuaXCH7go5iWfHBeXZi4ZNhOP
9s6eqEDT3hWzZA9/S1xzz2pWe9J1c/gNztvP/N1oCJ+UExv0lf8cZAJl5KdpZ/GU
c+5RXVheoFNjzJpbLyOIeEEttw==
-----END PRIVATE KEY-----
";

    fn test_key_json(token_uri: &str) -> String {
        serde_json::json!({
            "type": "service_account",
            "client_email": "svc@example.iam.gserviceaccount.com",
            "private_key": TEST_PKCS8,
            "token_uri": token_uri,
        })
        .to_string()
    }

    fn read_http_headers(stream: &mut impl Read) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        loop {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        buf
    }

    fn write_http_json(stream: &mut impl Write, status: u16, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
    }

    fn spawn_http_server(status: u16, body: &str) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let addr = listener.local_addr().expect("local_addr");
        let body = body.to_owned();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let buf = read_http_headers(&mut stream);
            write_http_json(&mut stream, status, &body);
            String::from_utf8_lossy(&buf).into_owned()
        });
        (format!("http://{addr}/token"), handle)
    }

    fn spawn_http_script(responses: &[(u16, &str)]) -> (String, thread::JoinHandle<usize>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let addr = listener.local_addr().expect("local_addr");
        let responses: Vec<(u16, String)> = responses
            .iter()
            .map(|(status, body)| (*status, (*body).to_owned()))
            .collect();
        let handle = thread::spawn(move || {
            let mut served = 0usize;
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().expect("accept");
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let _ = read_http_headers(&mut stream);
                write_http_json(&mut stream, status, &body);
                served += 1;
            }
            served
        });
        (format!("http://{addr}/token"), handle)
    }

    #[tokio::test]
    async fn gcp_jwt_bearer_returns_access_token() {
        let (url, handle) = spawn_http_server(
            200,
            r#"{"access_token":"ya29.gcp","expires_in":3600,"token_type":"Bearer"}"#,
        );
        let p = GcpTokenProvider::from_key(&test_key_json(&url)).expect("from_key");
        assert_eq!(p.get_token().await.expect("token"), "ya29.gcp");
        let req = handle.join().expect("join");
        assert!(
            req.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer")
                || req.contains("grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer"),
            "{req}"
        );
        assert!(req.contains("assertion="), "{req}");
    }

    #[tokio::test]
    async fn gcp_from_key_file_round_trips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sa.json");
        let (url, handle) =
            spawn_http_server(200, r#"{"access_token":"from-file","expires_in":60}"#);
        std::fs::write(&path, test_key_json(&url)).expect("write key");
        let p = GcpTokenProvider::from_key_file(&path).expect("from_key_file");
        assert_eq!(p.get_token().await.expect("token"), "from-file");
        let _ = handle.join();
    }

    #[test]
    fn gcp_debug_redacts_private_key() {
        let json = test_key_json(
            "https://user:s3cret@oauth2.googleapis.com/token?client_secret=supersecret",
        );
        let p = GcpTokenProvider::from_key(&json).expect("from_key");
        let debug = format!("{p:?}");
        assert!(!debug.contains("BEGIN PRIVATE"), "{debug}");
        assert!(debug.contains("[REDACTED]"), "{debug}");
        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(!debug.contains("supersecret"), "{debug}");
        assert!(!debug.contains("client_secret="), "{debug}");
        assert!(!debug.contains("user:"), "{debug}");
        assert!(debug.contains("https://oauth2.googleapis.com"), "{debug}");
    }

    #[test]
    fn gcp_missing_email_fails() {
        let err = GcpTokenProvider::from_key(r#"{"private_key":"x"}"#).expect_err("missing");
        assert!(err.to_string().contains("client_email"), "{err}");
    }

    fn authorized_user_json(token_uri: &str) -> String {
        serde_json::json!({
            "type": "authorized_user",
            "client_id": "123.apps.googleusercontent.com",
            "client_secret": "user-secret",
            "refresh_token": "1//refresh-me",
            "token_uri": token_uri,
        })
        .to_string()
    }

    #[tokio::test]
    async fn authorized_user_refresh_returns_access_token() {
        let (url, handle) = spawn_http_server(
            200,
            r#"{"access_token":"ya29.user","expires_in":3600,"token_type":"Bearer"}"#,
        );
        let p = GcpTokenProvider::from_key(&authorized_user_json(&url)).expect("from_key");
        assert_eq!(p.get_token().await.expect("token"), "ya29.user");
        let req = handle.join().expect("join");
        assert!(req.contains("grant_type=refresh_token"), "{req}");
        assert!(
            req.contains("client_id=123.apps.googleusercontent.com"),
            "{req}"
        );
        assert!(req.contains("refresh_token="), "{req}");
    }

    #[test]
    fn authorized_user_debug_redacts_secrets() {
        let p =
            GcpTokenProvider::from_key(&authorized_user_json(DEFAULT_TOKEN_URI)).expect("from_key");
        let debug = format!("{p:?}");
        assert!(debug.contains("authorized_user"), "{debug}");
        assert!(debug.contains("[REDACTED]"), "{debug}");
        assert!(!debug.contains("user-secret"), "{debug}");
        assert!(!debug.contains("1//refresh-me"), "{debug}");
    }

    fn authorized_user_json_with_quota(token_uri: &str, quota_project_id: &str) -> String {
        serde_json::json!({
            "type": "authorized_user",
            "client_id": "123.apps.googleusercontent.com",
            "client_secret": "user-secret",
            "refresh_token": "1//refresh-me",
            "token_uri": token_uri,
            "quota_project_id": quota_project_id,
        })
        .to_string()
    }

    #[test]
    fn authorized_user_quota_project_id_from_key_and_file() {
        let json = authorized_user_json_with_quota(DEFAULT_TOKEN_URI, "billing-proj");
        let p = GcpTokenProvider::from_key(&json).expect("from_key");
        assert_eq!(p.quota_project_id(), Some("billing-proj"));
        let debug = format!("{p:?}");
        assert!(debug.contains("billing-proj"), "{debug}");
        assert!(!debug.contains("user-secret"), "{debug}");
        assert!(!debug.contains("1//refresh-me"), "{debug}");

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("adc.json");
        std::fs::write(&path, json).expect("write adc");
        let from_file = GcpTokenProvider::from_key_file(&path).expect("from_key_file");
        assert_eq!(from_file.quota_project_id(), Some("billing-proj"));
    }

    #[test]
    fn authorized_user_without_quota_project_id_is_none() {
        let p =
            GcpTokenProvider::from_key(&authorized_user_json(DEFAULT_TOKEN_URI)).expect("from_key");
        assert_eq!(p.quota_project_id(), None);
    }

    fn contains_token_exchange(req: &str) -> bool {
        req.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Atoken-exchange")
            || req.contains("grant_type=urn:ietf:params:oauth:grant-type:token-exchange")
    }

    fn contains_audience(req: &str, audience: &str) -> bool {
        req.contains(audience) || req.contains(&audience.replace('/', "%2F"))
    }

    fn external_account_json(
        audience: &str,
        credential_source: serde_json::Value,
        token_url: &str,
        impersonation_url: Option<&str>,
        delegates: Option<Vec<&str>>,
        quota_project_id: Option<&str>,
    ) -> String {
        let mut body = serde_json::json!({
            "type": "external_account",
            "audience": audience,
            "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
            "token_url": token_url,
            "credential_source": credential_source,
        });
        if let Some(url) = impersonation_url {
            body["service_account_impersonation_url"] = serde_json::json!(url);
        }
        if let Some(delegates) = delegates {
            body["delegates"] = serde_json::json!(delegates);
        }
        if let Some(quota) = quota_project_id {
            body["quota_project_id"] = serde_json::json!(quota);
        }
        body.to_string()
    }

    #[tokio::test]
    async fn gcp_external_account_adc_returns_a_token() {
        const AUDIENCE: &str = "//iam.googleapis.com/projects/1/locations/global/workloadIdentityPools/pool/providers/prov";
        let (cred_url, cred_handle) = spawn_http_server(200, r#"{"access_token":"subject-tok"}"#);
        let (sts_url, sts_handle) = spawn_http_server(
            200,
            r#"{"access_token":"sts-tok","expires_in":3600,"token_type":"Bearer"}"#,
        );
        let (imp_url, imp_handle) = spawn_http_server(
            200,
            r#"{"accessToken":"imp-tok","expireTime":"2030-01-01T00:00:00Z"}"#,
        );
        let impersonated = external_account_json(
            AUDIENCE,
            serde_json::json!({
                "url": cred_url,
                "format": {"type": "json", "subject_token_field_name": "access_token"}
            }),
            &sts_url,
            Some(&imp_url),
            Some(vec![
                "projects/-/serviceAccounts/delegate@example.iam.gserviceaccount.com",
            ]),
            Some("billing-proj"),
        );
        let provider = GcpTokenProvider::from_key(&impersonated).expect("from_key");
        assert_eq!(provider.quota_project_id(), Some("billing-proj"));
        let token = provider.get_token().await.expect("token");
        assert_eq!(token, "imp-tok");
        assert_ne!(token, "subject-tok");
        assert_ne!(token, "sts-tok");
        let cred_req = cred_handle.join().expect("cred");
        let sts_req = sts_handle.join().expect("sts");
        let imp_req = imp_handle.join().expect("imp");
        assert!(cred_req.starts_with("GET"), "{cred_req}");
        assert!(contains_audience(&sts_req, AUDIENCE), "{sts_req}");
        assert!(contains_token_exchange(&sts_req), "{sts_req}");
        assert!(sts_req.contains("subject-tok"), "{sts_req}");
        assert!(sts_req.contains("billing-proj"), "{sts_req}");
        let imp_lower = imp_req.to_ascii_lowercase();
        assert!(
            imp_lower.contains("authorization: bearer sts-tok"),
            "{imp_req}"
        );
        assert!(
            imp_req.contains("delegate@example.iam.gserviceaccount.com"),
            "{imp_req}"
        );
        assert!(imp_lower.contains("x-goog-user-project"), "{imp_req}");
        assert!(!imp_req.contains("client_secret"), "{imp_req}");

        let (cred_url, cred_handle) = spawn_http_server(200, r#"{"access_token":"subject-tok"}"#);
        let (sts_url, sts_handle) =
            spawn_http_server(200, r#"{"access_token":"sts-tok","expires_in":3600}"#);
        let plain = external_account_json(
            AUDIENCE,
            serde_json::json!({
                "url": cred_url,
                "format": {"type": "json", "subject_token_field_name": "access_token"}
            }),
            &sts_url,
            None,
            Some(vec![
                "projects/-/serviceAccounts/ignored-delegate@example.iam.gserviceaccount.com",
            ]),
            None,
        );
        let provider = GcpTokenProvider::from_key(&plain).expect("sts only");
        let token = provider.get_token().await.expect("sts token");
        assert_eq!(token, "sts-tok");
        assert_ne!(token, "imp-tok");
        assert_ne!(token, "subject-tok");
        let sts_req = sts_handle.join().expect("sts only");
        assert!(sts_req.contains("subject-tok"), "{sts_req}");
        assert!(
            !sts_req.contains("ignored-delegate@example.iam.gserviceaccount.com"),
            "{sts_req}"
        );
        let _ = cred_handle.join();

        let dir = tempfile::tempdir().expect("tempdir");
        let text_path = dir.path().join("subject.txt");
        std::fs::write(&text_path, "subject-file-tok").expect("write text");
        let (sts_url, sts_handle) =
            spawn_http_server(200, r#"{"access_token":"sts-file-tok","expires_in":3600}"#);
        let text_file = external_account_json(
            AUDIENCE,
            serde_json::json!({
                "file": text_path.to_str().expect("utf8"),
                "format": {"type": "text"}
            }),
            &sts_url,
            None,
            None,
            None,
        );
        let provider = GcpTokenProvider::from_key(&text_file).expect("text file");
        assert_eq!(
            provider.get_token().await.expect("text token"),
            "sts-file-tok"
        );
        let sts_req = sts_handle.join().expect("text sts");
        assert!(sts_req.contains("subject-file-tok"), "{sts_req}");

        let json_path = dir.path().join("subject.json");
        std::fs::write(&json_path, r#"{"access_token":"subject-json"}"#).expect("write json");
        let (sts_url, sts_handle) =
            spawn_http_server(200, r#"{"access_token":"sts-json-tok","expires_in":3600}"#);
        let json_file = external_account_json(
            AUDIENCE,
            serde_json::json!({
                "file": json_path.to_str().expect("utf8"),
                "format": {"type": "json", "subject_token_field_name": "access_token"}
            }),
            &sts_url,
            None,
            None,
            None,
        );
        let provider = GcpTokenProvider::from_key(&json_file).expect("json file");
        let token = provider.get_token().await.expect("json token");
        assert_eq!(token, "sts-json-tok");
        assert_ne!(token, "subject-json");
        let sts_req = sts_handle.join().expect("json sts");
        assert!(sts_req.contains("subject-json"), "{sts_req}");
        assert!(!sts_req.contains("subject-file-tok"), "{sts_req}");

        let err = GcpTokenProvider::from_key(r#"{"type":"not-a-real-adc"}"#).expect_err("type");
        assert!(err.to_string().contains("not-a-real-adc"), "{err}");
        let err = GcpTokenProvider::from_key(
            r#"{"type":"external_account","audience":"//iam","subject_token_type":"urn:x","credential_source":{"environment_id":"aws1","url":"http://127.0.0.1:1/latest","region_url":"http://127.0.0.1:1/region"}}"#,
        )
        .expect_err("aws");
        assert!(err.to_string().contains("environment_id"), "{err}");
        let err = GcpTokenProvider::from_key(
            r#"{"type":"external_account","audience":"//iam","subject_token_type":"urn:x","credential_source":{"executable":{"command":"cat"}}}"#,
        )
        .expect_err("executable");
        assert!(err.to_string().contains("executable"), "{err}");
    }

    #[tokio::test]
    async fn gcp_impersonated_service_account_adc_returns_a_token() {
        let (src_url, src_handle) =
            spawn_http_server(200, r#"{"access_token":"src-tok","expires_in":3600}"#);
        let (imp_url, imp_handle) = spawn_http_server(
            200,
            r#"{"accessToken":"imp-tok","expireTime":"2030-01-01T00:00:00Z"}"#,
        );
        let json = serde_json::json!({
            "type": "impersonated_service_account",
            "service_account_impersonation_url": imp_url,
            "delegates": ["projects/-/serviceAccounts/delegate@example.iam.gserviceaccount.com"],
            "source_credentials": {
                "type": "authorized_user",
                "client_id": "123.apps.googleusercontent.com",
                "client_secret": "user-secret",
                "refresh_token": "1//refresh-me",
                "token_uri": src_url,
                "quota_project_id": "from-source"
            }
        });
        let provider = GcpTokenProvider::from_key(&json.to_string()).expect("from_key");
        assert_eq!(provider.quota_project_id(), Some("from-source"));
        assert_eq!(provider.get_token().await.expect("token"), "imp-tok");
        let src_req = src_handle.join().expect("source");
        let imp_req = imp_handle.join().expect("imp");
        assert!(src_req.contains("grant_type=refresh_token"), "{src_req}");
        let imp_lower = imp_req.to_ascii_lowercase();
        assert!(
            imp_lower.contains("authorization: bearer src-tok"),
            "{imp_req}"
        );
        assert!(!imp_req.contains("client_secret"), "{imp_req}");
        assert!(!imp_req.contains("user-secret"), "{imp_req}");

        let outer = serde_json::json!({
            "type": "impersonated_service_account",
            "service_account_impersonation_url": "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/a:generateAccessToken",
            "quota_project_id": "outer-proj",
            "source_credentials": {
                "type": "authorized_user",
                "client_id": "123.apps.googleusercontent.com",
                "client_secret": "user-secret",
                "refresh_token": "1//refresh-me",
                "token_uri": DEFAULT_TOKEN_URI,
                "quota_project_id": "from-source"
            }
        });
        let provider = GcpTokenProvider::from_key(&outer.to_string()).expect("outer quota");
        assert_eq!(provider.quota_project_id(), Some("outer-proj"));
        let nested = GcpTokenProvider::from_key(
            r#"{"type":"impersonated_service_account","service_account_impersonation_url":"https://iamcredentials.googleapis.com/v1/a:generateAccessToken","source_credentials":{"type":"external_account","audience":"//iam"}}"#,
        )
        .expect_err("nested");
        assert!(nested.to_string().contains("external_account"), "{nested}");
    }

    #[tokio::test]
    async fn provider_from_profile_uses_default_adc_file() {
        use crate::{IsolatedHome, parse_profile_str, provider_from_profile};

        let (url, handle) = spawn_http_server(
            200,
            r#"{"access_token":"ya29.adc","expires_in":3600,"token_type":"Bearer"}"#,
        );
        let home = IsolatedHome::new();
        let adc = default_adc_path().expect("default adc path");
        std::fs::create_dir_all(adc.parent().expect("parent")).expect("mkdir");
        std::fs::write(&adc, authorized_user_json(&url)).expect("write adc");
        let profile = parse_profile_str(
            r#"
schema_version = 1
id = "google-vertex"
wire = "gemini"
gcp_key_env = "GOOGLE_APPLICATION_CREDENTIALS"
access_env = ["GOOGLE_OAUTH_ACCESS_TOKEN"]
"#,
        )
        .expect("parse");
        let provider = provider_from_profile(&profile).expect("adc");
        assert_eq!(provider.get_token().await.expect("token"), "ya29.adc");
        handle.join().expect("join");
        let _ = home;
    }

    #[tokio::test]
    async fn forced_refresh_http_error_restores_force_flag() {
        let (url, handle) = spawn_http_script(&[
            (200, r#"{"access_token":"ya29.first","expires_in":3600}"#),
            (401, r#"{"error":"invalid_grant"}"#),
            (200, r#"{"access_token":"ya29.retry","expires_in":3600}"#),
        ]);
        let p = GcpTokenProvider::from_key(&test_key_json(&url)).expect("from_key");
        assert_eq!(p.get_token().await.expect("cache"), "ya29.first");
        p.mark_stale();
        let err = p.get_token().await.expect_err("forced 401");
        let msg = err.to_string();
        assert!(msg.contains("401") || msg.contains("GCP"), "{msg}");
        assert_eq!(
            msg.matches("(HTTP ").count(),
            1,
            "VendorRejected must not re-wrap HTTP: {msg}"
        );
        assert_eq!(
            p.get_token().await.expect("retry after failed force"),
            "ya29.retry"
        );
        assert_eq!(handle.join().expect("join"), 3);
    }

    #[tokio::test]
    async fn provider_from_profile_uses_gcp_key_file() {
        use crate::{IsolatedHome, parse_profile_str, provider_from_profile};

        let (url, handle) = spawn_http_server(
            200,
            r#"{"access_token":"ya29.from-file","expires_in":3600,"token_type":"Bearer"}"#,
        );
        let home = IsolatedHome::new();
        let key_path = home.path().join("sa.json");
        std::fs::write(&key_path, test_key_json(&url)).expect("write key");
        home.set_env(
            "GOOGLE_APPLICATION_CREDENTIALS",
            key_path.to_str().expect("utf8"),
        );
        let profile = parse_profile_str(
            r#"
schema_version = 1
id = "google-vertex"
wire = "gemini"
gcp_key_env = "GOOGLE_APPLICATION_CREDENTIALS"
access_env = ["GOOGLE_OAUTH_ACCESS_TOKEN"]
"#,
        )
        .expect("parse");
        let provider = provider_from_profile(&profile).expect("gcp");
        assert_eq!(provider.get_token().await.expect("token"), "ya29.from-file");
        handle.join().expect("join");
        let _ = home;
    }

    #[tokio::test]
    async fn provider_from_profile_gcp_falls_back_to_access_env() {
        use crate::{IsolatedHome, parse_profile_str, provider_from_profile};

        let home = IsolatedHome::new();
        home.set_env("GOOGLE_OAUTH_ACCESS_TOKEN", "ya29.bearer");
        let profile = parse_profile_str(
            r#"
schema_version = 1
id = "google-vertex"
wire = "gemini"
gcp_key_env = "GOOGLE_APPLICATION_CREDENTIALS"
access_env = ["GOOGLE_OAUTH_ACCESS_TOKEN"]
"#,
        )
        .expect("parse");
        let provider = provider_from_profile(&profile).expect("bearer");
        assert_eq!(provider.get_token().await.expect("token"), "ya29.bearer");
        let _ = home;
    }
}
