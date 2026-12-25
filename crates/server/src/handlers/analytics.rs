pub mod statistics;
use axum::Json;
use axum::extract::{Query, State};
use chrono::Datelike;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use think_watch_common::cost_decimal::decode_i128;
use think_watch_common::errors::AppError;

use crate::app::AppState;
use crate::handlers::clickhouse_util::{ch_available, ch_client, ch_or_default, ch_read_failed};
use crate::handlers::time_range::{RangeQuery, TimeRange};
use crate::middleware::auth_guard::AuthUser;
use crate::services::analytics_repository as repo;

/// Resolve the caller's analytics scope as a user-id allowlist that
/// ClickHouse's `has(?, user_id)` can bind against.
///
/// Returns:
///   - `None` — caller has `analytics:read_all` AND no `team_filter`
///     was requested. Every row in `gateway_logs` is visible.
///   - `Some(user_id_strings)` — the caller is scope-limited (or the
///     caller asked to narrow to a specific team). Set contains the
///     caller's own id, every member of any team they hold
///     `analytics:read_team` for, intersected with `team_filter`'s
///     members when supplied. May be empty (the team filter excluded
///     everything visible).
///
/// `team_filter` is the optional `?team_id=` from the caller; the
/// dropdown on the analytics pages was previously sending it but the
/// handlers ignored it, so the picker did nothing.
///
/// User ids are stringified because `gateway_logs.user_id` is
/// `LowCardinality(Nullable(String))` — the CH query binds an array
/// of strings for the `has()` lookup.
async fn analytics_user_id_filter(
    auth_user: &AuthUser,
    pool: &sqlx::PgPool,
    team_filter: Option<uuid::Uuid>,
) -> Result<Option<Vec<String>>, AppError> {
    // Compute the caller's role-derived scope first.
    let scope: Option<std::collections::HashSet<String>> = if auth_user
        .owned_team_scope_for_perm(pool, "analytics:read_all")
        .await?
        .is_none()
    {
        None
    } else {
        let caller_id = auth_user.claims.sub;
        let mut visible: std::collections::HashSet<String> =
            std::collections::HashSet::from([caller_id.to_string()]);
        if let Some(team_ids) = auth_user
            .owned_team_scope_for_perm(pool, "analytics:read_team")
            .await?
            && !team_ids.is_empty()
        {
            let team_ids_vec: Vec<uuid::Uuid> = team_ids.into_iter().collect();
            let members = repo::members_of_teams(pool, &team_ids_vec).await?;
            for (uid,) in members {
                visible.insert(uid);
            }
        }
        Some(visible)
    };

    // No team filter → return scope as-is.
    let Some(team_id) = team_filter else {
        return Ok(scope.map(|s| s.into_iter().collect()));
    };

    // Team filter requested. Resolve membership and intersect.
    let team_members: std::collections::HashSet<String> = repo::members_of_team(pool, team_id)
        .await?
        .into_iter()
        .map(|(s,)| s)
        .collect();

    let intersected: Vec<String> = match scope {
        None => team_members.into_iter().collect(), // global → just the team
        Some(scope) => scope.intersection(&team_members).cloned().collect(),
    };
    Ok(Some(intersected))
}

/// 轮换透明的 API 密钥筛选条件：若密钥存在则按 `api_key_lineage_id` 合并全部轮换代次，
/// 若密钥已硬删除则回退按原始 `api_key_id` 保留历史账单查询。
#[derive(Debug, Clone)]
struct ApiKeyFilter {
    column: &'static str,
    value: String,
    lineage_id: Option<uuid::Uuid>,
}

/// 统一拼装分析查询中的权限、API 密钥、模型与供应商过滤片段（所有列名均来自编译期白名单常量）。
struct ScopeSql<'a> {
    user_ids: Option<&'a [String]>,
    api_key: Option<&'a ApiKeyFilter>,
    model: Option<&'a str>,
    provider: Option<&'a str>,
}

impl<'a> ScopeSql<'a> {
    fn sql_fragment(&self) -> String {
        let mut buf = String::new();
        if self.user_ids.is_some() {
            buf.push_str(" AND has(?, user_id)");
        }
        if let Some(kf) = self.api_key {
            buf.push_str(" AND ");
            buf.push_str(kf.column);
            buf.push_str(" = ?");
        }
        if self.model.is_some() {
            buf.push_str(" AND model_id = ?");
        }
        if self.provider.is_some() {
            buf.push_str(" AND provider = ?");
        }
        buf
    }

    fn bind(&self, mut q: clickhouse::query::Query) -> clickhouse::query::Query {
        if let Some(ids) = self.user_ids {
            q = q.bind(ids);
        }
        if let Some(kf) = self.api_key {
            q = q.bind(kf.value.as_str());
        }
        if let Some(model) = self.model {
            q = q.bind(model);
        }
        if let Some(provider) = self.provider {
            q = q.bind(provider);
        }
        q
    }
}

/// 去除首尾空白并忽略空字符串，避免 `?model=` 误拼出精确空值匹配。
fn normalize_filter(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

/// 统一计算分析查询的窗口起始时间：支持 `24h` / `7d` / `30d` / `mtd`。
fn resolve_analytics_window_start(
    range: Option<&str>,
    default_range: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> chrono::DateTime<chrono::Utc> {
    match range.unwrap_or(default_range) {
        "24h" => TimeRange::Day.window_start(now),
        "7d" => TimeRange::Week.window_start(now),
        "30d" => TimeRange::Month.window_start(now),
        "mtd" => now
            .date_naive()
            .with_day(1)
            .unwrap_or(now.date_naive())
            .and_hms_opt(0, 0, 0)
            .expect("valid hms")
            .and_utc(),
        _ if default_range == "mtd" => now
            .date_naive()
            .with_day(1)
            .unwrap_or(now.date_naive())
            .and_hms_opt(0, 0, 0)
            .expect("valid hms")
            .and_utc(),
        _ => TimeRange::Month.window_start(now),
    }
}

async fn resolve_api_key_filter(
    pool: &sqlx::PgPool,
    api_key_id: Option<uuid::Uuid>,
) -> Result<Option<ApiKeyFilter>, AppError> {
    let Some(key_id) = api_key_id else {
        return Ok(None);
    };
    let lineage_id = repo::api_key_lineage_id(pool, key_id)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("api key lineage lookup: {e}")))?;
    Ok(Some(match lineage_id {
        Some(lid) => ApiKeyFilter {
            column: "api_key_lineage_id",
            value: lid.to_string(),
            lineage_id: Some(lid),
        },
        None => ApiKeyFilter {
            column: "api_key_id",
            value: key_id.to_string(),
            lineage_id: None,
        },
    }))
}

/// 格式化分析报表中的 API 密钥可读标签，例如 `codex (tw-a91f…)`。
fn format_api_key_label(name: &str, key_prefix: &str) -> String {
    let trimmed_name = name.trim();
    let trimmed_prefix = key_prefix.trim();
    match (trimmed_name.is_empty(), trimmed_prefix.is_empty()) {
        (false, false) => format!("{trimmed_name} ({trimmed_prefix}…)"),
        (false, true) => trimmed_name.to_string(),
        (true, false) => format!("{trimmed_prefix}…"),
        (true, true) => "(none)".to_string(),
    }
}

/// 供分析页筛选下拉框使用的 API 密钥摘要项。
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AnalyticsKeyOption {
    pub user_id: Option<uuid::Uuid>,
    pub id: uuid::Uuid,
    pub lineage_id: uuid::Uuid,
    pub name: String,
    pub key_prefix: String,
    pub user_email: Option<String>,
    pub cost_center: Option<String>,
    pub is_active: bool,
    pub disabled_reason: Option<String>,
    pub archived: bool,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub struct AnalyticsKeysQuery {
    pub team_id: Option<uuid::Uuid>,
}

/// 列出当前调用方分析权限范围内可见的 API 密钥（按 lineage_id 去重，含已停用/已吊销密钥以便查历史用量）。
#[utoipa::path(
    get,
    path = "/api/analytics/keys",
    tag = "Analytics",
    params(AnalyticsKeysQuery),
    responses(
        (status = 200, description = "Visible API keys for analytics filtering", body = Vec<AnalyticsKeyOption>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    ),
    security(("bearer_token" = []))
)]
pub async fn list_analytics_keys(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(params): Query<AnalyticsKeysQuery>,
) -> Result<Json<Vec<AnalyticsKeyOption>>, AppError> {
    let user_filter = analytics_user_id_filter(&auth_user, &state.db, params.team_id).await?;
    let user_uuids: Option<Vec<uuid::Uuid>> = user_filter.map(|ids| {
        ids.into_iter()
            .filter_map(|s| uuid::Uuid::parse_str(&s).ok())
            .collect()
    });
    let rows = repo::list_analytics_keys(&state.db, user_uuids.as_deref()).await?;
    let items = rows
        .into_iter()
        .map(|r| AnalyticsKeyOption {
            user_id: r.user_id,
            id: r.id,
            lineage_id: r.lineage_id,
            name: r.name,
            key_prefix: r.key_prefix,
            user_email: r.user_email,
            cost_center: r.cost_center,
            is_active: r.is_active,
            disabled_reason: r.disabled_reason,
            archived: r.archived,
        })
        .collect();
    Ok(Json(items))
}

