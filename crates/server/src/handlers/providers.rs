use axum::Json;
use axum::extract::{Path, State};
pub mod account;
use think_watch_gateway::chatgpt_account::{
    ACCOUNT_META_FIELD, CREDENTIAL_FIELD, PROVIDER_TYPE as CHATGPT, jwt_expires_at,
};
use think_watch_gateway::oauth_account::{
    OAUTH_CREDENTIAL_FIELD, OAUTH_META_FIELD, OAuthCredential,
};
use think_watch_gateway::protocol::UpstreamProtocol;
use uuid::Uuid;

use think_watch_common::dto::{CreateProviderRequest, OAuthCredentialInput, ProviderHeader};
use think_watch_common::errors::AppError;
use think_watch_common::models::Provider;

use crate::app::AppState;
use crate::gateway_adapters::ProviderMaterials;
use crate::middleware::auth_guard::AuthUser;
use crate::services::provider_repository as repo;
use think_watch_gateway::proxy::transport::Credential;

// ---------------------------------------------------------------------------
// At-rest encryption for provider secrets stored in `providers.config_json`.
//
// Every header `value` and the `aws_secret_access_key` field are wrapped as
// `{"$enc": "<hex-envelope>"}` before INSERT/UPDATE. The hex payload is the
// AES-256-GCM versioned envelope produced by `think_watch_common::crypto`
// (same envelope MCP OAuth client_secrets use). Hex (not base64) keeps us
// dependency-aligned with the OIDC / TOTP storage path which already encodes
// the envelope as hex.
//
// ---------------------------------------------------------------------------

use think_watch_common::json_secret::JsonSecret;

/// Encrypt `plaintext` and return a value suitable for storing inside
/// `providers.config_json`. Thin wrapper over [`JsonSecret::encrypt`]
/// that exposes the unified envelope shape to callers in this module.
pub(crate) fn encrypt_secret_to_json(
    plaintext: &str,
    encryption_key: &str,
) -> Result<serde_json::Value, AppError> {
    Ok(JsonSecret::encrypt(plaintext, encryption_key)?.to_json())
}

/// Inverse of [`encrypt_secret_to_json`]. Returns the plaintext or an
/// error if the wire value isn't a valid envelope (corrupted /
/// hand-edited row).
pub(crate) fn decrypt_secret_from_json(
    value: &serde_json::Value,
    encryption_key: &str,
) -> Result<String, AppError> {
    JsonSecret::from_json(value)?.decrypt(encryption_key)
}

/// Take a header list as supplied in a request and return a JSON array
/// whose `value` fields are encrypted-at-rest. Headers with empty values
/// remain plaintext-empty (no point allocating a ciphertext for `""`).
fn encrypt_headers_for_storage(
    headers: &[ProviderHeader],
    encryption_key: &str,
) -> Result<serde_json::Value, AppError> {
    let mut out = Vec::with_capacity(headers.len());
    for h in headers {
        let enc_value = encrypt_secret_to_json(&h.value, encryption_key)?;
        out.push(serde_json::json!({
            "key": h.key,
            "value": enc_value,
        }));
    }
    Ok(serde_json::Value::Array(out))
}

