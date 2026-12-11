//! Durable console sessions, bound to the browser's request-signing key.

use chrono::{DateTime, Duration, Utc};
use sqlx::{Executor, Postgres};
use think_watch_auth::jwt::{Claims, JWT_AUDIENCE, JWT_ISSUER};
use think_watch_common::{dto::ConsoleSessionInfo, errors::AppError};
use uuid::Uuid;

use super::session_service::{
    AuthSession, clear_signing_key_slot, issue_auth_session, session_response,
};
use crate::app::AppState;

#[derive(Clone, sqlx::FromRow)]
pub(crate) struct BrowserSession {
    pub id: Uuid,
    pub user_id: Uuid,
    pub refresh_id: Uuid,
    previous_refresh_id: Option<Uuid>,
    refreshed_at: DateTime<Utc>,
    pub public_key: String,
    pub bound_ip: String,
    expires_at: DateTime<Utc>,
}

pub(crate) const PUBLIC_KEY_HEADER: &str = "x-thinkwatch-browser-key";

pub(crate) fn public_key(raw: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(raw) = raw else { return Ok(None) };
    if raw.len() > 1024 {
        return Err(AppError::BadRequest("Invalid browser signing key".into()));
    }
    let jwk: serde_json::Value = serde_json::from_str(raw)
        .map_err(|_| AppError::BadRequest("Invalid browser signing key".into()))?;
    let minimal = serde_json::json!({
        "kty": jwk.get("kty"),
        "crv": jwk.get("crv"),
        "x": jwk.get("x"),
        "y": jwk.get("y"),
    })
    .to_string();
    crate::middleware::verify_signature::p256_public_key_from_jwk(&minimal)
        .map_err(|_| AppError::BadRequest("Invalid browser signing key".into()))?;
    Ok(Some(minimal))
}

pub(crate) fn requested_key(headers: &axum::http::HeaderMap) -> Result<Option<String>, AppError> {
    let raw = headers
        .get(PUBLIC_KEY_HEADER)
        .map(|value| {
            value
                .to_str()
                .map_err(|_| AppError::BadRequest("Invalid browser signing key".into()))
        })
        .transpose()?;
    public_key(raw)
}

pub(crate) async fn start(
    state: &AppState,
    user_id: Uuid,
    email: &str,
    public_key: Option<&str>,
    ip: Option<&str>,
    verified_password_hash: Option<&str>,
) -> Result<AuthSession, AppError> {
    let Some(public_key) = public_key else {
        clear_signing_key_slot(&state.redis, user_id).await;
        return issue_auth_session(state, user_id, email, None).await;
    };
    let ip = ip.ok_or_else(|| AppError::BadRequest("Cannot determine browser IP".into()))?;
    let id = Uuid::new_v4();
    let (now, expires_at) = next_expiry(state).await;
    let sql =
        "INSERT INTO console_sessions (id, user_id, refresh_id, refreshed_at, expires_at, public_key, bound_ip)
         SELECT $1, id, $3, $4, $5, $6, $7 FROM users
         WHERE id = $2 AND is_active AND deleted_at IS NULL
           AND ($8::text IS NULL OR password_hash = $8)
         FOR SHARE
         RETURNING id, user_id, refresh_id, previous_refresh_id, refreshed_at, public_key, bound_ip, expires_at";
    let session = sqlx::query_as::<_, BrowserSession>(sql)
        .bind(id)
        .bind(user_id)
        .bind(Uuid::new_v4())
        .bind(now)
        .bind(expires_at)
        .bind(public_key)
        .bind(ip)
        .bind(verified_password_hash)
        .fetch_optional(&state.db)
        .await?
        .ok_or(AppError::Unauthorized)?;
    session.cookies(state, email).await
}

pub(crate) async fn load(
    state: &AppState,
    id: Uuid,
    user_id: Uuid,
) -> Result<Option<BrowserSession>, sqlx::Error> {
    let sql =
        "SELECT id, user_id, refresh_id, previous_refresh_id, refreshed_at, public_key, bound_ip, expires_at FROM console_sessions
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL AND expires_at > now()";
    sqlx::query_as(sql)
        .bind(id)
        .bind(user_id)
        .fetch_optional(&state.db)
        .await
}

impl BrowserSession {
    pub fn info(&self) -> ConsoleSessionInfo {
        ConsoleSessionInfo {
            id: self.id,
            expires_at: self.expires_at.timestamp(),
            revision: self.refresh_id,
        }
    }