/// 单把 API 密钥（按轮换谱系聚合）在指定时间窗内的请求数、Token 与费用汇总。
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ApiKeyUsageSummary {
    /// 密钥稳定标识（优先 `api_key_lineage_id`，历史无谱系日志回退 `api_key_id`）。
    pub api_key_id: String,
    pub request_count: i64,
    pub total_tokens: i64,
    #[schema(value_type = String)]
    #[serde(with = "rust_decimal::serde::str")]
    pub total_cost: Decimal,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub struct KeyUsageSummaryQuery {
    /// 时间范围：`24h` | `7d` | `30d`（默认）| `mtd`。
    pub range: Option<String>,
    /// 可选团队范围过滤。
    pub team_id: Option<uuid::Uuid>,
}

/// 批量返回当前调用方可见范围内各 API 密钥的聚合用量，供 API 密钥列表页一次查询展示。
#[utoipa::path(
    get,
    path = "/api/analytics/keys/summary",
    tag = "Analytics",
    params(KeyUsageSummaryQuery),
    responses(
        (status = 200, description = "Aggregated usage summary per API key", body = Vec<ApiKeyUsageSummary>),
        (status = 401, description = "Unauthorized"),
    ),
    security(("bearer_token" = []))
)]
pub async fn list_key_usage_summary(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(params): Query<KeyUsageSummaryQuery>,
) -> Result<Json<Vec<ApiKeyUsageSummary>>, AppError> {
    if !ch_available(&state) {
        return Ok(Json(Vec::new()));
    }
    let user_filter = analytics_user_id_filter(&auth_user, &state.db, params.team_id).await?;
    if matches!(user_filter, Some(ref v) if v.is_empty()) {
        return Ok(Json(Vec::new()));
    }

    let now = chrono::Utc::now();
    let window_start = resolve_analytics_window_start(params.range.as_deref(), "30d", now);
    let from = window_start.format("%Y-%m-%d %H:%M:%S").to_string();
    let ch = ch_client(&state)?;
    let scope = ScopeSql {
        user_ids: user_filter.as_deref(),
        api_key: None,
        model: None,
        provider: None,
    };
    let scope_sql = scope.sql_fragment();

    #[derive(clickhouse::Row, Deserialize)]
    struct KeySummaryCh {
        key_id: String,
        request_count: u64,
        total_tokens: u64,
        total_cost: i128,
    }

    let sql = format!(
        "SELECT \
            ifNull(api_key_lineage_id, ifNull(api_key_id, '')) AS key_id, \
            toUInt64(count()) AS request_count, \
            toUInt64(sum(ifNull(input_tokens, 0)) + sum(ifNull(output_tokens, 0))) AS total_tokens, \
            sum(ifNull(cost_usd, 0)) AS total_cost \
         FROM gateway_usage FINAL \
         PREWHERE created_at >= parseDateTimeBestEffort(?){scope_sql} \
         WHERE ifNull(api_key_lineage_id, ifNull(api_key_id, '')) != '' \
         GROUP BY key_id"
    );

    let rows: Vec<KeySummaryCh> = ch_or_default(
        scope
            .bind(ch.query(&sql).bind(&from))
            .fetch_all::<KeySummaryCh>()
            .await,
        "analytics_keys_summary",
    );

    let items = rows
        .into_iter()
        .filter(|r| !r.key_id.is_empty())
        .map(|r| ApiKeyUsageSummary {
            api_key_id: r.key_id,
            request_count: r.request_count as i64,
            total_tokens: r.total_tokens as i64,
            total_cost: decode_i128(r.total_cost),
        })
        .collect();
    Ok(Json(items))
}

/// 分析页动态筛选器候选值（仅包含当前权限与时间窗内真实出现过的模型和供应商，按调用量降序）。
#[derive(Debug, Default, Serialize, utoipa::ToSchema)]
pub struct AnalyticsFilterOptions {
    pub models: Vec<String>,
    pub providers: Vec<String>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub struct AnalyticsFiltersQuery {
    pub from: Option<i64>,
    pub to: Option<i64>,
    /// 时间范围：`24h` | `7d` | `30d`（默认）| `mtd`。
    pub range: Option<String>,
    /// 可选团队范围过滤。
    pub team_id: Option<uuid::Uuid>,
}

/// 返回分析页动态筛选器的模型与供应商候选项（仅限调用方权限范围内有真实调用记录的项）。
#[utoipa::path(
    get,
    path = "/api/analytics/filters",
    tag = "Analytics",
    params(AnalyticsFiltersQuery),
    responses(
        (status = 200, description = "Available model and provider filter options", body = AnalyticsFilterOptions),
        (status = 401, description = "Unauthorized"),
    ),
    security(("bearer_token" = []))
)]
pub async fn list_analytics_filters(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(params): Query<AnalyticsFiltersQuery>,
) -> Result<Json<AnalyticsFilterOptions>, AppError> {
    if !ch_available(&state) {
        return Ok(Json(AnalyticsFilterOptions::default()));
    }
    let user_filter = analytics_user_id_filter(&auth_user, &state.db, params.team_id).await?;
    if matches!(user_filter, Some(ref v) if v.is_empty()) {
        return Ok(Json(AnalyticsFilterOptions::default()));
    }

    let now = chrono::Utc::now();
    let window_start = resolve_analytics_window_start(params.range.as_deref(), "30d", now);
    let from = params.from.unwrap_or_else(|| window_start.timestamp());
    let to = params.to.unwrap_or_else(|| now.timestamp() + 1);
    if from < 86400 || to <= from || to - from > 90 * 86400 || to > 4_102_444_800 {
        return Err(AppError::BadRequest("Invalid analytics period".into()));
    }
    let ch = ch_client(&state)?;
    let scope = ScopeSql {
        user_ids: user_filter.as_deref(),
        api_key: None,
        model: None,
        provider: None,
    };
    let scope_sql = scope.sql_fragment();

    #[derive(clickhouse::Row, Deserialize)]
    struct DimVal {
        val: String,
    }

    let models_sql = format!(
        "SELECT ifNull(model_id, '') AS val \
         FROM gateway_usage FINAL \
         PREWHERE created_at >= fromUnixTimestamp64Second(toInt64(?)) AND created_at < fromUnixTimestamp64Second(toInt64(?)){scope_sql} \
         WHERE ifNull(model_id, '') != '' \
         GROUP BY val \
         ORDER BY count() DESC, val ASC \
         LIMIT 500"
    );
    let providers_sql = format!(
        "SELECT ifNull(provider, '') AS val \
         FROM gateway_usage FINAL \
         PREWHERE created_at >= fromUnixTimestamp64Second(toInt64(?)) AND created_at < fromUnixTimestamp64Second(toInt64(?)){scope_sql} \
         WHERE ifNull(provider, '') != '' \
         GROUP BY val \
         ORDER BY count() DESC, val ASC \
         LIMIT 500"
    );

    let (model_res, provider_res) = tokio::join!(
        scope
            .bind(ch.query(&models_sql).bind(from).bind(to))
            .fetch_all::<DimVal>(),
        scope
            .bind(ch.query(&providers_sql).bind(from).bind(to))
            .fetch_all::<DimVal>(),
    );

    let models = ch_or_default(model_res, "analytics_filter_models")
        .into_iter()
        .map(|r| r.val)
        .filter(|s| !s.is_empty())
        .collect();
    let providers = ch_or_default(provider_res, "analytics_filter_providers")
        .into_iter()
        .map(|r| r.val)
        .filter(|s| !s.is_empty())
        .collect();

    Ok(Json(AnalyticsFilterOptions { models, providers }))
}

/// ClickHouse bucket-start expression for the selected range — mirrors
/// what `TimeRange::trunc_unit` gives PG. Hourly buckets on 24h,
/// daily buckets on 7d/30d.
fn ch_bucket_expr(range: TimeRange) -> &'static str {
    match range {
        TimeRange::Day => "toStartOfHour(created_at)",
        TimeRange::Week | TimeRange::Month => "toStartOfDay(created_at)",
    }
}

