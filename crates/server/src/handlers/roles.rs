use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use think_watch_auth::rbac;
use think_watch_common::errors::AppError;

use super::serde_util::deserialize_some;
use crate::app::AppState;
use crate::middleware::auth_guard::{
    AuthUser, invalidate_role_perms, invalidate_users_perms, users_affected_by_role,
};
use crate::services::role_repository::{self as repo, RoleRow};

/// Validate any Constraints blocks inside a policy_document's statements.
fn validate_policy_constraints_in_doc(doc: &serde_json::Value) -> Result<(), AppError> {
    let statements = match doc.get("Statement").and_then(|s| s.as_array()) {
        Some(arr) => arr,
        None => return Ok(()),
    };
    for (i, stmt) in statements.iter().enumerate() {
        if let Some(c) = stmt.get("Constraints")
            && !c.is_null()
        {
            let constraints: think_watch_common::limits::PolicyConstraints =
                serde_json::from_value(c.clone()).map_err(|e| {
                    AppError::BadRequest(format!("Statement[{i}].Constraints: {e}"))
                })?;
            think_watch_common::limits::validate_policy_constraints(&constraints)
                .map_err(|e| AppError::BadRequest(format!("Statement[{i}].{e}")))?;
        }
    }
    Ok(())
}

/// One permission entry in the structured catalog.
///
/// `key` is the canonical `resource:action` string the rest of the system
/// matches against. `resource` and `action` are denormalized for grouping
/// in the UI. `dangerous` flags permissions that should require an extra
/// confirmation when granted (rotating API keys, revoking sessions,
/// disabling PII redaction, etc).
#[derive(Debug, Clone, Copy, Serialize, utoipa::ToSchema)]
pub struct PermissionDef {
    pub key: &'static str,
    pub resource: &'static str,
    pub action: &'static str,
    pub dangerous: bool,
}

/// Helper to make the catalog readable.
const fn p(key: &'static str, resource: &'static str, action: &'static str) -> PermissionDef {
    PermissionDef {
        key,
        resource,
        action,
        dangerous: false,
    }
}
const fn d(key: &'static str, resource: &'static str, action: &'static str) -> PermissionDef {
    PermissionDef {
        key,
        resource,
        action,
        dangerous: true,
    }
}