/// Decrypt the header list stored in a provider's `config_json`.
///
/// The stored `value` is a `{"$enc": …}` envelope, so deserializing the
/// array straight into `Vec<ProviderHeader>` (whose `value` is a
/// `String`) always fails — callers that did that silently ended up
/// with zero headers and made unauthenticated upstream calls. Headers
/// that fail to decrypt are skipped with a loud log line: the row is
/// corrupted, and forwarding a ciphertext as a header value would be
/// worse than omitting it.
pub(crate) fn decrypt_headers_from_config(
    config_json: &serde_json::Value,
    encryption_key: &str,
    provider_name: &str,
) -> Vec<ProviderHeader> {
    config_json
        .get("headers")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let key = item.get("key")?.as_str()?.to_string();
                    let raw = item.get("value")?;
                    match decrypt_secret_from_json(raw, encryption_key) {
                        Ok(value) => Some(ProviderHeader { key, value }),
                        Err(e) => {
                            tracing::error!(
                                provider = %provider_name,
                                header = %key,
                                "Failed to decrypt provider header — skipping: {e}"
                            );
                            None
                        }
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Same as [`encrypt_headers_for_storage`], but a header submitted with
/// an empty value keeps whatever ciphertext is already stored under that
/// key. The read endpoints redact secrets (see
/// [`redact_provider_secrets`]), so the edit form can only ever send
/// back a blank for an untouched header — without this merge, opening
/// the dialog and pressing Save would silently wipe every API key.
/// Clearing a value is done by removing the header row, not by blanking
/// it.
fn merge_headers_for_storage(
    headers: &[ProviderHeader],
    existing_config: &serde_json::Value,
    encryption_key: &str,
) -> Result<serde_json::Value, AppError> {
    let stored = existing_config
        .get("headers")
        .and_then(|h| h.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();

    let mut out = Vec::with_capacity(headers.len());
    for h in headers {
        let enc_value = if h.value.is_empty() {
            stored
                .iter()
                .find(|s| s.get("key").and_then(|k| k.as_str()) == Some(h.key.as_str()))
                .map(|s| s.get("value").cloned().unwrap_or(serde_json::Value::Null))
                .filter(JsonSecret::json_is_encrypted)
                .map_or_else(
                    || encrypt_secret_to_json(&h.value, encryption_key),
                    Ok::<_, AppError>,
                )?
        } else {
            encrypt_secret_to_json(&h.value, encryption_key)?
        };
        out.push(serde_json::json!({
            "key": h.key,
            "value": enc_value,
        }));
    }
    Ok(serde_json::Value::Array(out))
}

/// Strip at-rest ciphertext from a provider before it goes over the
/// wire. The read endpoints return `config_json` verbatim, so without
/// this the `{"$enc": …}` envelopes reach the browser — the admin UI
/// rendered one as the literal string `[object Object]` in the
/// header-value input and would have written that back as the new
/// secret on save.
///
/// Header entries gain an `encrypted` flag so the UI can tell "a secret
/// is stored, leave blank to keep it" from "genuinely empty".
fn redact_provider_secrets(provider: &mut Provider) {
    let Some(obj) = provider.config_json.as_object_mut() else {
        return;
    };
    obj.remove(CREDENTIAL_FIELD);
    obj.remove(OAUTH_CREDENTIAL_FIELD);
    for field in ["aws_secret_access_key", "aws_session_token"] {
        if let Some(secret) = obj.get_mut(field) {
            *secret = serde_json::Value::String(String::new());
        }
    }
    let Some(headers) = obj.get_mut("headers").and_then(|h| h.as_array_mut()) else {
        return;
    };
    for header in headers.iter_mut() {
        let Some(entry) = header.as_object_mut() else {
            continue;
        };
        let encrypted = entry
            .get("value")
            .is_some_and(JsonSecret::json_is_encrypted);
        entry.insert("value".into(), serde_json::Value::String(String::new()));
        entry.insert("encrypted".into(), serde_json::Value::Bool(encrypted));
    }
}

/// If `config["aws_secret_access_key"]` is a plaintext string, wrap it
/// with the encryption envelope. Already-encrypted or empty values are
/// left alone (idempotent under repeated calls).
fn encrypt_aws_secret_in_config(
    config: &mut serde_json::Value,
    encryption_key: &str,
) -> Result<(), AppError> {
    let Some(obj) = config.as_object_mut() else {
        return Ok(());
    };
    for field in ["aws_secret_access_key", "aws_session_token"] {
        if let Some(raw) = obj.get(field)
            && !JsonSecret::json_is_encrypted(raw)
            && let Some(secret) = raw.as_str().filter(|value| !value.is_empty())
        {
            let enc = encrypt_secret_to_json(secret, encryption_key)?;
            obj.insert(field.to_string(), enc);
        }
    }
    Ok(())
}

mod balance;
pub(crate) use balance::{
    list_provider_status_summary, list_subscription_resets, read_balance, read_subscription_quota,
    refresh_provider_status, spawn_provider_status_loop, status_revision, use_subscription_reset,
    watch_account_quota,
};
pub mod model_data;
mod probe;
pub(crate) use probe::{probe_l1, probe_l3, probe_l3_estimate};

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ProviderOptions {
    pub proxy: Option<String>,
    #[schema(value_type = String)]
    pub on_proxy_fail: tw_config::OnProxyFail,
    pub forward_client_identity: bool,
    pub use_client_prompt_cache_key: bool,
    #[schema(value_type = String)]
    pub reasoning_history: tw_config::ReasoningHistory,
    pub reasoning_history_group: Option<String>,
    pub max_concurrent: Option<u32>,
    #[schema(value_type = Vec<serde_json::Value>)]
    pub limits: Vec<tw_config::KeyLimit>,
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    #[schema(value_type = String)]
    pub balance: tw_config::BalanceSetting,
}

impl ProviderOptions {
    pub fn from_config(config: &serde_json::Value) -> Self {
        config
            .get("options")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default()
    }

    fn validate(&self, provider_type: &str) -> Result<(), AppError> {
        if self
            .max_concurrent
            .is_some_and(|value| !(1..=tw_config::MAX_PROVIDER_CONCURRENCY).contains(&value))
        {
            return Err(AppError::BadRequest(format!(
                "Provider concurrency must be between 1 and {}",
                tw_config::MAX_PROVIDER_CONCURRENCY
            )));
        }
        if self.forward_client_identity && matches!(provider_type, CHATGPT | "bedrock") {
            return Err(AppError::BadRequest(
                "This provider cannot forward client identity".into(),
            ));
        }
        if let Some(group) = &self.reasoning_history_group {
            let trimmed = group.trim();
            if trimmed.is_empty() || trimmed.len() > 64 || trimmed.chars().any(char::is_control) {
                return Err(AppError::BadRequest(
                    "Reasoning history group must be 1 to 64 printable characters".into(),
                ));
            }
        }
        // Redis retains limit windows independently of audit log retention.
        tw_config::check_provider_limits(provider_type, &self.limits, 31)
            .map_err(|error| AppError::BadRequest(error.msg().text))?;
        if let Some(field) = tw_config::managed_extra_body_field(&self.extra_body) {
            return Err(AppError::BadRequest(format!(
                "Extra request body cannot replace {field}"
            )));
        }
        Ok(())
    }
}

/// 将前端提交的通用 OAuth 表单配置解析为完整的 Core `tw_config::OAuth`。
/// 编辑或测试已保存提供商时，留空的敏感字段（refresh_token / client_secret）会从已有密文中保留。
fn resolve_oauth_input(
    input: &OAuthCredentialInput,
    existing_config: Option<&serde_json::Value>,
    encryption_key: &str,
    validate_url: &think_watch_common::validation::UrlValidator,
) -> Result<tw_config::OAuth, AppError> {
    let endpoint = input.endpoint.trim();
    if endpoint.is_empty() {
        return Err(AppError::BadRequest(
            "OAuth token endpoint is required".into(),
        ));
    }
    validate_url(endpoint)?;

    let refresh_before = input
        .refresh_before
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(spec) = refresh_before.as_deref() {
        let secs = tw_config::parse_duration_secs(spec).ok_or_else(|| {
            AppError::BadRequest(
                "OAuth refresh_before must be a duration such as 30s, 5m, or 1h".into(),
            )
        })?;
        if !(1..=86_400).contains(&secs) {
            return Err(AppError::BadRequest(
                "OAuth refresh_before must be between 1s and 24h".into(),
            ));
        }
    }

    let existing = existing_config
        .and_then(|cfg| cfg.get(OAUTH_CREDENTIAL_FIELD))
        .and_then(|raw| OAuthCredential::decrypt(raw, encryption_key).ok())
        .map(|cred| cred.oauth);

    let new_refresh = input
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let refresh_changed = new_refresh
        .as_deref()
        .is_some_and(|rt| existing.as_ref().is_none_or(|prev| prev.refresh != rt));
    let endpoint_changed = existing
        .as_ref()
        .is_none_or(|prev| prev.endpoint != endpoint);

    let refresh = new_refresh
        .or_else(|| existing.as_ref().map(|prev| prev.refresh.clone()))
        .ok_or_else(|| AppError::BadRequest("OAuth refresh token is required".into()))?;

    let new_access = input
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let (access, expires_at) = if let Some(token) = new_access {
        let exp = jwt_expires_at(&token).map(|dt| dt.to_rfc3339());
        (Some(token), exp)
    } else if !refresh_changed && !endpoint_changed {
        existing
            .as_ref()
            .map(|prev| (prev.access.clone(), prev.expires_at.clone()))
            .unwrap_or((None, None))
    } else {
        (None, None)
    };

    let client_id = input
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let client_secret = if input.clear_client_secret {
        None
    } else {
        input
            .client_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| existing.and_then(|prev| prev.client_secret))
    };

    Ok(tw_config::OAuth {
        access,
        expires_at,
        refresh,
        endpoint: endpoint.to_owned(),
        client_id,
        client_secret,
        refresh_before,
    })
}

/// 将通用 OAuth 凭据加密写入 `config_json`，或根据 `clear` 清除。
fn apply_oauth_config(
    provider_type: &str,
    input: &OAuthCredentialInput,
    config: &mut serde_json::Value,
    existing_config: Option<&serde_json::Value>,
    encryption_key: &str,
    validate_url: &think_watch_common::validation::UrlValidator,
) -> Result<(), AppError> {
    if matches!(provider_type, CHATGPT | "bedrock") {
        return Err(AppError::BadRequest(
            "This provider manages authentication separately and does not accept custom OAuth"
                .into(),
        ));
    }
    let obj = config
        .as_object_mut()
        .ok_or_else(|| AppError::BadRequest("Provider config must be an object".into()))?;
    if input.clear {
        obj.remove(OAUTH_CREDENTIAL_FIELD);
        obj.remove(OAUTH_META_FIELD);
        obj.remove(ACCOUNT_META_FIELD);
        return Ok(());
    }
    let oauth = resolve_oauth_input(input, existing_config, encryption_key, validate_url)?;
    let credential = OAuthCredential::new(oauth);
    let encrypted = credential.encrypt(encryption_key)?;
    let meta = serde_json::to_value(credential.meta()).map_err(anyhow::Error::from)?;
    obj.insert(OAUTH_CREDENTIAL_FIELD.to_string(), encrypted);
    obj.insert(OAUTH_META_FIELD.to_string(), meta);
    // 管理员更新凭据后清除旧的 needs_login 标记。
    obj.remove(ACCOUNT_META_FIELD);
    // 避免静态 Authorization 请求头与 OAuth 动态 Bearer 冲突。
    if let Some(headers) = obj
        .get_mut("headers")
        .and_then(serde_json::Value::as_array_mut)
    {
        headers.retain(|header| {
            !header["key"]
                .as_str()
                .is_some_and(|key| key.eq_ignore_ascii_case("authorization"))
        });
    }
    Ok(())
}

pub(crate) fn outbound_client(
    state: &AppState,
    proxy: Option<&str>,
) -> Result<reqwest::Client, AppError> {
    match proxy {
        Some(proxy) => state.provider_egress.client(proxy),
        None => Ok((**state.http_client.load()).clone()),
    }
}

/// Check a provider's `base_url` before it is stored or called.
///
/// Bedrock keeps an AWS region there instead of a URL, and builds its
/// host from it, so it gets a region check rather than the URL one.
fn validate_base_url(
    provider_type: &str,
    base_url: &str,
    validate_url: &think_watch_common::validation::UrlValidator,
) -> Result<(), AppError> {
    if provider_type == "bedrock" {
        return think_watch_common::validation::validate_aws_region(base_url);
    }
    if provider_type == "azure_v1" {
        let azure_v1 = url::Url::parse(base_url).is_ok_and(|url| {
            url.scheme() == "https"
                && url.path().trim_end_matches('/') == "/openai/v1"
                && url.host_str().is_some_and(|host| {
                    host.ends_with(".openai.azure.com") || host.ends_with(".services.ai.azure.com")
                })
                && url.query().is_none()
                && url.fragment().is_none()
        });
        if !azure_v1 {
            return Err(AppError::BadRequest(
                "Use the Azure OpenAI HTTPS resource endpoint ending in /openai/v1".into(),
            ));
        }
    }
    validate_url(base_url)
}

#[utoipa::path(
    get,
    path = "/api/admin/providers",
    tag = "Providers",
    security(("bearer_token" = [])),
    responses(
        (status = 200, description = "List of AI providers"),
        (status = 403, description = "Forbidden"),
    )
)]
pub async fn list_providers(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<Provider>>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:read")
        .await?;
    let mut providers = repo::list_live(&state.db).await?;
    providers.iter_mut().for_each(redact_provider_secrets);

    Ok(Json(providers))
}

