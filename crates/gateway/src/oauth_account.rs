//! 通用自定义 OAuth AI 上游凭据的加密存储与分布式串行刷新引擎。
//! 与 ChatGPT 账号采用相同的 PostgreSQL `FOR UPDATE` 行锁策略，确保多副本下
//! 不会并发轮换同一个 refresh token，并在不可恢复刷新失败时自动标记 `needs_login`。

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use think_watch_common::errors::AppError;
use think_watch_common::json_secret::JsonSecret;
use tw_gateway::oauth;
use uuid::Uuid;

use crate::error::GatewayError;

/// 通用 OAuth 凭据在 `providers.config_json` 中的密文字段名。
pub const OAUTH_CREDENTIAL_FIELD: &str = "oauth_credential";
/// 返回给管理端界面的脱敏 OAuth 配置摘要字段名（不含任何 token/secret）。
pub const OAUTH_META_FIELD: &str = "oauth_meta";

/// 脱敏后的通用 OAuth 元数据，用于编辑表单回显非敏感字段。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OAuthMeta {
    pub endpoint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_before: Option<String>,
    pub has_refresh_token: bool,
    pub has_client_secret: bool,
    pub needs_login: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// 持久化在 `providers.config_json.oauth_credential` 中的加密结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthCredential {
    pub oauth: tw_config::OAuth,
}

impl OAuthCredential {
    pub fn new(oauth: tw_config::OAuth) -> Self {
        Self { oauth }
    }

    pub fn encrypt(&self, key: &str) -> Result<Value, AppError> {
        let serialized = serde_json::to_string(self).map_err(anyhow::Error::from)?;
        Ok(JsonSecret::encrypt(&serialized, key)?.to_json())
    }

    pub fn decrypt(value: &Value, key: &str) -> Result<Self, GatewayError> {
        let json = JsonSecret::from_json(value)
            .and_then(|secret| secret.decrypt(key))
            .map_err(|_| credential_unavailable())?;
        let credential: Self = serde_json::from_str(&json).map_err(|_| credential_unavailable())?;
        if credential.oauth.endpoint.trim().is_empty() || credential.oauth.refresh.trim().is_empty()
        {
            return Err(credential_unavailable());
        }
        Ok(credential)
    }

    pub fn meta(&self) -> OAuthMeta {
        OAuthMeta {
            endpoint: self.oauth.endpoint.clone(),
            client_id: self.oauth.client_id.clone(),
            refresh_before: self.oauth.refresh_before.clone(),
            has_refresh_token: !self.oauth.refresh.is_empty(),
            has_client_secret: self
                .oauth
                .client_secret
                .as_deref()
                .is_some_and(|s| !s.is_empty()),
            needs_login: false,
            last_error: None,
        }
    }

    fn bearer_header(access: &str) -> Vec<(String, String)> {
        vec![("authorization".to_string(), format!("Bearer {access}"))]
    }
}

/// 单个通用 OAuth 提供商的运行时凭据句柄（支持跨副本串行刷新）。
pub struct OAuthAccount {
    db: PgPool,
    provider_id: Uuid,
    encryption_key: String,
    cache: Mutex<Option<(Value, Arc<oauth::Cache>)>>,
    refresh: tokio::sync::Mutex<()>,
}

