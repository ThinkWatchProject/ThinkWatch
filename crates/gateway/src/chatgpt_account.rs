//! 企业版对 Core ChatGPT OAuth 凭据的加密存储与分布式串行刷新适配器。

use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Utc};
use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use think_watch_common::errors::AppError;
use think_watch_common::json_secret::JsonSecret;
use tw_gateway::{chatgpt, oauth};
use uuid::Uuid;

use crate::error::GatewayError;

pub const PROVIDER_TYPE: &str = "chatgpt";
pub const CREDENTIAL_FIELD: &str = "chatgpt_credential";
/// 脱敏后的账号元数据字段，不含任何令牌明文，可安全返回给管理端界面展示。
pub const ACCOUNT_META_FIELD: &str = "account_meta";

/// 供管理端列表与编辑界面展示的脱敏账号状态信息。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<tw_api::ChatgptPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub needs_login: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// 从 JWT 的 payload 段解析 `exp` 字段并转为 UTC 时间。
/// 不做签名校验：仅用于读取导入或换发令牌的过期时间，不用于鉴权决策。
pub fn jwt_expires_at(jwt: &str) -> Option<DateTime<Utc>> {
    let payload = jwt.split('.').nth(1)?.trim_end_matches('=');
    let bytes = BASE64URL_NOPAD.decode(payload.as_bytes()).ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let exp = claims.get("exp")?.as_i64()?;
    DateTime::from_timestamp(exp, 0)
}

#[derive(Serialize, Deserialize)]
pub struct Credential {
    oauth: tw_config::OAuth,
    account_id: Option<String>,
}

impl Credential {
    /// 从设备码授权换回的完整令牌构造凭据。
    pub fn from_tokens(tokens: &chatgpt::Tokens) -> Self {
        let (oauth, account_id) = chatgpt::provider_credentials(chatgpt::TOKEN_ENDPOINT, tokens);
        Self { oauth, account_id }
    }

    /// 从管理员直接导入的 `refresh_token`（必填）与可选的 `access_token` / `account_id` 构造凭据。
    /// 若提供了 `access_token`，自动解码其 JWT 提取 `account_id` 与过期时间 `expires_at`。
    pub fn from_imported(
        refresh_token: String,
        access_token: Option<String>,
        explicit_account_id: Option<String>,
    ) -> Self {
        let jwt_info = access_token.as_deref().map(chatgpt::account);
        let account_id = explicit_account_id
            .filter(|id| !id.is_empty())
            .or_else(|| jwt_info.and_then(|info| info.account_id));
        let expires_at = access_token
            .as_deref()
            .and_then(jwt_expires_at)
            .map(|dt| dt.to_rfc3339());
        let oauth = tw_config::OAuth {
            access: access_token,
            expires_at,
            refresh: refresh_token,
            endpoint: chatgpt::TOKEN_ENDPOINT.to_string(),
            client_id: Some(chatgpt::CLIENT_ID.to_string()),
            client_secret: None,
            refresh_before: None,
        };
        Self { oauth, account_id }
    }

    pub fn access_token(&self) -> Option<&str> {
        self.oauth.access.as_deref().filter(|s| !s.is_empty())
    }

    pub fn expires_at(&self) -> Option<DateTime<Utc>> {
        self.oauth
            .expires_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
    }

    /// 提取供界面展示的脱敏账号元数据（优先读 `id_token`，缺失时回落读 `access_token`）。
    pub fn account_meta(&self, id_token: Option<&str>) -> AccountMeta {
        let from_id = id_token.map(chatgpt::account).unwrap_or_default();
        let from_access = self
            .oauth
            .access
            .as_deref()
            .map(chatgpt::account)
            .unwrap_or_default();
        AccountMeta {
            email: from_id.email.or(from_access.email),
            plan: from_id.plan.or(from_access.plan),
            expires_at: self.oauth.expires_at.clone(),
            needs_login: false,
            last_error: None,
        }
    }

    /// 构造发往 ChatGPT 后端接口的鉴权请求头。
    pub fn request_headers(&self, access: &str) -> Vec<(String, String)> {
        self.headers(access)
    }

