use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::serde_util::deserialize_some;

use think_watch_auth::{api_key, rbac};
use think_watch_common::dto::{CreateApiKeyRequest, CreateApiKeyResponse, PaginatedResponse};
use think_watch_common::errors::AppError;
use think_watch_common::models::ApiKey;

use crate::app::AppState;
use crate::middleware::auth_guard::AuthUser;
use crate::services::api_key_repository::{self as repo, ApiKeyPatch, NewApiKey};

/// Resolve whether the caller sees only their own keys or the whole
/// table. API keys are user-owned, so scope collapses to two cases:
/// the caller has `perm` at GLOBAL scope (sees everything) or they
/// only see their own rows. Team-scoped grants no longer widen the
/// visible set because api_keys don't belong to teams.
async fn caller_has_global(
    auth_user: &AuthUser,
    pool: &sqlx::PgPool,
    perm: &str,
) -> Result<bool, AppError> {
    Ok(auth_user
        .owned_team_scope_for_perm(pool, perm)
        .await?
        .is_none())
}

/// Reject the request when the caller neither owns the target key
/// nor holds the dedicated `api_keys:admin` perm.
///
/// Owners always pass — the basic perm gate (`api_keys:read`,
/// `api_keys:update`, `api_keys:rotate`) is checked at the route
/// layer and means "caller can perform this op on their OWN
/// keys". Cross-tenant reach goes exclusively through
/// `api_keys:admin` so a developer / viewer / team_manager who
/// happens to hold the basic perm at global scope can no longer
/// read every key in the system.
async fn assert_owner_or_admin(
    auth_user: &AuthUser,
    pool: &sqlx::PgPool,
    key_id: Uuid,
) -> Result<(), AppError> {
    // Treat soft-deleted keys as if they don't exist — a 404 here is
    // the right answer (callers can't operate on a key in the GDPR
    // retention window). Without the filter, the auth check succeeded
    // and the downstream UPDATE no-op'd because it carried its own
    // `AND deleted_at IS NULL` guard, but an audit entry still fired
    // claiming the operation happened.
    let owner = repo::owner_of_live(pool, key_id)
        .await?
        .ok_or_else(|| AppError::NotFound("API key not found".into()))?;
    if auth_user.claims.sub == owner {
        return Ok(());
    }
    if auth_user
        .require_global_permission(pool, "api_keys:admin")
        .await
        .is_ok()
    {
        return Ok(());
    }
    Err(AppError::Forbidden(
        "api_keys:admin required to operate on another user's key".into(),
    ))
}

/// Returns whether the caller holds `api_keys:admin` (admin tier).
/// Used by the list endpoints to decide between "all keys" and
/// "own keys" without leaking other tenants' data when a basic
/// `api_keys:read` happens to be granted at global scope.
async fn caller_is_admin_tier(auth_user: &AuthUser, pool: &sqlx::PgPool) -> Result<bool, AppError> {
    Ok(auth_user
        .require_global_permission(pool, "api_keys:admin")
        .await
        .is_ok())
}

/// Check that `requested` is a subset of `granted` using the same
/// match semantics the gateway applies at request time. An `m` in
/// `requested` is covered iff some `g` in `granted` satisfies
/// `m == g || m.starts_with(g)` — matches the `starts_with` prefix
/// grant logic in [`crates/gateway/src/proxy.rs`]. Returns the first
/// uncovered id (for a helpful error message) or `None` if all are
/// covered.
fn first_uncovered_model<'a>(requested: &'a [String], granted: &[String]) -> Option<&'a str> {
    requested
        .iter()
        .find(|m| !granted.iter().any(|g| *m == g || m.starts_with(g)))
        .map(String::as_str)
}

/// Check that every `requested` MCP tool pattern is covered by some
/// pattern in `granted`. "Covered" means every tool the requested
/// pattern would match is also matched by at least one granted
/// pattern — the user can narrow (`github__*` → `github__list_issues`)
/// but not widen (`github__list_issues` → `github__*`).
fn first_uncovered_mcp_tool<'a>(requested: &'a [String], granted: &[String]) -> Option<&'a str> {
    requested
        .iter()
        .find(|p| !mcp_pattern_covered(p, granted))
        .map(String::as_str)
}

fn mcp_pattern_covered(requested: &str, granted: &[String]) -> bool {
    // `*` in granted covers everything.
    if granted.iter().any(|g| g == "*") {
        return true;
    }
    // Exact match in granted.
    if granted.iter().any(|g| g == requested) {
        return true;
    }
    // Requested is a concrete tool `<server>__<tool>` — a server-wide
    // grant `<server>__*` covers it. Wildcard-to-wildcard widening is
    // intentionally NOT allowed: a request for `github__*` is only
    // covered by an identical grant or `*`.
    if !requested.ends_with("__*")
        && let Some((server, _)) = requested.split_once("__")
    {
        let server_wild = format!("{server}__*");
        if granted.iter().any(|g| g == &server_wild) {
            return true;
        }
    }
    false
}