/// Canonical permission catalog: split by verb, flagging genuinely
/// dangerous ones, grouped by resource for the UI.
pub const PERMISSIONS: &[PermissionDef] = &[
    // --- AI gateway ---
    p("ai_gateway:use", "ai_gateway", "use"),
    // --- MCP gateway ---
    p("mcp_gateway:use", "mcp_gateway", "use"),
    // Allow the user to authorize per-user credentials for upstream MCP
    // servers (OAuth dance or pasted PAT). Granted at user-level scope —
    // an admin who wants to lock an org down can drop this from the
    // default user role and per-user MCP connections become unavailable.
    p("mcp:connect", "mcp", "connect"),
    // --- API keys ---
    // The basic perms are scoped to "your own keys": a developer
    // with `api_keys:read` can list / get / rotate / update keys
    // they own. Cross-user reach (admins seeing every tenant's
    // keys, force-revoking someone else's) goes through the
    // dedicated `api_keys:admin` perm so we don't have to overload
    // "perm at global scope" to mean "admin tier" — that
    // overloading let any role with a basic perm at global read
    // every key in the system.
    p("api_keys:read", "api_keys", "read"),
    p("api_keys:create", "api_keys", "create"),
    p("api_keys:update", "api_keys", "update"),
    d("api_keys:rotate", "api_keys", "rotate"),
    d("api_keys:delete", "api_keys", "delete"),
    d("api_keys:admin", "api_keys", "admin"),
    // --- Teams ---
    // Teams are the unit of "scoped admin": a custom role with
    // `team_members:write` granted in scope `team:<id>` lets the
    // holder add/remove members of that team without touching any
    // other team. `teams:read` at team scope shows that one team
    // and its roster (the seeded team_manager holds both); at
    // global scope it lists every team. Create / delete operate on
    // the team catalog itself and need global scope.
    p("teams:read", "teams", "read"),
    p("teams:create", "teams", "create"),
    p("teams:update", "teams", "update"),
    d("teams:delete", "teams", "delete"),
    d("team_members:write", "team_members", "write"),
    // --- Providers (AI upstream) ---
    p("providers:read", "providers", "read"),
    p("providers:create", "providers", "create"),
    p("providers:update", "providers", "update"),
    d("providers:delete", "providers", "delete"),
    d("providers:rotate_key", "providers", "rotate_key"),
    // --- Models (exposed catalog + routes) ---
    p("models:read", "models", "read"),
    // Write covers create/update/delete. Marked dangerous because
    // tweaking `output_weight` on a heavily-used model can silently
    // invalidate every existing budget cap and rate-limit rule that
    // touches it.
    d("models:write", "models", "write"),
    // --- MCP servers ---
    p("mcp_servers:read", "mcp_servers", "read"),
    p("mcp_servers:create", "mcp_servers", "create"),
    p("mcp_servers:update", "mcp_servers", "update"),
    d("mcp_servers:delete", "mcp_servers", "delete"),
    // --- Users / teams ---
    p("users:read", "users", "read"),
    p("users:create", "users", "create"),
    p("users:update", "users", "update"),
    d("users:delete", "users", "delete"),
    // --- Sessions (revoke other users) ---
    d("sessions:revoke", "sessions", "revoke"),
    // --- Roles & permissions (self-modifying — always dangerous) ---
    p("roles:read", "roles", "read"),
    d("roles:create", "roles", "create"),
    d("roles:update", "roles", "update"),
    d("roles:delete", "roles", "delete"),
    // Editing the system roles is strictly more dangerous than
    // editing custom roles: a typo here can lock every existing
    // user out of the entire system at once. Gated separately so
    // an org can grant `roles:update` (custom roles) without
    // implicitly handing out the ability to neuter `super_admin`.
    d("roles:edit_system", "roles", "edit_system"),
    // --- Analytics & audit ---
    p("analytics:read_own", "analytics", "read_own"),
    p("analytics:read_team", "analytics", "read_team"),
    p("analytics:read_all", "analytics", "read_all"),
    // --- Logs (gateway, MCP, audit, access and app logs) ---
    // Every log endpoint is platform-wide and needs this at global
    // scope; there is no per-user or per-team log view.
    d("logs:read_all", "logs", "read_all"),
    // Reading the raw request/response payload (prompts, completions,
    // tool arguments, tool results) is a strictly stronger right than
    // reading the metadata row. The bastion captures bodies by default
    // so an auditor / compliance engineer has the legal evidence on
    // hand, but the access surface for it is intentionally narrower:
    // a separate perm, marked dangerous, NOT included in the seeded
    // admin policy. Each call to the body endpoints also emits an
    // `audit.body_viewed` row so an operator can answer "who has
    // looked at this user's prompts" out of audit_logs.
    d("logs:read_bodies", "logs", "read_bodies"),
    p("log_forwarders:read", "log_forwarders", "read"),
    d("log_forwarders:write", "log_forwarders", "write"),
    // --- Webhooks (SSRF surface) ---
    p("webhooks:read", "webhooks", "read"),
    d("webhooks:write", "webhooks", "write"),
    // --- Content filtering / PII redaction ---
    p("content_filter:read", "content_filter", "read"),
    d("content_filter:write", "content_filter", "write"),
    p("pii_redactor:read", "pii_redactor", "read"),
    d("pii_redactor:write", "pii_redactor", "write"),
    // --- Rate limits & budget caps ---
    // Read covers viewing the rules, caps, and current usage on
    // any subject's edit page. Write covers create/update/delete
    // of rules and caps. Both are dangerous because tightening a
    // limit can lock real users out and loosening one can blow
    // through a budget.
    p("rate_limits:read", "rate_limits", "read"),
    d("rate_limits:write", "rate_limits", "write"),
    // --- System settings ---
    p("settings:read", "settings", "read"),
    d("settings:write", "settings", "write"),
    d("system:configure_oidc", "system", "configure_oidc"),
];

pub(super) fn is_known_permission(key: &str) -> bool {
    PERMISSIONS.iter().any(|p| p.key == key)
}

/// Keys that earlier releases put in the catalog and in the seeded
/// system roles, but that no handler ever checked:
///
///   - `team:read` / `team:write` predate the `teams:*` and
///     `team_members:write` permissions the team handlers enforce.
///   - `logs:read_own` / `logs:read_team` and `audit_logs:*` — every
///     log endpoint (audit logs included) is gated on `logs:read_all`
///     at global scope; no own- or team-filtered log view exists.
///
/// They are gone from the catalog, so the role editor no longer
/// offers them. Stored policies may still name them (the seeds only
/// insert missing roles, and custom roles could grant them), so the
/// startup check tolerates them with a warning instead of refusing to
/// boot. `db/release_migrations/2026-09-30_retire_unchecked_permissions.sql`
/// strips them.
pub(super) const RETIRED_PERMISSIONS: &[&str] = &[
    "team:read",
    "team:write",
    "logs:read_own",
    "logs:read_team",
    "audit_logs:read_own",
    "audit_logs:read_team",
    "audit_logs:read_all",
];