// --- Usage analytics ---

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct UsageStats {
    /// Total tokens in the selected window.
    pub total_tokens: i64,
    /// Total requests in the selected window.
    pub total_requests: i64,
    /// Per-bucket token totals (oldest → newest). Length = 24 / 7 / 30
    /// depending on the `range` query param.
    pub tokens_buckets: Vec<i64>,
    /// Echo of the range the server used, so the frontend can render labels.
    pub range: String,
    /// Same totals over the immediately-preceding window of the same
    /// length. Populated only when `?compare=true`. Frontend computes
    /// `(current - prev) / prev` to render a percentage delta.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev_total_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev_total_requests: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/api/analytics/usage/stats",
    tag = "Analytics",
    params(
        ("range" = Option<String>, Query, description = "24h | 7d | 30d (default 24h)"),
        ("compare" = Option<bool>, Query, description = "Include previous window totals"),
        ("team_id" = Option<uuid::Uuid>, Query, description = "Filter by team ID"),
        ("api_key_id" = Option<uuid::Uuid>, Query, description = "Filter by API key ID (rotation-transparent)"),
        ("model" = Option<String>, Query, description = "Filter by exact model ID"),
        ("provider" = Option<String>, Query, description = "Filter by exact provider name"),
    ),
    responses(
        (status = 200, description = "Usage statistics over the selected range", body = UsageStats),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    ),
    security(("bearer_token" = []))
)]
pub async fn get_usage_stats(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Json<UsageStats>, AppError> {
    let range = TimeRange::parse(q.range.as_deref());
    let now = chrono::Utc::now();
    let window_start = range.window_start(now);
    let user_filter = analytics_user_id_filter(&auth_user, &state.db, q.team_id).await?;
    let key_filter = resolve_api_key_filter(&state.db, q.api_key_id).await?;

    // Empty visible-user set short-circuits. CH rejects an empty IN
    // list at parse time, and the answer is zeros anyway.
    if matches!(user_filter, Some(ref v) if v.is_empty()) {
        return Ok(Json(UsageStats {
            total_tokens: 0,
            total_requests: 0,
            tokens_buckets: vec![0; range.bucket_count()],
            range: range_label(range).into(),
            prev_total_tokens: q.compare.unwrap_or(false).then_some(0),
            prev_total_requests: q.compare.unwrap_or(false).then_some(0),
        }));
    }

    let ch = ch_client(&state)?;
    let window_start_str = window_start.format("%Y-%m-%d %H:%M:%S").to_string();
    let scope = ScopeSql {
        user_ids: user_filter.as_deref(),
        api_key: key_filter.as_ref(),
        model: normalize_filter(q.model.as_deref()),
        provider: normalize_filter(q.provider.as_deref()),
    };
    let scope_sql = scope.sql_fragment();

    // Fold SUM(tokens) + COUNT(*) into one scan. Total tokens =
    // input + output summed across the window.
    #[derive(clickhouse::Row, Deserialize)]
    struct Totals {
        total_tokens: u64,
        total_requests: u64,
    }
    let totals_sql = format!(
        "SELECT \
            toUInt64(sum(ifNull(input_tokens, 0)) + sum(ifNull(output_tokens, 0))) AS total_tokens, \
            toUInt64(count()) AS total_requests \
         FROM gateway_usage FINAL \
         PREWHERE created_at >= parseDateTimeBestEffort(?){scope_sql}"
    );
    let totals = scope
        .bind(ch.query(&totals_sql).bind(&window_start_str))
        .fetch_one::<Totals>()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("usage_stats totals: {e}")))?;

    // Per-bucket token totals. CH emits `toStartOfHour / toStartOfDay`
    // as the bucket; we align to `range.bucket_starts` in Rust so the
    // zero-fill stays consistent with the PG implementation we replaced.
    #[derive(clickhouse::Row, Deserialize)]
    struct Bucket {
        bucket: String,
        tokens: u64,
    }
    let bucket_expr = ch_bucket_expr(range);
    let bucket_sql = format!(
        "SELECT toString({bucket_expr}) AS bucket, \
                toUInt64(sum(ifNull(input_tokens, 0)) + sum(ifNull(output_tokens, 0))) AS tokens \
           FROM gateway_usage FINAL \
         PREWHERE created_at >= parseDateTimeBestEffort(?){scope_sql} \
          GROUP BY bucket ORDER BY bucket ASC"
    );
    let bucket_rows: Vec<Bucket> = scope
        .bind(ch.query(&bucket_sql).bind(&window_start_str))
        .fetch_all::<Bucket>()
        .await
        .map_err(ch_read_failed("usage_stats buckets"))?;
    let lookup: std::collections::HashMap<i64, i64> = bucket_rows
        .into_iter()
        .filter_map(|b| {
            chrono::NaiveDateTime::parse_from_str(&b.bucket, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|ndt| (ndt.and_utc().timestamp(), b.tokens as i64))
        })
        .collect();
    let tokens_buckets: Vec<i64> = range
        .bucket_starts(now)
        .into_iter()
        .map(|t| *lookup.get(&t.timestamp()).unwrap_or(&0))
        .collect();

    // Compare-period totals — same shape, `[prev_start, prev_end)`.
    let (prev_total_tokens, prev_total_requests) = if q.compare.unwrap_or(false) {
        let (prev_start, prev_end) = range.prev_window(now);
        let prev_start_str = prev_start.format("%Y-%m-%d %H:%M:%S").to_string();
        let prev_end_str = prev_end.format("%Y-%m-%d %H:%M:%S").to_string();
        let prev_sql = format!(
            "SELECT \
                toUInt64(sum(ifNull(input_tokens, 0)) + sum(ifNull(output_tokens, 0))) AS total_tokens, \
                toUInt64(count()) AS total_requests \
             FROM gateway_usage FINAL \
             PREWHERE created_at >= parseDateTimeBestEffort(?) \
               AND created_at <  parseDateTimeBestEffort(?){scope_sql}"
        );
        let prev = scope
            .bind(
                ch.query(&prev_sql)
                    .bind(&prev_start_str)
                    .bind(&prev_end_str),
            )
            .fetch_one::<Totals>()
            .await
            .map_err(ch_read_failed("usage_stats previous window"))?;
        (
            Some(prev.total_tokens as i64),
            Some(prev.total_requests as i64),
        )
    } else {
        (None, None)
    };

    Ok(Json(UsageStats {
        total_tokens: totals.total_tokens as i64,
        total_requests: totals.total_requests as i64,
        tokens_buckets,
        range: range_label(range).into(),
        prev_total_tokens,
        prev_total_requests,
    }))
}

fn range_label(r: TimeRange) -> &'static str {
    match r {
        TimeRange::Day => "24h",
        TimeRange::Week => "7d",
        TimeRange::Month => "30d",
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct UsageRow {
    pub date: chrono::NaiveDate,
    pub model_id: String,
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// USD total for the (date, model) bucket. Serialized as a
    /// string so JS consumers don't downgrade to f64 before they can
    /// feed it into decimal.js — the whole cost pipeline is Decimal
    /// end-to-end now.
    #[schema(value_type = String)]
    #[serde(with = "rust_decimal::serde::str")]
    pub total_cost: Decimal,
}

#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
pub struct AnalyticsQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// Narrow rows to a specific team (only members visible to the
    /// caller are kept; cross-team requests collapse to empty).
    pub team_id: Option<uuid::Uuid>,
    /// 按指定 API 密钥筛选（轮换透明，聚合同一 lineage_id 下全部代次）。
    pub api_key_id: Option<uuid::Uuid>,
    /// 按指定模型 ID 精确筛选。
    pub model: Option<String>,
    /// 按指定供应商名称精确筛选。
    pub provider: Option<String>,
    /// Time window: `24h` / `7d` / `30d` / `mtd` (month-to-date).
    /// Defaults to `30d` if absent — without this default, the
    /// query scans the entire CH retention window (~90 days) per
    /// page request, costing more for callers that don't care
    /// about ancient data. `get_costs` already had this knob;
    /// `get_usage` was the asymmetric path.
    pub range: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/analytics/usage",
    tag = "Analytics",
    params(AnalyticsQuery),
    responses(
        (status = 200, description = "Usage records grouped by date and model", body = Vec<UsageRow>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    ),
    security(("bearer_token" = []))
)]
pub async fn get_usage(
    auth_user: AuthUser,
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<AnalyticsQuery>,
) -> Result<Json<Vec<UsageRow>>, AppError> {
    let (limit, offset) =
        super::clickhouse_util::clamp_pagination(params.limit, params.offset, 200);
    let user_filter = analytics_user_id_filter(&auth_user, &state.db, params.team_id).await?;
    let key_filter = resolve_api_key_filter(&state.db, params.api_key_id).await?;
    if matches!(user_filter, Some(ref v) if v.is_empty()) {
        return Ok(Json(Vec::new()));
    }

    // Mirrors `get_costs` — default to `30d` so pagination doesn't
    // scan the full retention window on every page. `mtd` matches the
    // cost-breakdown page's default; `24h` / `7d` / `30d` align with
    // the dashboard range selector. Unknown values fall through to
    // the default rather than 400ing.
    let now = chrono::Utc::now();
    let window_start = resolve_analytics_window_start(params.range.as_deref(), "30d", now);
    let from = window_start.format("%Y-%m-%d %H:%M:%S").to_string();

    // `total_cost` here is the raw i128 ClickHouse returns for
    // `sum(Decimal(18, 10))` (widened to Decimal(38, 10) under
    // aggregation). `cost_decimal::decode_i128` lifts it back into
    // Decimal at the boundary; the CH crate has no Decimal of its
    // own to deserialize directly into.
    #[derive(clickhouse::Row, Deserialize)]
    struct UsageRowCh {
        date: String,
        model_id: String,
        request_count: u64,
        input_tokens: u64,
        output_tokens: u64,
        total_cost: i128,
    }

    let ch = ch_client(&state)?;
    let scope = ScopeSql {
        user_ids: user_filter.as_deref(),
        api_key: key_filter.as_ref(),
        model: normalize_filter(params.model.as_deref()),
        provider: normalize_filter(params.provider.as_deref()),
    };
    let scope_sql = scope.sql_fragment();
    let usage_sql = format!(
        "SELECT \
            toString(toDate(created_at)) AS date, \
            ifNull(model_id, '') AS model_id, \
            toUInt64(count()) AS request_count, \
            toUInt64(sum(ifNull(input_tokens, 0))) AS input_tokens, \
            toUInt64(sum(ifNull(output_tokens, 0))) AS output_tokens, \
            sum(ifNull(cost_usd, 0)) AS total_cost \
         FROM gateway_usage FINAL \
         PREWHERE created_at >= toDateTime(?){scope_sql} \
         GROUP BY date, model_id \
         ORDER BY date DESC \
         LIMIT ? OFFSET ?"
    );
    let ch_rows: Vec<UsageRowCh> = scope
        .bind(ch.query(&usage_sql).bind(from))
        .bind(limit)
        .bind(offset)
        .fetch_all::<UsageRowCh>()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("usage CH query: {e}")))?;

    let rows: Vec<UsageRow> = ch_rows
        .into_iter()
        .filter_map(|r| {
            chrono::NaiveDate::parse_from_str(&r.date, "%Y-%m-%d")
                .ok()
                .map(|date| UsageRow {
                    date,
                    model_id: r.model_id,
                    request_count: r.request_count as i64,
                    input_tokens: r.input_tokens as i64,
                    output_tokens: r.output_tokens as i64,
                    total_cost: decode_i128(r.total_cost),
                })
        })
        .collect();

    Ok(Json(rows))
}

