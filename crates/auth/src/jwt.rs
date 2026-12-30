use chrono::{Duration, Utc};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Audience claim — identifies the application that consumes this token.
/// Hardcoded to a stable string so any token issued by another service
/// using the same secret won't validate here.
pub const JWT_AUDIENCE: &str = "thinkwatch";
/// Issuer claim — identifies the application that issued this token.
pub const JWT_ISSUER: &str = "thinkwatch";

/// One row from `rbac_role_assignments`. No longer embedded in
/// the JWT (permissions are computed at request time), but kept
/// as a data type for `compute_user_role_assignments` and any
/// callers that need the raw assignment shape.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RoleAssignmentClaim {
    pub role_id: Uuid,
    /// Always one of `"global"` or `"team"` per the schema CHECK.
    pub scope_kind: String,
    /// `Some(team_id)` when `scope_kind == "team"`, `None` when
    /// `scope_kind == "global"`.
    #[serde(default)]
    pub scope_id: Option<Uuid>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Claims {
    pub sub: Uuid,
    pub email: String,
    pub exp: i64,
    pub iat: i64,
    pub token_type: String, // "access" or "refresh"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jti: Option<Uuid>,
    #[serde(default)]
    pub aud: String,
    /// Issuer — must equal `JWT_ISSUER` on verify.
    #[serde(default)]
    pub iss: String,
}

/// Default `validation.leeway` for [`JwtManager::verify_token`] when the
/// operator hasn't set `JWT_LEEWAY_SECS` in the environment. 10s
/// tolerates the ~5s of clock drift NTP-synced hosts see in practice
/// without meaningfully extending short-lived access tokens (15min
/// default). Larger values amount to lengthening every token's
/// effective TTL; smaller values risk rejecting valid tokens on
/// hosts with even small steal-time spikes.
pub const DEFAULT_JWT_LEEWAY_SECS: u64 = 10;

/// Cap on `JWT_LEEWAY_SECS` — anything above five minutes effectively
/// disables exp checking. Operators who genuinely need more should
/// fix their time-sync instead.
pub const MAX_JWT_LEEWAY_SECS: u64 = 300;

pub struct JwtManager {
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
    leeway_secs: u64,
}

impl JwtManager {
    pub fn new(secret: &str) -> Self {
        Self::with_leeway(secret, DEFAULT_JWT_LEEWAY_SECS)
    }

    /// Build a manager with an explicit verification leeway. Use this
    /// from the app entrypoint to honour the `JWT_LEEWAY_SECS` env
    /// override — deployments on hosts with chronic clock drift (KVM
    /// guests under steal-time spikes, e.g.) need to bump this beyond
    /// the conservative 10s default without recompiling.
    pub fn with_leeway(secret: &str, leeway_secs: u64) -> Self {
        Self {
            encoding_key: EncodingKey::from_secret(secret.as_bytes())
                .expect("JWT secret must not be empty"),
            decoding_key: DecodingKey::from_secret(secret.as_bytes())
                .expect("JWT secret must not be empty"),
            leeway_secs: leeway_secs.min(MAX_JWT_LEEWAY_SECS),
        }
    }

    /// Read `JWT_LEEWAY_SECS` from the environment, falling back to
    /// [`DEFAULT_JWT_LEEWAY_SECS`]. Invalid / out-of-range values log
    /// a warning and use the default rather than panicking — JWT
    /// verification is on the request hot path and must not fail
    /// closed because of a typo in env.
    pub fn leeway_from_env() -> u64 {
        match std::env::var("JWT_LEEWAY_SECS") {
            Err(_) => DEFAULT_JWT_LEEWAY_SECS,
            Ok(s) => match s.parse::<u64>() {
                Ok(n) if n <= MAX_JWT_LEEWAY_SECS => n,
                Ok(n) => {
                    tracing::warn!(
                        requested = n,
                        cap = MAX_JWT_LEEWAY_SECS,
                        "JWT_LEEWAY_SECS exceeds cap; clamping",
                    );
                    MAX_JWT_LEEWAY_SECS
                }
                Err(e) => {
                    tracing::warn!(
                        value = %s,
                        error = %e,
                        "JWT_LEEWAY_SECS is not a non-negative integer; falling back to default ({DEFAULT_JWT_LEEWAY_SECS})",
                    );
                    DEFAULT_JWT_LEEWAY_SECS
                }
            },
        }
    }