/// Split the permissions named by stored role policies into
/// `(unknown, retired)` entries, each formatted `"role: perm"`.
fn classify_role_permissions(rows: &[(String, serde_json::Value)]) -> (Vec<String>, Vec<String>) {
    let all_perm_keys: Vec<&str> = PERMISSIONS.iter().map(|p| p.key).collect();
    let mut unknown = Vec::new();
    let mut retired = Vec::new();
    for (role_name, doc) in rows {
        for perm in think_watch_common::limits::extract_permissions(doc, &all_perm_keys) {
            if is_known_permission(&perm) {
                continue;
            }
            let entry = format!("{role_name}: {perm}");
            if RETIRED_PERMISSIONS.contains(&perm.as_str()) {
                retired.push(entry);
            } else {
                unknown.push(entry);
            }
        }
    }
    (unknown, retired)
}

/// Default policy document for each seeded system role.
///
/// This is the **single source of truth** for "what should this
/// system role grant out of the box". `db/seeds.sql` uses these to
/// seed `rbac_roles.policy_document` on a fresh database, and the
/// "Reset to defaults" UI in the system-role editor uses them to
/// roll back any in-place edits.
///
/// Kept in lockstep with the seed in `db/seeds.sql` —
/// `validate_seeded_roles` runs at startup so a drift between
/// the two would fail-fast.
pub const SYSTEM_ROLE_DEFAULTS: &[(&str, &str)] = &[
    (
        "super_admin",
        r#"{"Version":"2024-01-01","Statement":[{"Sid":"FullAccess","Effect":"Allow","Action":"*","Resource":"*"}]}"#,
    ),
    (
        "admin",
        r#"{"Version":"2024-01-01","Statement":[{"Sid":"AdminAccess","Effect":"Allow","Action":["ai_gateway:use","mcp_gateway:use","mcp:connect","api_keys:read","api_keys:create","api_keys:update","api_keys:rotate","api_keys:delete","api_keys:admin","providers:read","providers:create","providers:update","providers:delete","providers:rotate_key","models:read","models:write","mcp_servers:read","mcp_servers:create","mcp_servers:update","mcp_servers:delete","users:read","users:create","users:update","teams:read","teams:create","teams:update","teams:delete","team_members:write","sessions:revoke","roles:read","roles:create","roles:update","roles:delete","analytics:read_all","logs:read_all","log_forwarders:read","log_forwarders:write","webhooks:read","webhooks:write","content_filter:read","content_filter:write","pii_redactor:read","pii_redactor:write","rate_limits:read","rate_limits:write","settings:read","settings:write"],"Resource":"*"}]}"#,
    ),
    (
        "team_manager",
        r#"{"Version":"2024-01-01","Statement":[{"Sid":"TeamManagement","Effect":"Allow","Action":["ai_gateway:use","mcp_gateway:use","mcp:connect","api_keys:read","api_keys:create","api_keys:update","api_keys:rotate","providers:read","models:read","mcp_servers:read","users:read","users:update","team_members:write","teams:read","analytics:read_team","rate_limits:read","rate_limits:write"],"Resource":"*"}]}"#,
    ),
    (
        "developer",
        r#"{"Version":"2024-01-01","Statement":[{"Sid":"DeveloperAccess","Effect":"Allow","Action":["ai_gateway:use","mcp_gateway:use","mcp:connect","api_keys:read","api_keys:create","api_keys:update","providers:read","models:read","mcp_servers:read","analytics:read_own"],"Resource":"*"}]}"#,
    ),
    (
        "viewer",
        r#"{"Version":"2024-01-01","Statement":[{"Sid":"ViewerAccess","Effect":"Allow","Action":["api_keys:read","providers:read","models:read","mcp_servers:read","analytics:read_own"],"Resource":"*"}]}"#,
    ),
];

fn system_role_default_policy(name: &str) -> Option<serde_json::Value> {
    SYSTEM_ROLE_DEFAULTS
        .iter()
        .find(|(n, _)| *n == name)
        .and_then(|(_, json)| serde_json::from_str(json).ok())
}

/// Startup-time validation: every permission derived from a role's
/// `policy_document` must appear in the static `PERMISSIONS` catalog.
///
/// If this check fails the server refuses to start. Rationale: a seeded
/// role that grants a permission the catalog doesn't know about means
/// either (a) the seed is stale, (b) the catalog was trimmed without
/// updating the seed, or (c) someone wrote to the DB by hand. All three
/// are footguns that silently break authorization, so we want a loud
/// fail-fast.
pub async fn validate_seeded_roles(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    let rows = repo::policy_documents(pool).await?;
    let (unknown, retired) = classify_role_permissions(&rows);
    if !retired.is_empty() {
        tracing::warn!(
            "Roles still grant retired permissions that nothing checks: {}. \
             Apply db/release_migrations/2026-09-30_retire_unchecked_permissions.sql \
             to remove them.",
            retired.join(", "),
        );
    }
    if !unknown.is_empty() {
        anyhow::bail!(
            "Found {} role permission(s) not in PERMISSION_CATALOG:\n  - {}\n\
             Either update the catalog in crates/server/src/handlers/roles.rs \
             or fix the seed in db/seeds.sql.",
            unknown.len(),
            unknown.join("\n  - "),
        );
    }
    tracing::info!(
        role_count = rows.len(),
        "RBAC catalog validation passed: all seeded role permissions are known"
    );
    Ok(())
}

