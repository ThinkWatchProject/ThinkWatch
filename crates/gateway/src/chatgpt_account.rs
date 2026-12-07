//! The enterprise storage adapter for Core's ChatGPT OAuth credential.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use think_watch_common::errors::AppError;
use think_watch_common::json_secret::JsonSecret;
use tw_gateway::{chatgpt, oauth};
use uuid::Uuid;

use crate::error::GatewayError;

pub const PROVIDER_TYPE: &str = "chatgpt";
pub const CREDENTIAL_FIELD: &str = "chatgpt_credential";

#[derive(Serialize, Deserialize)]
pub struct Credential {
    oauth: tw_config::OAuth,
    account_id: Option<String>,
}

impl Credential {
    pub fn from_tokens(tokens: &chatgpt::Tokens) -> Self {
        let (oauth, account_id) = chatgpt::provider_credentials(chatgpt::TOKEN_ENDPOINT, tokens);
        Self { oauth, account_id }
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

/// The fast path reads the saved credential and lets Core check expiry.
/// Refresh serializes within a process before locking the database row,
/// so only one enterprise replica can rotate the same refresh token.
pub struct Account {
    db: PgPool,
    provider_id: Uuid,
    encryption_key: String,
    cache: Mutex<Option<(Value, Arc<oauth::Cache>)>>,
    refresh: tokio::sync::Mutex<()>,
}

impl Account {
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
        let (access, renewed) = match refused {
            Some((old, sent_at)) if credential.oauth.access.as_deref() == Some(old) => {
                cache
                    .invalidate_and_refresh(&name, &credential.oauth, client, sent_at)
                    .await
            }
            _ => cache.token(&name, &credential.oauth, client).await,
        }
        .map_err(oauth_error)?;

        let saved = if let Some(renewed) = renewed {
            credential.oauth.access = Some(renewed.access);
            credential.oauth.expires_at = renewed.expires_at;
            if let Some(refresh) = renewed.refresh {
                credential.oauth.refresh = refresh;
            }
            let encrypted = credential
                .encrypt(&self.encryption_key)
                .map_err(|_| credential_unavailable())?;
            sqlx::query(
                "UPDATE providers SET config_json = jsonb_set(config_json, '{chatgpt_credential}', $2)
                 WHERE id = $1",
            )
            .bind(self.provider_id)
            .bind(&encrypted)
            .execute(&mut *tx)
            .await
            .map_err(storage_error)?;
            Some(encrypted)
        } else {
            None
        };
        tx.commit().await.map_err(storage_error)?;
        if let Some(saved) = saved {
            // Retain Core's latest refresh time for this copy of the credential.
            *self.cache.lock().expect("account cache lock") = Some((saved, cache));
        }
        Ok(credential.headers(&access))
    }

    /// Resolve the credential after ChatGPT refuses the one sent.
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
        // A replica can replace the access token without rotating the refresh
        // token. The encrypted value distinguishes those persisted revisions.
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
    tracing::warn!(%error, "Could not read or update a ChatGPT provider credential");
    GatewayError::ProviderError("ChatGPT credential storage is temporarily unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
