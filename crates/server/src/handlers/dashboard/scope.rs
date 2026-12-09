//! RBAC-shaped "which user_ids should be visible" resolver, shared
//! by every dashboard endpoint that scans ClickHouse.
//!
//! Returns:
//!   - `None` — caller has `analytics:read_all` at global scope and
//!     should see every gateway log (no SQL filter)
//!   - `Some(user_ids)` — caller has either `analytics:read_team` at
//!     team scope, or no analytics perm at all. The set always
//!     contains the caller's own id, plus every team member of any
//!     team the caller has `analytics:read_team` for. The list is
//!     stringified because the ClickHouse `user_id` column is
//!     `LowCardinality(Nullable(String))`.
//!
//! Sits in its own module (not on `AuthUser`) because the WebSocket
//! loop only has a user_id from a ticket — it never sees the JWT —
//! so it can't lean on the `AuthUser` helpers from auth_guard.

use think_watch_common::errors::AppError;

use crate::services::observability_repository as repo;

pub(super) async fn resolve_dashboard_user_filter(
    pool: &sqlx::PgPool,
    caller_id: uuid::Uuid,
) -> Result<Option<Vec<String>>, AppError> {
    // Global analytics:read_all → no filter.
    let has_global_all = repo::has_global_analytics_read_all(pool, caller_id)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("dashboard scope check failed: {e}")))?;
    if has_global_all {
        return Ok(None);
    }

    // Otherwise build the visible-user set: caller themself + every
    // team member of any team the caller holds analytics:read_team
    // (or analytics:read_all) for at team scope.
    let user_id_strs = repo::analytics_team_scope_user_ids(pool, caller_id)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("dashboard scope query failed: {e}")))?;
    Ok(Some(user_id_strs.into_iter().map(|(s,)| s).collect()))
}

/// 从 Postgres `users` 表按 `user_id` 批量动态解析当前最新的 `(user_name, user_email)`。
pub(super) async fn resolve_user_profiles<'a>(
    pool: &sqlx::PgPool,
    raw_user_ids: impl IntoIterator<Item = &'a str>,
) -> Result<std::collections::HashMap<String, (String, String)>, AppError> {
    let uuids: Vec<uuid::Uuid> = raw_user_ids
        .into_iter()
        .filter_map(|s| uuid::Uuid::parse_str(s).ok())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if uuids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows = repo::user_profiles_by_ids(pool, &uuids)
        .await
        .map_err(|e| {
            AppError::Internal(anyhow::anyhow!("dashboard user profile query failed: {e}"))
        })?;
    Ok(rows
        .into_iter()
        .map(|(id, display_name, email)| {
            let trimmed = display_name.trim();
            let name = if trimmed.is_empty() {
                email.clone()
            } else {
                trimmed.to_string()
            };
            (id.to_string(), (name, email))
        })
        .collect())
}

/// 根据动态查询的用户档案映射当前 `(user_name, user_email)`；
/// 若用户记录已被物理清理，则仅使用日志快照邮箱，绝不暴露内部 `user_id`。
pub(super) fn resolve_user_display(
    profiles: &std::collections::HashMap<String, (String, String)>,
    user_id: &str,
    snapshot_email: &str,
) -> (String, String) {
    if let Some((name, email)) = profiles.get(user_id) {
        return (name.clone(), email.clone());
    }
    let email = snapshot_email.trim();
    if email.is_empty() {
        (String::new(), String::new())
    } else {
        (email.to_string(), email.to_string())
    }
}