/// All permission keys as a static slice, used when passing the catalog
/// to `compute_user_permissions` in the auth crate.
pub fn all_permission_keys() -> Vec<&'static str> {
    PERMISSIONS.iter().map(|p| p.key).collect()
}

// ============================================================================
// Role + role-assignment handlers.
//
// All reads and writes go through `rbac_roles` and `rbac_role_assignments`.
// ============================================================================

// --- Response types ---

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoleResponse {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub is_system: bool,
    /// The unified policy document containing permissions, resource
    /// scopes, rate limits, and budgets.
    pub policy_document: serde_json::Value,
    /// Number of users currently assigned to this role.
    pub user_count: i64,
    /// Email of the user who created this role. `None` for system
    /// roles seeded by migrations and for any role whose creator was
    /// later soft-deleted.
    pub created_by_email: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RolesListResponse {
    pub items: Vec<RoleResponse>,
}

fn row_to_response(row: RoleRow, user_count: i64) -> RoleResponse {
    RoleResponse {
        id: row.0,
        name: row.1,
        description: row.2,
        is_system: row.3,
        policy_document: row.4,
        user_count,
        created_by_email: row.5,
        created_at: row.6.to_rfc3339(),
        updated_at: row.7.to_rfc3339(),
    }
}

// --- List all roles ---

#[utoipa::path(
    get,
    path = "/api/admin/roles",
    tag = "Roles",
    responses(
        (status = 200, description = "All roles with user counts", body = RolesListResponse),
        (status = 403, description = "Forbidden"),
    ),
    security(("BearerAuth" = []))
)]
pub async fn list_roles(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<RolesListResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "roles:read")
        .await?;
    // System rows first, then alphabetical. Permissions and counts are
    // pulled in two more queries (no N+1) and merged in Rust.
    let rows = repo::list(&state.db).await?;

    let role_ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();

    let counts = repo::assignment_counts(&state.db, &role_ids).await?;
    let mut count_map: std::collections::HashMap<Uuid, i64> = std::collections::HashMap::new();
    for (rid, c) in counts {
        count_map.insert(rid, c);
    }

    let items = rows
        .into_iter()
        .map(|row| {
            let id = row.0;
            row_to_response(row, count_map.get(&id).copied().unwrap_or(0))
        })
        .collect();

    Ok(Json(RolesListResponse { items }))
}

// --- Create role ---

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateRoleRequest {
    pub name: String,
    pub description: Option<String>,
    pub policy_document: serde_json::Value,
}

#[utoipa::path(
    post,
    path = "/api/admin/roles",
    tag = "Roles",
    request_body = CreateRoleRequest,
    responses(
        (status = 200, description = "Created role", body = RoleResponse),
        (status = 400, description = "Bad request"),
        (status = 403, description = "Forbidden"),
    ),
    security(("BearerAuth" = []))
)]
pub async fn create_role(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(payload): Json<CreateRoleRequest>,
) -> Result<Json<RoleResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "roles:create")
        .await?;
    let name = payload.name.trim();
    if name.is_empty() || name.len() > 100 {
        return Err(AppError::BadRequest(
            "Role name must be 1-100 characters".into(),
        ));
    }
    rbac::validate_policy_document(&payload.policy_document).map_err(AppError::BadRequest)?;
    validate_policy_constraints_in_doc(&payload.policy_document)?;

    let row: RoleRow = repo::insert(
        &state.db,
        name,
        payload.description.as_deref(),
        &payload.policy_document,
        auth_user.claims.sub,
    )
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db_err) if db_err.constraint() == Some("rbac_roles_name_key") => {
            AppError::BadRequest(format!("Role name '{name}' already exists"))
        }
        _ => AppError::from(e),
    })?;

    let response = row_to_response(row, 0);

    state.audit.log(
        auth_user
            .audit("role.created")
            .resource("role")
            .resource_id(response.id.to_string())
            .detail(serde_json::json!({ "name": name })),
    );

    Ok(Json(response))
}

// --- Update role ---

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateRoleRequest {
    pub name: Option<String>,
    /// PATCH semantics: absent = leave unchanged, JSON `null` = clear,
    /// JSON string = replace. Without `deserialize_some` the COALESCE
    /// below would conflate absent and null, so a user clearing the
    /// description in the UI silently no-oped.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<String>)]
    pub description: Option<Option<String>>,
    pub policy_document: Option<serde_json::Value>,
}