    pub fn create_access_token(&self, user_id: Uuid, email: &str) -> anyhow::Result<String> {
        self.create_access_token_with_ttl(user_id, email, 900)
    }

    pub fn create_access_token_with_ttl(
        &self,
        user_id: Uuid,
        email: &str,
        ttl_secs: i64,
    ) -> anyhow::Result<String> {
        let now = Utc::now();
        let claims = Claims {
            sub: user_id,
            email: email.to_string(),
            exp: (now + Duration::seconds(ttl_secs)).timestamp(),
            iat: now.timestamp(),
            token_type: "access".to_string(),
            session_id: None,
            jti: None,
            aud: JWT_AUDIENCE.to_string(),
            iss: JWT_ISSUER.to_string(),
        };
        self.sign_claims(&claims)
    }

    pub fn create_refresh_token(&self, user_id: Uuid, email: &str) -> anyhow::Result<String> {
        self.create_refresh_token_with_ttl(user_id, email, 7)
    }

    pub fn create_refresh_token_with_ttl(
        &self,
        user_id: Uuid,
        email: &str,
        ttl_days: i64,
    ) -> anyhow::Result<String> {
        let now = Utc::now();
        let claims = Claims {
            sub: user_id,
            email: email.to_string(),
            exp: (now + Duration::days(ttl_days)).timestamp(),
            iat: now.timestamp(),
            token_type: "refresh".to_string(),
            session_id: None,
            jti: None,
            aud: JWT_AUDIENCE.to_string(),
            iss: JWT_ISSUER.to_string(),
        };
        self.sign_claims(&claims)
    }

    pub fn sign_claims(&self, claims: &Claims) -> anyhow::Result<String> {
        Ok(encode(
            &Header::new(Algorithm::HS256),
            claims,
            &self.encoding_key,
        )?)
    }

    pub fn verify_token(&self, token: &str) -> anyhow::Result<Claims> {
        // Pin to HS256 only and require the hardcoded audience + issuer.
        // Without aud/iss enforcement, a token from another service that
        // happens to share the JWT secret would validate here, breaking
        // multi-tenant isolation.
        let mut validation = Validation::new(Algorithm::HS256);
        validation.leeway = self.leeway_secs;
        validation.set_audience(&[JWT_AUDIENCE]);
        validation.set_issuer(&[JWT_ISSUER]);
        let token_data = decode::<Claims>(token, &self.decoding_key, &validation)?;
        Ok(token_data.claims)
    }
}