#[utoipa::path(
    post,
    path = "/api/admin/providers",
    tag = "Providers",
    security(("bearer_token" = [])),
    request_body(content_type = "application/json", description = "Provider creation request"),
    responses(
        (status = 200, description = "Provider created"),
        (status = 400, description = "Bad request"),
        (status = 403, description = "Forbidden"),
    )
)]
pub async fn create_provider(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateProviderRequest>,
) -> Result<Json<Provider>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:create")
        .await?;
    let base_url = if req.provider_type == CHATGPT {
        if req.account_login_id.is_none() || !req.headers.is_empty() {
            return Err(AppError::BadRequest(
                "Use the ChatGPT account authorization to add this provider".into(),
            ));
        }
        tw_gateway::chatgpt::BASE_URL
    } else {
        &req.base_url
    };
    if req.name.is_empty() || base_url.is_empty() {
        return Err(AppError::BadRequest(
            "name and base_url are required".into(),
        ));
    }

    // SSRF prevention: validate base_url
    validate_base_url(&req.provider_type, base_url, &state.url_validator)?;

    // Store unified headers in config_json, encrypting every header
    // value at rest. AWS bedrock secrets (when nested in `config`) get
    // the same wrapper.
    let mut config = req.config.unwrap_or(serde_json::json!({}));
    if !config.is_object() {
        return Err(AppError::BadRequest(
            "Provider config must be an object".into(),
        ));
    }
    if config.get(CREDENTIAL_FIELD).is_some()
        || config.get(ACCOUNT_META_FIELD).is_some()
        || config.get(OAUTH_CREDENTIAL_FIELD).is_some()
        || config.get(OAUTH_META_FIELD).is_some()
        || config.get("signed_in").is_some()
    {
        return Err(AppError::BadRequest(
            "Provider account credentials must be authorized".into(),
        ));
    }
    if let Some(protocol) = config.get("upstream_protocol") {
        validate_provider_protocol(&req.provider_type, protocol.as_str().unwrap_or_default())?;
    }
    if let Some(options) = config.get("options") {
        serde_json::from_value::<ProviderOptions>(options.clone())
            .map_err(|error| AppError::BadRequest(format!("Invalid provider options: {error}")))?
            .validate(&req.provider_type)?;
    }
    encrypt_aws_secret_in_config(&mut config, &state.config.encryption_key)?;
    config["headers"] = encrypt_headers_for_storage(&req.headers, &state.config.encryption_key)?;
    if let Some(oauth) = &req.oauth
        && !oauth.clear
    {
        apply_oauth_config(
            &req.provider_type,
            oauth,
            &mut config,
            None,
            &state.config.encryption_key,
            &state.url_validator,
        )?;
    }

    let min_speed = min_speed(
        req.min_speed_tokens_per_sec,
        req.min_speed_window_secs
            .unwrap_or(i64::from(DEFAULT_MIN_SPEED_WINDOW_SECS)),
    )?;

    let mut tx = state.db.begin().await?;
    let options = ProviderOptions::from_config(&config);
    state
        .provider_egress
        .lock_selection(&mut tx, options.proxy.as_deref())
        .await?;
    let approval = authorize_save(
        &mut tx,
        auth_user.claims.sub,
        req.account_login_id,
        None,
        &req.provider_type,
        base_url,
    )
    .await?;
    if let Some((kind, approval)) = &approval {
        set_account_credential(&mut config, *kind, approval)?;
    }

    let mut provider = repo::insert(
        &mut tx,
        &req.name,
        &req.display_name,
        &req.provider_type,
        base_url,
        &config,
        min_speed,
    )
    .await?;
    tx.commit().await?;

    state.audit.log(
        auth_user
            .audit("provider.created")
            .resource("provider")
            .resource_id(provider.id.to_string())
            .detail(serde_json::json!({ "name": &req.name })),
    );

    crate::app::rebuild_gateway_router(&state).await;

    redact_provider_secrets(&mut provider);
    Ok(Json(provider))
}

async fn authorize_save(
    tx: &mut sqlx::PgConnection,
    user: Uuid,
    login_id: Option<Uuid>,
    provider_id: Option<Uuid>,
    provider_type: &str,
    base_url: &str,
) -> Result<Option<(account::Kind, account::ApprovedAccount)>, AppError> {
    let Some(login_id) = login_id else {
        return Ok(None);
    };
    let kind = if provider_type == CHATGPT {
        Some(account::Kind::Chatgpt)
    } else {
        account::Kind::for_zai_endpoint(base_url)
    };
    let kind = kind
        .filter(|kind| kind.matches_provider(provider_type, base_url))
        .ok_or_else(|| AppError::BadRequest("This account does not match the provider".into()))?;
    let approval = account::claim(tx, user, login_id, provider_id, kind).await?;
    Ok(Some((kind, approval)))
}

fn set_account_credential(
    config: &mut serde_json::Value,
    kind: account::Kind,
    approval: &account::ApprovedAccount,
) -> Result<(), AppError> {
    if let Some(signed_in) = kind.signed_in() {
        config["signed_in"] = serde_json::to_value(signed_in).map_err(anyhow::Error::from)?;
        config["preset"] = serde_json::json!("zai");
        let headers = config["headers"]
            .as_array_mut()
            .ok_or_else(|| AppError::BadRequest("Provider headers must be an array".into()))?;
        headers.retain(|header| {
            !header["key"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case("x-api-key"))
        });
        headers.push(serde_json::json!({ "key": "x-api-key", "value": approval.credential }));
    } else {
        config[CREDENTIAL_FIELD] = approval.credential.clone();
        config["preset"] = serde_json::json!("openai");
        if let Some(meta) = &approval.meta {
            config[ACCOUNT_META_FIELD] = meta.clone();
        }
    }
    Ok(())
}

fn validate_provider_protocol(provider_type: &str, value: &str) -> Result<(), AppError> {
    use UpstreamProtocol::*;
    match (provider_type, UpstreamProtocol::from_provider_config(value)) {
        ("bedrock", Some(BedrockNative))
        | ("anthropic", Some(AnthropicMessages))
        | ("google", Some(GoogleGenerate))
        | ("openai" | "azure_v1" | "azure_openai" | "custom", Some(OpenAiChat | OpenAiResponses)) => {
            Ok(())
        }
        _ => Err(AppError::BadRequest(
            "Invalid protocol for this provider".into(),
        )),
    }
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum BedrockAuthUpdate {
    AccessKeys {
        access_key_id: String,
        secret_access_key: Option<String>,
        session_token: Option<String>,
    },
    ApiKey,
    InstanceRole,
}

impl BedrockAuthUpdate {
    fn apply(self, config: &mut serde_json::Value, encryption_key: &str) -> Result<(), AppError> {
        let config = config.as_object_mut().expect("provider config object");
        let is_authorization = |header: &serde_json::Value| {
            header["key"]
                .as_str()
                .is_some_and(|key| key.eq_ignore_ascii_case("authorization"))
        };
        if matches!(self, Self::ApiKey) {
            let has_key = config
                .get("headers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|headers| {
                    headers.iter().any(|header| {
                        is_authorization(header)
                            && decrypt_secret_from_json(&header["value"], encryption_key).is_ok_and(
                                |value| {
                                    value
                                        .strip_prefix("Bearer ")
                                        .is_some_and(|key| !key.trim().is_empty())
                                },
                            )
                    })
                });
            if !has_key {
                return Err(AppError::BadRequest("Enter a Bedrock API key".into()));
            }
        } else if let Some(headers) = config
            .get_mut("headers")
            .and_then(serde_json::Value::as_array_mut)
        {
            headers.retain(|header| !is_authorization(header));
        }
        match self {
            Self::AccessKeys {
                access_key_id,
                secret_access_key,
                session_token,
            } => {
                let access_key_id = access_key_id.trim();
                let has_saved_pair = config
                    .get("aws_access_key_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(access_key_id)
                    && config
                        .get("aws_secret_access_key")
                        .is_some_and(JsonSecret::json_is_encrypted);
                let secret_access_key = secret_access_key
                    .as_deref()
                    .filter(|key| !key.trim().is_empty());
                if access_key_id.is_empty() || (secret_access_key.is_none() && !has_saved_pair) {
                    return Err(AppError::BadRequest("Enter both AWS access keys".into()));
                }
                config.insert("aws_access_key_id".into(), serde_json::json!(access_key_id));
                if let Some(secret) = secret_access_key {
                    config.insert(
                        "aws_secret_access_key".into(),
                        encrypt_secret_to_json(secret, encryption_key)?,
                    );
                    // A token belongs to the previous access key pair.
                    config.remove("aws_session_token");
                }
                if let Some(token) = session_token {
                    if token.trim().is_empty() {
                        config.remove("aws_session_token");
                    } else {
                        config.insert(
                            "aws_session_token".into(),
                            encrypt_secret_to_json(token.trim(), encryption_key)?,
                        );
                    }
                }
            }
            Self::ApiKey | Self::InstanceRole => {
                for field in [
                    "aws_access_key_id",
                    "aws_secret_access_key",
                    "aws_session_token",
                ] {
                    config.remove(field);
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
pub struct UpdateProviderRequest {
    /// Configured monthly subscription fee in USD cents. Null clears it.
    #[serde(
        default,
        deserialize_with = "crate::handlers::serde_util::deserialize_some"
    )]
    #[schema(value_type = Option<i64>)]
    pub monthly_usd_cents: Option<Option<i64>>,
    pub account_login_id: Option<Uuid>,
    pub(crate) options: Option<ProviderOptions>,
    bedrock_auth: Option<BedrockAuthUpdate>,
    /// 更新或清除通用自定义 OAuth 凭据。
    pub oauth: Option<OAuthCredentialInput>,
    pub display_name: Option<String>,
    /// The upstream's URL, or for Bedrock its AWS region (`us-east-1`).
    pub base_url: Option<String>,
    /// Unified request headers (auth + custom + identity templates).
    pub headers: Option<Vec<ProviderHeader>>,
    /// A selected Core protocol. An explicit null restores auto selection.
    #[serde(
        default,
        deserialize_with = "crate::handlers::serde_util::deserialize_some"
    )]
    pub upstream_protocol: Option<Option<String>>,
    /// PATCH-clearable slowest generation, in tokens per second. Absent
    /// = unchanged, JSON `null` = off, number (1 to 1000) = cut a stream
    /// that averages fewer over `min_speed_window_secs`.
    #[serde(
        default,
        deserialize_with = "crate::handlers::serde_util::deserialize_some"
    )]
    #[schema(value_type = Option<i64>)]
    pub min_speed_tokens_per_sec: Option<Option<i64>>,
    /// The window that speed is averaged over, in seconds (5 to 120).
    /// Absent = unchanged.
    pub min_speed_window_secs: Option<i64>,
}

