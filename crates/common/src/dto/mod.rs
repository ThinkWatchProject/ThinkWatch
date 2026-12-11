//! # DTO placement convention
//!
//! A type belongs here (in `think_watch_common::dto`) when **more than
//! one crate** names it — auth/gateway/mcp-gateway/server all referring
//! to the same request or response shape. Classic examples:
//! `LoginRequest`, `PaginationParams`, `CreateApiKeyResponse`.
//!
//! A type belongs **next to its handler** (private or `pub(crate)` in
//! the handler module) when only that one handler parses or emits it —
//! `TestMcpServerRequest`, `ForceRevokeRequest`, `UpdateKeyRequest`.
//! Moving those here would bloat the crate without adding a seam.
//!
//! When a handler-local type grows a second caller (another handler,
//! a gateway, the CLI, etc.), that's the promotion trigger — lift it
//! into this module and update the imports in one pass. Until then,
//! leave it where the request actually lands. The rule is "shared
//! types converge here"; it isn't "every DTO lives here".

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// --- Auth DTOs ---

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
    /// TOTP code for two-factor authentication (required if user has TOTP enabled).
    pub totp_code: Option<String>,
    /// Proof-of-work solution. Required on every login attempt so a
    /// distributed brute-forcer can't dodge per-IP / per-email rate
    /// limits without committing CPU. The challenge must have been
    /// minted for this exact `email` (the server stored it at mint
    /// time and re-checks both via the hash input and a metadata
    /// equality check). The frontend grinds in a Web Worker while
    /// the user types their password, so legitimate users almost
    /// never wait.
    #[serde(default)]
    pub pow: Option<PowSolution>,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct PowSolution {
    /// Opaque ID returned by `POST /api/auth/pow-challenge`.
    pub challenge_id: String,
    /// UTF-8 nonce the client found such that the SHA-256 of
    /// `challenge_random || ":" || email || ":" || nonce` has the
    /// required leading-zero bits. The email must be the same value
    /// (normalized to trim + lowercase) that was passed to the mint
    /// endpoint — see [`think_watch_auth::pow::verify_pow`].
    pub nonce: String,
}

/// Mint request for `POST /api/auth/pow-challenge`. Email is
/// required so the server can bind the challenge to the account
/// the client will eventually try to authenticate as (see
/// [`think_watch_auth::pow::verify_pow`] for why).
#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct PowChallengeRequest {
    pub email: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct PowChallengeResponse {
    pub challenge_id: String,
    pub challenge_random: String,
    pub difficulty: u8,
    /// Issued-at timestamp (epoch seconds) so the client can age out
    /// stale challenges proactively rather than rely on the server's
    /// `Challenge expired` error.
    pub issued_at: i64,
    /// Server-authoritative lifetime of the challenge in seconds.
    /// Client counts down from `issued_at + ttl_secs` and re-mints
    /// before the Redis key dies, so a slow user never sees a stale
    /// "verified" chip.
    pub ttl_secs: i64,
}

#[derive(Clone, Debug, Serialize, utoipa::ToSchema)]
pub struct ConsoleSessionInfo {
    pub id: uuid::Uuid,
    pub expires_at: i64,
    pub revision: uuid::Uuid,
}

/// Login / refresh / SSO callback response.
///
/// **Tokens are NOT in the body anymore.** access_token and
/// refresh_token are delivered exclusively as httpOnly cookies
/// (`Set-Cookie: access_token=...; HttpOnly; Secure; SameSite=Lax`)
/// so client-side JavaScript — and any XSS attacker who lands in
/// that JS — cannot read them. The frontend never sees the JWT
/// payload directly.
///
/// **No signing key in the body.** Request signing uses ECDSA P-256
/// with client-generated key pairs. The client generates a key pair
/// after login and registers the public key via POST /api/auth/register-key.
/// The private key (non-extractable) lives in IndexedDB.
///
/// What the body still carries:
///   - `permissions` / `roles`: the JWT claims the frontend used
///     to decode out of the access token to gate UI buttons. With
///     the token now opaque from JS, the server has to surface
///     them explicitly.
///   - `expires_in`: how long the access cookie is valid, so the
///     frontend can schedule a proactive refresh before it expires.
#[derive(Debug, Serialize)]
pub struct LoginResponse {
    pub token_type: String,
    pub expires_in: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<ConsoleSessionInfo>,
    /// Flat union of every role's `permissions` field — the
    /// authoritative set the UI uses for hasPermission() checks.
    #[serde(default)]
    pub permissions: Vec<String>,
    /// Permissions explicitly denied by policy documents.
    #[serde(default)]
    pub denied_permissions: Vec<String>,
    /// Role names (system + custom union). Cosmetic — used by the
    /// UI for badges, never for authorization decisions.
    #[serde(default)]
    pub roles: Vec<String>,
    /// If true, the user must change their password before using the platform.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password_change_required: Option<bool>,
}