/// Enforce that any explicit allow-list on the incoming request is a
/// subset of what the caller's roles already grant them. Callers that
/// don't set the field (leave it as `None`) are unrestricted at the
/// key layer and get intersected with role grants at request time —
/// that path doesn't need validation here.
///
/// `None` in a granted list means "unrestricted" — no check needed.
async fn validate_allowlists_within_role(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    requested_models: Option<&[String]>,
    requested_mcp_tools: Option<&[String]>,
) -> Result<(), AppError> {
    if requested_models.is_none() && requested_mcp_tools.is_none() {
        return Ok(());
    }
    let limits = rbac::compute_user_resource_limits(pool, user_id)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Failed to load role limits: {e}")))?;

    if let (Some(req), Some(granted)) = (requested_models, limits.allowed_models.as_deref())
        && let Some(bad) = first_uncovered_model(req, granted)
    {
        return Err(AppError::BadRequest(format!(
            "allowed_models entry '{bad}' is not granted by your roles"
        )));
    }
    if let (Some(req), Some(granted)) = (requested_mcp_tools, limits.allowed_mcp_tools.as_deref())
        && let Some(bad) = first_uncovered_mcp_tool(req, granted)
    {
        return Err(AppError::BadRequest(format!(
            "allowed_mcp_tools entry '{bad}' is not granted by your roles"
        )));
    }
    Ok(())
}

/// Validate the optional `mcp_account_overrides` map on key
/// create/update: every (server_id, account_label) it points at must
/// exist in `mcp_user_credentials` for the calling user. Returns the
/// canonicalized JSON value (object or `{}`) ready to bind.
async fn validate_mcp_account_overrides(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    overrides: Option<&serde_json::Value>,
) -> Result<serde_json::Value, AppError> {
    let Some(v) = overrides else {
        return Ok(serde_json::json!({}));
    };
    let map = match v {
        serde_json::Value::Object(m) => m,
        serde_json::Value::Null => return Ok(serde_json::json!({})),
        _ => {
            return Err(AppError::BadRequest(
                "mcp_account_overrides must be a JSON object".into(),
            ));
        }
    };
    if map.is_empty() {
        return Ok(serde_json::json!({}));
    }
    for (server_id_str, label_val) in map {
        let server_id = Uuid::parse_str(server_id_str).map_err(|_| {
            AppError::BadRequest(format!(
                "mcp_account_overrides key '{server_id_str}' is not a UUID"
            ))
        })?;
        let label = label_val.as_str().ok_or_else(|| {
            AppError::BadRequest("mcp_account_overrides values must be strings".into())
        })?;
        if !repo::mcp_credential_exists(pool, server_id, user_id, label).await? {
            return Err(AppError::BadRequest(format!(
                "mcp_account_overrides points at '{label}' for server {server_id_str}, \
                 but you have no credential with that label"
            )));
        }
    }
    Ok(serde_json::Value::Object(map.clone()))
}

/// Query params for `GET /api/keys`. Wraps the standard pagination
/// shape and adds the `archived` flag that flips the list between
/// "live keys" and "the audit-window view of revoked keys".
#[derive(Debug, Deserialize)]
pub struct ListKeysParams {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    /// `false` (default): only live keys (`deleted_at IS NULL`).
    /// `true`: only revoke-archived keys (`deleted_at IS NOT NULL`
    /// AND `disabled_reason` is a revoke variant). Soft-deleted rows
    /// from user / admin deletion are excluded — those are a
    /// different concern and shouldn't surface as "revoked" in the UI.
    #[serde(default)]
    pub archived: bool,
}

impl ListKeysParams {
    fn per_page(&self) -> u32 {
        self.per_page.unwrap_or(20).min(100)
    }
    fn offset(&self) -> u32 {
        let page = self.page.unwrap_or(1).max(1);
        (page - 1) * self.per_page()
    }
}

#[derive(serde::Serialize)]
pub struct ListedKey {
    #[serde(flatten)]
    key: ApiKey,
    /// Settings refer to the stable key identity across rotations.
    lineage_id: Uuid,
}

