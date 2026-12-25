//! One bounded ClickHouse scan for the comparison period, charts and CSV.
//! The dashboard and prior public analytics endpoints keep their wire formats.
use super::*;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub struct StatisticsQuery {
    /// Unix seconds, inclusive start and exclusive end. At most 90 days.
    pub from: i64,
    pub to: i64,
    pub interval: String,
    pub group_by: String,
    pub team_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    pub api_key_id: Option<Uuid>,
    pub model: Option<String>,
    pub provider: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct StatisticsRow {
    /// Zero is the preceding equal-length period, combined into one row.
    pub bucket: i64,
    pub ids: Vec<String>,
    pub labels: Vec<String>,
    pub requests: u64,
    pub success: u64,
    pub throttled: u64,
    pub cancelled: u64,
    pub input: u64,
    pub output: u64,
    pub read: u64,
    pub written: u64,
    pub cost: String,
    pub unpriced: u64,
    pub latency: u64,
    pub timed: u64,
    pub fast: u64,
    pub slow: u64,
}

#[derive(clickhouse::Row, Deserialize)]
struct Aggregate {
    bucket: i64,
    dim1: String,
    dim2: String,
    requests: u64,
    success: u64,
    throttled: u64,
    cancelled: u64,
    input: u64,
    output: u64,
    read: u64,
    written: u64,
    cost: i128,
    unpriced: u64,
    latency: u64,
    timed: u64,
    fast: u64,
    slow: u64,
}

const MAX_BUCKETS: usize = 25000;
fn query_sql(params: &StatisticsQuery, scope_sql: &str) -> Result<String, AppError> {
    let from = params.from;
    if from < 86400
        || params.to <= from
        || params.to - from > 90 * 86400
        || params.to > 4_102_444_800
    {
        return Err(AppError::BadRequest(
            "Choose a valid period of at most 90 days".into(),
        ));
    }
    let step = match params.interval.as_str() {
        "hour" => 3600,
        "day" => 86400,
        _ => return Err(AppError::BadRequest("Expected hour or day".into())),
    };
    let dims: Vec<_> = params.group_by.split(',').collect();
    if dims.len() > 2 || (dims.len() == 2 && dims[0] == dims[1]) {
        return Err(AppError::BadRequest(
            "Choose one or two distinct dimensions".into(),
        ));
    }
    let dimension = |name: &str| -> Result<&'static str, AppError> {
        if name == "team" {
            return Ok(CostGroupBy::User.ch_expr());
        }
        CostGroupBy::parse_single(name)
            .filter(|d| d.key() == name)
            .map(|d| d.ch_expr())
            .ok_or_else(|| AppError::BadRequest("Unknown dimension".into()))
    };
    let first = dimension(dims[0])?;
    let second = dims
        .get(1)
        .map(|d| dimension(d))
        .transpose()?
        .unwrap_or("''");
    // SQL identifiers come exclusively from the dimension whitelist. Use
    // half-open UTC windows, including partial buckets at either edge.
    Ok(format!(
        r#"
    WITH toInt64(toUnixTimestamp(created_at)) AS stamp, stamp >= {from} AS current_period
    SELECT
       if(current_period, intDiv(stamp,{step}) * {step}, toInt64(0)) AS bucket,
       toString(if(current_period,{first},'')) AS dim1,
       toString(if(current_period,{second},'')) AS dim2,
       count() AS requests,
       countIf(status_code >= 200 AND status_code < 400) AS success,
       countIf(status_code = 429) AS throttled,
       countIf(status_code = 499) AS cancelled,
       toUInt64(sum(ifNull(input_tokens,0))) AS input,
       toUInt64(sum(ifNull(output_tokens,0))) AS output,
       sum(JSONExtractUInt(ifNull(detail,''),'cache_read_tokens')) AS read,
       sum(JSONExtractUInt(ifNull(detail,''),'cache_write_tokens')) AS written,
       sum(ifNull(cost_usd,0)) AS cost,
       countIf(isNull(cost_usd)) AS unpriced,
       toUInt64(sum(ifNull(latency_ms,0))) AS latency,
       count(latency_ms) AS timed,
       countIf(latency_ms < 1000) AS fast,
       countIf(latency_ms >= 5000) AS slow
    FROM gateway_usage FINAL
    PREWHERE created_at >= fromUnixTimestamp64Second(toInt64(?)) AND created_at < fromUnixTimestamp64Second(toInt64(?)) {scope_sql}
    GROUP BY bucket,dim1,dim2 ORDER BY bucket
    LIMIT {limit}"#,
        limit = MAX_BUCKETS + 1
    ))
}