/// Returned when login credentials are valid but TOTP verification is needed.
#[derive(Debug, Serialize)]
pub struct TotpRequiredResponse {
    pub totp_required: bool,
}

#[derive(Debug, Deserialize, Default)]
pub struct RefreshRequest {
    /// Optional. When omitted, the server reads `refresh_token`
    /// from the httpOnly cookie set at login time. The body field
    /// is kept for any non-browser clients that might still post
    /// the token explicitly, but the cookie path is the standard
    /// browser flow.
    #[serde(default)]
    pub refresh_token: Option<String>,
}

// --- User DTOs ---

#[derive(Debug, Deserialize)]
pub struct CreateUserRequest {
    pub email: String,
    pub display_name: String,
    pub password: String,
}

/// One role assignment for a user. Unified over system and custom
/// roles — the frontend uses `is_system` to style the badge and to
/// decide whether the role can be removed/edited.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RoleAssignment {
    pub role_id: Uuid,
    pub name: String,
    pub is_system: bool,
    pub scope: String,
}

/// Request shape for creating / updating a user's role assignments.
/// `scope` defaults to `"global"` when omitted.
#[derive(Debug, Deserialize, Clone)]
pub struct RoleAssignmentRequest {
    pub role_id: Uuid,
    #[serde(default)]
    pub scope: Option<String>,
}

/// Lightweight team summary embedded in `UserResponse` so the
/// admin user list can display team memberships without a second
/// round-trip per row.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct UserTeamSummary {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct UserResponse {
    pub id: Uuid,
    pub email: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub is_active: bool,
    /// OIDC subject identifier, present iff the user was provisioned
    /// (or last logged in) via SSO. Surfaced to the admin user list
    /// so the OIDC badge column has a real source — without this the
    /// frontend was reading an undefined field and never showing it.
    #[serde(default)]
    pub oidc_subject: Option<String>,
    /// All role assignments for this user (system + custom, union).
    #[serde(default)]
    pub role_assignments: Vec<RoleAssignment>,
    /// Flat union of every role's `permissions` field. Returned
    /// from `/api/auth/me` so the frontend hasPermission() helper
    /// can populate without needing to decode the access token
    /// (which is now an httpOnly cookie unreadable from JS).
    #[serde(default)]
    pub permissions: Vec<String>,
    /// Permissions explicitly denied by policy documents.
    #[serde(default)]
    pub denied_permissions: Vec<String>,
    /// Teams this user is a member of. Used by the admin user
    /// list to render scope context: a team_manager looking at
    /// their merged-team list can tell which row belongs to
    /// which team.
    #[serde(default)]
    pub teams: Vec<UserTeamSummary>,
    pub created_at: DateTime<Utc>,
}

// --- API Key DTOs ---