/// GET /api/keys
///
/// Result set is the union of:
///   - the caller's own keys (always, when they hold `api_keys:read`)
///   - everyone's keys, when the caller has `api_keys:read` at
///     global scope (super_admin / admin case)
///
/// Revoked keys are soft-deleted at revoke time so they vanish from
/// the default list immediately. Pass `?archived=true` to get the
/// audit-window view of revoked rows that haven't yet been hard-
/// deleted by the data-retention sweep (currently 30 days).
#[utoipa::path(
    get,
    path = "/api/keys",
    tag = "API Keys",
    params(
        ("page" = Option<u32>, Query, description = "Page number (1-based, default 1)"),
        ("per_page" = Option<u32>, Query, description = "Items per page (max 100, default 20)"),
        ("archived" = Option<bool>, Query, description = "When true, return revoke-archived keys instead of live keys"),
    ),
    responses(
        (status = 200, description = "Paginated list of API keys visible to the caller"),
        (status = 401, description = "Unauthorized"),
    ),
    security(("bearer_token" = []))
)]
pub async fn list_keys(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(params): Query<ListKeysParams>,
) -> Result<Json<PaginatedResponse<ListedKey>>, AppError> {
    auth_user.require_permission("api_keys:read")?;
    let per_page = params.per_page();
    let offset = params.offset();
    let caller_id = auth_user.claims.sub;
    // Cross-tenant visibility requires the dedicated admin perm.
    // Holding `api_keys:read` at global scope is no longer enough
    // — that would let any developer / viewer paginate through
    // every key in the system.
    let global = caller_is_admin_tier(&auth_user, &state.db).await?;

    // Two view modes: live keys (default), or `archived` — revoked
    // keys only, not the soft-deletes cascaded from a user wipe.
    let archived = params.archived;
    let (total, keys): (i64, Vec<ApiKey>) = if global {
        let total = repo::count_all(&state.db, archived).await?;
        let keys = repo::list_all_page(&state.db, archived, per_page as i64, offset as i64).await?;
        (total, keys)
    } else {
        let total = repo::count_for_user(&state.db, archived, caller_id).await?;
        let keys = repo::list_for_user_page(
            &state.db,
            archived,
            caller_id,
            per_page as i64,
            offset as i64,
        )
        .await?;
        (total, keys)
    };

    Ok(Json(PaginatedResponse {
        data: keys
            .into_iter()
            .map(|key| ListedKey {
                lineage_id: key.lineage_id,
                key,
            })
            .collect(),
        total,
        page: params.page.unwrap_or(1).max(1),
        per_page,
    }))
}

/// Surface kinds accepted by `api_keys.surfaces`. Kept in lockstep
/// with the `api_key_surface_kinds` lookup table seeded by
/// `db/seeds.sql` and with `RateLimitSubject::Surface` on the limits
/// engine — the DB trigger is the final gate, this is the fast-path
/// check so handlers don't need a round-trip to reject a typo.
/// Adding a surface means editing this const AND the seed AND the
/// limits-engine enum.
pub(crate) const ALLOWED_SURFACES: &[&str] = &["ai_gateway", "mcp_gateway", "console"];

/// Validate + dedupe a caller-supplied surfaces list. Rejects unknown
/// values and empty input. Returns the normalized list (sorted,
/// deduped) so the DB row is stable across re-saves.
fn normalize_surfaces(input: &[String]) -> Result<Vec<String>, AppError> {
    if input.is_empty() {
        return Err(AppError::BadRequest(
            "API key must be enabled for at least one gateway surface".into(),
        ));
    }
    let mut out: Vec<String> = Vec::with_capacity(input.len());
    for s in input {
        if !ALLOWED_SURFACES.contains(&s.as_str()) {
            return Err(AppError::BadRequest(format!(
                "Unknown surface '{s}' (allowed: ai_gateway, mcp_gateway, console)"
            )));
        }
        if !out.contains(s) {
            out.push(s.clone());
        }
    }
    out.sort();
    Ok(out)
}