#[utoipa::path(
    patch,
    path = "/api/admin/roles/{id}",
    tag = "Roles",
    params(
        ("id" = uuid::Uuid, Path, description = "Role ID"),
    ),
    request_body = UpdateRoleRequest,
    responses(
        (status = 200, description = "Updated role", body = RoleResponse),
        (status = 400, description = "Bad request"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Role not found"),
    ),
    security(("BearerAuth" = []))
)]
pub async fn update_role(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(payload): Json<UpdateRoleRequest>,
) -> Result<Json<RoleResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "roles:update")
        .await?;
    let existing = repo::find_kind(&state.db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Role not found".into()))?;
    let is_system = existing.0;

    // System role gating:
    //   - Editing the policy_document or description of a system role
    //     requires the additional `roles:edit_system` permission, which
    //     is strictly more dangerous than `roles:update`.
    //   - The `name` and `is_system` columns are immovable on system rows
    //     because the rest of the app key off the literal string
    //     ("super_admin", "developer", ...). The UI hides the name field
    //     for system rows; the SQL clause below enforces it on the wire.
    if is_system {
        auth_user
            .require_global_permission(&state.db, "roles:edit_system")
            .await?;
        if payload.name.is_some() {
            return Err(AppError::BadRequest("Cannot rename system roles".into()));
        }
    }

    if let Some(ref doc) = payload.policy_document {
        rbac::validate_policy_document(doc).map_err(AppError::BadRequest)?;
        validate_policy_constraints_in_doc(doc)?;
    }

    let (description_set, description_value) = match &payload.description {
        None => (false, None),
        Some(inner) => (true, inner.as_deref()),
    };
    repo::update(
        &state.db,
        id,
        payload.name.as_deref().map(str::trim),
        description_value,
        payload.policy_document.as_ref(),
        description_set,
    )
    .await?;

    let row = repo::get(&state.db, id).await?;

    let user_count = repo::assignment_count(&state.db, id).await.unwrap_or(0);

    invalidate_role_perms(&state.db, &state.redis, id).await;

    state.audit.log(
        auth_user
            .audit("role.updated")
            .resource("role")
            .resource_id(id.to_string())
            .detail(serde_json::json!({ "name": existing.1 })),
    );

    Ok(Json(row_to_response(row, user_count)))
}

// --- Reset system role to defaults ---
//
// Re-applies the catalog-default permission set for a system role
// (whatever `SYSTEM_ROLE_DEFAULTS` says) and clears any
// allowed_models / allowed_mcp_tools / policy_document overrides
// that have accumulated. Useful after an in-place edit goes wrong.
//
// Custom roles have no canonical defaults, so this endpoint is
// system-only and rejects everything else with 400.

#[utoipa::path(
    post,
    path = "/api/admin/roles/{id}/reset",
    tag = "Roles",
    params(
        ("id" = uuid::Uuid, Path, description = "Role ID"),
    ),
    responses(
        (status = 200, description = "Role reset to defaults", body = RoleResponse),
        (status = 400, description = "Not a system role"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Role not found"),
    ),
    security(("BearerAuth" = []))
)]
pub async fn reset_role(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<RoleResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "roles:edit_system")
        .await?;

    let existing = repo::find_kind(&state.db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Role not found".into()))?;
    if !existing.0 {
        return Err(AppError::BadRequest(
            "Reset is only available for system roles".into(),
        ));
    }

    let default_doc = system_role_default_policy(&existing.1).ok_or_else(|| {
        AppError::BadRequest(format!(
            "No defaults registered for system role '{}'",
            existing.1
        ))
    })?;

    repo::set_policy_document(&state.db, id, &default_doc).await?;

    let row = repo::get(&state.db, id).await?;
    let user_count = repo::assignment_count(&state.db, id).await.unwrap_or(0);

    invalidate_role_perms(&state.db, &state.redis, id).await;

    state.audit.log(
        auth_user
            .audit("role.reset")
            .resource("role")
            .resource_id(id.to_string())
            .detail(serde_json::json!({ "name": existing.1 })),
    );

    Ok(Json(row_to_response(row, user_count)))
}

// --- Delete role (with reassign-on-members) ---

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct DeleteRoleQuery {
    pub reassign_to: Option<Uuid>,
}

