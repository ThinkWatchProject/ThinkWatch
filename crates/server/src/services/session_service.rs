//! Session service — shared bits of the login / register / refresh /
//! force-logout plumbing that used to live at the top of
//! `handlers::auth`.
//!
//! Three jobs:
//!
//! 1. `issue_auth_session` — loads the user's RBAC, mints a JWT access/
//!    refresh pair, and returns them pre-formatted as `Set-Cookie`
//!    values plus the body fields the login response carries.
//! 2. `invalidate_refresh_tokens` — bumps the per-user "min iat"
//!    epoch in Redis so any refresh token older than the epoch is
//!    rejected by the refresh handler. Called after password changes
//!    and admin force-logout.
//! 3. The temp-password marker (`mark_temporary_password`,
//!    `clear_temporary_password_marker`) — set by admin create/reset,
//!    consumed by login to enforce the 24h TTL on admin-issued temps.
//!
//! Handlers stay in `handlers::auth` and re-export these at their
//! original paths for back-compat while the migration completes.

use axum::Json;
use axum::response::IntoResponse;
use think_watch_common::dto::LoginResponse;
use think_watch_common::errors::AppError;

use crate::app::AppState;
use crate::middleware::verify_signature;

/// Intermediate result from [`issue_auth_session`] containing every
/// piece of data needed to build the final HTTP response: the JWT
/// cookies (pre-formatted as `Set-Cookie` header values) and the
/// fields the JSON body exposes to the frontend.
pub(crate) struct AuthSession {
    pub permissions: Vec<String>,
    pub denied_permissions: Vec<String>,
    pub roles: Vec<String>,
    pub access_ttl: i64,
    /// Pre-formatted Set-Cookie header values (access, refresh).
    cookie_headers: [String; 2],
    browser_session: Option<think_watch_common::dto::ConsoleSessionInfo>,
}

impl AuthSession {
    pub fn browser_session_info(&self) -> Option<&think_watch_common::dto::ConsoleSessionInfo> {
        self.browser_session.as_ref()
    }

    /// Append the auth cookies to an existing response.
    pub fn set_cookies(&self, response: &mut axum::response::Response) {
        let headers = response.headers_mut();
        for cookie_str in &self.cookie_headers {
            if let Ok(v) = cookie_str.parse() {
                headers.append(axum::http::header::SET_COOKIE, v);
            }
        }
    }

    /// Build a `LoginResponse`-shaped response with cookies attached.
    pub fn into_login_response(self, password_change_required: bool) -> axum::response::Response {
        let mut response = Json(LoginResponse {
            token_type: "Bearer".into(),
            expires_in: self.access_ttl,
            session: self.browser_session,
            permissions: self.permissions,
            denied_permissions: self.denied_permissions,
            roles: self.roles,
            password_change_required: if password_change_required {
                Some(true)
            } else {
                None
            },
        })
        .into_response();
        let headers = response.headers_mut();
        for cookie_str in &self.cookie_headers {
            if let Ok(v) = cookie_str.parse() {
                headers.append(axum::http::header::SET_COOKIE, v);
            }
        }
        response
    }
}

/// DEL the signing-key + bound-IP slots for a user. Callers that
/// genuinely start a new session (login, register, setup_initialize,
/// SSO callback, change_password) invoke this BEFORE
/// `issue_auth_session` so the client's follow-up
/// `/api/auth/register-key` lands on a clean NX slot.
///
/// **MUST NOT be called from `/api/auth/refresh`.** Refresh rotates
/// JWTs but keeps the same logical session — DEL'ing the signing
/// key would force the client to re-register, which:
///   1. Re-opens the 120s bootstrap grace window on EVERY refresh
///      (default 15-min cycle, 7-day refresh TTL → ~672 windows
///      per session) — design intent is bootstrap-only.
///   2. Causes any signed request in flight during the
///      DEL → register-key gap to 401.
///   3. Breaks non-browser clients (CI, SDKs, scripts) that lack
///      the browser's auto-`registerKeyPair()` retry chain.
///
/// Best-effort: a Redis hiccup here is non-fatal — the worst
/// case is the client sees a 409 on register-key and has to log
/// out + back in. The lockout / rate-limit machinery is what
/// gates the session, not this plumbing.
pub(crate) async fn clear_signing_key_slot(redis: &fred::clients::Client, user_id: uuid::Uuid) {
    let _: Result<(), _> =
        fred::interfaces::KeysInterface::del::<(), _>(redis, format!("signing_pubkey:{user_id}"))
            .await;
    let _: Result<(), _> =
        fred::interfaces::KeysInterface::del::<(), _>(redis, format!("signing_key_ip:{user_id}"))
            .await;
}

/// Issue a full auth session: load RBAC, create JWT pair, and
/// prepare cookie headers. Shared by login, register, refresh,
/// setup_initialize, SSO, and change_password.
///
/// Does NOT touch the signing-key slot — refresh must keep the
/// existing key intact across token rotation. Callers that start
/// a new logical session call `clear_signing_key_slot` FIRST.
pub(crate) async fn issue_auth_session(
    state: &AppState,
    user_id: uuid::Uuid,
    email: &str,
    _client_ip: Option<&str>,
) -> Result<AuthSession, AppError> {
    let access_ttl = state.dynamic_config.jwt_access_ttl_secs().await;
    let refresh_ttl_days = state.dynamic_config.jwt_refresh_ttl_days().await;

    // JWT tokens only carry identity (sub, email) — permissions are
    // computed at request time from DB (with Redis cache).
    let access_token = state
        .jwt
        .create_access_token_with_ttl(user_id, email, access_ttl)?;
    let refresh_token =
        state
            .jwt
            .create_refresh_token_with_ttl(user_id, email, refresh_ttl_days)?;

    session_response(
        state,
        user_id,
        (&access_token, access_ttl),
        (&refresh_token, refresh_ttl_days * 86400),
        None,
    )
    .await
}