#[derive(Debug, Deserialize)]
pub struct CreateApiKeyRequest {
    pub name: String,
    /// Which gateways this key can call. Must be non-empty;
    /// each entry must be `ai_gateway` or `mcp_gateway`. The
    /// handler validates and normalizes the list.
    pub surfaces: Vec<String>,
    pub allowed_models: Option<Vec<String>>,
    /// MCP tool allow-list, parallel to `allowed_models`. `None`
    /// = unrestricted; must be a subset of the caller's
    /// role-granted `allowed_mcp_tools` (enforced by the handler).
    pub allowed_mcp_tools: Option<Vec<String>>,
    /// Per-server account-label override map:
    /// `{ "<mcp_server_uuid>": "<account_label>" }`. Optional —
    /// missing or empty means "use the user's default account".
    /// Validated by the handler against the user's existing
    /// `mcp_user_credentials` rows.
    #[serde(default)]
    pub mcp_account_overrides: Option<serde_json::Value>,
    pub expires_in_days: Option<i32>,
    /// Optional cost-center / project tag for analytics attribution.
    /// Free-form up to 64 chars; the admin UI autocompletes from the
    /// distinct values already in use.
    pub cost_center: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CreateApiKeyResponse {
    pub id: Uuid,
    pub key: String, // plaintext, shown only once
    pub name: String,
    pub key_prefix: String,
}

// --- Provider DTOs ---

#[derive(Debug, Clone, Default, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OAuthCredentialInput {
    /// 设为 true 时清除已保存的通用 OAuth 凭据（仅更新场景使用）。
    #[serde(default)]
    pub clear: bool,
    /// OAuth 令牌刷新端点（启用 OAuth 时必填）。
    #[serde(default)]
    pub endpoint: String,
    /// Refresh token；创建时必填，编辑时留空保留已存储密文。
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// 可选初始 access token。
    #[serde(default)]
    pub access_token: Option<String>,
    /// 可选 client_id。
    #[serde(default)]
    pub client_id: Option<String>,
    /// 可选 client_secret；编辑时留空保留已存储密文。
    #[serde(default)]
    pub client_secret: Option<String>,
    /// 设为 true 时显式清空已保存的 client_secret。
    #[serde(default)]
    pub clear_client_secret: bool,
    /// 提前刷新时长（如 `5m`、`30s`、`1h`），留空使用默认 5 分钟。
    #[serde(default)]
    pub refresh_before: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateProviderRequest {
    pub name: String,
    pub account_login_id: Option<Uuid>,
    pub display_name: String,
    pub provider_type: String,
    /// The upstream's URL, or for Bedrock its AWS region (`us-east-1`).
    pub base_url: String,
    /// Unified request headers (auth + custom + identity templates).
    /// Stored in config_json.headers as `[{key, value}]`.
    #[serde(default)]
    pub headers: Vec<ProviderHeader>,
    /// 通用自定义 OAuth 凭据配置（与静态 Authorization 认证头互斥）。
    #[serde(default)]
    pub oauth: Option<OAuthCredentialInput>,
    pub config: Option<serde_json::Value>,
    /// Cut a stream that generates fewer tokens per second than this
    /// (1–1000), averaged over `min_speed_window_secs`. Absent or `null`
    /// ⇒ off.
    #[serde(default)]
    pub min_speed_tokens_per_sec: Option<i64>,
    /// The window the speed is averaged over, in seconds (5–120).
    /// Absent ⇒ 20.
    #[serde(default)]
    pub min_speed_window_secs: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, Clone, utoipa::ToSchema)]
pub struct ProviderHeader {
    pub key: String,
    pub value: String,
}

// --- MCP Server DTOs ---