/// Compute a SHA-256 hex hash of a token (for blacklist keys; never store raw tokens).
pub fn sha2_hash(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Add a token hash to the Redis blacklist with a TTL.
pub async fn revoke_token(
    redis: &fred::clients::Client,
    token_hash: &str,
    ttl_secs: i64,
) -> anyhow::Result<()> {
    use fred::interfaces::KeysInterface;
    let key = format!("jwt_blacklist:{token_hash}");
    // Use atomic SET EX to avoid a race condition where a crash between
    // SET and EXPIRE would leave the key without a TTL (never expiring).
    let _: () = redis
        .set(
            &key,
            "1",
            Some(fred::types::Expiration::EX(ttl_secs)),
            None,
            false,
        )
        .await?;
    Ok(())
}

/// Check whether a token hash has been revoked.
///
/// Returns `Err` if the Redis lookup itself fails — callers MUST treat
/// this as fail-closed (deny the request). Silently returning `false`
/// on Redis errors would let revoked tokens bypass the blacklist
/// whenever Redis is unavailable.
pub async fn is_revoked(
    redis: &fred::clients::Client,
    token_hash: &str,
) -> Result<bool, fred::error::Error> {
    use fred::interfaces::KeysInterface;
    let key = format!("jwt_blacklist:{token_hash}");
    let count: u8 = redis.exists(&key).await?;
    Ok(count > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HS256 token written by jsonwebtoken 10.3.0 with the test secret,
    /// valid until 2100. Sessions in flight during an upgrade must survive.
    const KAT_HS256: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJ0aGlua3dhdGNoIiwiZW1haWwiOiJrYXRAZXhhbXBsZS5jb20iLCJleHAiOjQxMDI0NDQ4MDAsImlhdCI6MTc2NzIyNTYwMCwiaXNzIjoidGhpbmt3YXRjaCIsInN1YiI6IjU1MGU4NDAwLWUyOWItNDFkNC1hNzE2LTQ0NjY1NTQ0MDAwMCIsInRva2VuX3R5cGUiOiJhY2Nlc3MifQ.p-MxHUJmArio32oT6tJt3wqIZBCGOt8ffjBvi32ZEZQ";
    /// The same claims signed HS512 with the same secret.
    const KAT_HS512: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzUxMiJ9.eyJhdWQiOiJ0aGlua3dhdGNoIiwiZW1haWwiOiJrYXRAZXhhbXBsZS5jb20iLCJleHAiOjQxMDI0NDQ4MDAsImlhdCI6MTc2NzIyNTYwMCwiaXNzIjoidGhpbmt3YXRjaCIsInN1YiI6IjU1MGU4NDAwLWUyOWItNDFkNC1hNzE2LTQ0NjY1NTQ0MDAwMCIsInRva2VuX3R5cGUiOiJhY2Nlc3MifQ.L2JlgTNVUVTEdsVftiPY6UOjVwKmeYPHnO91JDyv3OBBvx-D2Fa64e1gXTSu2l4LPyYbOJepsimYm1matRjTGQ";

    #[test]
    fn token_from_earlier_release_verifies() {
        let claims = test_jwt_manager().verify_token(KAT_HS256).unwrap();
        assert_eq!(claims.sub, test_user_id());
        assert_eq!(claims.email, "kat@example.com");
    }

    #[test]
    fn only_hs256_is_accepted() {
        let mgr = test_jwt_manager();
        assert!(
            mgr.verify_token(KAT_HS512).is_err(),
            "HS512 must be rejected"
        );

        // `alg: none` with the signature stripped.
        let payload = KAT_HS256.split('.').nth(1).unwrap();
        let none = format!("eyJ0eXAiOiJKV1QiLCJhbGciOiJub25lIn0.{payload}.");
        assert!(
            mgr.verify_token(&none).is_err(),
            "alg none must be rejected"
        );

        // Same header and claims, signature from a different secret.
        let mut forged = KAT_HS256.rsplit_once('.').unwrap().0.to_string();
        forged.push_str(".AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        assert!(mgr.verify_token(&forged).is_err());
    }

    fn test_jwt_manager() -> JwtManager {
        JwtManager::new("test-secret-key-for-unit-tests")
    }

    fn test_user_id() -> Uuid {
        Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap()
    }

    #[test]
    fn access_token_roundtrip() {
        let mgr = test_jwt_manager();
        let uid = test_user_id();
        let token = mgr
            .create_access_token(uid, "alice@example.com")
            .expect("create should succeed");

        let claims = mgr.verify_token(&token).expect("verify should succeed");
        assert_eq!(claims.sub, uid);
        assert_eq!(claims.email, "alice@example.com");
        assert_eq!(claims.token_type, "access");
    }

    #[test]
    fn expired_token_fails_verification() {
        let mgr = test_jwt_manager();
        let uid = test_user_id();

        // Manually create an already-expired token
        let now = Utc::now();
        let claims = Claims {
            sub: uid,
            email: "bob@example.com".into(),
            exp: (now - Duration::hours(1)).timestamp(),
            iat: (now - Duration::hours(2)).timestamp(),
            token_type: "access".into(),
            session_id: None,
            jti: None,
            aud: JWT_AUDIENCE.into(),
            iss: JWT_ISSUER.into(),
        };
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(b"test-secret-key-for-unit-tests")
                .expect("test JWT secret must not be empty"),
        )
        .unwrap();

        let result = mgr.verify_token(&token);
        assert!(result.is_err(), "expired token must fail verification");
    }

    #[test]
    fn token_with_wrong_audience_fails() {
        let mgr = test_jwt_manager();
        let uid = test_user_id();
        let now = Utc::now();
        let claims = Claims {
            sub: uid,
            email: "x@y.com".into(),
            exp: (now + Duration::hours(1)).timestamp(),
            iat: now.timestamp(),
            token_type: "access".into(),
            session_id: None,
            jti: None,
            aud: "some-other-app".into(),
            iss: JWT_ISSUER.into(),
        };
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(b"test-secret-key-for-unit-tests")
                .expect("test JWT secret must not be empty"),
        )
        .unwrap();
        assert!(
            mgr.verify_token(&token).is_err(),
            "token with foreign aud must be rejected"
        );
    }

    #[test]
    fn token_with_wrong_issuer_fails() {
        let mgr = test_jwt_manager();
        let uid = test_user_id();
        let now = Utc::now();
        let claims = Claims {
            sub: uid,
            email: "x@y.com".into(),
            exp: (now + Duration::hours(1)).timestamp(),
            iat: now.timestamp(),
            token_type: "access".into(),
            session_id: None,
            jti: None,
            aud: JWT_AUDIENCE.into(),
            iss: "some-other-issuer".into(),
        };
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(b"test-secret-key-for-unit-tests")
                .expect("test JWT secret must not be empty"),
        )
        .unwrap();
        assert!(
            mgr.verify_token(&token).is_err(),
            "token with foreign iss must be rejected"
        );
    }

    #[test]
    fn refresh_token_has_correct_type() {
        let mgr = test_jwt_manager();
        let uid = test_user_id();
        let token = mgr
            .create_refresh_token(uid, "carol@example.com")
            .expect("create should succeed");

        let claims = mgr.verify_token(&token).expect("verify should succeed");
        assert_eq!(claims.token_type, "refresh");
    }

    #[test]
    fn access_token_custom_ttl() {
        let mgr = test_jwt_manager();
        let uid = test_user_id();
        let now = Utc::now().timestamp();
        let token = mgr
            .create_access_token_with_ttl(uid, "ttl@example.com", 60)
            .expect("create should succeed");

        let claims = mgr.verify_token(&token).expect("verify should succeed");
        assert_eq!(claims.token_type, "access");
        // exp should be approximately now + 60 seconds (allow 5s tolerance)
        let expected_exp = now + 60;
        assert!(
            (claims.exp - expected_exp).abs() <= 5,
            "exp {} should be ~{} (now + 60s)",
            claims.exp,
            expected_exp
        );
    }

    #[test]
    fn refresh_token_custom_ttl() {
        let mgr = test_jwt_manager();
        let uid = test_user_id();
        let now = Utc::now().timestamp();
        let token = mgr
            .create_refresh_token_with_ttl(uid, "ttl@example.com", 1)
            .expect("create should succeed");

        let claims = mgr.verify_token(&token).expect("verify should succeed");
        assert_eq!(claims.token_type, "refresh");
        // exp should be approximately now + 1 day (86400 seconds, allow 5s tolerance)
        let expected_exp = now + 86400;
        assert!(
            (claims.exp - expected_exp).abs() <= 5,
            "exp {} should be ~{} (now + 1 day)",
            claims.exp,
            expected_exp
        );
    }
}