pub(crate) async fn session_response(
    state: &AppState,
    user_id: uuid::Uuid,
    (access_token, access_ttl): (&str, i64),
    (refresh_token, refresh_ttl_secs): (&str, i64),
    browser_session: Option<think_watch_common::dto::ConsoleSessionInfo>,
) -> Result<AuthSession, AppError> {
    // Load roles/permissions for the login response body (frontend needs them),
    // but they are NOT embedded in the JWT anymore.
    let roles = think_watch_auth::rbac::load_user_role_names(&state.db, user_id).await?;
    let all_perm_keys = crate::handlers::roles::all_permission_keys();
    let permissions =
        think_watch_auth::rbac::compute_user_permissions(&state.db, user_id, &all_perm_keys)
            .await?;
    let denied_permissions =
        think_watch_auth::rbac::compute_denied_permissions(&state.db, user_id, &permissions)
            .await?;

    Ok(AuthSession {
        permissions,
        denied_permissions,
        roles,
        access_ttl,
        cookie_headers: [
            verify_signature::access_token_cookie(access_token, access_ttl),
            verify_signature::refresh_token_cookie(refresh_token, refresh_ttl_secs),
        ],
        browser_session,
    })
}

/// Store the password-change epoch in Redis so the refresh handler
/// rejects refresh tokens issued before this moment. Used by
/// `change_password`, admin `force_logout_user`, and admin
/// `delete_user`.
///
/// **Failure mode:** Redis SET errors are surfaced via the
/// `session_invalidate_failures_total` counter and an ERROR log,
/// but the function still returns `()` rather than propagating the
/// error to the caller. The rationale is that every caller is
/// either already past the point of no return (password row
/// updated in PG, admin already saw "you did this") or is in a
/// best-effort revocation path (delete_user post-commit cleanup).
/// If a caller cares about strict invalidation it should preflight
/// Redis health; the metric lets operators alert when this happens
/// at scale.
pub(crate) async fn invalidate_refresh_tokens(
    redis: &fred::clients::Client,
    user_id: uuid::Uuid,
    refresh_ttl_days: i64,
) {
    // Bounded retry: a transient Redis blip during a password change
    // used to silently leak old refresh tokens for the full TTL window
    // (default 7 days). Two attempts with a 100 ms backoff catch the
    // overwhelming majority of failover/restart blips. We deliberately
    // do NOT loop further — the fred client's own connect/op timeout
    // dominates the wall-clock on a hard Redis outage (each failed
    // SET can take seconds), and the password-change handler awaits
    // this inline. More attempts would push the user-facing request
    // past common reverse-proxy timeouts even though the underlying
    // PG password write already committed. Persistent outages fall
    // through to the metric + ERROR log path where operator alerting
    // takes over.
    const ATTEMPTS: u32 = 2;
    let mut last_err = None;
    for attempt in 0..ATTEMPTS {
        let result: Result<(), _> = fred::interfaces::KeysInterface::set(
            redis,
            &format!("pw_epoch:{user_id}"),
            &chrono::Utc::now().timestamp().to_string(),
            Some(fred::types::Expiration::EX(refresh_ttl_days * 86400)),
            None,
            false,
        )
        .await;
        match result {
            Ok(()) => {
                if attempt > 0 {
                    metrics::counter!("session_invalidate_retried_total").increment(1);
                }
                return;
            }
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < ATTEMPTS {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    }
    // All retries exhausted — surface via metric + ERROR log. The
    // alternative (propagating to the caller) would leave the user
    // staring at a 500 after their password row has already been
    // committed; the operator alert path is the right escalation here.
    metrics::counter!("session_invalidate_failures_total").increment(1);
    tracing::error!(
        user_id = %user_id,
        error = ?last_err,
        attempts = ATTEMPTS,
        "Failed to set pw_epoch after retries — old refresh tokens for this user remain valid \
         until their natural exp ({refresh_ttl_days} days). Likely Redis outage."
    );
}

/// How long an admin-issued temporary password remains usable.
/// Anchors both the Redis marker TTL at issuance and the legacy
/// grandfather window at login; keeping them identical means a
/// deployed user with `password_change_required=true` is accepted
/// for exactly one window regardless of which side saw them first.
pub(crate) const TEMP_PASSWORD_TTL_SECS: i64 = 86400;

pub(crate) fn temp_password_marker_key(user_id: uuid::Uuid) -> String {
    format!("pw_temp:{user_id}")
}

/// Record that `user_id` has an active admin-issued temporary password.
/// Called from `admin::create_user` (when a password was generated)
/// and `admin::reset_password`. Consumed by the login handler, which
/// rejects logins after this marker expires.
pub(crate) async fn mark_temporary_password(redis: &fred::clients::Client, user_id: uuid::Uuid) {
    let _: Result<(), _> = fred::interfaces::KeysInterface::set(
        redis,
        &temp_password_marker_key(user_id),
        &chrono::Utc::now().timestamp().to_string(),
        Some(fred::types::Expiration::EX(TEMP_PASSWORD_TTL_SECS)),
        None,
        false,
    )
    .await;
}

pub(crate) async fn clear_temporary_password_marker(
    redis: &fred::clients::Client,
    user_id: uuid::Uuid,
) {
    let _: Result<(), _> =
        fred::interfaces::KeysInterface::del::<(), _>(redis, &temp_password_marker_key(user_id))
            .await;
}