    /// 立即用当前的 `refresh_token` 换发新的 `access_token` 并同步更新本凭据（含可能轮换的 `refresh_token`）。
    pub async fn refresh_now(
        &mut self,
        client: &reqwest::Client,
    ) -> Result<String, oauth::OauthError> {
        let mut oauth_cfg = self.oauth.clone();
        // 强制跳过缓存直接走一次 refresh 换发
        oauth_cfg.access = None;
        oauth_cfg.expires_at = None;
        let cache = oauth::Cache::new();
        let (access, renewed) = cache.token("chatgpt-import", &oauth_cfg, client).await?;
        if let Some(renewed) = renewed {
            self.oauth.access = Some(renewed.access.clone());
            self.oauth.expires_at = renewed
                .expires_at
                .or_else(|| jwt_expires_at(&renewed.access).map(|dt| dt.to_rfc3339()));
            if let Some(refresh) = renewed.refresh {
                self.oauth.refresh = refresh;
            }
        } else {
            self.oauth.access = Some(access.clone());
            if self.oauth.expires_at.is_none() {
                self.oauth.expires_at = jwt_expires_at(&access).map(|dt| dt.to_rfc3339());
            }
        }
        if self.account_id.is_none() {
            self.account_id = chatgpt::account(&access).account_id;
        }
        Ok(access)
    }

    pub fn encrypt(&self, key: &str) -> Result<Value, AppError> {
        let serialized = serde_json::to_string(self).map_err(anyhow::Error::from)?;
        Ok(JsonSecret::encrypt(&serialized, key)?.to_json())
    }

    fn decrypt(value: &Value, key: &str) -> Result<Self, GatewayError> {
        let json = JsonSecret::from_json(value)
            .and_then(|secret| secret.decrypt(key))
            .map_err(|_| credential_unavailable())?;
        let credential: Self = serde_json::from_str(&json).map_err(|_| credential_unavailable())?;
        if credential.oauth.endpoint != chatgpt::TOKEN_ENDPOINT
            || credential.oauth.client_id.as_deref() != Some(chatgpt::CLIENT_ID)
        {
            return Err(credential_unavailable());
        }
        Ok(credential)
    }

    fn headers(&self, access: &str) -> Vec<(String, String)> {
        let mut headers = vec![("authorization".to_string(), format!("Bearer {access}"))];
        if let Some(id) = &self.account_id {
            headers.push((chatgpt::ACCOUNT_HEADER.to_string(), id.clone()));
        }
        headers
    }
}

/// 快速路径直接读取已保存的加密凭据并由 Core 校验过期时间。
/// 需要刷新时先进程内加锁，再对数据库行加 `FOR UPDATE` 行锁，保证多副本下只有一个实例轮换同一 refresh token。
pub struct Account {
    quota: tokio::sync::watch::Sender<Option<QuotaReading>>,
    db: PgPool,
    provider_id: Uuid,
    encryption_key: String,
    cache: Mutex<Option<(Value, Arc<oauth::Cache>)>>,
    refresh: tokio::sync::Mutex<()>,
}

#[derive(Clone)]
pub struct QuotaReading {
    pub observed_at_ms: u64,
    pub windows: Vec<tw_api::QuotaWindow>,
}

impl Account {
    pub(crate) fn provider_id(&self) -> Uuid {
        self.provider_id
    }

    /// One latest reading per account. Slow cache writes never block streaming
    /// or create an unbounded queue of requests.
    pub fn subscribe_quota(&self) -> tokio::sync::watch::Receiver<Option<QuotaReading>> {
        self.quota.subscribe()
    }