// --- Cost analytics ---

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CostStats {
    /// Total cost (USD) over the selected range, serialized as a
    /// string so the JS side stays precision-safe.
    #[schema(value_type = String)]
    #[serde(with = "rust_decimal::serde::str")]
    pub total_cost: Decimal,
    /// Budget utilisation is a ratio (0..100) computed in Rust from
    /// Redis counters — stays f64, it isn't a money value.
    pub budget_usage_pct: Option<f64>,
    /// Per-bucket cost totals (USD, oldest → newest). Length depends on range.
    pub cost_buckets: Vec<CostBucket>,
    /// Echo of the range the server used.
    pub range: String,
    /// Month-to-date cost, always included regardless of `range`.
    #[schema(value_type = String)]
    #[serde(with = "rust_decimal::serde::str")]
    pub total_cost_mtd: Decimal,
    /// Total cost over the immediately-preceding window of the same
    /// length. Populated only when `?compare=true`.
    #[schema(value_type = Option<String>)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(with = "rust_decimal::serde::str_option")]
    pub prev_total_cost: Option<Decimal>,
}

/// Single bucket's cost — wrapped so we get `rust_decimal::serde::str`
/// on each element without needing a Vec-level helper.
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(transparent)]
#[schema(value_type = String)]
pub struct CostBucket(#[serde(with = "rust_decimal::serde::str")] pub Decimal);

#[utoipa::path(
    get,
    path = "/api/analytics/costs/stats",
    tag = "Analytics",
    params(
        ("range" = Option<String>, Query, description = "24h | 7d | 30d (default 24h)"),
        ("compare" = Option<bool>, Query, description = "Include previous window totals"),
        ("team_id" = Option<uuid::Uuid>, Query, description = "Filter by team ID"),
        ("api_key_id" = Option<uuid::Uuid>, Query, description = "Filter by API key ID (rotation-transparent)"),
        ("model" = Option<String>, Query, description = "Filter by exact model ID"),
        ("provider" = Option<String>, Query, description = "Filter by exact provider name"),
    ),
    responses(
        (status = 200, description = "Cost summary over the selected range", body = CostStats),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    ),
    security(("bearer_token" = []))
)]
pub async fn get_cost_stats(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Json<CostStats>, AppError> {
    let range = TimeRange::parse(q.range.as_deref());
    let now = chrono::Utc::now();
    let window_start = range.window_start(now);
    let month_start = now
        .date_naive()
        .with_day(1)
        .unwrap_or(now.date_naive())
        .and_hms_opt(0, 0, 0)
        .expect("valid hms")
        .and_utc();
    let user_filter = analytics_user_id_filter(&auth_user, &state.db, q.team_id).await?;
    let key_filter = resolve_api_key_filter(&state.db, q.api_key_id).await?;
    let caller_id = auth_user.claims.sub;
    let scope = ScopeSql {
        user_ids: user_filter.as_deref(),
        api_key: key_filter.as_ref(),
        model: normalize_filter(q.model.as_deref()),
        provider: normalize_filter(q.provider.as_deref()),
    };
    let scope_sql = scope.sql_fragment();

    // Empty visible-user set → all zeros. Short-circuit so the
    // `budget_usage_pct` Redis check still runs below — a scope-zero
    // caller can still have their own budget caps.
    let empty_scope = matches!(user_filter, Some(ref v) if v.is_empty());

    #[derive(clickhouse::Row, Deserialize)]
    struct CostPair {
        total: i128,
        total_mtd: i128,
    }

    let (total_decimal, total_mtd_decimal) = if empty_scope {
        (Decimal::ZERO, Decimal::ZERO)
    } else {
        let ch = ch_client(&state)?;
        let window_start_str = window_start.format("%Y-%m-%d %H:%M:%S").to_string();
        let month_start_str = month_start.format("%Y-%m-%d %H:%M:%S").to_string();
        let pair_sql = format!(
            "SELECT \
                sumIf(ifNull(cost_usd, 0), created_at >= parseDateTimeBestEffort(?)) AS total, \
                sumIf(ifNull(cost_usd, 0), created_at >= parseDateTimeBestEffort(?)) AS total_mtd \
             FROM gateway_usage FINAL \
             WHERE created_at >= least(parseDateTimeBestEffort(?), parseDateTimeBestEffort(?)){scope_sql}"
        );
        let row = scope
            .bind(
                ch.query(&pair_sql)
                    .bind(&window_start_str)
                    .bind(&month_start_str)
                    .bind(&window_start_str)
                    .bind(&month_start_str),
            )
            .fetch_one::<CostPair>()
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("cost_stats CH query: {e}")))?;
        (decode_i128(row.total), decode_i128(row.total_mtd))
    };

    // 月度预算使用率：按指定 API 密钥筛选时只读取该密钥谱系自己的月度预算，
    // 未指定密钥时沿用当前登录用户的角色月度预算。
    let budget_usage_pct: Option<f64> = {
        use think_watch_common::limits::{BudgetCap, BudgetPeriod, BudgetSubject, Surface, budget};
        let caps: Vec<BudgetCap> = if let Some(ref kf) = key_filter {
            match kf.lineage_id {
                Some(lid) if !empty_scope => repo::monthly_budget_caps_for_lineage(&state.db, lid)
                    .await
                    .unwrap_or_default(),
                _ => Vec::new(),
            }
        } else {
            let constraints =
                think_watch_auth::rbac::compute_user_surface_constraints(&state.db, caller_id)
                    .await
                    .unwrap_or_default();
            constraints
                .block(Surface::AiGateway)
                .map(|block| {
                    block
                        .budgets
                        .iter()
                        .filter(|b| b.enabled && b.period == BudgetPeriod::Monthly)
                        .map(|b| BudgetCap {
                            id: uuid::Uuid::nil(),
                            subject_kind: BudgetSubject::User,
                            subject_id: caller_id,
                            period: b.period,
                            limit_tokens: b.limit_tokens,
                            enabled: true,
                            expires_at: None,
                            reason: None,
                            created_by: None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        if caps.is_empty() {
            None
        } else {
            let total_limit: i64 = caps.iter().map(|c| c.limit_tokens).sum();
            if total_limit <= 0 {
                None
            } else {
                let statuses = budget::current_spend(&state.redis, &caps)
                    .await
                    .unwrap_or_default();
                let total_current: i64 = statuses.iter().map(|s| s.current).sum();
                Some(total_current as f64 / total_limit as f64 * 100.0)
            }
        }
    };

    // Per-bucket cost totals over the selected range. CH row struct
    // keeps the raw i128 (sum widens to Decimal128); we decode to
    // Decimal at the bucket lookup boundary.
    #[derive(clickhouse::Row, Deserialize)]
    struct CostBucketCh {
        bucket: String,
        cost: i128,
    }
    let cost_buckets: Vec<CostBucket> = if empty_scope {
        (0..range.bucket_count())
            .map(|_| CostBucket(Decimal::ZERO))
            .collect()
    } else {
        let ch = ch_client(&state)?;
        let window_start_str = window_start.format("%Y-%m-%d %H:%M:%S").to_string();
        let bucket_expr = ch_bucket_expr(range);
        let bucket_sql = format!(
            "SELECT toString({bucket_expr}) AS bucket, \
                    sum(ifNull(cost_usd, 0)) AS cost \
               FROM gateway_usage FINAL \
             PREWHERE created_at >= parseDateTimeBestEffort(?){scope_sql} \
              GROUP BY bucket ORDER BY bucket ASC"
        );
        let rows: Vec<CostBucketCh> = scope
            .bind(ch.query(&bucket_sql).bind(&window_start_str))
            .fetch_all::<CostBucketCh>()
            .await
            .map_err(ch_read_failed("cost_stats buckets"))?;
        let lookup: std::collections::HashMap<i64, Decimal> = rows
            .into_iter()
            .filter_map(|b| {
                chrono::NaiveDateTime::parse_from_str(&b.bucket, "%Y-%m-%d %H:%M:%S")
                    .ok()
                    .map(|ndt| (ndt.and_utc().timestamp(), decode_i128(b.cost)))
            })
            .collect();
        range
            .bucket_starts(now)
            .into_iter()
            .map(|t| CostBucket(lookup.get(&t.timestamp()).copied().unwrap_or(Decimal::ZERO)))
            .collect()
    };

    let prev_total_cost: Option<Decimal> = if q.compare.unwrap_or(false) {
        if empty_scope {
            Some(Decimal::ZERO)
        } else {
            let ch = ch_client(&state)?;
            let (prev_start, prev_end) = range.prev_window(now);
            let prev_start_str = prev_start.format("%Y-%m-%d %H:%M:%S").to_string();
            let prev_end_str = prev_end.format("%Y-%m-%d %H:%M:%S").to_string();
            #[derive(clickhouse::Row, Deserialize)]
            struct PrevCost {
                cost: i128,
            }
            let prev_sql = format!(
                "SELECT sum(ifNull(cost_usd, 0)) AS cost FROM gateway_usage FINAL \
                 PREWHERE created_at >= parseDateTimeBestEffort(?) \
                    AND created_at <  parseDateTimeBestEffort(?){scope_sql}"
            );
            let prev = scope
                .bind(
                    ch.query(&prev_sql)
                        .bind(&prev_start_str)
                        .bind(&prev_end_str),
                )
                .fetch_one::<PrevCost>()
                .await
                .map_err(ch_read_failed("cost_stats previous window"))?;
            Some(decode_i128(prev.cost))
        }
    } else {
        None
    };

    Ok(Json(CostStats {
        total_cost: total_decimal,
        budget_usage_pct,
        cost_buckets,
        range: range_label(range).into(),
        total_cost_mtd: total_mtd_decimal,
        prev_total_cost,
    }))
}

/// A single row in the multi-dimension cost breakdown response.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CostItem {
    /// Dimension name → display value for each requested `group_by` dimension.
    pub dimensions: std::collections::HashMap<String, String>,
    /// 维度原始标识（如 `api_key` 对应的真实 UUID、`model`/`provider` 精确值），供前端无损点击下钻。
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub dimension_ids: std::collections::HashMap<String, String>,
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    #[schema(value_type = String)]
    #[serde(with = "rust_decimal::serde::str")]
    pub total_cost: Decimal,
}

/// Aggregate totals across all groups.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CostTotals {
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    #[schema(value_type = String)]
    #[serde(with = "rust_decimal::serde::str")]
    pub total_cost: Decimal,
}

/// Top-level cost breakdown response.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CostBreakdown {
    pub items: Vec<CostItem>,
    pub total: CostTotals,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CostGroupBy {
    Model,
    User,
    ApiKey,
    CostCenter,
    Provider,
}

impl CostGroupBy {
    fn parse_single(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "model" => Some(Self::Model),
            "user" => Some(Self::User),
            "api_key" | "apikey" => Some(Self::ApiKey),
            "cost_center" | "costcenter" => Some(Self::CostCenter),
            "provider" => Some(Self::Provider),
            _ => None,
        }
    }

    /// Parse a comma-separated list of dimensions.
    ///
    /// Returns `Err` with a message for invalid dimension names or if
    /// more than 3 dimensions are requested. An empty / missing value
    /// defaults to `[Model]`.
    fn parse_multi(s: Option<&str>) -> Result<Vec<Self>, String> {
        let raw = s.unwrap_or("").trim();
        if raw.is_empty() {
            return Ok(vec![Self::Model]);
        }
        let mut dims = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for part in raw.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            match Self::parse_single(part) {
                Some(dim) => {
                    if seen.insert(dim) {
                        dims.push(dim);
                    }
                }
                None => {
                    return Err(format!(
                        "unknown group_by dimension: `{part}`. \
                         Valid values: model, user, api_key, cost_center, provider"
                    ));
                }
            }
        }
        if dims.is_empty() {
            return Ok(vec![Self::Model]);
        }
        if dims.len() > 3 {
            return Err("at most 3 group_by dimensions are allowed".into());
        }
        Ok(dims)
    }

    /// ClickHouse expression that produces this dimension's raw value
    /// from a `gateway_logs` row. For `CostCenter` we carry the
    /// `api_key_id` through CH and remap it to the cost-center label
    /// in Rust — cost_center lives on `api_keys` and isn't snapshotted.
    fn ch_expr(self) -> &'static str {
        match self {
            Self::Model => "ifNull(model_id, '(none)')",
            Self::User => "ifNull(user_id, '(none)')",
            // 按轮换透明的 api_key_lineage_id 分组（早期无 lineage 的老行回退到 api_key_id），
            // 后续在 Rust 层反查 PG 转换为「密钥名 (前缀…)」可读标签。
            Self::ApiKey => "ifNull(api_key_lineage_id, ifNull(api_key_id, ''))",
            // Raw api_key_id placeholder — the Rust post-pass
            // rewrites this into the cost_center label (or
            // '(untagged)' when no label is set).
            Self::CostCenter => "ifNull(api_key_id, '')",
            // `gateway_logs.provider` is already the snapshotted
            // provider name. We pick that directly instead of
            // joining back to `providers.display_name` because the
            // snapshot survives provider soft-delete.
            Self::Provider => "ifNull(provider, '(none)')",
        }
    }

    /// Human-readable dimension key used in the `dimensions` map.
    fn key(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::User => "user",
            Self::ApiKey => "api_key",
            Self::CostCenter => "cost_center",
            Self::Provider => "provider",
        }
    }
}