#[utoipa::path(
    delete,
    path = "/api/admin/roles/{id}",
    tag = "Roles",
    params(
        ("id" = uuid::Uuid, Path, description = "Role ID"),
        ("reassign_to" = Option<uuid::Uuid>, Query, description = "Role ID to migrate existing members to"),
    ),
    responses(
        (status = 200, description = "Role deleted"),
        (status = 400, description = "System role or members still assigned without reassignment target"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Role not found"),
    ),
    security(("BearerAuth" = []))
)]
pub async fn delete_role(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    axum::extract::Query(query): axum::extract::Query<DeleteRoleQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth_user
        .require_global_permission(&state.db, "roles:delete")
        .await?;
    let existing = repo::find_kind(&state.db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Role not found".into()))?;
    if existing.0 {
        return Err(AppError::BadRequest("Cannot delete system roles".into()));
    }
    let role_name = existing.1;
    let affected_users = users_affected_by_role(&state.db, id).await;

    let assigned = repo::assignment_count(&state.db, id).await.unwrap_or(0);

    let mut tx = state.db.begin().await?;

    if assigned > 0 {
        match query.reassign_to {
            Some(target_id) if target_id == id => {
                return Err(AppError::BadRequest(
                    "reassign_to must be a different role".into(),
                ));
            }
            Some(target_id) => {
                let target_exists = repo::exists_in(&mut tx, target_id).await?;
                if !target_exists {
                    return Err(AppError::BadRequest("reassign_to role not found".into()));
                }
                // Migrate every (user, scope) pair to the new role.
                repo::copy_assignments(&mut tx, id, target_id, auth_user.claims.sub).await?;
                repo::delete_assignments(&mut tx, id).await?;
            }
            None => {
                return Err(AppError::BadRequest(format!(
                    "Role still has {assigned} member(s). Pass reassign_to=<other_role_id> to migrate them."
                )));
            }
        }
    }

    repo::delete_custom(&mut tx, id).await?;

    tx.commit().await?;
    invalidate_users_perms(&state.redis, affected_users).await;

    state.audit.log(
        auth_user
            .audit("role.deleted")
            .resource("role")
            .resource_id(id.to_string())
            .detail(serde_json::json!({
                "name": role_name,
                "reassign_to": query.reassign_to,
                "members_migrated": assigned,
            })),
    );

    Ok(Json(serde_json::json!({
        "deleted": true,
        "reassigned": assigned,
    })))
}

// --- List members of a role ---

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoleMember {
    pub user_id: Uuid,
    pub email: String,
    pub display_name: Option<String>,
    /// Encoded scope string matching `RoleAssignment.scope` shape:
    /// `"global"` for unscoped, `"team:<uuid>"` for team-scoped. Kept
    /// as a single string (not a kind/id pair) because every other
    /// scope-bearing DTO in this codebase uses the same encoding —
    /// admins comparing assignments across endpoints expect one shape.
    pub scope: String,
    pub assigned_at: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoleMembersResponse {
    pub items: Vec<RoleMember>,
}

#[utoipa::path(
    get,
    path = "/api/admin/roles/{id}/members",
    tag = "Roles",
    params(
        ("id" = uuid::Uuid, Path, description = "Role ID"),
    ),
    responses(
        (status = 200, description = "Users assigned to this role", body = RoleMembersResponse),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Role not found"),
    ),
    security(("BearerAuth" = []))
)]
pub async fn list_role_members(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<RoleMembersResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "roles:read")
        .await?;
    let exists = repo::exists(&state.db, id).await?;
    if !exists {
        return Err(AppError::NotFound("Role not found".into()));
    }

    let rows = repo::members(&state.db, id).await?;

    let items = rows
        .into_iter()
        .map(
            |(user_id, email, display_name, scope_kind, scope_id, assigned_at)| {
                let scope = match (scope_kind.as_str(), scope_id) {
                    ("global", _) => "global".to_string(),
                    (kind, Some(id)) => format!("{kind}:{id}"),
                    (kind, None) => kind.to_string(),
                };
                RoleMember {
                    user_id,
                    email,
                    display_name,
                    scope,
                    assigned_at: assigned_at.to_rfc3339(),
                }
            },
        )
        .collect();

    Ok(Json(RoleMembersResponse { items }))
}