    pub(crate) async fn observe_quota(
        &self,
        headers: &reqwest::header::HeaderMap,
        gate: Option<&crate::provider_quota::Gate>,
    ) -> bool {
        let observed_at_ms = Utc::now().timestamp_millis().max(0) as u64;
        let quota = tw_gateway::quota::from_headers(headers, observed_at_ms);
        let windows: Vec<_> = quota
            .windows
            .iter()
            .filter(|w| w.used_percent.is_finite())
            .map(tw_api::QuotaWindow::from)
            .collect();
        if windows.is_empty() {
            return false;
        }
        let usage = tw_api::ChatgptUsage {
            windows,
            reset_credits: None,
        };
        let blocked =
            crate::provider_quota::QuotaBlock::from_reading(None, Some(&usage), observed_at_ms)
                .is_some();
        // Exhaustion must reach the shared gate before another attempt.
        // Ordinary readings can still be coalesced off the response path.
        if blocked && let Some(gate) = gate {
            crate::provider_quota::save_status_snapshot(
                &gate.redis,
                gate.id,
                None,
                Some(usage),
                observed_at_ms,
                crate::provider_quota::ReadingSource::Headers,
            )
            .await;
        } else {
            let _ = self.quota.send(Some(QuotaReading {
                observed_at_ms,
                windows: usage.windows,
            }));
        }
        blocked
    }

    pub fn new(db: PgPool, provider_id: Uuid, encryption_key: String) -> Self {
        Self {
            quota: tokio::sync::watch::channel(None).0,
            db,
            provider_id,
            encryption_key,
            cache: Mutex::new(None),
            refresh: tokio::sync::Mutex::new(()),
        }
    }

    pub async fn headers(
        &self,
        client: &reqwest::Client,
        refused: Option<(&str, Instant)>,
    ) -> Result<Vec<(String, String)>, GatewayError> {
        let name = self.provider_id.to_string();
        let value = sqlx::query_scalar::<_, Option<Value>>(READ_CREDENTIAL)
            .bind(self.provider_id)
            .fetch_optional(&self.db)
            .await
            .map_err(storage_error)?
            .flatten()
            .ok_or_else(credential_unavailable)?;
        let credential = Credential::decrypt(&value, &self.encryption_key)?;
        let cache = self.cache_for(&value);
        if let Some(access) = Self::ready(&cache, &name, &credential, refused)? {
            return Ok(credential.headers(&access));
        }

        let _refresh = self.refresh.lock().await;
        let mut tx = self.db.begin().await.map_err(storage_error)?;
        let value = sqlx::query_scalar::<_, Option<Value>>(LOCK_CREDENTIAL)
            .bind(self.provider_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage_error)?
            .flatten()
            .ok_or_else(credential_unavailable)?;
        let mut credential = Credential::decrypt(&value, &self.encryption_key)?;
        let cache = self.cache_for(&value);
        if let Some(access) = Self::ready(&cache, &name, &credential, refused)? {
            tx.commit().await.map_err(storage_error)?;
            return Ok(credential.headers(&access));
        }
        let refreshed = match refused {
            Some((old, sent_at)) if credential.oauth.access.as_deref() == Some(old) => {
                cache
                    .invalidate_and_refresh(&name, &credential.oauth, client, sent_at)
                    .await
            }
            _ => cache.token(&name, &credential.oauth, client).await,
        };
        let (access, renewed) = match refreshed {
            Ok(pair) => pair,
            Err(error) => {
                if error.needs_login() {
                    let detail = error.msg().text.clone();
                    tracing::warn!(
                        provider_id = %self.provider_id,
                        error = %detail,
                        "ChatGPT 账号令牌刷新失败，标记为需要重新登录"
                    );
                    let patch = json!({
                        "needs_login": true,
                        "last_error": detail,
                    });
                    if let Err(db_err) = sqlx::query(
                        "UPDATE providers
                         SET config_json = jsonb_set(
                             config_json,
                             '{account_meta}',
                             COALESCE(config_json->'account_meta', '{}'::jsonb) || $2::jsonb,
                             true
                         )
                         WHERE id = $1",
                    )
                    .bind(self.provider_id)
                    .bind(&patch)
                    .execute(&mut *tx)
                    .await
                    {
                        tracing::warn!(
                            provider_id = %self.provider_id,
                            error = %db_err,
                            "写入 ChatGPT needs_login 状态失败"
                        );
                    } else {
                        let _ = tx.commit().await;
                    }
                }
                return Err(oauth_error(error));
            }
        };

        let saved = if let Some(renewed) = renewed {
            credential.oauth.access = Some(renewed.access);
            credential.oauth.expires_at = renewed.expires_at.or_else(|| {
                credential
                    .oauth
                    .access
                    .as_deref()
                    .and_then(jwt_expires_at)
                    .map(|dt| dt.to_rfc3339())
            });
            if let Some(refresh) = renewed.refresh {
                credential.oauth.refresh = refresh;
            }
            if credential.account_id.is_none()
                && let Some(token) = credential.oauth.access.as_deref()
            {
                credential.account_id = chatgpt::account(token).account_id;
            }
            let encrypted = credential
                .encrypt(&self.encryption_key)
                .map_err(|_| credential_unavailable())?;
            let meta = serde_json::to_value(credential.account_meta(None))
                .map_err(|_| credential_unavailable())?;
            sqlx::query(
                "UPDATE providers
                 SET config_json = jsonb_set(
                     jsonb_set(config_json, '{chatgpt_credential}', $2, true),
                     '{account_meta}',
                     (COALESCE(config_json->'account_meta', '{}'::jsonb) - 'last_error') || $3::jsonb,
                     true
                 )
                 WHERE id = $1",
            )
            .bind(self.provider_id)
            .bind(&encrypted)
            .bind(&meta)
            .execute(&mut *tx)
            .await
            .map_err(storage_error)?;
            Some(encrypted)
        } else {
            None
        };
        tx.commit().await.map_err(storage_error)?;
        if let Some(saved) = saved {
            // 保留该份持久化凭据在 Core 缓存里的最新刷新时间
            *self.cache.lock().expect("account cache lock") = Some((saved, cache));
        }
        Ok(credential.headers(&access))
    }

