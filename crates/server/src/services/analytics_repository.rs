//! Analytics repository — the Postgres lookups the ClickHouse-backed
//! reports lean on: who is in a team, which cost center an API key
//! carries, a user's email, and an API key's rotation lineage.

use sqlx::PgPool;
use think_watch_common::errors::AppError;
use think_watch_common::limits::{BudgetCap, BudgetPeriod, BudgetSubject};
use uuid::Uuid;

/// 供分析页下拉筛选器展示的 API 密钥摘要行（按 lineage_id 去重保留最新一代）。
#[derive(Debug, sqlx::FromRow)]
pub struct AnalyticsKeyRow {
    pub user_id: Option<Uuid>,
    pub id: Uuid,
    pub lineage_id: Uuid,
    pub name: String,
    pub key_prefix: String,
    pub user_email: Option<String>,
    pub cost_center: Option<String>,
    pub is_active: bool,
    pub disabled_reason: Option<String>,
    pub archived: bool,
}

/// Distinct members (as text) of any of the given teams.
pub async fn members_of_teams(
    pool: &PgPool,
    team_ids: &[Uuid],
) -> Result<Vec<(String,)>, AppError> {
    Ok(
        sqlx::query_as("SELECT DISTINCT user_id::text FROM team_members WHERE team_id = ANY($1)")
            .bind(team_ids)
            .fetch_all(pool)
            .await?,
    )
}

/// Members (as text) of one team.
pub async fn members_of_team(pool: &PgPool, team_id: Uuid) -> Result<Vec<(String,)>, AppError> {
    Ok(
        sqlx::query_as::<_, (String,)>("SELECT user_id::text FROM team_members WHERE team_id = $1")
            .bind(team_id)
            .fetch_all(pool)
            .await?,
    )
}

/// Each key's cost center, `None` where it has none.
pub async fn cost_centers_of_keys(
    pool: &PgPool,
    key_ids: &[Uuid],
) -> Result<Vec<(Uuid, Option<String>)>, AppError> {
    Ok(
        sqlx::query_as("SELECT id, cost_center FROM api_keys WHERE id = ANY($1)")
            .bind(key_ids)
            .fetch_all(pool)
            .await?,
    )
}

/// Each user's email.
pub async fn emails_of_users(
    pool: &PgPool,
    user_ids: &[Uuid],
) -> Result<Vec<(Uuid, String)>, AppError> {
    Ok(
        sqlx::query_as("SELECT id, email FROM users WHERE id = ANY($1)")
            .bind(user_ids)
            .fetch_all(pool)
            .await?,
    )
}

/// The rotation lineage of an API key, `None` when no such key exists.
/// Returns the raw `sqlx::Error`: callers word the failure themselves.
pub async fn api_key_lineage_id(pool: &PgPool, key_id: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar::<_, Uuid>("SELECT lineage_id FROM api_keys WHERE id = $1")
        .bind(key_id)
        .fetch_optional(pool)
        .await
}