#[derive(Debug, Deserialize)]
pub struct CreateMcpServerRequest {
    pub name: String,
    /// Optional short identifier used as tool namespace prefix. If omitted,
    /// derived automatically from `name`. Must match `[a-z0-9_]{1,32}`.
    pub namespace_prefix: Option<String>,
    /// Friendly user-facing label shown on the My Connections page and
    /// in the tool catalog. Falls back to `name` when null/empty —
    /// useful when the same template is installed multiple times and
    /// each instance gets a `name` like `GitHub #2` while the operator
    /// wants both to read as `GitHub` in the user-facing list.
    pub display_label: Option<String>,
    pub description: Option<String>,
    pub endpoint_url: String,
    pub transport_type: Option<String>,
    /// OAuth client config (per-user `oauth_authcode` mode). All fields
    /// optional individually but `oauth_issuer` + `oauth_client_id` +
    /// the plaintext `oauth_client_secret` must move together — the
    /// handler validates the combination.
    pub oauth_issuer: Option<String>,
    pub oauth_authorization_endpoint: Option<String>,
    pub oauth_token_endpoint: Option<String>,
    pub oauth_revocation_endpoint: Option<String>,
    /// Userinfo endpoint hit after the OAuth callback to populate
    /// `mcp_user_credentials.upstream_subject`.
    pub oauth_userinfo_endpoint: Option<String>,
    pub oauth_client_id: Option<String>,
    /// Plaintext on the wire; encrypted at rest by the handler before
    /// it lands in `oauth_client_secret_encrypted`.
    pub oauth_client_secret: Option<String>,
    pub oauth_scopes: Option<Vec<String>>,
    /// Authentication shape — `'anonymous'`, `'oauth'`, or `'static'`.
    /// Single-valued (no "OAuth + PAT" combo). Defaults to
    /// `'anonymous'` when omitted. Determines which auth path the
    /// resolver runs and which UI the per-user connections page
    /// shows.
    pub auth_shape: Option<String>,
    /// Optional link to where the user generates the token. Only
    /// meaningful when `auth_shape='static'`.
    pub static_token_help_url: Option<String>,
    /// Custom HTTP headers forwarded when connecting to this MCP server.
    /// Values may contain `{{user_id}}` and `{{user_email}}` template
    /// variables which are resolved per-request from the caller's identity.
    pub custom_headers: Option<std::collections::HashMap<String, String>>,
    /// Per-server response cache TTL in seconds. `None` = use global
    /// `mcp.cache_ttl_secs` setting. `0` = disable caching for this server.
    pub cache_ttl_secs: Option<u64>,
    /// HTTP header name + value-template under which the upstream
    /// credential is injected. Both default to the Bearer pattern when
    /// omitted (`Authorization` / `Bearer {{token}}`). The template
    /// supports a single `{{token}}` placeholder; any other `{{…}}`
    /// is rejected — secret splicing and identity templating are kept
    /// in different machinery on purpose (custom_headers handles the
    /// latter).
    pub auth_header_name: Option<String>,
    pub auth_value_template: Option<String>,
    /// Where the upstream credential lives. Defaults to `'per_user'`
    /// when absent. `'admin_shared'` is normally paired with one of
    /// the two fields below to provision the shared credential
    /// atomically with row insert; if neither is present the row is
    /// created with `credential_owner='admin_shared'` but no
    /// credential — admin must configure it later via the edit panel.
    pub credential_owner: Option<String>,
    /// Set by the registration wizard when an admin completed the
    /// OAuth dance for an admin_shared server before the row exists.
    /// The handler GETDELs Redis blob `mcp_wizard:cred:{id}` and
    /// inserts it into `mcp_server_shared_credentials` in the same
    /// transaction as the row insert.
    pub wizard_session_id: Option<String>,
    /// Direct paste of an admin-shared static token at server
    /// creation time. Plaintext on the wire; encrypted at rest by
    /// the handler before insert. Mutually exclusive with
    /// `wizard_session_id` — handler 400s if both are set.
    pub shared_static_token: Option<String>,
    /// When set, the server is being installed from an
    /// `mcp_store_templates` row identified by this slug. The
    /// handler validates the slug exists, auto-resolves
    /// (name, namespace_prefix) collisions by appending `_2` /
    /// `_3` / …, and atomically writes a `mcp_store_installs`
    /// audit row + bumps `install_count` inside the same TX as the
    /// server INSERT. The other request fields still apply (admin
    /// can override anything from the template).
    pub template_slug: Option<String>,
}

// --- Pagination ---

#[derive(Debug, Deserialize)]
pub struct PaginationParams {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

impl PaginationParams {
    pub fn offset(&self) -> u32 {
        let page = self.page.unwrap_or(1).max(1);
        let per_page = self.per_page();
        // `(page - 1) * per_page` overflows u32 for large page
        // values (page is unbounded by deserialization). In release
        // builds the wrap silently returned a small offset, letting
        // an attacker bypass intended pagination by passing
        // `?page=42949673` and landing back near the start of the
        // table. saturating_mul caps at u32::MAX so the query
        // returns an empty page instead, which is the right answer
        // for "you asked for page eleventy".
        (page - 1).saturating_mul(per_page)
    }

    pub fn per_page(&self) -> u32 {
        self.per_page.unwrap_or(20).min(100)
    }
}

#[derive(Debug, Serialize)]
pub struct PaginatedResponse<T: Serialize> {
    pub data: Vec<T>,
    pub total: i64,
    pub page: u32,
    pub per_page: u32,
}