    /// ChatGPT 返回 401 后，按之前发送的令牌触发一次串行刷新。
    pub async fn headers_after_401(
        &self,
        client: &reqwest::Client,
        headers: &[(String, String)],
        sent_at: Instant,
    ) -> Result<Vec<(String, String)>, GatewayError> {
        let token = headers
            .iter()
            .find_map(|(name, value)| {
                name.eq_ignore_ascii_case("authorization")
                    .then(|| value.strip_prefix("Bearer "))
                    .flatten()
            })
            .ok_or_else(credential_unavailable)?;
        self.headers(client, Some((token, sent_at))).await
    }

    fn cache_for(&self, value: &Value) -> Arc<oauth::Cache> {
        let mut entry = self.cache.lock().expect("account cache lock");
        if let Some((saved, cache)) = &*entry
            && saved == value
        {
            return cache.clone();
        }
        // 其他副本可能在不轮换 refresh_token 的情况下替换了 access_token，密文值变化即可区分版本
        let cache = Arc::new(oauth::Cache::new());
        *entry = Some((value.clone(), cache.clone()));
        cache
    }

    fn ready(
        cache: &oauth::Cache,
        name: &str,
        credential: &Credential,
        refused: Option<(&str, Instant)>,
    ) -> Result<Option<String>, GatewayError> {
        let access = cache.cached(name, &credential.oauth).map_err(oauth_error)?;
        Ok(access.filter(|access| refused.is_none_or(|(old, _)| old != access)))
    }
}

const READ_CREDENTIAL: &str = "SELECT config_json->'chatgpt_credential' FROM providers
    WHERE id = $1 AND provider_type = 'chatgpt' AND is_active AND deleted_at IS NULL";
const LOCK_CREDENTIAL: &str = "SELECT config_json->'chatgpt_credential' FROM providers
    WHERE id = $1 AND provider_type = 'chatgpt' AND is_active AND deleted_at IS NULL FOR UPDATE";

fn credential_unavailable() -> GatewayError {
    GatewayError::UpstreamAuthError {
        status: 401,
        message: "Reconnect the ChatGPT account for this provider".into(),
    }
}