/// 查询当前分析权限范围内可见的 API 密钥列表（按 `lineage_id` 折叠为最新一代元数据，含已停用/已吊销密钥以便查历史账单）。
pub async fn list_analytics_keys(
    pool: &PgPool,
    user_ids: Option<&[Uuid]>,
) -> Result<Vec<AnalyticsKeyRow>, AppError> {
    if matches!(user_ids, Some([])) {
        return Ok(Vec::new());
    }
    // 内层用 DISTINCT ON (lineage_id) 选出每条逻辑密钥最新且优先活跃的代表行，外层再按活跃状态和创建时间倒序排列。
    let rows = match user_ids {
        None => {
            sqlx::query_as::<_, AnalyticsKeyRow>(
                "SELECT id, lineage_id, user_id, name, key_prefix, user_email, cost_center, \
                        is_active, disabled_reason, archived \
                 FROM ( \
                     SELECT DISTINCT ON (k.lineage_id) \
                         k.id, k.lineage_id, k.user_id, k.name, k.key_prefix, \
                         u.email AS user_email, k.cost_center, \
                         k.is_active, k.disabled_reason, \
                         (k.deleted_at IS NOT NULL) AS archived, \
                         k.created_at \
                     FROM api_keys k \
                     LEFT JOIN users u ON u.id = k.user_id \
                     ORDER BY k.lineage_id, k.is_active DESC, (k.deleted_at IS NULL) DESC, k.created_at DESC \
                 ) sub \
                 ORDER BY is_active DESC, archived ASC, created_at DESC \
                 LIMIT 500",
            )
            .fetch_all(pool)
            .await?
        }
        Some(ids) => {
            sqlx::query_as::<_, AnalyticsKeyRow>(
                "SELECT id, lineage_id, user_id, name, key_prefix, user_email, cost_center, \
                        is_active, disabled_reason, archived \
                 FROM ( \
                     SELECT DISTINCT ON (k.lineage_id) \
                         k.id, k.lineage_id, k.user_id, k.name, k.key_prefix, \
                         u.email AS user_email, k.cost_center, \
                         k.is_active, k.disabled_reason, \
                         (k.deleted_at IS NOT NULL) AS archived, \
                         k.created_at \
                     FROM api_keys k \
                     LEFT JOIN users u ON u.id = k.user_id \
                     WHERE k.user_id = ANY($1) \
                     ORDER BY k.lineage_id, k.is_active DESC, (k.deleted_at IS NULL) DESC, k.created_at DESC \
                 ) sub \
                 ORDER BY is_active DESC, archived ASC, created_at DESC \
                 LIMIT 500",
            )
            .bind(ids)
            .fetch_all(pool)
            .await?
        }
    };
    Ok(rows)
}

/// 批量按密钥 ID 或 lineage_id 反查 `(id, lineage_id, name, key_prefix)`，
/// 按活跃与最新优先排序，供成本报表的 `api_key` 维度展示可读名称。
pub async fn key_labels_by_ids_or_lineages(
    pool: &PgPool,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, Uuid, String, String)>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(
        "SELECT id, lineage_id, name, key_prefix \
         FROM api_keys \
         WHERE id = ANY($1) OR lineage_id = ANY($1) \
         ORDER BY is_active DESC, (deleted_at IS NULL) DESC, created_at DESC",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?)
}

/// 查询指定 API 密钥谱系（`api_key_lineage`）下处于生效期的月度预算上限。
pub async fn monthly_budget_caps_for_lineage(
    pool: &PgPool,
    lineage_id: Uuid,
) -> Result<Vec<BudgetCap>, AppError> {
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT id, limit_tokens \
         FROM budget_caps \
         WHERE subject_kind = 'api_key_lineage' \
           AND subject_id = $1 \
           AND period = 'monthly' \
           AND enabled = TRUE \
           AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(lineage_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(id, limit_tokens)| BudgetCap {
            id,
            subject_kind: BudgetSubject::ApiKeyLineage,
            subject_id: lineage_id,
            period: BudgetPeriod::Monthly,
            limit_tokens,
            enabled: true,
            expires_at: None,
            reason: None,
            created_by: None,
        })
        .collect())
}

/// Group multiple visible memberships together so each request counts once.
pub async fn statistics_teams(
    pool: &PgPool,
    ids: &[Uuid],
    caller: Uuid,
    allowed: Option<&[Uuid]>,
    team: Option<Uuid>,
) -> Result<Vec<(String, String, String)>, AppError> {
    Ok(sqlx::query_as(
        "SELECT m.user_id::text, string_agg(t.id::text, ',' ORDER BY t.name),
            string_agg(t.name, ' + ' ORDER BY t.name)
         FROM team_members m JOIN teams t ON t.id=m.team_id
         WHERE m.user_id=ANY($1) AND ($4::uuid IS NULL OR t.id=$4)
           AND ($2::uuid[] IS NULL OR t.id=ANY($2) OR EXISTS (
             SELECT 1 FROM team_members own WHERE own.team_id=t.id AND own.user_id=$3))
         GROUP BY m.user_id",
    )
    .bind(ids)
    .bind(allowed)
    .bind(caller)
    .bind(team)
    .fetch_all(pool)
    .await?)
}