#[utoipa::path(
    post,
    path = "/api/keys",
    tag = "API Keys",
    request_body(
        content_type = "application/json",
        description = "Key name, surfaces, optional allowed_models, expiry, and cost_center",
    ),
    responses(
        (status = 200, description = "API key created — plaintext key shown only once"),
        (status = 400, description = "Invalid surfaces"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Missing api_keys:create permission"),
    ),
    security(("bearer_token" = []))
)]
#[tracing::instrument(skip_all, fields(handler = "api_keys.create_key"))]
pub async fn create_key(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateApiKeyRequest>,
) -> Result<Json<CreateApiKeyResponse>, AppError> {
    // Self-serve creation: any role granting `api_keys:create` lets the
    // caller mint a key bound to themselves. Keys no longer have a team
    // concept, so no cross-tenant gate is needed — the key inherits
    // permissions from the owner's roles only.
    auth_user.require_permission("api_keys:create")?;

    let surfaces = normalize_surfaces(&req.surfaces)?;

    validate_allowlists_within_role(
        &state.db,
        auth_user.claims.sub,
        req.allowed_models.as_deref(),
        req.allowed_mcp_tools.as_deref(),
    )
    .await?;

    let generated = api_key::generate_api_key();

    // Global defaults the admin UI exposes under "API key settings".
    // Without this lookup, `api_keys.default_expiry_days` and
    // `api_keys.rotation_period_days` were silently write-only: the
    // operator could change them via /api/admin/settings, but
    // create_api_key never read either, so newly minted keys kept
    // the column-default (NULL = no expiry, NULL = no rotation).
    // Reject negative request input upfront — without this, a body
    // of `{"expires_in_days": -100}` was silently turned into a
    // chrono::Duration of -100 days and the key was created already
    // expired, which violates the basic "newly created key works"
    // contract and is almost certainly a client bug or injection
    // attempt worth surfacing rather than masking.
    if let Some(d) = req.expires_in_days
        && d < 0
    {
        return Err(AppError::BadRequest("expires_in_days must be >= 0".into()));
    }
    let default_expiry_days = state.dynamic_config.api_keys_default_expiry_days().await;
    let default_rotation_period_days = state.dynamic_config.api_keys_rotation_period_days().await;

    // Request body wins; setting is the fallback. 0 on the setting
    // means "no default" — leave expires_at NULL so the key never
    // expires. Same convention `inactivity_timeout_days` already
    // uses (see api_key_lifecycle.rs).
    let default_expiry_override = (default_expiry_days > 0).then_some(default_expiry_days as i32);
    let effective_expiry_days = req.expires_in_days.or(default_expiry_override);
    let expires_at = effective_expiry_days
        .filter(|&d| d > 0)
        .map(|days| chrono::Utc::now() + chrono::Duration::days(days as i64));
    // CreateApiKeyRequest doesn't expose a per-key rotation override
    // today, so the global setting is the only source. Stored as
    // Some(N) when N > 0, None when disabled — matches how the
    // update path treats 0/NULL as equivalent.
    let rotation_period_days = if default_rotation_period_days > 0 {
        Some(default_rotation_period_days as i32)
    } else {
        None
    };

    let cost_center = validate_cost_center(req.cost_center.as_deref())?;
    let mcp_account_overrides = validate_mcp_account_overrides(
        &state.db,
        auth_user.claims.sub,
        req.mcp_account_overrides.as_ref(),
    )
    .await?;

    // Pre-mint the row's id so we can bind it to BOTH `id` and
    // `lineage_id`. A brand-new key is its own lineage root —
    // making the two columns equal at creation makes the
    // root-of-chain invariant trivially observable in psql:
    // `WHERE id = lineage_id` returns every "first generation"
    // key. Subsequent rotations carry over the same lineage_id,
    // so descendants will have id != lineage_id.
    let id = uuid::Uuid::new_v4();
    let row = repo::insert(
        &state.db,
        &NewApiKey {
            id,
            key_prefix: &generated.prefix,
            key_hash: &generated.hash,
            name: &req.name,
            user_id: auth_user.claims.sub,
            surfaces: &surfaces,
            allowed_models: &req.allowed_models,
            allowed_mcp_tools: &req.allowed_mcp_tools,
            mcp_account_overrides: &mcp_account_overrides,
            expires_at,
            cost_center: cost_center.as_deref(),
            rotation_period_days,
        },
    )
    .await?;

    Ok(Json(CreateApiKeyResponse {
        id: row.id,
        key: generated.plaintext, // shown only once!
        name: row.name,
        key_prefix: row.key_prefix,
    }))
}

#[utoipa::path(
    get,
    path = "/api/keys/{id}",
    tag = "API Keys",
    params(
        ("id" = Uuid, Path, description = "API key UUID"),
    ),
    responses(
        (status = 200, description = "API key details"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden — caller is not the owner and lacks global scope"),
        (status = 404, description = "API key not found"),
    ),
    security(("bearer_token" = []))
)]
pub async fn get_key(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiKey>, AppError> {
    auth_user.require_permission("api_keys:read")?;
    assert_owner_or_admin(&auth_user, &state.db, id).await?;
    let key = repo::find_live(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("API key not found".into()))?;

    Ok(Json(key))
}

#[utoipa::path(
    delete,
    path = "/api/keys/{id}",
    tag = "API Keys",
    params(
        ("id" = Uuid, Path, description = "API key UUID"),
    ),
    responses(
        (status = 200, description = "API key revoked"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "API key not found"),
    ),
    security(("bearer_token" = []))
)]
#[tracing::instrument(skip_all, fields(handler = "api_keys.revoke_key"))]
pub async fn revoke_key(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth_user.require_permission("api_keys:delete")?;
    assert_owner_or_admin(&auth_user, &state.db, id).await?;

    // Also clear grace_period_ends_at: the auth middleware accepts a
    // key that is either is_active=true OR still inside its rotation
    // grace window, so an is_active=false alone leaves a rotated key
    // usable until grace expires.
    //
    // Setting `deleted_at = now()` archives the row immediately — it
    // disappears from the default list view and is hard-deleted by
    // the retention sweep ~30 days later. The `?archived=true` view
    // surfaces it in the meantime for audit / oh-shit lookups.
    if repo::revoke(&state.db, id).await? == 0 {
        return Err(AppError::NotFound("API key not found".into()));
    }

    state.audit.log(
        auth_user
            .audit("api_key.revoke")
            .resource(format!("api_key:{id}")),
    );

    Ok(Json(serde_json::json!({"status": "revoked"})))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ForceRevokeRequest {
    /// Reason for the emergency revocation (e.g. "suspected leak",
    /// "employee offboarding"). Recorded verbatim in the audit log.
    pub reason: String,
}

/// POST /api/admin/keys/{id}/force-revoke — admin-only, immediate kill.
///
/// Distinct from the owner-accessible DELETE /api/keys/{id}: this
/// endpoint requires `api_keys:delete` at GLOBAL scope (no owner
/// path), mandates a reason, and is intended for compromise-response
/// workflows where an admin needs to kill any user's key without
/// waiting for the normal rotation grace window to elapse.
#[utoipa::path(
    post,
    path = "/api/admin/keys/{id}/force-revoke",
    tag = "API Keys",
    params(
        ("id" = Uuid, Path, description = "API key UUID"),
    ),
    request_body = ForceRevokeRequest,
    responses(
        (status = 200, description = "API key force-revoked"),
        (status = 400, description = "Reason is required"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden — requires global api_keys:delete"),
        (status = 404, description = "API key not found"),
    ),
    security(("bearer_token" = []))
)]
#[tracing::instrument(skip_all, fields(handler = "api_keys.force_revoke_key"))]
pub async fn force_revoke_key(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<ForceRevokeRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth_user.require_permission("api_keys:delete")?;
    if !caller_has_global(&auth_user, &state.db, "api_keys:delete").await? {
        return Err(AppError::Forbidden(
            "Force-revoke requires api_keys:delete at global scope".into(),
        ));
    }
    let reason = req.reason.trim();
    if reason.is_empty() {
        return Err(AppError::BadRequest("reason is required".into()));
    }
    if reason.len() > 500 {
        return Err(AppError::BadRequest(
            "reason must be 500 characters or fewer".into(),
        ));
    }

    // Truncate to a short disabled_reason tag; full reason goes to audit.
    let disabled_reason = format!(
        "force_revoked:{}",
        reason.chars().take(64).collect::<String>()
    );
    if repo::force_revoke(&state.db, id, &disabled_reason).await? == 0 {
        return Err(AppError::NotFound("API key not found".into()));
    }

    state.audit.log(
        auth_user
            .audit("api_key.force_revoke")
            .resource(format!("api_key:{id}"))
            .detail(serde_json::json!({ "reason": reason })),
    );

    Ok(Json(serde_json::json!({
        "status": "force_revoked",
        "reason": reason,
    })))
}