    pub(crate) async fn cookies(
        &self,
        state: &AppState,
        email: &str,
    ) -> Result<AuthSession, AppError> {
        let now = Utc::now().timestamp();
        let refresh_exp = self.expires_at.timestamp();
        let access_exp = (now + state.dynamic_config.jwt_access_ttl_secs().await).min(refresh_exp);
        let mut claims = Claims {
            sub: self.user_id,
            email: email.to_owned(),
            exp: access_exp,
            iat: now,
            token_type: "access".into(),
            session_id: Some(self.id),
            jti: Some(self.refresh_id),
            aud: JWT_AUDIENCE.into(),
            iss: JWT_ISSUER.into(),
        };
        let access = state.jwt.sign_claims(&claims)?;
        claims.exp = refresh_exp;
        claims.iat = self.refreshed_at.timestamp();
        claims.token_type = "refresh".into();
        let refresh = state.jwt.sign_claims(&claims)?;
        session_response(
            state,
            self.user_id,
            (&access, access_exp.saturating_sub(now).max(0)),
            (&refresh, refresh_exp.saturating_sub(now).max(0)),
            Some(self.info()),
        )
        .await
    }
}

async fn next_expiry(state: &AppState) -> (DateTime<Utc>, DateTime<Utc>) {
    let now = Utc::now();
    let expires_at = now + Duration::days(state.dynamic_config.jwt_refresh_ttl_days().await);
    (now, expires_at)
}

pub(crate) async fn rotate(
    state: &AppState,
    session_id: Uuid,
    presented: Uuid,
    nonce: Uuid,
) -> Result<BrowserSession, AppError> {
    let (now, expires_at) = next_expiry(state).await;
    let nonce_lifetime = state.dynamic_config.signature_nonce_ttl_secs().await.max(
        state
            .dynamic_config
            .signature_drift_secs()
            .await
            .saturating_mul(2)
            + 1,
    );
    let mut tx = state.db.begin().await?;
    let current = sqlx::query_as::<_, BrowserSession>(
        "SELECT s.id, s.user_id, s.refresh_id, s.previous_refresh_id, s.refreshed_at,
                s.public_key, s.bound_ip, s.expires_at
         FROM console_sessions s JOIN users u ON u.id = s.user_id
         WHERE s.id = $1 AND s.revoked_at IS NULL AND s.expires_at > clock_timestamp()
           AND u.is_active AND u.deleted_at IS NULL
         FOR UPDATE OF s",
    )
    .bind(session_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::SessionEnded)?;

    // The previous token can recover a lost response while that
    // token is still valid. Recovery requires a fresh proof and
    // does not extend the session.
    let is_retry = current.previous_refresh_id == Some(presented);
    if current.refresh_id != presented && !is_retry {
        return Err(AppError::SessionEnded);
    }

    let claimed = sqlx::query(
        "INSERT INTO console_session_refresh_nonces (session_id, nonce, expires_at)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
    )
    .bind(current.id)
    .bind(nonce)
    .bind(now + Duration::seconds(nonce_lifetime))
    .execute(&mut *tx)
    .await?;
    if claimed.rows_affected() == 0 {
        return Err(AppError::SessionRefreshConflict);
    }

    // A concurrent request or a retry after a lost response must receive
    // the token issued by the winning transaction.
    let renewed = if is_retry {
        current
    } else {
        sqlx::query_as(
            "UPDATE console_sessions
             SET refresh_id = $2, previous_refresh_id = refresh_id, refreshed_at = $3, expires_at = $4
             WHERE id = $1
             RETURNING id, user_id, refresh_id, previous_refresh_id, refreshed_at, public_key, bound_ip, expires_at",
        )
        .bind(current.id)
        .bind(Uuid::new_v4())
        .bind(now)
        .bind(expires_at)
        .fetch_one(&mut *tx)
        .await?
    };
    tx.commit().await?;
    Ok(renewed)
}

pub(crate) async fn revoke<'e>(
    db: impl Executor<'e, Database = Postgres>,
    session_id: Uuid,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE console_sessions SET revoked_at = now() WHERE id = $1 AND revoked_at IS NULL",
    )
    .bind(session_id)
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn revoke_user<'e>(
    db: impl Executor<'e, Database = Postgres>,
    user_id: Uuid,
    except: Option<Uuid>,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE console_sessions SET revoked_at = now()
         WHERE user_id = $1 AND revoked_at IS NULL AND ($2::uuid IS NULL OR id <> $2)",
    )
    .bind(user_id)
    .bind(except)
    .execute(db)
    .await?;
    Ok(())
}
