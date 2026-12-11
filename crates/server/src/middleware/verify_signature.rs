use axum::{
    extract::State,
    http::{Method, Request, StatusCode},
    middleware::Next,
    response::Response,
};
use sha2::{Digest, Sha256};

use crate::app::AppState;

const HEADER_TIMESTAMP: &str = "x-signature-timestamp";
const HEADER_NONCE: &str = "x-signature-nonce";
const HEADER_SIGNATURE: &str = "x-signature";

/// Store a client-provided ECDSA P-256 public key (JWK JSON) in Redis,
/// keyed by user_id. Also stores the client IP for session binding.
/// Called from the `POST /api/auth/register-key` handler after login.
///
/// `ttl_secs` should match the session's refresh-token lifetime
/// (`jwt_refresh_ttl_days`) so the pubkey stays available for the
/// life of the session. Previously this was hard-coded to 86400 with
/// a comment claiming it "roughly matches" refresh — but refresh
/// defaults to 7 days, and after 24h the pubkey would silently
/// disappear from Redis. The verify middleware's grace branch
/// (no headers + no key → allow) then let unsigned requests through
/// unchecked, collapsing the signature-binding security model for
/// any session older than a day.
/// Outcome of an attempt to register a public key for a user.
#[derive(Debug, PartialEq, Eq)]
pub enum StoreKeyOutcome {
    /// First registration for this user (Redis SET NX accepted).
    Stored,
    /// A key was already registered. Caller should return 409 so a
    /// stolen access cookie can't silently overwrite the
    /// legitimate user's signing key from the attacker's IP within
    /// the 120s bootstrap grace window. To rotate, the user must
    /// re-authenticate (login DELetes the keys via
    /// `issue_auth_session`) before calling register-key again.
    AlreadyExists,
}

pub async fn store_public_key(
    redis: &fred::clients::Client,
    user_id: &uuid::Uuid,
    pubkey_jwk_json: &str,
    client_ip: Option<&str>,
    ttl_secs: i64,
) -> anyhow::Result<StoreKeyOutcome> {
    let redis_key = format!("signing_pubkey:{user_id}");
    // The FIRST register-key call for this session wins; a second one
    // (potentially an attacker who captured the access cookie, racing
    // the legitimate browser) must not overwrite the key.
    //
    // `SET … NX` answers `OK` when it wrote and **nil** when it
    // refused, so the reply has to be read as an Option. Binding it to
    // `bool` looked like it expressed "stored / not stored" but cannot
    // represent nil at all: the refusal path failed to parse and became
    // a 500, which the console reported as a broken session and
    // recovered from by logging the user out. That path was unreachable
    // while this endpoint was still returning 429 for an unrelated
    // reason, so the type error sat here undetected.
    let stored: Option<String> = fred::interfaces::KeysInterface::set(
        redis,
        &redis_key,
        pubkey_jwk_json,
        Some(fred::types::Expiration::EX(ttl_secs)),
        Some(fred::types::SetOptions::NX),
        false,
    )
    .await?;
    if stored.is_none() {
        // NX refused the write — key already exists. Don't touch the
        // IP key; we'd half-update the binding (pubkey from session A,
        // IP from attacker B) which is worse than refusing entirely.
        return Ok(StoreKeyOutcome::AlreadyExists);
    }

    // Store the IP the public key was registered from for session binding
    if let Some(ip) = client_ip {
        let ip_key = format!("signing_key_ip:{user_id}");
        fred::interfaces::KeysInterface::set::<(), _, _>(
            redis,
            &ip_key,
            ip,
            Some(fred::types::Expiration::EX(ttl_secs)),
            None,
            false,
        )
        .await?;
    }

    Ok(StoreKeyOutcome::Stored)
}