// --- API key lifecycle management ---

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateKeyRequest {
    /// PATCH semantics:
    ///   - field absent → leave unchanged
    ///   - JSON `null`  → clear the restriction (= unrestricted)
    ///   - JSON array   → replace with that list
    ///
    /// Use `deserialize_some` so the inner `None` (= JSON null)
    /// survives serde's normal collapse.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<Vec<String>>)]
    pub allowed_models: Option<Option<Vec<String>>>,
    /// Parallel to `allowed_models`. Same PATCH semantics; must be a
    /// subset of the caller's role-granted tools when set.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<Vec<String>>)]
    pub allowed_mcp_tools: Option<Option<Vec<String>>>,
    /// When `Some`, replaces the entire surfaces list. Must still
    /// be non-empty. Omit the field to leave surfaces untouched.
    pub surfaces: Option<Vec<String>>,
    pub expires_in_days: Option<i32>,
    pub rotation_period_days: Option<i32>,
    pub inactivity_timeout_days: Option<i32>,
    /// Free-form cost-center / project tag. `Some("")` clears the tag;
    /// `None` leaves it untouched.
    pub cost_center: Option<String>,
    /// PATCH semantics for the per-server account override map:
    ///   - field absent → leave unchanged
    ///   - empty `{}`   → drop all overrides
    ///   - object       → replace entirely
    ///
    /// Validated against the key owner's existing
    /// `mcp_user_credentials` rows.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<serde_json::Value>)]
    pub mcp_account_overrides: Option<Option<serde_json::Value>>,
}

