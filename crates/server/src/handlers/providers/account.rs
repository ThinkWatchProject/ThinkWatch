//! Enterprise admin sessions for Core provider account authorization.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, types::Json as DbJson};
use think_watch_common::errors::AppError;
use think_watch_gateway::chatgpt_account::{AccountMeta, Credential, PROVIDER_TYPE};
use tw_gateway::{
    chatgpt::{self, device},
    zai,
};
use uuid::Uuid;

use crate::{app::AppState, middleware::auth_guard::AuthUser};

const TTL: i64 = 15 * 60;
/// 导入的 `access_token` 至少距离过期超过 5 分钟才直接用于探测，否则先用 `refresh_token` 换发新令牌。
const IMPORT_ACCESS_FRESH_SECS: i64 = 300;
const MAX_TOKEN_LEN: usize = 8192;
const MAX_ACCOUNT_ID_LEN: usize = 256;

#[derive(Deserialize)]
pub struct Start {
    provider_id: Option<Uuid>,
    #[serde(default)]
    kind: Kind,
    proxy: Option<String>,
}

/// 管理员直接导入 ChatGPT 账号的 `refresh_token` 与可选 `access_token` / `account_id`。
#[derive(Deserialize)]
pub struct ImportChatgpt {
    provider_id: Option<Uuid>,
    proxy: Option<String>,
    refresh_token: String,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    account_id: Option<String>,
}

#[derive(Serialize)]
pub struct ImportedChatgpt {
    pub id: String,
    pub account: AccountMeta,
}

/// 事务性消费授权会话后取出的加密凭据与可选脱敏账号元数据。
pub(super) struct ApprovedAccount {
    pub credential: Value,
    pub meta: Option<Value>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    #[default]
    Chatgpt,
    Zai,
    Bigmodel,
}

impl Kind {
    fn zai_family(self) -> Option<zai::Family> {
        match self {
            Self::Chatgpt => None,
            Self::Zai => Some(zai::Family::Zai),
            Self::Bigmodel => Some(zai::Family::Bigmodel),
        }
    }

    pub(super) fn for_zai_endpoint(url: &str) -> Option<Self> {
        let endpoints = zai::Endpoints::default();
        [Self::Zai, Self::Bigmodel].into_iter().find(|kind| {
            kind.zai_family()
                .is_some_and(|family| endpoints.upstream(family) == url.trim_end_matches('/'))
        })
    }

    pub(super) fn matches_provider(self, provider_type: &str, url: &str) -> bool {
        match self {
            Self::Chatgpt => provider_type == PROVIDER_TYPE && url == chatgpt::BASE_URL,
            _ => provider_type == "anthropic" && Self::for_zai_endpoint(url) == Some(self),
        }
    }

    pub(super) fn signed_in(self) -> Option<tw_config::SignedIn> {
        self.zai_family().map(zai::Family::signed_in)
    }
}

#[derive(Serialize, Deserialize)]
struct Session {
    provider_id: Option<Uuid>,
    kind: Kind,
    outcome: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Pending,
    Approved {
        credential: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<Value>,
    },
    Failed {
        message: String,
    },
}

#[derive(Serialize)]
pub struct Status {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

fn permission(provider_id: Option<Uuid>) -> &'static str {
    if provider_id.is_some() {
        "providers:update"
    } else {
        "providers:create"
    }
}

fn expired() -> AppError {
    AppError::NotFound("The provider authorization session has expired".into())
}