#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
pub struct CostsQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// Comma-separated dimensions: `model` (default), `user`, `api_key`,
    /// `cost_center`, `provider`. Up to 3.
    /// Example: `group_by=api_key,model`.
    pub group_by: Option<String>,
    /// `json` (default) | `csv` — when `csv`, response is a text/csv
    /// download instead of JSON.
    pub format: Option<String>,
    /// Optional range filter: `24h` | `7d` | `30d` | `mtd` (default).
    /// MTD is what the Costs page has always shown.
    pub range: Option<String>,
    /// Narrow rows to a specific team (only members visible to the
    /// caller are kept; cross-team requests collapse to empty).
    pub team_id: Option<uuid::Uuid>,
    /// 按指定 API 密钥筛选（轮换透明，聚合同一 lineage_id 下全部代次）。
    pub api_key_id: Option<uuid::Uuid>,
    /// 按指定模型 ID 精确筛选。
    pub model: Option<String>,
    /// 按指定供应商名称精确筛选。
    pub provider: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/analytics/costs",
    tag = "Analytics",
    params(CostsQuery),
    responses(
        (status = 200, description = "Cost breakdown grouped by the requested dimensions", body = CostBreakdown),
        (status = 400, description = "Invalid group_by dimension"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    ),
    security(("bearer_token" = []))
)]
pub async fn get_costs(
    auth_user: AuthUser,
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<CostsQuery>,
) -> Result<axum::response::Response, AppError> {
    use axum::response::IntoResponse;
    let (limit, offset) =
        super::clickhouse_util::clamp_pagination(params.limit, params.offset, 200);

    let dims =
        CostGroupBy::parse_multi(params.group_by.as_deref()).map_err(AppError::BadRequest)?;

    // Range: default = month-to-date (the page's original semantics).
    let now = chrono::Utc::now();
    let window_start = resolve_analytics_window_start(params.range.as_deref(), "mtd", now);
    let user_filter = analytics_user_id_filter(&auth_user, &state.db, params.team_id).await?;
    let key_filter = resolve_api_key_filter(&state.db, params.api_key_id).await?;
    if matches!(user_filter, Some(ref v) if v.is_empty()) {
        return Ok(Json(CostBreakdown {
            items: Vec::new(),
            total: CostTotals {
                request_count: 0,
                input_tokens: 0,
                output_tokens: 0,
                total_cost: Decimal::ZERO,
            },
        })
        .into_response());
    }

    // When CostCenter is in the dim list we fetch more raw rows
    // than the user's LIMIT asks for, because the per-api_key_id
    // grouping may collapse into fewer cost_center rows after
    // enrichment. Cap the over-fetch at 10k — enough for realistic
    // breakdowns, protects against pathological queries.
    let need_cost_center_remap = dims.contains(&CostGroupBy::CostCenter);
    let ch_fetch_limit = if need_cost_center_remap {
        (limit + offset).min(10_000)
    } else {
        limit + offset
    };

    let ch = ch_client(&state)?;
    let window_start_str = window_start.format("%Y-%m-%d %H:%M:%S").to_string();

    // The clickhouse crate needs a concrete Row-deriving struct for
    // every fetch_all, but `dims` has a variable column count
    // (1..=3). Rather than reach for JSONEachRow, we always emit
    // three dimension slots; unused ones evaluate to an empty
    // string literal. GROUP BY always includes all three — grouping
    // by a constant is a no-op — and the Rust pass reads only the
    // dims actually requested. This keeps the Row struct fixed.
    let d1_expr = dims.first().map(|d| d.ch_expr()).unwrap_or("''");
    let d2_expr = dims.get(1).map(|d| d.ch_expr()).unwrap_or("''");
    let d3_expr = dims.get(2).map(|d| d.ch_expr()).unwrap_or("''");

    #[derive(clickhouse::Row, Deserialize)]
    struct CostBreakdownRow {
        dim1: String,
        dim2: String,
        dim3: String,
        request_count: u64,
        input_tokens: u64,
        output_tokens: u64,
        // Raw widened sum from CH (Decimal(38, 10)). Decoded via
        // cost_decimal::decode_i128 once per row below.
        total_cost: i128,
    }

    let scope = ScopeSql {
        user_ids: user_filter.as_deref(),
        api_key: key_filter.as_ref(),
        model: normalize_filter(params.model.as_deref()),
        provider: normalize_filter(params.provider.as_deref()),
    };
    let scope_sql = scope.sql_fragment();
    let sql = format!(
        "SELECT \
            {d1_expr} AS dim1, \
            {d2_expr} AS dim2, \
            {d3_expr} AS dim3, \
            toUInt64(count()) AS request_count, \
            toUInt64(sum(ifNull(input_tokens, 0))) AS input_tokens, \
            toUInt64(sum(ifNull(output_tokens, 0))) AS output_tokens, \
            sum(ifNull(cost_usd, 0)) AS total_cost \
         FROM gateway_usage FINAL \
         PREWHERE created_at >= parseDateTimeBestEffort(?){scope_sql} \
         GROUP BY dim1, dim2, dim3 \
         ORDER BY total_cost DESC \
         LIMIT ?"
    );
    let ch_rows: Vec<CostBreakdownRow> = scope
        .bind(ch.query(&sql).bind(&window_start_str))
        .bind(ch_fetch_limit)
        .fetch_all::<CostBreakdownRow>()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("get_costs CH: {e}")))?;

    // Stage 1 — rebuild `dim_values` using only the dims the user
    // asked for, picking from the fixed dim1/dim2/dim3 slots.
    struct RawItem {
        dim_values: Vec<String>,
        request_count: i64,
        input_tokens: i64,
        output_tokens: i64,
        total_cost: Decimal,
    }
    let raw_items: Vec<RawItem> = ch_rows
        .into_iter()
        .map(|r| {
            let slot_values = [r.dim1, r.dim2, r.dim3];
            let dim_values: Vec<String> = (0..dims.len()).map(|i| slot_values[i].clone()).collect();
            RawItem {
                dim_values,
                request_count: r.request_count as i64,
                input_tokens: r.input_tokens as i64,
                output_tokens: r.output_tokens as i64,
                total_cost: decode_i128(r.total_cost),
            }
        })
        .collect();

    // Stage 2 — resolve api_key_id → cost_center if needed.
    let key_to_center: std::collections::HashMap<uuid::Uuid, String> = if need_cost_center_remap {
        let cc_idx = dims
            .iter()
            .position(|d| *d == CostGroupBy::CostCenter)
            .expect("cost_center dim present");
        let key_ids: Vec<uuid::Uuid> = raw_items
            .iter()
            .filter_map(|it| uuid::Uuid::parse_str(&it.dim_values[cc_idx]).ok())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if key_ids.is_empty() {
            std::collections::HashMap::new()
        } else {
            let rows = repo::cost_centers_of_keys(&state.db, &key_ids).await?;
            rows.into_iter()
                .filter_map(|(id, cc)| cc.map(|c| (id, c)))
                .collect()
        }
    } else {
        std::collections::HashMap::new()
    };

    // Stage 3 — remap raw dim values (cost_center only) and re-aggregate.
    // A single cost_center may absorb multiple api_keys' contributions;
    // totals stay correct because we sum request_count/tokens/cost.
    let cc_idx_opt = dims.iter().position(|d| *d == CostGroupBy::CostCenter);
    type Totals = (i64, i64, i64, Decimal);
    let mut grouped: std::collections::BTreeMap<Vec<String>, Totals> =
        std::collections::BTreeMap::new();
    for it in raw_items {
        let mut dim_values = it.dim_values;
        if let Some(cc_idx) = cc_idx_opt {
            let cc_label = uuid::Uuid::parse_str(&dim_values[cc_idx])
                .ok()
                .and_then(|id| key_to_center.get(&id).cloned())
                .unwrap_or_else(|| "(untagged)".to_string());
            dim_values[cc_idx] = cc_label;
        }
        let entry = grouped
            .entry(dim_values)
            .or_insert((0, 0, 0, Decimal::ZERO));
        entry.0 += it.request_count;
        entry.1 += it.input_tokens;
        entry.2 += it.output_tokens;
        entry.3 += it.total_cost;
    }

    // Sort by total_cost DESC, apply offset+limit.
    let mut ordered: Vec<(Vec<String>, Totals)> = grouped.into_iter().collect();
    ordered.sort_by_key(|b| std::cmp::Reverse(b.1.3));
    let paged: Vec<(Vec<String>, Totals)> = ordered
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();

    let mut total_req: i64 = 0;
    let mut total_in: i64 = 0;
    let mut total_out: i64 = 0;
    let mut total_cost_sum: Decimal = Decimal::ZERO;
    // A user dimension groups by `user_id`, which is a UUID — useless
    // to whoever reads the report. Resolve to email here rather than in
    // the console so the CSV export and any API client get the same
    // readable value, and so a caller without `users:read` isn't
    // required to look them up itself.
    let user_idx = dims.iter().position(|d| *d == CostGroupBy::User);
    let user_labels: std::collections::HashMap<String, String> = match user_idx {
        None => std::collections::HashMap::new(),
        Some(idx) => {
            let ids: Vec<uuid::Uuid> = paged
                .iter()
                .filter_map(|(dim_values, _)| uuid::Uuid::parse_str(&dim_values[idx]).ok())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            if ids.is_empty() {
                std::collections::HashMap::new()
            } else {
                let rows = repo::emails_of_users(&state.db, &ids).await?;
                rows.into_iter()
                    .map(|(id, email)| (id.to_string(), email))
                    .collect()
            }
        }
    };

    let api_key_idx = dims.iter().position(|d| *d == CostGroupBy::ApiKey);
    let api_key_labels: std::collections::HashMap<String, String> = match api_key_idx {
        None => std::collections::HashMap::new(),
        Some(idx) => {
            let ids: Vec<uuid::Uuid> = paged
                .iter()
                .filter_map(|(dim_values, _)| uuid::Uuid::parse_str(&dim_values[idx]).ok())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            if ids.is_empty() {
                std::collections::HashMap::new()
            } else {
                let rows = repo::key_labels_by_ids_or_lineages(&state.db, &ids).await?;
                let mut map = std::collections::HashMap::new();
                for (id, lineage_id, name, key_prefix) in rows {
                    let label = format_api_key_label(&name, &key_prefix);
                    map.entry(lineage_id.to_string())
                        .or_insert_with(|| label.clone());
                    map.entry(id.to_string()).or_insert(label);
                }
                map
            }
        }
    };

    let items: Vec<CostItem> = paged
        .into_iter()
        .map(|(dim_values, (req, in_tok, out_tok, cost))| {
            total_req += req;
            total_in += in_tok;
            total_out += out_tok;
            total_cost_sum += cost;
            let mut dimensions = std::collections::HashMap::new();
            let mut dimension_ids = std::collections::HashMap::new();
            for (i, (d, raw_v)) in dims.iter().zip(dim_values).enumerate() {
                // 记录可用于精准下钻的原始维度值，排除空值与占位标记。
                match d {
                    CostGroupBy::ApiKey => {
                        if uuid::Uuid::parse_str(&raw_v).is_ok() {
                            dimension_ids.insert(d.key().to_string(), raw_v.clone());
                        }
                    }
                    CostGroupBy::Model | CostGroupBy::Provider | CostGroupBy::User => {
                        if !raw_v.is_empty() && raw_v != "(none)" {
                            dimension_ids.insert(d.key().to_string(), raw_v.clone());
                        }
                    }
                    CostGroupBy::CostCenter => {}
                }
                // A user or API key that has since been deleted keeps their spend in
                // the report — fall back to the id rather than dropping the row.
                let v = if Some(i) == user_idx {
                    user_labels.get(&raw_v).cloned().unwrap_or(raw_v)
                } else if Some(i) == api_key_idx {
                    if raw_v.is_empty() {
                        "(none)".to_string()
                    } else {
                        api_key_labels.get(&raw_v).cloned().unwrap_or(raw_v)
                    }
                } else {
                    raw_v
                };
                dimensions.insert(d.key().to_string(), v);
            }
            CostItem {
                dimensions,
                dimension_ids,
                request_count: req,
                input_tokens: in_tok,
                output_tokens: out_tok,
                total_cost: cost,
            }
        })
        .collect();

    let breakdown = CostBreakdown {
        items,
        total: CostTotals {
            request_count: total_req,
            input_tokens: total_in,
            output_tokens: total_out,
            total_cost: total_cost_sum,
        },
    };

    // CSV export for spreadsheet / finance handoff.
    if params.format.as_deref() == Some("csv") {
        let body = build_costs_csv(&dims, &breakdown);
        let filename = format!(
            "costs_{}_{}.csv",
            window_start.format("%Y%m%d"),
            now.format("%Y%m%d"),
        );
        return Ok((
            axum::http::StatusCode::OK,
            [
                (axum::http::header::CONTENT_TYPE, COSTS_CSV_CONTENT_TYPE),
                (
                    axum::http::header::CONTENT_DISPOSITION,
                    &format!("attachment; filename=\"{filename}\""),
                ),
            ],
            body,
        )
            .into_response());
    }

    Ok(Json(breakdown).into_response())
}