type Labels = HashMap<String, (String, String)>;
async fn labels_for(
    state: &AppState,
    auth: &AuthUser,
    dim: &str,
    ids: Vec<Uuid>,
    team: Option<Uuid>,
) -> Result<Labels, AppError> {
    let mut labels = Labels::new();
    if ids.is_empty() {
        return Ok(labels);
    }
    match dim {
        "user" => {
            for (id, email) in repo::emails_of_users(&state.db, &ids).await? {
                labels.insert(id.to_string(), (id.to_string(), email));
            }
        }
        "api_key" => {
            for (id, lineage, name, prefix) in
                repo::key_labels_by_ids_or_lineages(&state.db, &ids).await?
            {
                let label = format_api_key_label(&name, &prefix);
                for key in [lineage, id] {
                    labels
                        .entry(key.to_string())
                        .or_insert_with(|| (id.to_string(), label.clone()));
                }
            }
        }
        "cost_center" => {
            for (id, center) in repo::cost_centers_of_keys(&state.db, &ids).await? {
                let label = center.unwrap_or_default();
                labels.insert(id.to_string(), (label.clone(), label));
            }
        }
        "team" => {
            // Multiple memberships form a single combination to avoid double billing.
            let allowed = auth
                .owned_team_scope_for_perm(&state.db, "teams:read")
                .await?
                .map(|s| s.into_iter().collect::<Vec<_>>());
            for (user, team_ids, names) in
                repo::statistics_teams(&state.db, &ids, auth.claims.sub, allowed.as_deref(), team)
                    .await?
            {
                labels.insert(user, (team_ids, names));
            }
        }
        _ => {}
    }
    Ok(labels)
}

#[utoipa::path(get,path="/api/analytics/statistics",tag="Analytics",params(StatisticsQuery),
    responses((status=200,description="Grouped gateway usage and comparison totals",body=Vec<StatisticsRow>),
    (status=400,description="Invalid range or excessive grouping"),(status=403,description="Forbidden")),
    security(("bearer_token"=[])))]
pub async fn statistics(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(params): Query<StatisticsQuery>,
) -> Result<Json<Vec<StatisticsRow>>, AppError> {
    auth.require_permission("analytics:read_own")?;
    let dims: Vec<_> = params.group_by.split(',').collect();
    if dims.contains(&"team") {
        auth.require_permission("teams:read")?;
    }
    let mut users = analytics_user_id_filter(&auth, &state.db, params.team_id).await?;
    if let Some(id) = params.user_id {
        let user = id.to_string();
        if users.as_ref().is_some_and(|set| !set.contains(&user)) {
            return Ok(Json(vec![]));
        }
        users = Some(vec![user]);
    }
    if users.as_ref().is_some_and(Vec::is_empty) {
        return Ok(Json(vec![]));
    }
    let key = resolve_api_key_filter(&state.db, params.api_key_id).await?;
    let scope = ScopeSql {
        user_ids: users.as_deref(),
        api_key: key.as_ref(),
        model: normalize_filter(params.model.as_deref()),
        provider: normalize_filter(params.provider.as_deref()),
    };
    let sql = query_sql(&params, &scope.sql_fragment())?;
    let previous = params.from - (params.to - params.from);
    let rows = scope
        .bind(
            ch_client(&state)?
                .query(&sql)
                .bind(previous)
                .bind(params.to),
        )
        .fetch_all::<Aggregate>()
        .await
        .map_err(ch_read_failed("analytics_statistics"))?;
    if rows.len() > MAX_BUCKETS {
        return Err(AppError::BadRequest(
            "Too many groups. Narrow the time range or filters.".into(),
        ));
    }
    let mut maps = Vec::new();
    for (index, dim) in dims.iter().enumerate() {
        let ids = rows
            .iter()
            .filter_map(|r| Uuid::parse_str(if index == 0 { &r.dim1 } else { &r.dim2 }).ok())
            .collect::<BTreeSet<_>>();
        maps.push(
            labels_for(
                &state,
                &auth,
                dim,
                ids.into_iter().collect(),
                params.team_id,
            )
            .await?,
        );
    }
    Ok(Json(
        rows.into_iter()
            .map(|r| {
                let (ids, labels) = [r.dim1, r.dim2]
                    .into_iter()
                    .zip(&maps)
                    .zip(&dims)
                    .map(|((id, map), dim)| {
                        map.get(&id).cloned().unwrap_or_else(|| match *dim {
                            "team" | "cost_center" => (String::new(), String::new()),
                            _ => (id.clone(), id),
                        })
                    })
                    .unzip();
                StatisticsRow {
                    bucket: r.bucket,
                    ids,
                    labels,
                    requests: r.requests,
                    success: r.success,
                    throttled: r.throttled,
                    cancelled: r.cancelled,
                    input: r.input,
                    output: r.output,
                    read: r.read,
                    written: r.written,
                    cost: decode_i128(r.cost).to_string(),
                    unpriced: r.unpriced,
                    latency: r.latency,
                    timed: r.timed,
                    fast: r.fast,
                    slow: r.slow,
                }
            })
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_and_whitelisted() {
        let mut q = StatisticsQuery {
            from: 1_700_000_000,
            to: 1_700_086_400,
            interval: "hour".into(),
            group_by: "provider,model".into(),
            team_id: None,
            user_id: None,
            api_key_id: None,
            model: None,
            provider: None,
        };
        let sql = query_sql(&q, " AND has(?, user_id)").unwrap();
        assert!(sql.contains("AND has(?, user_id)"));
        for invalid in ["x) FROM users", "model,model", "model,provider,user", ""] {
            q.group_by = invalid.into();
            assert!(query_sql(&q, "").is_err());
        }
        q.group_by = "team".into();
        q.to = q.from + 90 * 86400 + 1;
        assert!(query_sql(&q, "").is_err());
        q.to = q.from;
        assert!(query_sql(&q, "").is_err());
    }
}