/// A stream's window when none is given, in seconds.
pub(crate) const DEFAULT_MIN_SPEED_WINDOW_SECS: i32 = 20;

/// A provider's slowest generation as stored: `tokens_per_sec` 1 to 1000
/// or none (off), `window_secs` 5 to 120 — the columns' CHECKs, as a
/// useful 400.
pub(crate) fn min_speed(
    tokens_per_sec: Option<i64>,
    window_secs: i64,
) -> Result<repo::MinSpeed, AppError> {
    let tokens_per_sec = tokens_per_sec
        .map(|n| {
            i32::try_from(n)
                .ok()
                .filter(|n| (1..=1000).contains(n))
                .ok_or_else(|| {
                    AppError::BadRequest(
                        "min_speed_tokens_per_sec must be between 1 and 1000".into(),
                    )
                })
        })
        .transpose()?;
    let window_secs = i32::try_from(window_secs)
        .ok()
        .filter(|n| (5..=120).contains(n))
        .ok_or_else(|| {
            AppError::BadRequest("min_speed_window_secs must be between 5 and 120".into())
        })?;
    Ok(repo::MinSpeed {
        tokens_per_sec,
        window_secs,
    })
}

#[utoipa::path(
    patch,
    path = "/api/admin/providers/{id}",
    tag = "Providers",
    security(("bearer_token" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Provider ID"),
    ),
    request_body = UpdateProviderRequest,
    responses(
        (status = 200, description = "Provider updated"),
        (status = 400, description = "Bad request"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
pub async fn update_provider(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateProviderRequest>,
) -> Result<Json<Provider>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:update")
        .await?;
    let mut tx = state.db.begin().await?;
    let existing = repo::lock_live(&mut tx, id)
        .await?
        .ok_or(AppError::NotFound("Provider not found".into()))?;

    let display_name = req
        .display_name
        .as_deref()
        .unwrap_or(&existing.display_name);
    let base_url = req.base_url.as_deref().unwrap_or(&existing.base_url);

    let is_chatgpt = existing.provider_type == CHATGPT;
    if is_chatgpt
        && (base_url != tw_gateway::chatgpt::BASE_URL
            || req
                .headers
                .as_ref()
                .is_some_and(|headers| !headers.is_empty())
            || req.upstream_protocol.is_some())
    {
        return Err(AppError::BadRequest(
            "ChatGPT account connections manage their own endpoint and authentication".into(),
        ));
    }
    if existing.config_json.get("signed_in").is_some() && base_url != existing.base_url {
        return Err(AppError::BadRequest(
            "An account connection uses its authorized service endpoint".into(),
        ));
    }

    if req.base_url.is_some() {
        validate_base_url(&existing.provider_type, base_url, &state.url_validator)?;
    }

    // Update headers in config_json if provided. Encrypt every header
    // value at rest, keeping the stored ciphertext for headers submitted
    // blank (the read path redacts them, so blank = "unchanged"); if any
    // AWS secret rode along in config_json we re-wrap it too (handles
    // admins editing plaintext legacy rows).
    let mut config_json = if existing.config_json.is_object() {
        existing.config_json.clone()
    } else {
        serde_json::json!({})
    };
    if let Some(amount) = req.monthly_usd_cents {
        if !is_chatgpt || amount.is_some_and(|v| !(0..=100_000_000).contains(&v)) {
            return Err(AppError::BadRequest(
                "Invalid ChatGPT subscription amount".into(),
            ));
        }
        if let Some(cents) = amount {
            config_json["monthly_usd_cents"] = cents.into();
        } else if let Some(fields) = config_json.as_object_mut() {
            fields.remove("monthly_usd_cents");
        }
    }
    if let Some(options) = &req.options {
        options.validate(&existing.provider_type)?;
        state
            .provider_egress
            .lock_selection(&mut tx, options.proxy.as_deref())
            .await?;
        config_json["options"] = serde_json::to_value(options).map_err(anyhow::Error::from)?;
    }
    encrypt_aws_secret_in_config(&mut config_json, &state.config.encryption_key)?;
    if let Some(ref headers) = req.headers {
        config_json["headers"] = merge_headers_for_storage(
            headers,
            &existing.config_json,
            &state.config.encryption_key,
        )?;
    }
    let bedrock_auth_changed = req.bedrock_auth.is_some();
    if let Some(credentials) = req.bedrock_auth {
        if existing.provider_type != "bedrock" {
            return Err(AppError::BadRequest(
                "Bedrock credentials require a Bedrock provider".into(),
            ));
        }
        credentials.apply(&mut config_json, &state.config.encryption_key)?;
    }
    let oauth_changed = req.oauth.is_some();
    if let Some(oauth) = &req.oauth {
        apply_oauth_config(
            &existing.provider_type,
            oauth,
            &mut config_json,
            Some(&existing.config_json),
            &state.config.encryption_key,
            &state.url_validator,
        )?;
    }
    if let Some(protocol) = &req.upstream_protocol {
        if let Some(value) = protocol {
            validate_provider_protocol(&existing.provider_type, value)?;
            config_json["upstream_protocol"] = serde_json::Value::String(value.clone());
        } else if let Some(config) = config_json.as_object_mut() {
            config.remove("upstream_protocol");
        }
    }

    let min_speed = min_speed(
        match req.min_speed_tokens_per_sec {
            None => existing.min_speed_tokens_per_sec.map(i64::from),
            Some(set) => set,
        },
        req.min_speed_window_secs
            .unwrap_or(i64::from(existing.min_speed_window_secs)),
    )?;

    let approval = authorize_save(
        &mut tx,
        auth_user.claims.sub,
        req.account_login_id,
        Some(id),
        &existing.provider_type,
        base_url,
    )
    .await?;
    if let Some((kind, approval)) = &approval {
        if config_json.get("headers").is_none() {
            config_json["headers"] = serde_json::json!([]);
        }
        set_account_credential(&mut config_json, *kind, approval)?;
    }

    let mut updated =
        repo::update(&mut tx, id, display_name, base_url, &config_json, min_speed).await?;
    tx.commit().await?;

    // 仅当端点地址或凭据发生变化时，才清空该提供商下已学到的路由级协议与探测缓存；
    // 单独调整提供商默认协议时保留各路由已区分好的协议，避免聚合提供商下 Claude 与 GPT 互相覆盖。
    let endpoint_or_auth_changed = req.base_url.is_some()
        || req.headers.is_some()
        || req.account_login_id.is_some()
        || bedrock_auth_changed
        || oauth_changed;
    if endpoint_or_auth_changed {
        let cleared = match repo::clear_learned_protocols(&state.db, id).await {
            Ok(cleared) => cleared,
            Err(error) => {
                tracing::warn!(%error, provider_id = %id, "Could not clear learned provider protocols");
                0
            }
        };
        let forgotten = crate::protocol_probe::clear_for_provider(&state.db, id).await;
        think_watch_gateway::proxy::effort::forget_provider(&state.redis, id).await;
        if cleared > 0 || forgotten > 0 {
            tracing::info!(
                provider = %existing.name,
                routes = cleared,
                probes = forgotten,
                "Provider endpoint changed — cleared learned protocols and probe verdicts"
            );
        }
    }

    state.audit.log(
        auth_user
            .audit("provider.updated")
            .resource("provider")
            .resource_id(id.to_string())
            .detail(serde_json::json!({ "name": existing.name })),
    );

    crate::app::rebuild_gateway_router(&state).await;

    redact_provider_secrets(&mut updated);
    Ok(Json(updated))
}

#[utoipa::path(
    get,
    path = "/api/admin/providers/{id}",
    tag = "Providers",
    security(("bearer_token" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Provider ID"),
    ),
    responses(
        (status = 200, description = "Provider details"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
pub async fn get_provider(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Provider>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:read")
        .await?;
    let mut provider = repo::find_live(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("Provider not found".into()))?;
    redact_provider_secrets(&mut provider);

    Ok(Json(provider))
}

#[utoipa::path(
    delete,
    path = "/api/admin/providers/{id}",
    tag = "Providers",
    security(("bearer_token" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Provider ID"),
    ),
    responses(
        (status = 200, description = "Provider deleted"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
pub async fn delete_provider(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:delete")
        .await?;
    let name = repo::name_of(&state.db, id).await?;
    let routes_deleted = repo::soft_delete(&state.db, id).await?;
    think_watch_gateway::provider_quota::forget_provider(&state.redis, id).await;
    think_watch_gateway::proxy::effort::forget_provider(&state.redis, id).await;

    state.audit.log(
        auth_user
            .audit("provider.deleted")
            .resource("provider")
            .resource_id(id.to_string())
            .detail(serde_json::json!({ "name": name, "routes_deleted": routes_deleted })),
    );

    crate::app::rebuild_gateway_router(&state).await;

    Ok(Json(serde_json::json!({"status": "deleted"})))
}

// ---------------------------------------------------------------------------
// Test connection — used by the setup wizard and Add Provider dialog so
// admins can verify base URL + API key + custom headers without persisting.
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
pub struct TestProviderRequest {
    pub provider_type: String,
    /// The upstream's URL, or for Bedrock its AWS region (`us-east-1`).
    pub base_url: String,
    /// Unified request headers (auth + custom).
    #[serde(default)]
    pub headers: Vec<ProviderHeader>,
    /// Bedrock access keys, as the create request's `config` carries
    /// them. Without them a Bedrock test is signed with the saved
    /// provider's keys, or else the instance role's — unless a header
    /// carries a Bedrock API key, which is then sent unsigned.
    #[serde(default)]
    pub config: Option<TestProviderConfig>,
    /// Existing provider the test is being run against, if any. Its
    /// stored secrets fill in whatever the request leaves out: any header
    /// submitted with an empty value, and Bedrock access keys when
    /// `config` has none. The edit dialog never receives the real values
    /// back (they're redacted), so without this "Test connection" from
    /// that dialog would always hit upstream unauthenticated.
    #[serde(default)]
    pub provider_id: Option<Uuid>,
    #[serde(default)]
    pub oauth: Option<OAuthCredentialInput>,
    #[serde(
        default,
        deserialize_with = "crate::handlers::serde_util::deserialize_some"
    )]
    #[schema(value_type = Option<String>)]
    pub proxy: Option<Option<String>>,
}

/// The part of a provider's `config` a connection test reads.
#[derive(Debug, Default, serde::Deserialize, utoipa::ToSchema)]
pub struct TestProviderConfig {
    #[serde(default)]
    pub preset: Option<String>,

    #[serde(default)]
    pub aws_access_key_id: String,
    #[serde(default)]
    pub aws_secret_access_key: String,
    #[serde(default)]
    pub aws_session_token: Option<String>,
    #[serde(default)]
    pub aws_instance_role: bool,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct TestProviderResponse {
    pub success: bool,
    pub message: String,
    /// HTTP status code returned by upstream, if a response was received.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    /// Round-trip latency in milliseconds.
    pub latency_ms: u64,
    /// Number of models returned by the upstream `/v1/models` (where applicable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_count: Option<usize>,
    /// Model IDs returned by the upstream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
}

/// Authenticated route — used by the providers admin page.
#[utoipa::path(
    post,
    path = "/api/admin/providers/test",
    tag = "Providers",
    security(("bearer_token" = [])),
    request_body = TestProviderRequest,
    responses(
        (status = 200, description = "Connection test result", body = TestProviderResponse),
        (status = 400, description = "Bad request"),
        (status = 403, description = "Forbidden"),
    )
)]
pub async fn test_provider(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TestProviderRequest>,
) -> Result<Json<TestProviderResponse>, AppError> {
    // A test with a saved provider's secrets sends them where the request
    // says, as saving a new base URL for it would: it takes the permission
    // to edit the provider. Values typed into the request are the create
    // dialog's, and take the permission to create one.
    let permission = if req.provider_id.is_some() {
        "providers:update"
    } else {
        "providers:create"
    };
    auth_user
        .require_global_permission(&state.db, permission)
        .await?;

    let stored_provider = match req.provider_id {
        Some(provider_id) => {
            let provider = repo::find_live(&state.db, provider_id)
                .await?
                .ok_or(AppError::NotFound("Provider not found".into()))?;
            if provider.config_json.get("signed_in").is_some()
                && (provider.base_url != req.base_url
                    || provider.provider_type != req.provider_type)
            {
                return Err(AppError::BadRequest(
                    "An account connection uses its authorized service endpoint".into(),
                ));
            }
            Some(provider)
        }
        None => None,
    };
    let stored = stored_provider.as_ref().map(|provider| {
        ProviderMaterials::from_provider(provider, &state.config.encryption_key, Some(&state.db))
    });
    let ephemeral_oauth = match &req.oauth {
        Some(input) if !input.clear => Some(resolve_oauth_input(
            input,
            stored_provider.as_ref().map(|p| &p.config_json),
            &state.config.encryption_key,
            &state.url_validator,
        )?),
        _ => None,
    };
    let clear_stored_oauth = req.oauth.as_ref().is_some_and(|input| input.clear);
    let mut materials = test_materials(req, stored.as_ref());
    if clear_stored_oauth {
        materials.oauth = None;
    }
    materials.ephemeral_oauth = ephemeral_oauth;

    let client = outbound_client(&state, materials.options.proxy.as_deref())?;
    run_provider_test(&materials, client, &state.url_validator).await
}

/// What a connection test connects with: the request's own values, and
/// the saved provider's secrets for whatever the request leaves out.
fn test_materials(
    req: TestProviderRequest,
    stored: Option<&ProviderMaterials>,
) -> ProviderMaterials {
    let saved_header = |key: &str| Some(stored?.headers.iter().find(|(k, _)| k == key)?.1.clone());
    let headers = req
        .headers
        .into_iter()
        .map(|h| {
            let value = if h.value.is_empty() {
                saved_header(&h.key).unwrap_or_default()
            } else {
                h.value
            };
            (h.key, value)
        })
        .collect();
    // No access key id means no keys, as for a saved provider
    let preset = req
        .config
        .as_ref()
        .and_then(|c| c.preset.clone())
        .or_else(|| stored.and_then(|s| s.preset.clone()));
    let saved_aws = stored
        .map(|s| s.aws.clone())
        .unwrap_or(Credential::InstanceRole);
    let aws = match req.config {
        Some(config) if config.aws_instance_role => Credential::InstanceRole,
        Some(config) if !config.aws_access_key_id.is_empty() => {
            let secret = match &saved_aws {
                Credential::Keys {
                    access_key_id,
                    secret_access_key,
                    ..
                } if config.aws_access_key_id == *access_key_id
                    && config.aws_secret_access_key.is_empty() =>
                {
                    secret_access_key.clone()
                }
                _ => config.aws_secret_access_key,
            };
            Credential::from_keys_with_token(
                config.aws_access_key_id,
                secret,
                config.aws_session_token.filter(|token| !token.is_empty()),
            )
        }
        _ => saved_aws,
    };

    ProviderMaterials {
        name: stored.map_or_else(|| "connection test".to_string(), |s| s.name.clone()),
        provider_type: req.provider_type,
        base_url: req.base_url,
        headers,
        api_version: stored.and_then(|s| s.api_version.clone()),
        protocol: stored.and_then(|s| s.protocol),
        preset,
        chatgpt: stored.and_then(|s| s.chatgpt.clone()),
        oauth: stored.and_then(|s| s.oauth.clone()),
        ephemeral_oauth: None,
        options: ProviderOptions {
            proxy: req
                .proxy
                .unwrap_or_else(|| stored.and_then(|s| s.options.proxy.clone())),
            ..Default::default()
        },
        aws,
        // A connection test lists models; it streams nothing.
        min_speed: None,
    }
}

/// Connect to a provider and list its models.
///
/// The connection test, and the model list the import dialog and the
/// route editor offer. For Bedrock that list is its catalog: see
/// [`crate::bedrock_catalog`].
pub(crate) async fn run_provider_test(
    m: &ProviderMaterials,
    client: reqwest::Client,
    // The pluggable SSRF guard from `AppState`, not the global
    // `validate_url`: this path fetches an admin-supplied URL exactly
    // like the gateway does, so it has to honour the same swappable
    // policy — otherwise the probe paths built on it can't be
    // integration-tested against a loopback mock at all.
    validate: &think_watch_common::validation::UrlValidator,
) -> Result<Json<TestProviderResponse>, AppError> {
    if m.base_url.is_empty() {
        return Err(AppError::BadRequest("base_url is required".into()));
    }

    // 如配置了通用自定义 OAuth，优先动态获取 Bearer 令牌并覆盖静态 Authorization 头。
    let mut resolved_headers = m.headers.clone();
    if let Some(ephemeral) = &m.ephemeral_oauth {
        let cache = tw_gateway::oauth::Cache::new();
        let (access, _) = match cache.token(&m.name, ephemeral, &client).await {
            Ok(pair) => pair,
            Err(error) => {
                return Ok(Json(
                    Listing::Failed(error.msg().text.clone()).into_response(0),
                ));
            }
        };
        resolved_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
        resolved_headers.push(("authorization".to_string(), format!("Bearer {access}")));
    } else if let Some(account) = &m.oauth {
        let auth_headers = match account.headers(&client, None).await {
            Ok(headers) => headers,
            Err(error) => return Ok(Json(Listing::Failed(error.to_string()).into_response(0))),
        };
        resolved_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
        resolved_headers.extend(auth_headers);
    }

    // `client` is the shared http_client: it carries the central
    // `redirect::Policy::none()` SSRF defense and the
    // `perf.http_client_secs` timeout knob, which a fresh client built
    // here would bypass.
    if m.provider_type == CHATGPT
        || (m.preset.is_some() && !matches!(m.provider_type.as_str(), "bedrock" | "google"))
    {
        let (base_url, protocol, headers) = if m.provider_type == CHATGPT {
            let account = m.chatgpt.as_ref().ok_or_else(|| {
                AppError::BadRequest(
                    "Save the authorized ChatGPT provider before testing it".into(),
                )
            })?;
            let headers = match account.headers(&client, None).await {
                Ok(headers) => headers,
                Err(error) => return Ok(Json(Listing::Failed(error.to_string()).into_response(0))),
            };
            (
                tw_gateway::chatgpt::BASE_URL,
                tw_config::Protocol::Chatgpt,
                headers,
            )
        } else {
            validate_base_url(&m.provider_type, &m.base_url, validate)?;
            let protocol = match m.provider_type.as_str() {
                "anthropic" => tw_config::Protocol::Anthropic,
                "azure_v1" => tw_config::Protocol::OpenaiResponses,
                _ => tw_config::Protocol::OpenaiChat,
            };
            (m.base_url.as_str(), protocol, resolved_headers.clone())
        };
        let result = tw_gateway::probe(&client, base_url, &headers, Some(protocol)).await;
        let latency_ms = result.latency_ms;
        let response = if !result.ok {
            let status = result
                .error
                .as_ref()
                .and_then(|e| e.arg("status").parse::<u16>().ok());
            let message = result
                .error
                .map_or_else(|| "Provider connection failed".to_owned(), |e| e.text);
            status
                .map_or_else(
                    || Listing::Failed(message.clone()),
                    |status| Listing::Refused {
                        status,
                        message: message.clone(),
                    },
                )
                .into_response(latency_ms)
        } else {
            use tw_gateway::ModelList;
            match result.models {
                ModelList::Listed { models, .. } => Listing::Listed {
                    status: 200,
                    models: Some(models),
                }
                .into_response(latency_ms),
                ModelList::Empty => Listing::Listed {
                    status: 200,
                    models: Some(vec![]),
                }
                .into_response(latency_ms),
                ModelList::Unrecognized { .. } => TestProviderResponse {
                    success: true,
                    message: "Connected, but the model list format was not recognized".into(),
                    status_code: Some(200),
                    latency_ms,
                    model_count: None,
                    models: None,
                },
                ModelList::NotImplemented {
                    status: status @ (404 | 405 | 501),
                } => TestProviderResponse {
                    success: true,
                    message: "The upstream answered but did not provide a model list".into(),
                    status_code: Some(status),
                    latency_ms,
                    model_count: None,
                    models: None,
                },
                ModelList::NotImplemented { status } => Listing::Refused {
                    status,
                    message: "The upstream did not return its model list".into(),
                }
                .into_response(latency_ms),
            }
        };
        return Ok(Json(response));
    }

    let started;
    let listing = if m.provider_type == "bedrock" {
        // Bedrock is authenticated as the gateway authenticates it: an API
        // key in the headers, or else SigV4 with the keys or the instance
        // role. The catalog is built to match.
        let endpoint = crate::bedrock_catalog::endpoint(&m.base_url)?;
        let upstream = crate::gateway_adapters::bedrock_upstream(m);
        started = std::time::Instant::now();
        match crate::bedrock_catalog::list_models(&client, &endpoint, &upstream).await {
            Ok(models) => Listing::Listed {
                status: 200,
                models: Some(models),
            },
            Err(tw_bedrock::catalog::Failure::Status {
                status, message, ..
            }) => Listing::Refused { status, message },
            Err(tw_bedrock::catalog::Failure::Request(e)) => Listing::Failed(e),
        }
    } else {
        let url = probe_url(&m.provider_type, &m.base_url, validate)?;
        started = std::time::Instant::now();
        list_models(&client, &url, &resolved_headers).await
    };
    let latency_ms = started.elapsed().as_millis() as u64;

    Ok(Json(listing.into_response(latency_ms)))
}

/// How a provider's model listing went.
enum Listing {
    /// The upstream answered, with its models if the answer named them.
    Listed {
        status: u16,
        models: Option<Vec<String>>,
    },
    /// The upstream answered with an error.
    Refused { status: u16, message: String },
    /// No answer.
    Failed(String),
}

impl Listing {
    fn into_response(self, latency_ms: u64) -> TestProviderResponse {
        match self {
            Listing::Listed { status, models } => TestProviderResponse {
                success: true,
                message: match &models {
                    Some(ids) => format!("Connected successfully — {} models available", ids.len()),
                    None => "Connected successfully".to_string(),
                },
                status_code: Some(status),
                latency_ms,
                model_count: models.as_ref().map(Vec::len),
                models,
            },
            Listing::Refused { status, message } => TestProviderResponse {
                success: false,
                message: format!("HTTP {status}: {message}"),
                status_code: Some(status),
                latency_ms,
                model_count: None,
                models: None,
            },
            Listing::Failed(e) => TestProviderResponse {
                success: false,
                message: format!("Request failed: {e}"),
                status_code: None,
                latency_ms,
                model_count: None,
                models: None,
            },
        }
    }
}

/// GET a provider's model listing at `url`, and read the ids out of it.
async fn list_models(client: &reqwest::Client, url: &str, headers: &[(String, String)]) -> Listing {
    let mut builder = client.get(url);
    // Apply all headers directly — auth is part of the unified headers list
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let resp = match builder.send().await {
        Ok(resp) => resp,
        Err(e) => return Listing::Failed(e.to_string()),
    };

    let status = resp.status();
    let memory = match think_watch_common::resources::read_response(
        resp,
        think_watch_common::resources::policy().max_body_bytes,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return Listing::Failed(error.to_string()),
    };
    let body: serde_json::Value = think_watch_common::resources::cpu(memory.len(), || {
        serde_json::from_slice(&memory).unwrap_or(serde_json::Value::Null)
    })
    .await;
    if !status.is_success() {
        let message = body
            .get("error")
            .and_then(|e| e.get("message"))
            // Some upstreams put it at the top level
            .or_else(|| body.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or_else(|| status.canonical_reason().unwrap_or("error"));
        return Listing::Refused {
            status: status.as_u16(),
            message: message.to_string(),
        };
    }

    // Extract model list from standard shapes:
    // OpenAI/Anthropic: { "data": [{ "id": "..." }, ...] }
    // Google:           { "models": [{ "name": "models/..." }, ...] }
    let models = body
        .get("data")
        .and_then(|v| v.as_array())
        .or_else(|| body.get("models").and_then(|v| v.as_array()))
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").or_else(|| m.get("name")))
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect()
        });
    Listing::Listed {
        status: status.as_u16(),
        models,
    }
}

/// Where a provider other than Bedrock lists its models: a cheap,
/// read-only endpoint that requires auth, so a wrong key is detected too.
fn probe_url(
    provider_type: &str,
    base_url: &str,
    validate: &think_watch_common::validation::UrlValidator,
) -> Result<String, AppError> {
    validate_base_url(provider_type, base_url, validate)?;
    Ok(match provider_type {
        "google" => tw_dialect::url::upstream_url(base_url, "/v1beta/models", None),
        // anthropic / openai / azure / custom — all answer /v1/models
        _ => tw_dialect::url::upstream_url(base_url, "/v1/models", None),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minimum_speed_is_in_the_columns_ranges_or_off() {
        let ok = |t, w| min_speed(t, w).unwrap();
        assert_eq!(
            ok(None, 20),
            repo::MinSpeed {
                tokens_per_sec: None,
                window_secs: 20
            }
        );
        assert_eq!(
            ok(Some(1), 5),
            repo::MinSpeed {
                tokens_per_sec: Some(1),
                window_secs: 5
            }
        );
        assert_eq!(ok(Some(1000), 120).tokens_per_sec, Some(1000));
        for (t, w) in [
            (Some(0), 20),
            (Some(1001), 20),
            (Some(-1), 20),
            (Some(i64::MAX), 20),
            (None, 4),
            (None, 121),
            (None, 0),
        ] {
            assert!(min_speed(t, w).is_err(), "{t:?} / {w}");
        }
        assert!(
            min_speed(Some(0), 20)
                .unwrap_err()
                .to_string()
                .contains("min_speed_tokens_per_sec")
        );
        assert!(
            min_speed(None, 4)
                .unwrap_err()
                .to_string()
                .contains("min_speed_window_secs")
        );
    }

    #[test]
    fn a_patch_tells_an_absent_speed_from_a_cleared_one() {
        let absent: UpdateProviderRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(absent.min_speed_tokens_per_sec, None);
        assert_eq!(absent.min_speed_window_secs, None);
        let cleared: UpdateProviderRequest =
            serde_json::from_value(serde_json::json!({"min_speed_tokens_per_sec": null})).unwrap();
        assert_eq!(cleared.min_speed_tokens_per_sec, Some(None));
        let set: UpdateProviderRequest = serde_json::from_value(
            serde_json::json!({"min_speed_tokens_per_sec": 15, "min_speed_window_secs": 30}),
        )
        .unwrap();
        assert_eq!(set.min_speed_tokens_per_sec, Some(Some(15)));
        assert_eq!(set.min_speed_window_secs, Some(30));
    }

    fn test_hex_key() -> &'static str {
        // 32 bytes of zeroes → valid 64-char hex key for AES-256.
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    }

    #[test]
    fn encrypt_secret_round_trips() {
        let json = encrypt_secret_to_json("sk-supersecret", test_hex_key()).unwrap();
        assert!(
            JsonSecret::json_is_encrypted(&json),
            "wrapper must round-trip as the encrypted envelope"
        );
        assert!(
            !serde_json::to_string(&json)
                .unwrap()
                .contains("sk-supersecret"),
            "plaintext must not appear in stored JSON"
        );

        let plain = decrypt_secret_from_json(&json, test_hex_key()).unwrap();
        assert_eq!(plain, "sk-supersecret");
    }

    #[test]
    fn empty_plaintext_stays_empty_no_envelope() {
        // Don't burn AES on "" — the loader treats missing/empty as
        // "no credential supplied".
        let json = encrypt_secret_to_json("", test_hex_key()).unwrap();
        assert_eq!(json, serde_json::Value::String(String::new()));
        let plain = decrypt_secret_from_json(&json, test_hex_key()).unwrap();
        assert_eq!(plain, "");
    }

    #[test]
    fn bare_string_at_rest_is_rejected() {
        // No producer writes a bare non-empty string into a secret
        // slot — encountering one at read time means the row was
        // corrupted or hand-edited. Surface the error instead of
        // silently degrading to a "no credentials" downstream
        // failure.
        let bare = serde_json::Value::String("Bearer abc123".to_string());
        assert!(decrypt_secret_from_json(&bare, test_hex_key()).is_err());
    }

    #[test]
    fn encrypt_headers_wraps_every_value() {
        let headers = vec![
            ProviderHeader {
                key: "Authorization".into(),
                value: "Bearer xyz".into(),
            },
            ProviderHeader {
                key: "X-Custom".into(),
                value: "not-a-secret-but-still-encrypted".into(),
            },
        ];
        let arr = encrypt_headers_for_storage(&headers, test_hex_key()).unwrap();
        let arr = arr.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        for item in arr {
            let v = &item["value"];
            assert!(
                JsonSecret::json_is_encrypted(v),
                "every header value must be wrapped in $enc — got {v}"
            );
            assert!(
                !serde_json::to_string(v).unwrap().contains("Bearer xyz"),
                "plaintext bearer leaked"
            );
        }
    }

    #[test]
    fn encrypt_aws_secret_wraps_only_plaintext() {
        let key = test_hex_key();
        let mut cfg = serde_json::json!({
            "aws_access_key_id": "AKIA-not-sensitive",
            "aws_secret_access_key": "secretsecret",
        });
        encrypt_aws_secret_in_config(&mut cfg, key).unwrap();
        let wrapped = &cfg["aws_secret_access_key"];
        assert!(
            JsonSecret::json_is_encrypted(wrapped),
            "plaintext aws_secret_access_key must be wrapped"
        );
        assert!(
            !serde_json::to_string(&cfg)
                .unwrap()
                .contains("secretsecret"),
            "plaintext aws secret leaked into stored JSON"
        );
        // Access key id is identifier, not a secret — left alone.
        assert_eq!(cfg["aws_access_key_id"], "AKIA-not-sensitive");

        // Idempotent: a second call doesn't double-encrypt.
        let first = cfg["aws_secret_access_key"].clone();
        encrypt_aws_secret_in_config(&mut cfg, key).unwrap();
        assert_eq!(cfg["aws_secret_access_key"], first);
    }

    /// A URL check that fails if it is asked at all.
    fn refuse_urls() -> think_watch_common::validation::UrlValidator {
        std::sync::Arc::new(|url: &str| {
            Err(AppError::BadRequest(format!("URL check asked about {url}")))
        })
    }

    fn saved_bedrock() -> ProviderMaterials {
        ProviderMaterials {
            name: "saved".into(),
            provider_type: "bedrock".into(),
            base_url: "us-east-1".into(),
            headers: vec![("Authorization".into(), "Bearer ABSK-saved".into())],
            api_version: None,
            protocol: None,
            preset: None,
            chatgpt: None,
            oauth: None,
            ephemeral_oauth: None,
            options: ProviderOptions::default(),
            aws: keys("AKIA-saved", "secret-saved"),
            min_speed: None,
        }
    }

    fn bedrock_test(headers: &[(&str, &str)], keys: Option<(&str, &str)>) -> TestProviderRequest {
        TestProviderRequest {
            provider_type: "bedrock".into(),
            base_url: "eu-west-1".into(),
            headers: headers
                .iter()
                .map(|(k, v)| ProviderHeader {
                    key: k.to_string(),
                    value: v.to_string(),
                })
                .collect(),
            config: keys.map(|(ak, sk)| TestProviderConfig {
                aws_access_key_id: ak.into(),
                aws_secret_access_key: sk.into(),
                ..Default::default()
            }),
            provider_id: None,
            oauth: None,
            proxy: None,
        }
    }

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.to_string(), b.to_string())
    }

    fn keys(id: &str, secret: &str) -> Credential {
        Credential::Keys {
            access_key_id: id.into(),
            secret_access_key: secret.into(),
            session_token: None,
        }
    }

    #[test]
    fn a_test_takes_what_it_leaves_out_from_the_saved_provider() {
        // The edit dialog gets secrets back redacted and has no fields for
        // access keys: a blank header and no keys mean "the saved ones"
        let m = test_materials(
            bedrock_test(&[("Authorization", "")], None),
            Some(&saved_bedrock()),
        );
        assert_eq!(m.headers, [pair("Authorization", "Bearer ABSK-saved")]);
        assert_eq!(m.aws, keys("AKIA-saved", "secret-saved"));
        // The region under test is the one in the dialog
        assert_eq!(m.base_url, "eu-west-1");
    }

    #[test]
    fn a_tests_own_credentials_win_over_the_saved_ones() {
        let m = test_materials(
            bedrock_test(
                &[("Authorization", "Bearer ABSK-new")],
                Some(("AKIA-new", "secret-new")),
            ),
            Some(&saved_bedrock()),
        );
        assert_eq!(m.headers, [pair("Authorization", "Bearer ABSK-new")]);
        assert_eq!(m.aws, keys("AKIA-new", "secret-new"));
    }

    #[test]
    fn a_new_providers_test_has_only_its_own_credentials() {
        let m = test_materials(bedrock_test(&[], Some(("AKIA-new", "secret-new"))), None);
        assert_eq!(m.aws, keys("AKIA-new", "secret-new"));
        // No access key id, no keys: the instance role signs
        let m = test_materials(bedrock_test(&[("Authorization", "")], Some(("", ""))), None);
        assert_eq!(m.aws, Credential::InstanceRole);
        assert_eq!(m.headers, [pair("Authorization", "")]);
        // An access key ID without its secret cannot sign: refused, not signed with nothing
        let m = test_materials(bedrock_test(&[], Some(("AKIA-new", ""))), None);
        assert!(matches!(m.aws, Credential::Unusable(_)), "{:?}", m.aws);
    }

    #[tokio::test]
    async fn a_bedrock_test_refuses_anything_but_a_region() {
        // The host is built from the region, so nothing is sent anywhere
        let allow_urls: think_watch_common::validation::UrlValidator =
            std::sync::Arc::new(|_: &str| Ok(()));
        for bad in ["https://bedrock.us-east-1.amazonaws.com", "evil.example#"] {
            let req = TestProviderRequest {
                base_url: bad.into(),
                ..bedrock_test(&[], Some(("AKIA-new", "secret-new")))
            };
            let m = test_materials(req, None);
            let result = run_provider_test(&m, reqwest::Client::new(), &allow_urls).await;
            assert!(result.is_err(), "{bad}");
        }
    }

    #[test]
    fn other_providers_still_go_through_the_url_check() {
        assert!(probe_url("openai", "https://api.openai.com", &refuse_urls()).is_err());
    }

    #[test]
    fn changing_bedrock_auth_discards_the_previous_identity() {
        let key = test_hex_key();
        let mut config = serde_json::json!({
            "headers": [{ "key": "Authorization", "value": encrypt_secret_to_json("Bearer example", key).unwrap() }],
        });
        BedrockAuthUpdate::AccessKeys {
            access_key_id: "test-access".into(),
            secret_access_key: Some("test-secret".into()),
            session_token: Some("test-session".into()),
        }
        .apply(&mut config, key)
        .unwrap();
        assert!(config["headers"].as_array().unwrap().is_empty());
        assert!(JsonSecret::json_is_encrypted(
            &config["aws_secret_access_key"]
        ));

        BedrockAuthUpdate::AccessKeys {
            access_key_id: "test-access".into(),
            secret_access_key: None,
            session_token: Some(String::new()),
        }
        .apply(&mut config, key)
        .unwrap();
        assert!(config.get("aws_session_token").is_none());
        assert_eq!(
            decrypt_secret_from_json(&config["aws_secret_access_key"], key).unwrap(),
            "test-secret"
        );

        BedrockAuthUpdate::InstanceRole
            .apply(&mut config, key)
            .unwrap();
        assert!(config.get("aws_access_key_id").is_none());
        assert!(config.get("aws_secret_access_key").is_none());
    }

    #[test]
    fn wrong_key_fails_decrypt() {
        let json = encrypt_secret_to_json("topsecret", test_hex_key()).unwrap();
        let other = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let err = decrypt_secret_from_json(&json, other).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("decrypt"),
            "expected decrypt failure, got: {msg}"
        );
    }

    #[test]
    fn provider_options_validates_reasoning_history_and_new_fields() {
        let mut opts = ProviderOptions {
            use_client_prompt_cache_key: true,
            on_proxy_fail: tw_config::OnProxyFail::Direct,
            reasoning_history: tw_config::ReasoningHistory::ContentBlocks,
            reasoning_history_group: Some("vendor-cluster-a".into()),
            ..Default::default()
        };
        opts.validate("openai").unwrap();

        opts.reasoning_history_group = Some("   ".into());
        assert!(opts.validate("openai").is_err());

        opts.reasoning_history_group = Some("a".repeat(65));
        assert!(opts.validate("openai").is_err());

        opts.reasoning_history_group = Some("bad\nline".into());
        assert!(opts.validate("openai").is_err());
    }

    #[test]
    fn apply_oauth_encrypts_preserves_blank_secrets_and_clears() {
        let key = test_hex_key();
        let allow_urls: think_watch_common::validation::UrlValidator =
            std::sync::Arc::new(|_: &str| Ok(()));

        let mut config = serde_json::json!({
            "headers": [
                { "key": "Authorization", "value": encrypt_secret_to_json("Bearer static-key", key).unwrap() },
                { "key": "X-Custom", "value": encrypt_secret_to_json("keep", key).unwrap() }
            ]
        });

        let create_input = OAuthCredentialInput {
            endpoint: "https://auth.example.com/oauth/token".into(),
            refresh_token: Some("rt-initial".into()),
            access_token: Some("at-initial".into()),
            client_id: Some("cid-1".into()),
            client_secret: Some("csec-initial".into()),
            refresh_before: Some("5m".into()),
            ..Default::default()
        };
        apply_oauth_config("custom", &create_input, &mut config, None, key, &allow_urls).unwrap();

        assert!(JsonSecret::json_is_encrypted(
            &config[OAUTH_CREDENTIAL_FIELD]
        ));
        assert_eq!(
            config[OAUTH_META_FIELD]["endpoint"],
            "https://auth.example.com/oauth/token"
        );
        assert_eq!(config[OAUTH_META_FIELD]["has_refresh_token"], true);
        assert_eq!(config[OAUTH_META_FIELD]["has_client_secret"], true);
        // 静态 Authorization 头已被清理，自定义头保留
        let headers = config["headers"].as_array().unwrap();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0]["key"], "X-Custom");

        // 编辑时留空敏感字段应保留原密文
        let snapshot = config.clone();
        let edit_input = OAuthCredentialInput {
            endpoint: "https://auth.example.com/oauth/token".into(),
            client_id: Some("cid-2".into()),
            refresh_before: Some("10m".into()),
            ..Default::default()
        };
        apply_oauth_config(
            "custom",
            &edit_input,
            &mut config,
            Some(&snapshot),
            key,
            &allow_urls,
        )
        .unwrap();
        let restored = OAuthCredential::decrypt(&config[OAUTH_CREDENTIAL_FIELD], key).unwrap();
        assert_eq!(restored.oauth.refresh, "rt-initial");
        assert_eq!(restored.oauth.access.as_deref(), Some("at-initial"));
        assert_eq!(restored.oauth.client_id.as_deref(), Some("cid-2"));
        assert_eq!(
            restored.oauth.client_secret.as_deref(),
            Some("csec-initial")
        );
        assert_eq!(restored.oauth.refresh_before.as_deref(), Some("10m"));

        // clear=true 移除 OAuth 凭据与摘要
        let clear_input = OAuthCredentialInput {
            clear: true,
            ..Default::default()
        };
        apply_oauth_config(
            "custom",
            &clear_input,
            &mut config,
            Some(&snapshot),
            key,
            &allow_urls,
        )
        .unwrap();
        assert!(config.get(OAUTH_CREDENTIAL_FIELD).is_none());
        assert!(config.get(OAUTH_META_FIELD).is_none());

        // chatgpt / bedrock 不允许配置自定义 OAuth
        assert!(
            apply_oauth_config(
                "chatgpt",
                &create_input,
                &mut config,
                None,
                key,
                &allow_urls
            )
            .is_err()
        );
        assert!(
            apply_oauth_config(
                "bedrock",
                &create_input,
                &mut config,
                None,
                key,
                &allow_urls
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod header_plumbing_tests {
    use super::*;

    fn test_hex_key() -> &'static str {
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    }

    fn config_with_header(key: &str, value: &str) -> serde_json::Value {
        let headers = encrypt_headers_for_storage(
            &[ProviderHeader {
                key: key.to_string(),
                value: value.to_string(),
            }],
            test_hex_key(),
        )
        .unwrap();
        serde_json::json!({ "headers": headers })
    }

    #[test]
    fn stored_headers_decrypt_back_to_plaintext() {
        // Regression: `serde_json::from_value::<Vec<ProviderHeader>>`
        // over the stored array can never succeed — `value` is a
        // `{"$enc": …}` object, not a String — so the remote-model
        // probe silently ran with zero headers and got a 401 from
        // upstream. The decrypt path must hand back the real value.
        let config = config_with_header("x-api-key", "sk-remote-probe");
        let headers = decrypt_headers_from_config(&config, test_hex_key(), "p");
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].key, "x-api-key");
        assert_eq!(headers[0].value, "sk-remote-probe");
    }

    #[test]
    fn blank_header_patch_keeps_stored_secret() {
        let config = config_with_header("x-api-key", "sk-keep-me");
        let merged = merge_headers_for_storage(
            &[ProviderHeader {
                key: "x-api-key".to_string(),
                value: String::new(),
            }],
            &config,
            test_hex_key(),
        )
        .unwrap();
        assert_eq!(merged, config["headers"], "blank must reuse the ciphertext");
    }

    #[test]
    fn non_blank_header_patch_overwrites_stored_secret() {
        let config = config_with_header("x-api-key", "sk-old");
        let merged = merge_headers_for_storage(
            &[ProviderHeader {
                key: "x-api-key".to_string(),
                value: "sk-new".to_string(),
            }],
            &config,
            test_hex_key(),
        )
        .unwrap();
        let decrypted = decrypt_headers_from_config(
            &serde_json::json!({ "headers": merged }),
            test_hex_key(),
            "p",
        );
        assert_eq!(decrypted[0].value, "sk-new");
    }
}