/// Build the httpOnly access-token cookie. SameSite=Lax (not Strict)
/// so SSO redirects from external IdPs work — the callback request
/// is cross-site by definition.
/// Cookie name for the short-lived access token. The `__Host-` prefix
/// is a browser-enforced contract: the cookie must be Secure, have
/// Path=/, and must NOT set a Domain attribute — which collectively
/// pins it to the exact origin host and prevents any sibling subdomain
/// from reading or setting it. Spelling this out explicitly means a
/// future well-intentioned `Domain=` edit would be rejected by the
/// browser rather than silently widening the session's reach.
pub const ACCESS_COOKIE_NAME: &str = "__Host-access_token";

/// Cookie name for the longer-lived refresh token. `__Host-` would
/// require Path=/, but we scope the refresh cookie to
/// `/api/auth/refresh` so a leaky proxy log on any other path is a
/// non-event — `__Secure-` is the right prefix here (Secure required,
/// Path/Domain unconstrained by the prefix itself).
pub const REFRESH_COOKIE_NAME: &str = "__Secure-refresh_token";

pub fn access_token_cookie(token: &str, max_age_secs: i64) -> String {
    format!(
        "{ACCESS_COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={max_age_secs}"
    )
}

/// Build the httpOnly refresh-token cookie. Path scoped to
/// `/api/auth/refresh` so it's only sent on the one endpoint that
/// needs it — minimizes the blast radius if cookies leak via a
/// downstream proxy log.
pub fn refresh_token_cookie(token: &str, max_age_secs: i64) -> String {
    format!(
        "{REFRESH_COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Lax; Path=/api/auth/refresh; Max-Age={max_age_secs}"
    )
}

/// Build the Set-Cookie values that clear the auth cookies.
/// Used by the logout handler to evict the session from the
/// browser without relying on the client to do anything.
pub fn clear_auth_cookies() -> [String; 2] {
    [
        format!("{ACCESS_COOKIE_NAME}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0"),
        format!(
            "{REFRESH_COOKIE_NAME}=; HttpOnly; Secure; SameSite=Lax; Path=/api/auth/refresh; Max-Age=0"
        ),
    ]
}

/// Extract a named cookie value from a `Cookie` header map.
pub fn extract_cookie_from_headers(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    let cookie_header = headers.get("cookie").and_then(|v| v.to_str().ok())?;
    let prefix = format!("{name}=");
    for cookie in cookie_header.split(';') {
        let cookie = cookie.trim();
        if let Some(value) = cookie.strip_prefix(prefix.as_str())
            && !value.is_empty()
        {
            return Some(value.to_string());
        }
    }
    None
}

/// Extract a named cookie value from the request's `Cookie` header.
pub fn extract_cookie(
    request: &axum::http::Request<axum::body::Body>,
    name: &str,
) -> Option<String> {
    extract_cookie_from_headers(request.headers(), name)
}