/// PATCH /api/keys/{id} — update key settings.
#[utoipa::path(
    patch,
    path = "/api/keys/{id}",
    tag = "API Keys",
    params(
        ("id" = Uuid, Path, description = "API key UUID"),
    ),
    request_body = UpdateKeyRequest,
    responses(
        (status = 200, description = "Updated API key details"),
        (status = 400, description = "Invalid surfaces"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "API key not found"),
    ),
)]
pub async fn update_key(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateKeyRequest>,
) -> Result<Json<ApiKey>, AppError> {
    auth_user.require_permission("api_keys:update")?;
    assert_owner_or_admin(&auth_user, &state.db, id).await?;
    // Reject negative day fields up front. Previously a PATCH with
    // `{"expires_in_days": -100}` hit the `if days > 0 { Some } else
    // { None }` branch below, silently CLEARING the expiry instead of
    // setting it — i.e. negative input quietly extended the key's
    // lifetime indefinitely, the opposite of the operator's intent.
    // Rotation / inactivity periods get the same treatment — both
    // are stored as-is and interpreted as TTLs downstream, so a
    // negative value would either panic on a duration subtract or
    // wrap to a huge number.
    for (name, value) in [
        ("expires_in_days", req.expires_in_days),
        ("rotation_period_days", req.rotation_period_days),
        ("inactivity_timeout_days", req.inactivity_timeout_days),
    ] {
        if let Some(v) = value
            && v < 0
        {
            return Err(AppError::BadRequest(format!("{name} must be >= 0")));
        }
    }
    let key = repo::find_live(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("API key not found".into()))?;

    // Subset check against the *key owner's* roles, not the caller's —
    // a super-admin editing someone else's key still can't grant tools
    // the owner's roles don't already permit. Only validates when the
    // request is actually setting an explicit list; clearing (Some(None))
    // is always allowed since it just removes the key-level tightening
    // and leaves the role-level grant in place.
    if let Some(owner) = key.user_id {
        let req_models = req.allowed_models.as_ref().and_then(|o| o.as_deref());
        let req_tools = req.allowed_mcp_tools.as_ref().and_then(|o| o.as_deref());
        validate_allowlists_within_role(&state.db, owner, req_models, req_tools).await?;
    }

    let normalized_surfaces = req
        .surfaces
        .as_deref()
        .map(normalize_surfaces)
        .transpose()?;

    let expires_at = req
        .expires_in_days
        .map(|days| {
            if days > 0 {
                Some(chrono::Utc::now() + chrono::Duration::days(days as i64))
            } else {
                None // 0 = no expiry
            }
        })
        .unwrap_or(key.expires_at.map(Some).unwrap_or(None));

    // cost_center semantics:
    //  * None              → leave unchanged
    //  * Some("")          → clear (NULL)
    //  * Some("anything")  → set after validation
    let (cost_center_set, cost_center_value) = match req.cost_center.as_deref() {
        None => (false, None),
        Some("") => (true, None),
        Some(s) => (true, validate_cost_center(Some(s))?),
    };

    // Detect an actual extension of expires_at (later than the current
    // value, or removed entirely). When that happens the lifecycle
    // task's `last_expiry_warning_days` dedupe column has to reset
    // — otherwise a key warned at 7-day-remaining and then extended
    // by 90 days would silently miss the next 7-day warning because
    // `bucket < last_expiry_warning_days` would still be false.
    let expiry_extended = match (key.expires_at, expires_at) {
        (Some(prev), Some(new_val)) => new_val > prev,
        (Some(_), None) => true, // expiry removed entirely
        _ => false,
    };

    // Distinguish "field absent" (preserve) from "field is null"
    // (clear). COALESCE collapses both to "preserve", which silently
    // strands users who try to widen a tightened key — they tick the
    // picker back to Unrestricted, save, and the old list survives.
    let (models_set, models_value) = match &req.allowed_models {
        None => (false, None),
        Some(inner) => (true, inner.as_deref()),
    };
    let (mcp_tools_set, mcp_tools_value) = match &req.allowed_mcp_tools {
        None => (false, None),
        Some(inner) => (true, inner.as_deref()),
    };

    // mcp_account_overrides PATCH:
    //  * None              → leave unchanged
    //  * Some(None)        → JSON null in the request → drop overrides ({})
    //  * Some(Some(value)) → validate + replace entirely
    let (overrides_set, overrides_value) = match &req.mcp_account_overrides {
        None => (false, serde_json::json!({})),
        Some(None) => (true, serde_json::json!({})),
        Some(Some(v)) => {
            let owner = key.user_id.ok_or_else(|| {
                AppError::BadRequest("service-account keys cannot use mcp_account_overrides".into())
            })?;
            (
                true,
                validate_mcp_account_overrides(&state.db, owner, Some(v)).await?,
            )
        }
    };

    let updated = repo::update(
        &state.db,
        id,
        &ApiKeyPatch {
            allowed_models_set: models_set,
            allowed_models: models_value,
            allowed_mcp_tools_set: mcp_tools_set,
            allowed_mcp_tools: mcp_tools_value,
            surfaces: normalized_surfaces.as_ref(),
            expires_at,
            rotation_period_days: req.rotation_period_days,
            inactivity_timeout_days: req.inactivity_timeout_days,
            cost_center_set,
            cost_center: cost_center_value.as_deref(),
            mcp_account_overrides_set: overrides_set,
            mcp_account_overrides: &overrides_value,
            expiry_extended,
        },
    )
    .await?;

    // Record what actually changed in the audit detail. Surfaces /
    // allowed_models / limits carry real security weight, so capturing
    // before/after values lets admins trace who loosened a key's scope.
    let mut changes = serde_json::Map::new();
    if models_set && key.allowed_models != updated.allowed_models {
        changes.insert(
            "allowed_models".into(),
            serde_json::json!({
                "before": key.allowed_models,
                "after": updated.allowed_models,
            }),
        );
    }
    if mcp_tools_set && key.allowed_mcp_tools != updated.allowed_mcp_tools {
        changes.insert(
            "allowed_mcp_tools".into(),
            serde_json::json!({
                "before": key.allowed_mcp_tools,
                "after": updated.allowed_mcp_tools,
            }),
        );
    }
    if normalized_surfaces.is_some()
        && normalized_surfaces.as_deref() != Some(key.surfaces.as_slice())
    {
        changes.insert(
            "surfaces".into(),
            serde_json::json!({
                "before": key.surfaces,
                "after": updated.surfaces,
            }),
        );
    }
    if expires_at != key.expires_at {
        changes.insert(
            "expires_at".into(),
            serde_json::json!({
                "before": key.expires_at,
                "after": updated.expires_at,
            }),
        );
    }
    if req.rotation_period_days.is_some() && req.rotation_period_days != key.rotation_period_days {
        changes.insert(
            "rotation_period_days".into(),
            serde_json::json!({
                "before": key.rotation_period_days,
                "after": updated.rotation_period_days,
            }),
        );
    }
    if req.inactivity_timeout_days.is_some()
        && req.inactivity_timeout_days != key.inactivity_timeout_days
    {
        changes.insert(
            "inactivity_timeout_days".into(),
            serde_json::json!({
                "before": key.inactivity_timeout_days,
                "after": updated.inactivity_timeout_days,
            }),
        );
    }
    state.audit.log(
        auth_user
            .audit("api_key.update")
            .resource(format!("api_key:{id}"))
            .detail(serde_json::Value::Object(changes)),
    );

    Ok(Json(updated))
}