// --- List all valid permissions ---
//
// Returns the structured catalog so the frontend can group by resource
// and surface dangerous permissions with extra confirmation.
#[utoipa::path(
    get,
    path = "/api/admin/permissions",
    tag = "Roles",
    responses(
        (status = 200, description = "Full permission catalog"),
        (status = 403, description = "Forbidden"),
    ),
    security(("BearerAuth" = []))
)]
pub async fn list_permissions(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<PermissionDef>>, AppError> {
    auth_user
        .require_global_permission(&state.db, "roles:read")
        .await?;
    Ok(Json(PERMISSIONS.to_vec()))
}

// --- Role audit history ---
//
// Reads the platform_logs table (where role mutations are recorded
// via `auth_user.audit("role.*")`) for entries scoped to one role.
// Gated by `roles:read` rather than `logs:read_all` so anyone who
// can view the role can also see who has touched it — there is no
// extra information here beyond what the role itself already shows.

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoleHistoryEntry {
    pub id: String,
    pub action: String,
    pub user_id: Option<String>,
    pub user_email: Option<String>,
    pub ip_address: Option<String>,
    pub detail: Option<serde_json::Value>,
    pub created_at: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoleHistoryResponse {
    pub items: Vec<RoleHistoryEntry>,
}

#[derive(Debug, Serialize, Deserialize, clickhouse::Row)]
struct RoleHistoryRow {
    id: String,
    action: String,
    user_id: Option<String>,
    user_email: Option<String>,
    ip_address: Option<String>,
    detail: Option<String>,
    created_at: String,
}

#[utoipa::path(
    get,
    path = "/api/admin/roles/{id}/history",
    tag = "Roles",
    params(
        ("id" = uuid::Uuid, Path, description = "Role ID"),
    ),
    responses(
        (status = 200, description = "Role audit history (last 100 entries)", body = RoleHistoryResponse),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Role not found"),
    ),
    security(("BearerAuth" = []))
)]
pub async fn list_role_history(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<RoleHistoryResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "roles:read")
        .await?;

    // 404 if the role doesn't exist — same shape as list_role_members.
    let exists = repo::exists(&state.db, id).await?;
    if !exists {
        return Err(AppError::NotFound("Role not found".into()));
    }

    let Some(ch) = state.clickhouse.as_ref() else {
        // ClickHouse not configured — history is recorded in
        // platform_logs only, so without it there is nothing to
        // return. Empty list, not an error: the rest of the page
        // should still render fine.
        return Ok(Json(RoleHistoryResponse { items: vec![] }));
    };

    // Bound the result set so a long-lived role can't load
    // unbounded history into the dialog. 100 rows == ~1 month of
    // typical activity for a single role.
    let sql = "SELECT id, action, user_id, user_email, ip_address, detail, \
                      toString(created_at) AS created_at \
               FROM audit_logs \
              WHERE resource = 'role' AND resource_id = ? \
              ORDER BY created_at DESC \
              LIMIT 100";
    let rows: Vec<RoleHistoryRow> = ch
        .query(sql)
        .bind(id.to_string().as_str())
        .fetch_all()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("ClickHouse: {e}")))?;

    let items = rows
        .into_iter()
        .map(|r| RoleHistoryEntry {
            id: r.id,
            action: r.action,
            user_id: r.user_id,
            user_email: r.user_email,
            ip_address: r.ip_address,
            detail: r.detail.and_then(|s| serde_json::from_str(&s).ok()),
            created_at: r.created_at,
        })
        .collect();

    Ok(Json(RoleHistoryResponse { items }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn is_known_permission_recognizes_real_keys() {
        // Spot-check well-known permissions across resource groups.
        assert!(is_known_permission("ai_gateway:use"));
        assert!(is_known_permission("api_keys:read"));
        assert!(is_known_permission("api_keys:rotate"));
        assert!(is_known_permission("settings:write"));
    }

    #[test]
    fn unchecked_log_and_team_permissions_are_not_in_catalog() {
        // No handler checks these; the catalog must not offer them.
        for key in [
            "team:read",
            "team:write",
            "logs:read_own",
            "logs:read_team",
            "audit_logs:read_own",
            "audit_logs:read_team",
            "audit_logs:read_all",
        ] {
            assert!(!is_known_permission(key), "{key} is still in the catalog");
        }
    }

    #[test]
    fn team_manager_default_grants_the_team_read_the_handlers_check() {
        // The team handlers gate listing a team, its roster and its
        // roles on `teams:read`; the seeded team_manager must hold it.
        let policy = system_role_default_policy("team_manager").unwrap();
        let actions: Vec<&str> = policy["Statement"][0]["Action"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(actions.contains(&"teams:read"), "{actions:?}");
        assert!(actions.contains(&"team_members:write"), "{actions:?}");
    }

    #[test]
    fn stored_roles_naming_retired_permissions_still_validate() {
        // An install upgraded without the release migration still has
        // the old seeds; that must warn, not refuse to boot.
        let rows = vec![
            (
                "team_manager".to_string(),
                serde_json::json!({"Statement": [{"Effect": "Allow",
                    "Action": ["team:read", "team:write", "logs:read_team", "teams:read"],
                    "Resource": "*"}]}),
            ),
            (
                "custom".to_string(),
                serde_json::json!({"Statement": [{"Effect": "Allow",
                    "Action": ["audit_logs:read_all", "nope:read"], "Resource": "*"}]}),
            ),
        ];
        let (unknown, retired) = classify_role_permissions(&rows);
        assert_eq!(unknown, vec!["custom: nope:read".to_string()]);
        assert_eq!(
            retired,
            vec![
                "team_manager: logs:read_team".to_string(),
                "team_manager: team:read".to_string(),
                "team_manager: team:write".to_string(),
                "custom: audit_logs:read_all".to_string(),
            ]
        );
        for key in RETIRED_PERMISSIONS {
            assert!(
                !is_known_permission(key),
                "{key} is retired but in the catalog"
            );
        }
    }

    #[test]
    fn is_known_permission_rejects_unknown() {
        assert!(!is_known_permission(""));
        assert!(!is_known_permission("nope:read"));
        // Action exists, resource doesn't.
        assert!(!is_known_permission("nonexistent:read"));
        // Resource exists, action doesn't.
        assert!(!is_known_permission("api_keys:teleport"));
        // Case-sensitive — the catalog is lowercase.
        assert!(!is_known_permission("API_KEYS:read"));
    }

    #[test]
    fn all_permission_keys_matches_permissions_catalog() {
        // Reflection consistency: every key in the PERMISSIONS array
        // shows up in the flat key list, and the lengths match.
        let keys = all_permission_keys();
        assert_eq!(keys.len(), PERMISSIONS.len());
        for p in PERMISSIONS {
            assert!(
                keys.contains(&p.key),
                "{} present in PERMISSIONS but missing from all_permission_keys()",
                p.key
            );
        }
    }

    #[test]
    fn all_permission_keys_has_no_duplicates() {
        // Two PermissionDef entries with the same key would silently
        // collapse to one permission in the UI grid. Catch the drift
        // here rather than in production.
        let keys = all_permission_keys();
        let mut sorted = keys.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            keys.len(),
            "duplicate permission key in PERMISSIONS catalog"
        );
    }

    #[test]
    fn system_role_default_policy_returns_super_admin_full_access() {
        let policy = system_role_default_policy("super_admin").expect("super_admin defaults");
        // Super-admin uses the wildcard form: Action="*", Resource="*".
        let statement = &policy["Statement"][0];
        assert_eq!(statement["Action"], "*");
        assert_eq!(statement["Resource"], "*");
        assert_eq!(statement["Effect"], "Allow");
    }

    #[test]
    fn system_role_default_policy_returns_none_for_unknown_role() {
        assert!(system_role_default_policy("nonexistent_role").is_none());
        assert!(system_role_default_policy("").is_none());
    }

    #[test]
    fn system_role_default_policy_all_seeded_roles_parse() {
        // Every entry in SYSTEM_ROLE_DEFAULTS must produce valid JSON.
        // A typo in the raw string literal would only surface when
        // someone hit "Reset to defaults" in production otherwise.
        for (name, _) in SYSTEM_ROLE_DEFAULTS {
            let policy = system_role_default_policy(name)
                .unwrap_or_else(|| panic!("{name} default policy failed to parse"));
            assert!(
                policy["Statement"].is_array(),
                "{name} missing Statement array"
            );
        }
    }

    #[test]
    fn system_role_default_policy_all_actions_in_catalog() {
        // Drift check: every action listed in a seeded role's default
        // policy MUST be in the PERMISSIONS catalog. Otherwise
        // `validate_seeded_roles` would fail at server startup the
        // moment someone clicks "Reset to defaults". Catch it here
        // instead of as a production server-refuses-to-start.
        for (name, _) in SYSTEM_ROLE_DEFAULTS {
            let policy = system_role_default_policy(name).unwrap();
            let actions = match policy["Statement"][0]["Action"].clone() {
                serde_json::Value::String(s) => vec![s],
                serde_json::Value::Array(arr) => arr
                    .into_iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect(),
                _ => continue,
            };
            for action in actions {
                if action == "*" {
                    continue; // wildcard
                }
                assert!(
                    is_known_permission(&action),
                    "role {name} grants unknown permission `{action}` — \
                     update PERMISSIONS catalog or fix the default"
                );
            }
        }
    }

    #[test]
    fn validate_policy_constraints_accepts_doc_without_constraints() {
        let doc = json!({
            "Version": "2024-01-01",
            "Statement": [{"Effect": "Allow", "Action": "*", "Resource": "*"}],
        });
        assert!(validate_policy_constraints_in_doc(&doc).is_ok());
    }

    #[test]
    fn validate_policy_constraints_accepts_missing_statement() {
        // Defensive: if the doc has no Statement array we should
        // pass through (other validators will reject the doc later).
        let doc = json!({"Version": "2024-01-01"});
        assert!(validate_policy_constraints_in_doc(&doc).is_ok());
    }

    #[test]
    fn validate_policy_constraints_accepts_null_constraints() {
        // `"Constraints": null` is treated the same as no Constraints
        // field at all — common output from a UI that uses `null` for
        // "unset".
        let doc = json!({
            "Statement": [{"Effect": "Allow", "Action": "*", "Constraints": null}],
        });
        assert!(validate_policy_constraints_in_doc(&doc).is_ok());
    }

    #[test]
    fn validate_policy_constraints_rejects_malformed_constraints() {
        // Non-object Constraints fails the inner deserialize.
        let doc = json!({
            "Statement": [{"Effect": "Allow", "Action": "*", "Constraints": "not an object"}],
        });
        let err = validate_policy_constraints_in_doc(&doc).unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));
    }
}