/// Quote-and-escape a field for RFC4180-ish CSV output. We wrap every
/// field in quotes to avoid ambiguity with commas / newlines inside tags.
fn csv_escape(s: &str) -> String {
    let escaped = s.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

/// Build the CSV body for the costs export.
///
/// Layout: a UTF-8 BOM (`\u{FEFF}`) prefix so Excel on macOS / Windows
/// decodes CJK + emoji correctly when accountants double-click the
/// download (Excel's CSV importer assumes the local ANSI codepage
/// unless the BOM is present). Followed by the dimension headers
/// (`model`, `user`, `cost_center`, `provider` — whichever the caller
/// asked for), then `request_count,input_tokens,output_tokens,total_cost_usd`.
///
/// `total_cost_usd` is emitted as a plain Decimal string with full
/// precision (no `$` prefix, no rounding). The `_usd` suffix names the
/// unit explicitly; keeping it numeric means `=SUM(...)` works without
/// massaging.
///
/// Content-Type for the costs CSV response. `charset=utf-8` paired
/// with the in-body BOM tells Excel to read this as UTF-8 instead of
/// falling back to the local codepage.
const COSTS_CSV_CONTENT_TYPE: &str = "text/csv; charset=utf-8";

fn build_costs_csv(dims: &[CostGroupBy], breakdown: &CostBreakdown) -> String {
    use std::fmt::Write;
    let mut body = String::new();
    // UTF-8 BOM.
    body.push('\u{FEFF}');
    let dim_headers: String = dims.iter().map(|d| d.key()).collect::<Vec<_>>().join(",");
    let _ = writeln!(
        &mut body,
        "{dim_headers},request_count,input_tokens,output_tokens,total_cost_usd",
    );
    for item in &breakdown.items {
        let dim_vals: String = dims
            .iter()
            .map(|d| {
                csv_escape(
                    item.dimensions
                        .get(d.key())
                        .map(|s| s.as_str())
                        .unwrap_or(""),
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let _ = writeln!(
            &mut body,
            "{},{},{},{},{}",
            dim_vals, item.request_count, item.input_tokens, item.output_tokens, item.total_cost,
        );
    }
    body
}

#[cfg(test)]
mod helper_tests {
    use super::*;

    #[test]
    fn cost_group_by_parses_single_known() {
        let dims = CostGroupBy::parse_multi(None).unwrap();
        assert_eq!(dims, vec![CostGroupBy::Model]);
        assert_eq!(
            CostGroupBy::parse_multi(Some("model")).unwrap(),
            vec![CostGroupBy::Model]
        );
        assert_eq!(
            CostGroupBy::parse_multi(Some("user")).unwrap(),
            vec![CostGroupBy::User]
        );
        assert_eq!(
            CostGroupBy::parse_multi(Some("provider")).unwrap(),
            vec![CostGroupBy::Provider]
        );
        assert_eq!(
            CostGroupBy::parse_multi(Some("cost_center")).unwrap(),
            vec![CostGroupBy::CostCenter]
        );
        assert_eq!(
            CostGroupBy::parse_multi(Some("costcenter")).unwrap(),
            vec![CostGroupBy::CostCenter]
        );
        assert_eq!(
            CostGroupBy::parse_multi(Some("USER")).unwrap(),
            vec![CostGroupBy::User]
        );
        assert_eq!(
            CostGroupBy::parse_multi(Some("api_key")).unwrap(),
            vec![CostGroupBy::ApiKey]
        );
        assert_eq!(
            CostGroupBy::parse_multi(Some("apikey")).unwrap(),
            vec![CostGroupBy::ApiKey]
        );
    }

    #[test]
    fn scope_sql_combines_user_and_api_key_filters() {
        let user_ids = vec!["u1".to_string()];
        let kf_lineage = ApiKeyFilter {
            column: "api_key_lineage_id",
            value: "lin-1".to_string(),
            lineage_id: Some(uuid::Uuid::nil()),
        };
        let kf_raw = ApiKeyFilter {
            column: "api_key_id",
            value: "key-1".to_string(),
            lineage_id: None,
        };
        assert_eq!(
            ScopeSql {
                user_ids: None,
                api_key: None,
                model: None,
                provider: None,
            }
            .sql_fragment(),
            ""
        );
        assert_eq!(
            ScopeSql {
                user_ids: Some(&user_ids),
                api_key: None,
                model: None,
                provider: None,
            }
            .sql_fragment(),
            " AND has(?, user_id)"
        );
        assert_eq!(
            ScopeSql {
                user_ids: None,
                api_key: Some(&kf_lineage),
                model: None,
                provider: None,
            }
            .sql_fragment(),
            " AND api_key_lineage_id = ?"
        );
        assert_eq!(
            ScopeSql {
                user_ids: Some(&user_ids),
                api_key: Some(&kf_raw),
                model: Some("gpt-5"),
                provider: Some("openai"),
            }
            .sql_fragment(),
            " AND has(?, user_id) AND api_key_id = ? AND model_id = ? AND provider = ?"
        );
    }

    #[test]
    fn normalize_filter_trims_and_ignores_blank() {
        assert_eq!(normalize_filter(None), None);
        assert_eq!(normalize_filter(Some("")), None);
        assert_eq!(normalize_filter(Some("   ")), None);
        assert_eq!(normalize_filter(Some(" gpt-5 ")), Some("gpt-5"));
    }

    #[test]
    fn cost_item_omits_empty_dimension_ids_and_keeps_populated() {
        let mut dimensions = std::collections::HashMap::new();
        dimensions.insert("api_key".to_string(), "codex (tw-a91f…)".to_string());
        let empty_item = CostItem {
            dimensions: dimensions.clone(),
            dimension_ids: std::collections::HashMap::new(),
            request_count: 1,
            input_tokens: 10,
            output_tokens: 20,
            total_cost: Decimal::ZERO,
        };
        let empty_json = serde_json::to_string(&empty_item).expect("serializes");
        assert!(!empty_json.contains("dimension_ids"));

        let mut dimension_ids = std::collections::HashMap::new();
        dimension_ids.insert("api_key".to_string(), uuid::Uuid::nil().to_string());
        let full_item = CostItem {
            dimensions,
            dimension_ids,
            request_count: 1,
            input_tokens: 10,
            output_tokens: 20,
            total_cost: Decimal::ZERO,
        };
        let val = serde_json::to_value(&full_item).expect("serializes");
        assert_eq!(
            val["dimension_ids"]["api_key"],
            serde_json::json!(uuid::Uuid::nil().to_string())
        );
    }

    #[test]
    fn api_key_usage_summary_serializes_cost_as_string() {
        use rust_decimal::prelude::FromStr;
        let summary = ApiKeyUsageSummary {
            api_key_id: uuid::Uuid::nil().to_string(),
            request_count: 42,
            total_tokens: 120_000,
            total_cost: Decimal::from_str("1.2345").unwrap(),
        };
        let val = serde_json::to_value(&summary).expect("serializes");
        assert_eq!(val["total_cost"], serde_json::json!("1.2345"));
        assert_eq!(val["request_count"], serde_json::json!(42));
        assert_eq!(val["total_tokens"], serde_json::json!(120_000));
    }

    #[test]
    fn format_api_key_label_handles_variants() {
        assert_eq!(format_api_key_label("codex", "tw-a91f"), "codex (tw-a91f…)");
        assert_eq!(format_api_key_label("codex", ""), "codex");
        assert_eq!(format_api_key_label("", "tw-a91f"), "tw-a91f…");
        assert_eq!(format_api_key_label("  ", "  "), "(none)");
    }

    #[test]
    fn cost_group_by_multi_dimensions() {
        let dims = CostGroupBy::parse_multi(Some("model,provider")).unwrap();
        assert_eq!(dims, vec![CostGroupBy::Model, CostGroupBy::Provider]);

        let dims = CostGroupBy::parse_multi(Some("user, cost_center, model")).unwrap();
        assert_eq!(
            dims,
            vec![
                CostGroupBy::User,
                CostGroupBy::CostCenter,
                CostGroupBy::Model
            ]
        );
    }

    #[test]
    fn cost_group_by_deduplicates() {
        let dims = CostGroupBy::parse_multi(Some("model,model,provider")).unwrap();
        assert_eq!(dims, vec![CostGroupBy::Model, CostGroupBy::Provider]);
    }

    #[test]
    fn cost_group_by_rejects_unknown() {
        let err = CostGroupBy::parse_multi(Some("garbage")).unwrap_err();
        assert!(err.contains("unknown group_by dimension"));
    }

    #[test]
    fn cost_group_by_rejects_more_than_3() {
        let err = CostGroupBy::parse_multi(Some("model,user,provider,cost_center")).unwrap_err();
        assert!(err.contains("at most 3"));
    }

    #[test]
    fn cost_group_by_empty_defaults_to_model() {
        assert_eq!(
            CostGroupBy::parse_multi(Some("")).unwrap(),
            vec![CostGroupBy::Model]
        );
    }

    #[test]
    fn csv_escape_wraps_simple_fields_in_quotes() {
        assert_eq!(csv_escape("hello"), "\"hello\"");
        assert_eq!(csv_escape(""), "\"\"");
    }

    #[test]
    fn csv_escape_doubles_embedded_quotes() {
        // RFC 4180: a literal `"` inside a quoted field becomes `""`.
        assert_eq!(csv_escape(r#"a"b"#), r#""a""b""#);
        assert_eq!(csv_escape("\"quoted\""), "\"\"\"quoted\"\"\"");
    }

    #[test]
    fn csv_escape_keeps_commas_and_newlines_safe() {
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        assert_eq!(csv_escape("line1\nline2"), "\"line1\nline2\"");
    }

    /// CostStats serializes Decimal fields as JSON strings (not
    /// numbers) so the JS side can feed them straight into decimal.js
    /// without round-tripping through f64. The Costs page relies on
    /// `total_cost` (period-scoped) and `prev_total_cost` (prior
    /// equal-length window) to render the period card + delta badge —
    /// regressions here silently break that UI.
    #[test]
    fn cost_stats_serializes_decimal_fields_as_strings() {
        use rust_decimal::prelude::FromStr;
        let stats = CostStats {
            total_cost: Decimal::from_str("12.3456789012").unwrap(),
            budget_usage_pct: Some(42.5),
            cost_buckets: vec![CostBucket(Decimal::from_str("1.0").unwrap())],
            range: "7d".into(),
            total_cost_mtd: Decimal::from_str("100.0000000001").unwrap(),
            prev_total_cost: Some(Decimal::from_str("8.0000000000").unwrap()),
        };
        let v: serde_json::Value = serde_json::to_value(&stats).expect("serializes");
        // Every money field is a string — never a JSON number.
        assert_eq!(v["total_cost"], serde_json::json!("12.3456789012"));
        assert_eq!(v["total_cost_mtd"], serde_json::json!("100.0000000001"));
        assert_eq!(v["prev_total_cost"], serde_json::json!("8.0000000000"));
        // Per-bucket cost is a string too (transparent newtype on Decimal).
        assert_eq!(v["cost_buckets"], serde_json::json!(["1.0"]));
        // Budget percentage stays a number — it's a ratio, not money.
        assert!(v["budget_usage_pct"].is_number());
        assert_eq!(v["range"], serde_json::json!("7d"));
    }

    /// The costs CSV export feeds finance / accounting workflows that
    /// open the file in Excel. Three guarantees keep the workflow
    /// painless:
    ///
    /// 1. UTF-8 BOM prefix — without it, Excel on macOS / Windows
    ///    guesses the local ANSI codepage and CJK / emoji become
    ///    mojibake (乱码).
    /// 2. The cost column is named `total_cost_usd`, making the unit
    ///    explicit (the period is already documented in the
    ///    filename).
    /// 3. The cost value is a plain Decimal string — no `$` prefix —
    ///    so `=SUM(...)` works without massaging. Full precision is
    ///    preserved (no rounding to 2dp).
    #[test]
    fn build_costs_csv_has_bom_and_usd_header_and_plain_decimal() {
        use rust_decimal::prelude::FromStr;
        let mut dimensions = std::collections::HashMap::new();
        dimensions.insert("model".to_string(), "gpt-4o".to_string());
        let breakdown = CostBreakdown {
            items: vec![CostItem {
                dimensions,
                dimension_ids: std::collections::HashMap::new(),
                request_count: 42,
                input_tokens: 1000,
                output_tokens: 2000,
                total_cost: Decimal::from_str("123.4567890123").unwrap(),
            }],
            total: CostTotals {
                request_count: 42,
                input_tokens: 1000,
                output_tokens: 2000,
                total_cost: Decimal::from_str("123.4567890123").unwrap(),
            },
        };

        let csv = build_costs_csv(&[CostGroupBy::Model], &breakdown);

        // (1) UTF-8 BOM is the first scalar value.
        assert!(
            csv.starts_with('\u{FEFF}'),
            "CSV body must begin with a UTF-8 BOM so Excel decodes CJK/emoji correctly, got: {:?}",
            csv.chars().take(4).collect::<String>(),
        );
        // BOM is U+FEFF = EF BB BF in UTF-8.
        assert_eq!(
            &csv.as_bytes()[..3],
            b"\xEF\xBB\xBF",
            "first three bytes must be the UTF-8 BOM",
        );

        // (2) Header row uses `total_cost_usd`, not `total_cost`. Strip the BOM
        // before splitting so the first column isn't masked by U+FEFF.
        let after_bom = csv.strip_prefix('\u{FEFF}').expect("BOM checked above");
        let header_line = after_bom.lines().next().expect("at least a header line");
        assert_eq!(
            header_line,
            "model,request_count,input_tokens,output_tokens,total_cost_usd",
        );
        assert!(
            !header_line.contains("total_cost,") && !header_line.ends_with("total_cost"),
            "the bare `total_cost` header is gone — only `total_cost_usd` should remain: {header_line}",
        );

        // (3) Cost value is a plain Decimal — no `$` prefix, full precision.
        let row_line = after_bom.lines().nth(1).expect("one data row");
        assert!(
            row_line.ends_with(",123.4567890123"),
            "row must end with the unprefixed Decimal at full precision, got: {row_line}",
        );
        assert!(
            !row_line.contains('$'),
            "no currency symbol — `$` breaks =SUM() in Excel, got: {row_line}",
        );
    }

    /// `text/csv; charset=utf-8` must be declared in the Content-Type so
    /// downstream HTTP clients (and Excel's `Get Data → From Web`)
    /// pick UTF-8 decoding instead of falling back to the local
    /// codepage. Pins the [`COSTS_CSV_CONTENT_TYPE`] const that
    /// `get_costs` actually emits, so a future refactor that swaps the
    /// literal breaks this test rather than silently regressing.
    #[test]
    fn costs_csv_content_type_declares_utf8_charset() {
        assert!(
            COSTS_CSV_CONTENT_TYPE.contains("charset=utf-8"),
            "Content-Type must declare charset=utf-8: {COSTS_CSV_CONTENT_TYPE}",
        );
        assert!(
            COSTS_CSV_CONTENT_TYPE.starts_with("text/csv"),
            "Content-Type must be text/csv: {COSTS_CSV_CONTENT_TYPE}",
        );
    }

    /// When `compare=false` the handler emits `prev_total_cost: None`,
    /// which must drop the field entirely (rather than emit
    /// `prev_total_cost: null`). The frontend treats "missing" as
    /// "hide the delta badge" via `prev_total_cost != null`.
    #[test]
    fn cost_stats_omits_prev_when_not_compared() {
        let stats = CostStats {
            total_cost: Decimal::ZERO,
            budget_usage_pct: None,
            cost_buckets: vec![],
            range: "24h".into(),
            total_cost_mtd: Decimal::ZERO,
            prev_total_cost: None,
        };
        let s = serde_json::to_string(&stats).expect("serializes");
        assert!(
            !s.contains("prev_total_cost"),
            "prev_total_cost must be skipped when None, got: {s}"
        );
    }
}