async fn read(db: &PgPool, owner: Uuid, id: Uuid) -> Result<Session, AppError> {
    let session: Option<DbJson<Session>> = sqlx::query_scalar(
        "SELECT session FROM provider_account_login_sessions
         WHERE id = $1 AND owner_id = $2 AND expires_at > now()",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(db)
    .await?;
    session.map(|DbJson(session)| session).ok_or_else(expired)
}

pub async fn start(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(request): Json<Start>,
) -> Result<Json<tw_api::ChatgptLogin>, AppError> {
    auth.require_global_permission(&state.db, permission(request.provider_id))
        .await?;
    if let Some(id) = request.provider_id {
        let provider = crate::services::provider_repository::find_live(&state.db, id)
            .await?
            .ok_or_else(|| AppError::NotFound("Provider not found".into()))?;
        if !request
            .kind
            .matches_provider(&provider.provider_type, &provider.base_url)
        {
            return Err(AppError::BadRequest(
                "This account does not match the provider".into(),
            ));
        }
    }

    let http = super::outbound_client(&state, request.proxy.as_deref())?;
    let endpoints = zai::Endpoints::default();
    let id = Uuid::new_v4();
    let mut login = tw_api::ChatgptLogin {
        id: id.to_string(),
        authorize_url: None,
        user_code: None,
        verification_url: None,
        expires_in_secs: TTL as u64,
    };
    let authorization = if let Some(family) = request.kind.zai_family() {
        let flow = zai::request(&http, &endpoints, family).await.map_err(|_| {
            AppError::ServiceUnavailable("Could not start the provider authorization".into())
        })?;
        login.expires_in_secs = flow.expires_in().as_secs().max(1);
        login.authorize_url = Some(flow.authorize_url().to_string());
        Authorization::Zai {
            flow,
            endpoints,
            family,
        }
    } else {
        let code = device::request(&http, chatgpt::ISSUER).await.map_err(|(status, _)| {
            if status == reqwest::StatusCode::CONFLICT {
                AppError::Conflict("ChatGPT device authorization is unavailable. Check the account's device-code sign-in setting.".into())
            } else {
                AppError::ServiceUnavailable("Could not start the ChatGPT authorization".into())
            }
        })?;
        login.user_code = Some(code.user_code().to_owned());
        login.verification_url = Some(chatgpt::device_page_url(chatgpt::ISSUER));
        Authorization::Chatgpt(code)
    };
    let pending = Session {
        provider_id: request.provider_id,
        kind: request.kind,
        outcome: Outcome::Pending,
    };
    let ttl = i64::try_from(login.expires_in_secs).unwrap_or(TTL);
    sqlx::query(
        "INSERT INTO provider_account_login_sessions (id, owner_id, session, expires_at)
         VALUES ($1, $2, $3, now() + make_interval(secs => $4::bigint::double precision))",
    )
    .bind(id)
    .bind(auth.claims.sub)
    .bind(DbJson(&pending))
    .bind(ttl)
    .execute(&state.db)
    .await?;
    tokio::spawn(finish(state, id, pending, http, authorization));
    Ok(Json(login))
}

enum Authorization {
    Chatgpt(device::DeviceCode),
    Zai {
        flow: zai::Flow,
        endpoints: zai::Endpoints,
        family: zai::Family,
    },
}

enum AuthorizationError {
    Expired,
    Failed,
}

/// 校验导入的令牌文本格式，拒绝空串、超长值与控制字符。
fn validate_import_input(
    req: &ImportChatgpt,
) -> Result<(String, Option<String>, Option<String>), AppError> {
    let check = |raw: &str, name: &str, max_len: usize| -> Result<String, AppError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > max_len || trimmed.chars().any(|c| c.is_control())
        {
            return Err(AppError::BadRequest(format!(
                "Invalid {name}: must be non-empty, at most {max_len} characters, and contain no control characters"
            )));
        }
        Ok(trimmed.to_string())
    };
    let refresh = check(&req.refresh_token, "refresh_token", MAX_TOKEN_LEN)?;
    let access = match req
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(value) => Some(check(value, "access_token", MAX_TOKEN_LEN)?),
        None => None,
    };
    let account_id = match req
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(value) => Some(check(value, "account_id", MAX_ACCOUNT_ID_LEN)?),
        None => None,
    };
    Ok((refresh, access, account_id))
}

/// 判断已提供的 `access_token` 是否距离过期尚余足够时间，可直接用于联网探测。
fn access_token_is_fresh(credential: &Credential, now: chrono::DateTime<chrono::Utc>) -> bool {
    let Some(_) = credential.access_token() else {
        return false;
    };
    match credential.expires_at() {
        Some(exp) => exp.timestamp() - now.timestamp() > IMPORT_ACCESS_FRESH_SECS,
        // 未能解析出 exp（例如非标准令牌）时仍先尝试探测，401 再触发 refresh
        None => true,
    }
}