/// POST /api/keys/{id}/rotate — rotate an API key, returning a new key.
#[utoipa::path(
    post,
    path = "/api/keys/{id}/rotate",
    tag = "API Keys",
    params(
        ("id" = Uuid, Path, description = "API key UUID to rotate"),
    ),
    responses(
        (status = 200, description = "New key generated; old key enters grace period"),
        (status = 400, description = "Key is inactive"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "API key not found"),
    ),
)]
#[tracing::instrument(skip_all, fields(handler = "api_keys.rotate_key"))]
pub async fn rotate_key(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<CreateApiKeyResponse>, AppError> {
    auth_user.require_permission("api_keys:rotate")?;
    assert_owner_or_admin(&auth_user, &state.db, id).await?;
    let old_key = repo::find_live(&state.db, id)
        .await?
        .ok_or(AppError::NotFound("API key not found".into()))?;

    if !old_key.is_active {
        return Err(AppError::BadRequest("Cannot rotate an inactive key".into()));
    }
    // A rotated key keeps `is_active = true` during the grace window
    // so existing clients can finish hot-swapping. Re-rotating it
    // would orphan the second-generation key (chain becomes gen1 →
    // gen2 → gen3 with gen2 leaving rotated_from_id pointing at the
    // wrong row) and silently extend gen1's grace period via the
    // UPDATE below. Block both effects here.
    if old_key.disabled_reason.as_deref() == Some("rotated") {
        return Err(AppError::BadRequest(
            "Key is already rotated and inside its grace period — rotate the new key instead, or revoke this one to short-circuit the grace window".into(),
        ));
    }

    let grace_hours = state
        .dynamic_config
        .api_keys_rotation_grace_period_hours()
        .await;
    let grace_period_ends_at = chrono::Utc::now() + chrono::Duration::hours(grace_hours);

    // Generate new key. Nothing to copy for limits: the key's
    // rate-limit rules and budgets are attached to its `lineage_id`
    // (`api_key_lineage` subjects, see `think_watch_common::limits`),
    // and the new key keeps that lineage, so they carry over as is.
    let generated = api_key::generate_api_key();

    // The new key carries the old one's name verbatim — the chain is
    // in `rotated_from_id` + `last_rotation_at`, so a " (rotated)"
    // suffix would only stack up on every rotation — and its lineage
    // id, so per-key analytics group every generation together. The
    // insert and the old key's grace window are one transaction.
    let new_key = repo::rotate(
        &state.db,
        &old_key,
        &generated.prefix,
        &generated.hash,
        grace_period_ends_at,
    )
    .await?;

    state.audit.log(
        auth_user
            .audit("api_key.rotate")
            .resource(format!("api_key:{id}"))
            .detail(serde_json::json!({
                "new_key_id": new_key.id,
                "grace_period_ends_at": grace_period_ends_at.to_rfc3339(),
            })),
    );

    Ok(Json(CreateApiKeyResponse {
        id: new_key.id,
        key: generated.plaintext,
        name: new_key.name,
        key_prefix: new_key.key_prefix,
    }))
}

#[derive(Debug, Deserialize)]
pub struct ExpiringKeysQuery {
    pub days: Option<i32>,
}

/// GET /api/keys/expiring — list keys expiring within N days.
///
/// Caller sees their own expiring keys; admins with `api_keys:read` at
/// global scope see everyone's. Soft-deleted keys are filtered out.
#[utoipa::path(
    get,
    path = "/api/keys/expiring",
    tag = "API Keys",
    params(
        ("days" = Option<i32>, Query, description = "Number of days to look ahead (default 7)"),
    ),
    responses(
        (status = 200, description = "List of API keys expiring within the specified window"),
        (status = 401, description = "Unauthorized"),
    ),
)]
pub async fn list_expiring_keys(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<ExpiringKeysQuery>,
) -> Result<Json<Vec<ApiKey>>, AppError> {
    auth_user.require_permission("api_keys:read")?;
    // Clamp to [0, 365]. Negative days would have inverted the
    // window — `?days=-365` made the endpoint return keys that
    // expired up to a YEAR AGO, which makes no sense for an
    // expiring-soon dashboard. Cap at 365 to bound query cost.
    let days = query.days.unwrap_or(7).clamp(0, 365);
    let threshold = chrono::Utc::now() + chrono::Duration::days(days as i64);
    let caller_id = auth_user.claims.sub;

    let global = caller_is_admin_tier(&auth_user, &state.db).await?;

    let keys = if global {
        repo::list_expiring_all(&state.db, threshold).await?
    } else {
        repo::list_expiring_for_user(&state.db, threshold, caller_id).await?
    };

    Ok(Json(keys))
}