/// Middleware that verifies ECDSA P-256 request signatures.
///
/// Skipped for OPTIONS and API-key authentication.
/// Also skipped for the `POST /api/auth/register-key` endpoint (chicken-and-egg:
/// the client cannot sign before registering its public key).
///
/// Expected headers:
/// - `X-Signature-Timestamp`: Unix seconds
/// - `X-Signature-Nonce`: UUID v4
/// - `X-Signature`: `ecdsa-p256:<base64url>`
///
/// String-to-sign: `{METHOD}\n{PATH}\n{TIMESTAMP}\n{NONCE}\n{BODY_SHA256}`
pub async fn verify_signature(
    State(state): State<AppState>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    // Skip CORS preflight — browsers don't attach custom headers.
    if *request.method() == Method::OPTIONS {
        return Ok(next.run(request).await);
    }

    // Skip for API key authenticated requests — signature verification is a
    // session-security mechanism (prevents cookie theft replay). API keys are
    // a separate credential and carry their own security guarantees.
    if request
        .extensions()
        .get::<super::auth_guard::ApiKeyAuthenticated>()
        .is_some()
    {
        return Ok(next.run(request).await);
    }

    // Skip for the register-key endpoint — the client has no key to sign
    // with until this request completes (chicken-and-egg).
    if request.uri().path() == "/api/auth/register-key" {
        return Ok(next.run(request).await);
    }

    // Extract auth user from extensions (set by require_auth middleware)
    if let Some(session) = request
        .extensions()
        .get::<crate::services::browser_sessions::BrowserSession>()
    {
        let ip = request
            .extensions()
            .get::<super::auth_guard::AuthUser>()
            .and_then(|u| u.ip.as_deref());
        check_browser_binding(session, ip)?;
        let key = session.public_key.clone();
        let session_id = session.id;
        let request = verify_signed_request(&state, request, session_id, &key).await?;
        return Ok(next.run(request).await);
    }

    if request.uri().path() == "/api/auth/logout" {
        return Ok(next.run(request).await);
    }

    let (user_id, token_iat) = request
        .extensions()
        .get::<super::auth_guard::AuthUser>()
        .map(|u| (u.claims.sub, u.claims.iat))
        .ok_or(StatusCode::UNAUTHORIZED)?;

    // If no signature headers: check whether a public key is registered.
    // - No key registered + token freshly minted → grace window (login
    //   just happened, register-key is in flight)
    // - No key registered + token older than the grace window →
    //   reject. The pubkey TTL matches refresh lifetime, so a missing
    //   key on an aged session is "key expired or evicted", not
    //   "bootstrap in progress." The old grace branch let unsigned
    //   requests through unconditionally — combined with the prior
    //   24h pubkey TTL on 7-day refresh tokens, every session
    //   silently lost signature enforcement after a day.
    // - Key registered but no signature → reject (attacker stripping)
    const REGISTER_KEY_GRACE_SECS: i64 = 120;
    let has_sig_headers = request.headers().contains_key(HEADER_SIGNATURE);
    if !has_sig_headers {
        let has_pubkey: bool = fred::interfaces::KeysInterface::exists::<bool, _>(
            &state.redis,
            &format!("signing_pubkey:{user_id}"),
        )
        .await
        .unwrap_or(false);
        if has_pubkey {
            tracing::warn!(
                "Signature headers missing but public key registered for user {user_id}"
            );
            return Err(StatusCode::UNAUTHORIZED);
        }
        let now = chrono::Utc::now().timestamp();
        let age = now.saturating_sub(token_iat);
        if age > REGISTER_KEY_GRACE_SECS {
            tracing::warn!(
                user_id = %user_id,
                age_secs = age,
                "Signature missing and pubkey expired/evicted past grace window — rejecting"
            );
            return Err(StatusCode::UNAUTHORIZED);
        }
        // Within bootstrap grace window — register-key may still
        // be in flight. Allow through.
        return Ok(next.run(request).await);
    }

    // Get public key JWK from Redis (the single source of truth)
    let pubkey_json: Option<String> =
        fred::interfaces::KeysInterface::get(&state.redis, &format!("signing_pubkey:{user_id}"))
            .await
            .unwrap_or(None);

    let pubkey_json = pubkey_json.ok_or_else(|| {
        tracing::warn!("No signing public key found for user {user_id}");
        StatusCode::UNAUTHORIZED
    })?;

    // Session binding: validate that the request IP matches the IP the
    // public key was registered from. Fail-closed: if a session has no
    // bound IP, reject so we don't silently accept session-replay attacks.
    let ip_key = format!("signing_key_ip:{user_id}");
    let bound_ip: Option<String> = fred::interfaces::KeysInterface::get(&state.redis, &ip_key)
        .await
        .unwrap_or(None);
    let request_ip = request
        .extensions()
        .get::<super::auth_guard::AuthUser>()
        .and_then(|u| u.ip.clone())
        .unwrap_or_default();
    match (&bound_ip, request_ip.is_empty()) {
        (Some(bound), false) => {
            if bound != &request_ip {
                tracing::warn!(
                    "Signing key IP mismatch for user {user_id}: bound={bound}, request={request_ip}"
                );
                return Err(StatusCode::UNAUTHORIZED);
            }
        }
        (None, _) => {
            tracing::warn!(
                "Signing key has no bound IP for user {user_id} — session must be re-issued"
            );
            return Err(StatusCode::UNAUTHORIZED);
        }
        (Some(_), true) => {
            tracing::warn!("Signing key has bound IP but request IP unknown for user {user_id}");
            return Err(StatusCode::UNAUTHORIZED);
        }
    }

    let request = verify_signed_request(&state, request, user_id, &pubkey_json).await?;
    let ttl = state.dynamic_config.jwt_refresh_ttl_days().await * 86_400;
    for key in [format!("signing_pubkey:{user_id}"), ip_key] {
        if let Err(error) =
            fred::interfaces::KeysInterface::expire::<bool, _>(&state.redis, &key, ttl, None).await
        {
            tracing::debug!(%error, "Failed to extend legacy signing binding");
        }
    }
    Ok(next.run(request).await)
}