/// 管理员直接通过 `refresh_token` 与可选 `access_token` 导入 ChatGPT 账号凭据。
/// 通过指定出站代理完成在线校验并加密写入一次性授权会话，后续由创建/保存提供商接口事务性消费。
pub async fn import_chatgpt(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(request): Json<ImportChatgpt>,
) -> Result<Json<ImportedChatgpt>, AppError> {
    auth.require_global_permission(&state.db, permission(request.provider_id))
        .await?;
    if let Some(id) = request.provider_id {
        let provider = crate::services::provider_repository::find_live(&state.db, id)
            .await?
            .ok_or_else(|| AppError::NotFound("Provider not found".into()))?;
        if !Kind::Chatgpt.matches_provider(&provider.provider_type, &provider.base_url) {
            return Err(AppError::BadRequest(
                "This account does not match the provider".into(),
            ));
        }
    }
    let (refresh_token, access_token, account_id) = validate_import_input(&request)?;
    let http = super::outbound_client(&state, request.proxy.as_deref())?;
    let mut credential = Credential::from_imported(refresh_token, access_token, account_id);
    let usage_url = chatgpt::wham_url(chatgpt::BASE_URL, "usage");

    // 若提供了尚未临近过期的 access_token，优先探测 wham/usage，避免提前消耗一次 refresh_token 轮换
    let mut verified = false;
    if access_token_is_fresh(&credential, chrono::Utc::now())
        && let Some(access) = credential.access_token()
    {
        let headers = credential.request_headers(access);
        let resp =
            chatgpt::account_api::send(&http, reqwest::Method::GET, &usage_url, &headers, None)
                .await
                .map_err(|error| {
                    tracing::warn!(code = error.code, "导入 ChatGPT 令牌时连接后端失败");
                    AppError::ServiceUnavailable("Could not reach the ChatGPT backend".into())
                })?;
        if resp.status().is_success() {
            chatgpt::account_api::decode(resp).await.map_err(|error| {
                tracing::warn!(code = error.code, "导入 ChatGPT 令牌时后端响应解析失败");
                AppError::ServiceUnavailable(
                    "The ChatGPT backend returned an unexpected response".into(),
                )
            })?;
            verified = true;
        } else if resp.status() != reqwest::StatusCode::UNAUTHORIZED {
            let status = resp.status().as_u16();
            tracing::warn!(status, "导入 ChatGPT 令牌探测被后端拒绝");
            return Err(AppError::BadRequest(format!(
                "ChatGPT backend rejected the imported access token (HTTP {status})"
            )));
        }
    }

    if !verified {
        let fresh_access = credential.refresh_now(&http).await.map_err(|error| {
            tracing::warn!(
                needs_login = error.needs_login(),
                error = %error.msg().text,
                "导入 ChatGPT 令牌时使用 refresh_token 换发失败"
            );
            if error.needs_login() {
                AppError::BadRequest(
                    "The imported refresh token was rejected by OpenAI. Check the token and try again."
                        .into(),
                )
            } else {
                AppError::ServiceUnavailable(
                    "Could not verify the imported refresh token with OpenAI".into(),
                )
            }
        })?;
        let headers = credential.request_headers(&fresh_access);
        let resp =
            chatgpt::account_api::send(&http, reqwest::Method::GET, &usage_url, &headers, None)
                .await
                .map_err(|error| {
                    tracing::warn!(code = error.code, "刷新后探测 ChatGPT 后端失败");
                    AppError::ServiceUnavailable("Could not reach the ChatGPT backend".into())
                })?;
        chatgpt::account_api::decode(resp).await.map_err(|error| {
            tracing::warn!(code = error.code, "刷新后探测 ChatGPT 后端响应失败");
            AppError::BadRequest("The refreshed token could not access the ChatGPT backend".into())
        })?;
    }

    let encrypted = credential.encrypt(&state.config.encryption_key)?;
    let meta = credential.account_meta(None);
    let meta_json = serde_json::to_value(&meta).map_err(anyhow::Error::from)?;
    let id = Uuid::new_v4();
    let approved = Session {
        provider_id: request.provider_id,
        kind: Kind::Chatgpt,
        outcome: Outcome::Approved {
            credential: encrypted,
            meta: Some(meta_json),
        },
    };
    sqlx::query(
        "INSERT INTO provider_account_login_sessions (id, owner_id, session, expires_at)
         VALUES ($1, $2, $3, now() + make_interval(secs => $4::bigint::double precision))",
    )
    .bind(id)
    .bind(auth.claims.sub)
    .bind(DbJson(&approved))
    .bind(TTL)
    .execute(&state.db)
    .await?;

    tracing::info!(
        session_id = %id,
        provider_id = ?request.provider_id,
        has_email = meta.email.is_some(),
        plan = ?meta.plan,
        "管理员已导入并验证 ChatGPT 账号令牌"
    );
    state.audit.log(
        auth.audit("provider.chatgpt_token_imported")
            .resource("provider")
            .resource_id(
                request
                    .provider_id
                    .map_or_else(|| id.to_string(), |pid| pid.to_string()),
            )
            .detail(serde_json::json!({
                "provider_id": request.provider_id,
                "plan": &meta.plan,
            })),
    );

    Ok(Json(ImportedChatgpt {
        id: id.to_string(),
        account: meta,
    }))
}