/// Validate a cost_center value: trim whitespace, reject if > 64 chars,
/// convert empty string to None. Shared by create_key and update_key so
/// both paths apply the same normalisation.
fn validate_cost_center(input: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(raw) = input else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > 64 {
        return Err(AppError::BadRequest(
            "cost_center must be 64 characters or fewer".into(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// GET /api/keys/cost-centers — distinct non-null tags currently in use,
/// sorted alphabetically. Used by the admin UI to autocomplete the
/// cost-center field on the api-key create / edit forms.
#[utoipa::path(
    get,
    path = "/api/keys/cost-centers",
    tag = "API Keys",
    responses(
        (status = 200, description = "Distinct cost-center tags in use", body = Vec<String>),
        (status = 401, description = "Unauthorized"),
    ),
    security(("bearer_token" = []))
)]
pub async fn list_cost_centers(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<String>>, AppError> {
    auth_user.require_permission("api_keys:read")?;
    let all = caller_is_admin_tier(&auth_user, &state.db).await?;
    let centers = if all {
        repo::cost_centers(&state.db).await?
    } else {
        repo::cost_centers_for_user(&state.db, auth_user.claims.sub).await?
    };
    Ok(Json(centers))
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct PolicyScopeResponse {
    /// `None` means unrestricted at the role layer — the API-key picker
    /// can offer every model in the catalog. `Some(list)` is a
    /// patterns/exact-id allow-list that narrows the picker to those
    /// entries; it is empty when no role of the caller grants
    /// `ai_gateway:use`.
    pub allowed_models: Option<Vec<String>>,
    /// Same semantics as `allowed_models` (empty without
    /// `mcp_gateway:use`). Patterns may include `<server>__*` wildcards.
    pub allowed_mcp_tools: Option<Vec<String>>,
}

/// GET /api/keys/policy-scope — effective resource limits for the
/// caller, aggregated across every role they hold. Returned to the
/// web UI so the "allowed models" / "allowed MCP tools" pickers on
/// the API-key create/edit dialogs can hide entries the caller could
/// not then use anyway. The same data also bounds what the handler
/// will accept back on POST / PATCH (see
/// `validate_allowlists_within_role`).
#[utoipa::path(
    get,
    path = "/api/keys/policy-scope",
    tag = "API Keys",
    responses(
        (status = 200, description = "Caller's effective allow-lists", body = PolicyScopeResponse),
        (status = 401, description = "Unauthorized"),
    ),
    security(("bearer_token" = []))
)]
pub async fn get_policy_scope(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<PolicyScopeResponse>, AppError> {
    // Same gate as the page that consumes this endpoint — anyone who
    // can read API keys can ask "what could a key of mine be scoped
    // to?". The data is purely about the caller's own roles, so there
    // is no privilege-escalation risk in exposing it here.
    auth_user.require_permission("api_keys:read")?;
    let limits = rbac::compute_user_resource_limits(&state.db, auth_user.claims.sub)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Failed to load role limits: {e}")))?;
    Ok(Json(PolicyScopeResponse {
        allowed_models: limits.allowed_models,
        allowed_mcp_tools: limits.allowed_mcp_tools,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_cost_center_accepts_valid_input() {
        assert_eq!(validate_cost_center(None).unwrap(), None);
        assert_eq!(validate_cost_center(Some("")).unwrap(), None);
        assert_eq!(validate_cost_center(Some("   ")).unwrap(), None);
        assert_eq!(
            validate_cost_center(Some(" team-alpha "))
                .unwrap()
                .as_deref(),
            Some("team-alpha"),
        );
    }

    #[test]
    fn validate_cost_center_rejects_too_long() {
        let too_long = "x".repeat(65);
        assert!(validate_cost_center(Some(&too_long)).is_err());
        // Exactly 64 is fine.
        let ok = "x".repeat(64);
        assert!(validate_cost_center(Some(&ok)).is_ok());
    }

    #[test]
    fn validate_cost_center_counts_chars_not_bytes() {
        // 64 4-byte CJK chars should pass (unicode length, not byte length).
        let cjk = "部".repeat(64);
        assert!(validate_cost_center(Some(&cjk)).is_ok());
        let cjk65 = "部".repeat(65);
        assert!(validate_cost_center(Some(&cjk65)).is_err());
    }
}