impl OAuthAccount {
    pub fn new(db: PgPool, provider_id: Uuid, encryption_key: String) -> Self {
        Self {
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
        let value = sqlx::query_scalar::<_, Option<Value>>(READ_OAUTH)
            .bind(self.provider_id)
            .fetch_optional(&self.db)
            .await
            .map_err(storage_error)?
            .flatten()
            .ok_or_else(credential_unavailable)?;
        let credential = OAuthCredential::decrypt(&value, &self.encryption_key)?;
        let cache = self.cache_for(&value);
        if let Some(access) = Self::ready(&cache, &name, &credential, refused)? {
            return Ok(OAuthCredential::bearer_header(&access));
        }

        let _refresh = self.refresh.lock().await;
        let mut tx = self.db.begin().await.map_err(storage_error)?;
        let value = sqlx::query_scalar::<_, Option<Value>>(LOCK_OAUTH)
            .bind(self.provider_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage_error)?
            .flatten()
            .ok_or_else(credential_unavailable)?;
        let mut credential = OAuthCredential::decrypt(&value, &self.encryption_key)?;
        let cache = self.cache_for(&value);
        if let Some(access) = Self::ready(&cache, &name, &credential, refused)? {
            tx.commit().await.map_err(storage_error)?;
            return Ok(OAuthCredential::bearer_header(&access));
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
                        "自定义 OAuth 提供商刷新令牌失败，标记为需要重新配置凭据"
                    );
                    let patch = json!({
                        "needs_login": true,
                        "last_error": detail,
                    });
                    if let Err(db_err) = sqlx::query(
                        "UPDATE providers
                         SET config_json = jsonb_set(
                             jsonb_set(
                                 config_json,
                                 '{oauth_meta}',
                                 COALESCE(config_json->'oauth_meta', '{}'::jsonb) || $2::jsonb,
                                 true
                             ),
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
                            "写入自定义 OAuth needs_login 状态失败"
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
            credential.oauth.expires_at = renewed.expires_at;
            if let Some(refresh) = renewed.refresh {
                credential.oauth.refresh = refresh;
            }
            let encrypted = credential
                .encrypt(&self.encryption_key)
                .map_err(|_| credential_unavailable())?;
            let meta =
                serde_json::to_value(credential.meta()).map_err(|_| credential_unavailable())?;
            let clear_account_meta = json!({ "needs_login": false });
            sqlx::query(
                "UPDATE providers
                 SET config_json = jsonb_set(
                     jsonb_set(
                         jsonb_set(config_json, '{oauth_credential}', $2, true),
                         '{oauth_meta}',
                         $3::jsonb,
                         true
                     ),
                     '{account_meta}',
                     (COALESCE(config_json->'account_meta', '{}'::jsonb) - 'last_error') || $4::jsonb,
                     true
                 )
                 WHERE id = $1",
            )
            .bind(self.provider_id)
            .bind(&encrypted)
            .bind(&meta)
            .bind(&clear_account_meta)
            .execute(&mut *tx)
            .await
            .map_err(storage_error)?;
            Some(encrypted)
        } else {
            None
        };
        tx.commit().await.map_err(storage_error)?;
        if let Some(saved) = saved {
            *self.cache.lock().expect("oauth cache lock") = Some((saved, cache));
        }
        Ok(OAuthCredential::bearer_header(&access))
    }

    /// 收到 401 时基于此前发送的 Bearer 令牌触发一次串行刷新。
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
        let mut entry = self.cache.lock().expect("oauth cache lock");
        if let Some((saved, cache)) = &*entry
            && saved == value
        {
            return cache.clone();
        }
        let cache = Arc::new(oauth::Cache::new());
        *entry = Some((value.clone(), cache.clone()));
        cache
    }

    fn ready(
        cache: &oauth::Cache,
        name: &str,
        credential: &OAuthCredential,
        refused: Option<(&str, Instant)>,
    ) -> Result<Option<String>, GatewayError> {
        let access = cache.cached(name, &credential.oauth).map_err(oauth_error)?;
        Ok(access.filter(|access| refused.is_none_or(|(old, _)| old != access)))
    }
}

const READ_OAUTH: &str = "SELECT config_json->'oauth_credential' FROM providers
    WHERE id = $1 AND is_active AND deleted_at IS NULL";
const LOCK_OAUTH: &str = "SELECT config_json->'oauth_credential' FROM providers
    WHERE id = $1 AND is_active AND deleted_at IS NULL FOR UPDATE";

fn credential_unavailable() -> GatewayError {
    GatewayError::UpstreamAuthError {
        status: 401,
        message: "Update the OAuth credentials for this provider".into(),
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
    tracing::warn!(%error, "读取或更新自定义 OAuth 提供商凭据失败");
    GatewayError::ProviderError("OAuth credential storage is temporarily unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_credential_encrypts_decrypts_and_redacts_meta() {
        let key = hex::encode([7u8; 32]);
        let cred = OAuthCredential::new(tw_config::OAuth {
            access: Some("at-1".into()),
            expires_at: None,
            refresh: "rt-secret".into(),
            endpoint: "https://auth.example.com/oauth/token".into(),
            client_id: Some("cid-1".into()),
            client_secret: Some("csec-secret".into()),
            refresh_before: Some("5m".into()),
        });
        let encrypted = cred.encrypt(&key).expect("加密应成功");
        let restored = OAuthCredential::decrypt(&encrypted, &key).expect("解密应成功");
        assert_eq!(restored.oauth.refresh, "rt-secret");
        let meta = restored.meta();
        assert_eq!(meta.endpoint, "https://auth.example.com/oauth/token");
        assert_eq!(meta.client_id.as_deref(), Some("cid-1"));
        assert!(meta.has_refresh_token);
        assert!(meta.has_client_secret);
        let meta_json = serde_json::to_string(&meta).unwrap();
        assert!(!meta_json.contains("rt-secret"));
        assert!(!meta_json.contains("csec-secret"));
        assert!(!meta_json.contains("at-1"));
    }
}