async fn finish(
    state: AppState,
    id: Uuid,
    mut session: Session,
    http: reqwest::Client,
    authorization: Authorization,
) {
    let authorized = async {
        let encryption_key = &state.config.encryption_key;
        match authorization {
            Authorization::Chatgpt(code) => device::wait(
                &http,
                chatgpt::ISSUER,
                chatgpt::TOKEN_ENDPOINT,
                code,
                Duration::from_secs(TTL as u64),
            )
            .await
            .map_err(|error| match error {
                device::WaitError::Expired => AuthorizationError::Expired,
                device::WaitError::Failed(_) => AuthorizationError::Failed,
            })
            .and_then(|tokens| {
                let cred = Credential::from_tokens(&tokens);
                let encrypted = cred
                    .encrypt(encryption_key)
                    .map_err(|_| AuthorizationError::Failed)?;
                let meta = serde_json::to_value(cred.account_meta(Some(&tokens.id_token)))
                    .map_err(|_| AuthorizationError::Failed)?;
                Ok((encrypted, Some(meta)))
            }),
            Authorization::Zai {
                flow,
                endpoints,
                family,
            } => zai::wait(&http, &endpoints, family, flow)
                .await
                .map_err(|error| match error {
                    zai::WaitError::Expired => AuthorizationError::Expired,
                    zai::WaitError::Failed(_) => AuthorizationError::Failed,
                })
                .and_then(|(key, _)| {
                    super::encrypt_secret_to_json(&key, encryption_key)
                        .map(|credential| (credential, None))
                        .map_err(|_| AuthorizationError::Failed)
                }),
        }
    };
    let cancelled = async {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let active = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM provider_account_login_sessions
                 WHERE id = $1 AND expires_at > now())",
            )
            .bind(id)
            .fetch_one(&state.db)
            .await;
            if matches!(active, Ok(false)) {
                return;
            }
        }
    };
    let result = tokio::select! {
        result = authorized => result,
        () = cancelled => return,
    };
    session.outcome = match result {
        Ok((credential, meta)) => Outcome::Approved { credential, meta },
        Err(AuthorizationError::Expired) => Outcome::Failed {
            message: "The provider authorization session has expired".into(),
        },
        Err(AuthorizationError::Failed) => Outcome::Failed {
            message: "Provider authorization failed. Start a new authorization to try again."
                .into(),
        },
    };
    // Updating only live rows keeps cancelled or expired sessions gone.
    if let Err(error) = sqlx::query(
        "UPDATE provider_account_login_sessions
         SET session = $2, expires_at = now() + make_interval(secs => $3::bigint::double precision)
         WHERE id = $1 AND expires_at > now()",
    )
    .bind(id)
    .bind(DbJson(session))
    .bind(TTL)
    .execute(&state.db)
    .await
    {
        tracing::warn!(%id, %error, "Could not save provider authorization result");
    }
}