fn oauth_error(error: oauth::OauthError) -> GatewayError {
    if error.needs_login() {
        credential_unavailable()
    } else {
        GatewayError::ProviderError(error.msg().to_string())
    }
}

fn storage_error(error: sqlx::Error) -> GatewayError {
    tracing::warn!(%error, "读取或更新 ChatGPT 提供商凭据失败");
    GatewayError::ProviderError("ChatGPT credential storage is temporarily unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fake_jwt(claims: Value) -> String {
        format!(
            "eyJhbGciOiJub25lIn0.{}.sig",
            BASE64URL_NOPAD.encode(claims.to_string().as_bytes())
        )
    }

    #[test]
    fn imported_credential_extracts_account_metadata_and_expiry_from_jwt() {
        let jwt = fake_jwt(json!({
            "exp": 1_900_000_000,
            "https://api.openai.com/profile": { "email": "ops@example.com" },
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acc-from-jwt",
                "chatgpt_plan_type": "enterprise"
            }
        }));
        let cred = Credential::from_imported("rt-1".into(), Some(jwt), None);
        assert_eq!(cred.account_id.as_deref(), Some("acc-from-jwt"));
        assert_eq!(
            cred.expires_at().map(|dt| dt.timestamp()),
            Some(1_900_000_000)
        );
        let meta = cred.account_meta(None);
        assert_eq!(meta.email.as_deref(), Some("ops@example.com"));
        assert_eq!(
            meta.plan,
            Some(tw_api::ChatgptPlan::Known(
                tw_api::KnownChatgptPlan::Enterprise
            ))
        );
        assert!(!meta.needs_login);

        // 显式传入 account_id 时优先保留显式值
        let overridden = Credential::from_imported(
            "rt-1".into(),
            cred.oauth.access.clone(),
            Some("acc-explicit".into()),
        );
        assert_eq!(overridden.account_id.as_deref(), Some("acc-explicit"));
    }

    #[tokio::test]
    async fn traffic_quota_keeps_latest_reading_and_ignores_missing_headers() {
        let db = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/test")
            .unwrap();
        let account = Account::new(db, Uuid::nil(), String::new());
        let mut rx = account.subscribe_quota();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-codex-primary-window-minutes", "10080".parse().unwrap());
        headers.insert(
            "x-codex-primary-reset-after-seconds",
            "120".parse().unwrap(),
        );
        for value in ["1", "29"] {
            headers.insert("x-codex-primary-used-percent", value.parse().unwrap());
            account.observe_quota(&headers, None).await;
        }
        let reading = rx.borrow_and_update().clone().unwrap();
        let window = &reading.windows[0];
        assert_eq!(window.window, "weekly");
        assert_eq!(window.used_percent, 29.0);
        assert_eq!(window.resets_at_ms, Some(reading.observed_at_ms + 120_000));
        account.observe_quota(&Default::default(), None).await;
        assert!(!rx.has_changed().unwrap());
    }

    #[tokio::test]
    async fn a_saved_access_token_replacement_invalidates_the_replica_cache() {
        let db = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/test")
            .unwrap();
        let account = Account::new(db, Uuid::nil(), String::new());
        let mut credential = Credential {
            oauth: serde_json::from_value(json!({
                "endpoint": chatgpt::TOKEN_ENDPOINT,
                "client_id": chatgpt::CLIENT_ID,
                "refresh": "same-refresh-token",
                "access": "old-access",
            }))
            .unwrap(),
            account_id: None,
        };
        let before = account.cache_for(&json!({"$enc": "previous-db-value"}));
        assert_eq!(
            Account::ready(&before, "saved", &credential, None)
                .unwrap()
                .as_deref(),
            Some("old-access")
        );

        credential.oauth.access = Some("new-access".into());
        let after = account.cache_for(&json!({"$enc": "next-db-value"}));
        assert_eq!(
            Account::ready(
                &after,
                "saved",
                &credential,
                Some(("old-access", Instant::now()))
            )
            .unwrap()
            .as_deref(),
            Some("new-access"),
        );
    }
}