pub(crate) fn check_browser_binding(
    session: &crate::services::browser_sessions::BrowserSession,
    request_ip: Option<&str>,
) -> Result<(), StatusCode> {
    if Some(session.bound_ip.as_str()) == request_ip {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

pub(crate) async fn verify_signed_request(
    state: &AppState,
    request: Request<axum::body::Body>,
    scope_id: uuid::Uuid,
    pubkey_json: &str,
) -> Result<Request<axum::body::Body>, StatusCode> {
    let (request, nonce) = verify_request_proof(state, request, scope_id, pubkey_json)
        .await
        .map_err(|status| {
            if status == StatusCode::REQUEST_TIMEOUT {
                StatusCode::UNAUTHORIZED
            } else {
                status
            }
        })?;
    let nonce_key = format!("nonce:{scope_id}:{nonce}");
    let nonce_ttl = state.dynamic_config.signature_nonce_ttl_secs().await;
    let result: Result<Option<String>, _> = fred::interfaces::KeysInterface::set(
        &state.redis,
        &nonce_key,
        "1",
        Some(fred::types::Expiration::EX(nonce_ttl)),
        Some(fred::types::SetOptions::NX),
        false,
    )
    .await;
    match result {
        Ok(Some(_)) => Ok(request),
        Ok(None) => Err(StatusCode::UNAUTHORIZED),
        Err(error) => {
            metrics::counter!("signature_replay_check_redis_err_total").increment(1);
            tracing::warn!(%error, "Signature replay check unavailable");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

pub(crate) async fn verify_request_proof(
    state: &AppState,
    request: Request<axum::body::Body>,
    scope_id: uuid::Uuid,
    pubkey_json: &str,
) -> Result<(Request<axum::body::Body>, String), StatusCode> {
    if !request.headers().contains_key(HEADER_SIGNATURE) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    // Extract signature headers (clone to release borrow on request)
    let timestamp_str = request
        .headers()
        .get(HEADER_TIMESTAMP)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_owned())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let nonce = request
        .headers()
        .get(HEADER_NONCE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_owned())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let signature_header = request
        .headers()
        .get(HEADER_SIGNATURE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_owned())
        .ok_or(StatusCode::BAD_REQUEST)?;

    // Parse timestamp and check drift
    let max_drift = state.dynamic_config.signature_drift_secs().await;

    let timestamp: i64 = timestamp_str.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
    let now = chrono::Utc::now().timestamp();
    if now.abs_diff(timestamp) > max_drift.max(0) as u64 {
        tracing::warn!("Signature timestamp drift too large: {timestamp} vs {now}");
        return Err(StatusCode::REQUEST_TIMEOUT);
    }

    // Parse expected signature: ecdsa-p256:<base64url>
    let sig_b64url = signature_header
        .strip_prefix("ecdsa-p256:")
        .ok_or(StatusCode::BAD_REQUEST)?;
    let sig_bytes = data_encoding::BASE64URL_NOPAD
        .decode(sig_b64url.as_bytes())
        .map_err(|_| StatusCode::BAD_REQUEST)?;

    // Buffer the body to compute hash, then reconstruct
    let method = request.method().clone();
    let path = request
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(request.uri().path())
        .to_string();
    let (parts, body) = request.into_parts();
    let body_bytes = axum::body::to_bytes(body, 10 * 1024 * 1024) // 10MB max
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;

    // Compute body SHA-256
    let body_hash = hex::encode(Sha256::digest(&body_bytes));

    // Compute string-to-sign (same format as before)
    let string_to_sign = format!("{method}\n{path}\n{timestamp_str}\n{nonce}\n{body_hash}");

    match verify_p256_jwk(pubkey_json, string_to_sign.as_bytes(), &sig_bytes) {
        Ok(()) => {}
        Err(SignatureCheck::BadKey(e)) => {
            tracing::error!("Failed to parse public key JWK for session {scope_id}: {e}");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        Err(SignatureCheck::BadSignature(e)) => {
            tracing::warn!("Invalid ECDSA signature format for session {scope_id}: {e}");
            return Err(StatusCode::BAD_REQUEST);
        }
        Err(SignatureCheck::Mismatch) => {
            tracing::warn!("ECDSA signature verification failed for session {scope_id}");
            return Err(StatusCode::UNAUTHORIZED);
        }
    }

    Ok((
        Request::from_parts(parts, axum::body::Body::from(body_bytes)),
        nonce,
    ))
}

/// Why an ECDSA P-256 signature check failed.
enum SignatureCheck {
    /// The stored JWK is not a P-256 public key.
    BadKey(String),
    /// The signature is not 64 bytes of `r || s`.
    BadSignature(String),
    /// Well-formed, but does not verify.
    Mismatch,
}

/// Parse a P-256 public key from an EC JWK (RFC 7518 §6.2.1), the shape
/// Web Crypto exports. Only `kty`, `crv`, `x` and `y` are read; the point
/// has to lie on the curve.
pub fn p256_public_key_from_jwk(jwk: &str) -> Result<p256::PublicKey, String> {
    #[derive(serde::Deserialize)]
    struct EcJwk {
        kty: String,
        crv: String,
        x: String,
        y: String,
    }

    let jwk: EcJwk = serde_json::from_str(jwk).map_err(|e| format!("not an EC JWK: {e}"))?;
    if jwk.kty != "EC" {
        return Err(format!("kty must be EC, got {}", jwk.kty));
    }
    if jwk.crv != "P-256" {
        return Err(format!("crv must be P-256, got {}", jwk.crv));
    }
    let coordinate = |name: &str, value: &str| -> Result<Vec<u8>, String> {
        let bytes = data_encoding::BASE64URL_NOPAD
            .decode(value.as_bytes())
            .map_err(|e| format!("{name} is not base64url: {e}"))?;
        if bytes.len() != 32 {
            return Err(format!("{name} must be 32 bytes, got {}", bytes.len()));
        }
        Ok(bytes)
    };
    // SEC1 uncompressed point: 0x04 || x || y.
    let mut sec1 = Vec::with_capacity(65);
    sec1.push(0x04);
    sec1.extend_from_slice(&coordinate("x", &jwk.x)?);
    sec1.extend_from_slice(&coordinate("y", &jwk.y)?);
    p256::PublicKey::from_sec1_bytes(&sec1).map_err(|_| "point is not on P-256".to_string())
}

/// The EC JWK for a P-256 public key: the inverse of
/// [`p256_public_key_from_jwk`].
pub fn p256_public_key_to_jwk(key: &p256::PublicKey) -> serde_json::Value {
    use p256::elliptic_curve::sec1::ToSec1Point;

    let point = key.to_sec1_point(false);
    let encode = |bytes: &[u8]| data_encoding::BASE64URL_NOPAD.encode(bytes);
    serde_json::json!({
        "kty": "EC",
        "crv": "P-256",
        "x": encode(point.x().expect("uncompressed point has x")),
        "y": encode(point.y().expect("uncompressed point has y")),
    })
}

/// Verify a raw (`r || s`, 64 bytes) ECDSA P-256 / SHA-256 signature
/// against a public key stored as a JWK. Web Crypto does not normalise
/// `s`, so high-S signatures must verify too.
fn verify_p256_jwk(
    pubkey_json: &str,
    message: &[u8],
    sig_bytes: &[u8],
) -> Result<(), SignatureCheck> {
    use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};

    let public_key = p256_public_key_from_jwk(pubkey_json).map_err(SignatureCheck::BadKey)?;
    let verifying_key = VerifyingKey::from(&public_key);
    let signature = Signature::from_slice(sig_bytes)
        .map_err(|e| SignatureCheck::BadSignature(e.to_string()))?;
    verifying_key
        .verify(message, &signature)
        .map_err(|_| SignatureCheck::Mismatch)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Known-answer vectors produced with p256 0.13.2 / ecdsa 0.16.9, so a
    // crate upgrade that changes what verifies shows up here. The key is
    // the scalar 0x11 repeated; HIGH is LOW with `s` replaced by `n - s`,
    // which is what Web Crypto hands out about half of the time.
    const KAT_JWK: &str = r#"{"kty":"EC","crv":"P-256","x":"AhfmF_C2RDkoJ4-WmZ5pojpPLBUr321s32bluAKC1O0","y":"GUp968uXcS0t2jyoWqh2Wlb0X8dYWZZS8ol8ZTBuV5Q"}"#;
    const KAT_MESSAGE: &[u8] = b"POST\n/api/admin/users\n1767225600\n6f1d3c1e-0000-4000-8000-000000000000\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const KAT_SIG_LOW_S: &str = "ca61c9a51b7168f798a98c755c82e1195cb799bcd1f8818f2623543e8573978b7c6c74cea4b6e214f912a94745e64eafb6fc8fe7207ec9103b348bebaad3a44b";
    const KAT_SIG_HIGH_S: &str = "ca61c9a51b7168f798a98c755c82e1195cb799bcd1f8818f2623543e8573978b83938b305b491dec06ed56b8ba19b15005ea6ac68698d574b8853ed7518f8106";

    #[test]
    fn p256_known_signatures_verify() {
        for sig in [KAT_SIG_LOW_S, KAT_SIG_HIGH_S] {
            let sig = hex::decode(sig).unwrap();
            assert!(verify_p256_jwk(KAT_JWK, KAT_MESSAGE, &sig).is_ok());
        }
    }

    #[test]
    fn p256_jwk_round_trips() {
        let key = p256_public_key_from_jwk(KAT_JWK).unwrap();
        let jwk = p256_public_key_to_jwk(&key);
        let expected: serde_json::Value = serde_json::from_str(KAT_JWK).unwrap();
        assert_eq!(jwk, expected);
    }

    #[test]
    fn p256_jwk_rejects_malformed_keys() {
        let jwk: serde_json::Value = serde_json::from_str(KAT_JWK).unwrap();
        let with = |field: &str, value: &str| {
            let mut j = jwk.clone();
            j[field] = serde_json::Value::String(value.to_string());
            j.to_string()
        };
        // Wrong key type / curve.
        assert!(p256_public_key_from_jwk(&with("kty", "RSA")).is_err());
        assert!(p256_public_key_from_jwk(&with("crv", "P-384")).is_err());
        // Short coordinate, padded base64, off-curve point.
        assert!(p256_public_key_from_jwk(&with("x", "AhfmF_C2RDkoJ4")).is_err());
        let padded = format!("{}=", jwk["y"].as_str().unwrap());
        assert!(p256_public_key_from_jwk(&with("y", &padded)).is_err());
        let off_curve = data_encoding::BASE64URL_NOPAD.encode(&[1u8; 32]);
        assert!(p256_public_key_from_jwk(&with("y", &off_curve)).is_err());
        // Missing coordinate.
        assert!(p256_public_key_from_jwk(r#"{"kty":"EC","crv":"P-256","x":"AA"}"#).is_err());
    }

    #[test]
    fn p256_rejects_tampered_message_and_bad_input() {
        let sig = hex::decode(KAT_SIG_LOW_S).unwrap();
        assert!(matches!(
            verify_p256_jwk(KAT_JWK, b"GET\n/", &sig),
            Err(SignatureCheck::Mismatch)
        ));
        assert!(matches!(
            verify_p256_jwk(KAT_JWK, KAT_MESSAGE, &sig[..63]),
            Err(SignatureCheck::BadSignature(_))
        ));
        assert!(matches!(
            verify_p256_jwk(r#"{"kty":"EC","crv":"P-256"}"#, KAT_MESSAGE, &sig),
            Err(SignatureCheck::BadKey(_))
        ));
    }

    #[test]
    fn access_token_cookie_has_required_attrs() {
        let cookie = access_token_cookie("eyJhbGciOiJIUzI1NiJ9.test", 900);
        assert!(cookie.starts_with("__Host-access_token=eyJhbGciOiJIUzI1NiJ9.test"));
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("Secure"));
        // SameSite=Lax (not Strict) so SSO redirects work
        assert!(cookie.contains("SameSite=Lax"));
        assert!(cookie.contains("Path=/;"));
        assert!(cookie.contains("Max-Age=900"));
        // __Host- prefix forbids a Domain attribute; spell that out so
        // a future regression trips the test instead of the browser.
        assert!(
            !cookie.to_ascii_lowercase().contains("domain="),
            "__Host- cookies must not set Domain: {cookie}"
        );
    }

    #[test]
    fn refresh_token_cookie_path_is_scoped_to_auth() {
        let cookie = refresh_token_cookie("rt-token-here", 7 * 86400);
        assert!(cookie.starts_with("__Secure-refresh_token=rt-token-here"));
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("Secure"));
        assert!(cookie.contains("SameSite=Lax"));
        assert!(
            cookie.contains("Path=/api/auth/refresh"),
            "refresh_token cookie must be scoped to /api/auth/refresh, got: {cookie}"
        );
        assert!(cookie.contains(&format!("Max-Age={}", 7 * 86400)));
    }

    #[test]
    fn clear_auth_cookies_evicts_all() {
        let cookies = clear_auth_cookies();
        assert_eq!(cookies.len(), 2);
        let joined = cookies.join("\n");
        assert!(joined.contains("__Host-access_token=;"));
        assert!(joined.contains("__Secure-refresh_token=;"));
        assert!(joined.matches("Max-Age=0").count() == 2);
        assert!(joined.contains("Path=/api/auth/refresh")); // refresh_token
        assert!(joined.contains("Path=/;")); // access_token
    }

    #[test]
    fn extract_cookie_finds_named_value() {
        let request = Request::builder()
            .header(
                "cookie",
                "session=abc; __Host-access_token=eyJ.test.sig; __Secure-refresh_token=rt-x",
            )
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            extract_cookie(&request, ACCESS_COOKIE_NAME).as_deref(),
            Some("eyJ.test.sig")
        );
        assert_eq!(
            extract_cookie(&request, REFRESH_COOKIE_NAME).as_deref(),
            Some("rt-x")
        );
        assert_eq!(extract_cookie(&request, "missing"), None);
    }

    #[test]
    fn extract_cookie_handles_extra_whitespace() {
        let request = Request::builder()
            .header("cookie", "  access_token=val ;  other=y  ")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            extract_cookie(&request, "access_token").as_deref(),
            Some("val")
        );
    }
}