pub async fn status(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Status>, AppError> {
    let session = read(&state.db, auth.claims.sub, id).await?;
    auth.require_global_permission(&state.db, permission(session.provider_id))
        .await?;
    Ok(Json(session.public_status()))
}

impl Session {
    fn public_status(&self) -> Status {
        let (status, message) = match &self.outcome {
            Outcome::Pending => ("pending", None),
            Outcome::Approved { .. } => ("approved", None),
            Outcome::Failed { message } => ("failed", Some(message.clone())),
        };
        Status { status, message }
    }
}

pub async fn cancel(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<axum::http::StatusCode, AppError> {
    let session = read(&state.db, auth.claims.sub, id).await?;
    auth.require_global_permission(&state.db, permission(session.provider_id))
        .await?;
    sqlx::query("DELETE FROM provider_account_login_sessions WHERE id = $1 AND owner_id = $2")
        .bind(id)
        .bind(auth.claims.sub)
        .execute(&state.db)
        .await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Claim the approval inside the provider write transaction. Rollback
/// restores it, and competing saves can only claim it once.
pub(super) async fn claim(
    tx: &mut PgConnection,
    owner: Uuid,
    id: Uuid,
    provider_id: Option<Uuid>,
    kind: Kind,
) -> Result<ApprovedAccount, AppError> {
    let session: Option<DbJson<Session>> = sqlx::query_scalar(
        "DELETE FROM provider_account_login_sessions
         WHERE id = $1 AND owner_id = $2 AND expires_at > clock_timestamp()
         RETURNING session",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(tx)
    .await?;
    session
        .ok_or_else(expired)?
        .0
        .approved_for(provider_id, kind)
}

impl Session {
    fn approved_for(
        self,
        provider_id: Option<Uuid>,
        kind: Kind,
    ) -> Result<ApprovedAccount, AppError> {
        if self.provider_id == provider_id
            && self.kind == kind
            && let Outcome::Approved { credential, meta } = self.outcome
        {
            return Ok(ApprovedAccount { credential, meta });
        }
        Err(AppError::Conflict(
            "Finish the authorization for this provider first".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_approval_is_bound_to_the_provider_and_service() {
        let provider_id = Some(Uuid::new_v4());
        let approved = || Session {
            provider_id,
            kind: Kind::Bigmodel,
            outcome: Outcome::Approved {
                credential: json!({"$enc": "test"}),
                meta: None,
            },
        };
        assert!(approved().approved_for(None, Kind::Bigmodel).is_err());
        assert!(approved().approved_for(provider_id, Kind::Zai).is_err());
        assert_eq!(
            approved()
                .approved_for(provider_id, Kind::Bigmodel)
                .unwrap()
                .credential,
            json!({"$enc": "test"})
        );
        assert_eq!(
            serde_json::to_value(approved().public_status()).unwrap(),
            json!({"status":"approved"})
        );
    }

    #[test]
    fn import_input_validates_required_refresh_and_optional_fields() {
        let ok = validate_import_input(&ImportChatgpt {
            provider_id: None,
            proxy: None,
            refresh_token: "  rt-valid  ".into(),
            access_token: Some("  at-valid  ".into()),
            account_id: Some("   ".into()),
        })
        .expect("合法令牌导入参数应通过校验");
        assert_eq!(ok, ("rt-valid".into(), Some("at-valid".into()), None));

        for bad in ["", "   ", "bad\ntoken"] {
            assert!(
                validate_import_input(&ImportChatgpt {
                    provider_id: None,
                    proxy: None,
                    refresh_token: bad.into(),
                    access_token: None,
                    account_id: None,
                })
                .is_err()
            );
        }
    }

    #[test]
    fn an_account_is_bound_to_its_core_service_endpoint() {
        let endpoints = zai::Endpoints::default();
        assert!(
            Kind::Bigmodel.matches_provider("anthropic", endpoints.upstream(zai::Family::Bigmodel))
        );
        assert!(
            !Kind::Bigmodel.matches_provider("anthropic", endpoints.upstream(zai::Family::Zai))
        );
        assert!(
            !Kind::Bigmodel.matches_provider("openai", endpoints.upstream(zai::Family::Bigmodel))
        );
        assert!(!Kind::Chatgpt.matches_provider(PROVIDER_TYPE, "https://example.org"));
    }
}
