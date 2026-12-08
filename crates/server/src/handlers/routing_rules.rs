//! 条件路由规则 CRUD、排序与只读路由演练（Dry Run）接口。

use std::str::FromStr;

use axum::Json;
use axum::extract::{Path, State};
use chrono::{DateTime, Timelike, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use think_watch_common::errors::AppError;
use think_watch_gateway::health::{CircuitBreakerConfig, HealthTracker};
use think_watch_gateway::proxy::{ModelDiscovery, apply_priority_tier, apply_provider_preferences};
use think_watch_gateway::routing_rules::{
    RoutingRule, RuleActions, RuleConditions, RuleEvalContext,
};
use think_watch_gateway::strategy::{self, RouteSignal, RoutingStrategy};
use uuid::Uuid;

use crate::app::AppState;
use crate::middleware::auth_guard::AuthUser;

#[derive(Debug, sqlx::FromRow)]
struct RoutingRuleRow {
    id: Uuid,
    name: String,
    enabled: bool,
    sort_order: i32,
    conditions_json: serde_json::Value,
    actions_json: serde_json::Value,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoutingRuleView {
    pub id: Uuid,
    pub name: String,
    pub enabled: bool,
    pub sort_order: i32,
    #[schema(value_type = serde_json::Value)]
    pub conditions: RuleConditions,
    #[schema(value_type = serde_json::Value)]
    pub actions: RuleActions,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl RoutingRuleRow {
    fn into_view(self) -> RoutingRuleView {
        let conditions: RuleConditions =
            serde_json::from_value(self.conditions_json).unwrap_or_default();
        let actions: RuleActions = serde_json::from_value(self.actions_json).unwrap_or_default();
        RoutingRuleView {
            id: self.id,
            name: self.name,
            enabled: self.enabled,
            sort_order: self.sort_order,
            conditions,
            actions,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }

    fn into_runtime(self) -> Option<RoutingRule> {
        let conditions = serde_json::from_value::<RuleConditions>(self.conditions_json).ok()?;
        let actions = serde_json::from_value::<RuleActions>(self.actions_json).ok()?;
        Some(RoutingRule {
            id: self.id,
            name: self.name,
            enabled: self.enabled,
            sort_order: self.sort_order,
            conditions,
            actions,
        })
    }
}

/// 供 `app::load_providers_into_router` 加载全部有序条件路由规则。
pub(crate) async fn load_rules_for_router(db: &PgPool) -> anyhow::Result<Vec<RoutingRule>> {
    let rows = sqlx::query_as::<_, RoutingRuleRow>(
        "SELECT id, name, enabled, sort_order, conditions_json, actions_json, created_at, updated_at
         FROM routing_rules
         ORDER BY sort_order ASC, created_at ASC",
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(RoutingRuleRow::into_runtime)
        .collect())
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateRoutingRuleRequest {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_sort_order")]
    pub sort_order: i32,
    #[serde(default)]
    #[schema(value_type = serde_json::Value)]
    pub conditions: RuleConditions,
    #[schema(value_type = serde_json::Value)]
    pub actions: RuleActions,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateRoutingRuleRequest {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub sort_order: Option<i32>,
    #[schema(value_type = Option<serde_json::Value>)]
    pub conditions: Option<RuleConditions>,
    #[schema(value_type = Option<serde_json::Value>)]
    pub actions: Option<RuleActions>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ReorderRoutingRulesRequest {
    pub ids: Vec<Uuid>,
}

fn default_true() -> bool {
    true
}

fn default_sort_order() -> i32 {
    100
}

fn validate_rule_name(name: &str) -> Result<String, AppError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        return Err(AppError::BadRequest(
            "Routing rule name must be 1 to 128 printable characters".into(),
        ));
    }
    Ok(trimmed.to_string())
}

/// GET /api/admin/routing/rules
pub async fn list_routing_rules(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<RoutingRuleView>>, AppError> {
    auth_user
        .require_global_permission(&state.db, "models:read")
        .await?;
    let rows = sqlx::query_as::<_, RoutingRuleRow>(
        "SELECT id, name, enabled, sort_order, conditions_json, actions_json, created_at, updated_at
         FROM routing_rules
         ORDER BY sort_order ASC, created_at ASC",
    )
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        rows.into_iter().map(RoutingRuleRow::into_view).collect(),
    ))
}

/// POST /api/admin/routing/rules
pub async fn create_routing_rule(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateRoutingRuleRequest>,
) -> Result<Json<RoutingRuleView>, AppError> {
    auth_user
        .require_global_permission(&state.db, "models:write")
        .await?;
    let name = validate_rule_name(&req.name)?;
    req.conditions.validate().map_err(AppError::BadRequest)?;
    req.actions.validate().map_err(AppError::BadRequest)?;

    let conditions_json = serde_json::to_value(&req.conditions).map_err(anyhow::Error::from)?;
    let actions_json = serde_json::to_value(&req.actions).map_err(anyhow::Error::from)?;

    let row = sqlx::query_as::<_, RoutingRuleRow>(
        "INSERT INTO routing_rules (name, enabled, sort_order, conditions_json, actions_json)
         VALUES ($1, $2, $3, $4, $5)
         RETURNING id, name, enabled, sort_order, conditions_json, actions_json, created_at, updated_at",
    )
    .bind(&name)
    .bind(req.enabled)
    .bind(req.sort_order)
    .bind(&conditions_json)
    .bind(&actions_json)
    .fetch_one(&state.db)
    .await?;

    state.audit.log(
        auth_user
            .audit("routing_rule.created")
            .resource("routing_rule")
            .resource_id(row.id.to_string())
            .detail(serde_json::json!({ "name": &name })),
    );
    crate::app::rebuild_gateway_router(&state).await;
    Ok(Json(row.into_view()))
}

/// PATCH /api/admin/routing/rules/{id}
pub async fn update_routing_rule(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateRoutingRuleRequest>,
) -> Result<Json<RoutingRuleView>, AppError> {
    auth_user
        .require_global_permission(&state.db, "models:write")
        .await?;
    let name = req.name.as_deref().map(validate_rule_name).transpose()?;
    let conditions_json = match &req.conditions {
        Some(c) => {
            c.validate().map_err(AppError::BadRequest)?;
            Some(serde_json::to_value(c).map_err(anyhow::Error::from)?)
        }
        None => None,
    };
    let actions_json = match &req.actions {
        Some(a) => {
            a.validate().map_err(AppError::BadRequest)?;
            Some(serde_json::to_value(a).map_err(anyhow::Error::from)?)
        }
        None => None,
    };

    let row = sqlx::query_as::<_, RoutingRuleRow>(
        "UPDATE routing_rules SET
            name = COALESCE($2, name),
            enabled = COALESCE($3, enabled),
            sort_order = COALESCE($4, sort_order),
            conditions_json = COALESCE($5, conditions_json),
            actions_json = COALESCE($6, actions_json),
            updated_at = now()
         WHERE id = $1
         RETURNING id, name, enabled, sort_order, conditions_json, actions_json, created_at, updated_at",
    )
    .bind(id)
    .bind(name.as_deref())
    .bind(req.enabled)
    .bind(req.sort_order)
    .bind(conditions_json)
    .bind(actions_json)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("Routing rule not found".into()))?;

    state.audit.log(
        auth_user
            .audit("routing_rule.updated")
            .resource("routing_rule")
            .resource_id(id.to_string())
            .detail(serde_json::json!({ "name": &row.name })),
    );
    crate::app::rebuild_gateway_router(&state).await;
    Ok(Json(row.into_view()))
}

/// DELETE /api/admin/routing/rules/{id}
pub async fn delete_routing_rule(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth_user
        .require_global_permission(&state.db, "models:write")
        .await?;
    let res = sqlx::query("DELETE FROM routing_rules WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Routing rule not found".into()));
    }
    state.audit.log(
        auth_user
            .audit("routing_rule.deleted")
            .resource("routing_rule")
            .resource_id(id.to_string()),
    );
    crate::app::rebuild_gateway_router(&state).await;
    Ok(Json(serde_json::json!({ "status": "deleted" })))
}

/// POST /api/admin/routing/rules/reorder
pub async fn reorder_routing_rules(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ReorderRoutingRulesRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth_user
        .require_global_permission(&state.db, "models:write")
        .await?;
    let mut tx = state.db.begin().await?;
    for (idx, id) in req.ids.iter().enumerate() {
        let sort_order = ((idx as i32) + 1) * 10;
        sqlx::query("UPDATE routing_rules SET sort_order = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(sort_order)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    state.audit.log(
        auth_user
            .audit("routing_rule.reordered")
            .resource("routing_rule")
            .detail(serde_json::json!({ "count": req.ids.len() })),
    );
    crate::app::rebuild_gateway_router(&state).await;
    Ok(Json(serde_json::json!({ "status": "reordered" })))
}

// ---------------------------------------------------------------------------
// 路由演练（Dry Run）：纯只读复现真实网关决策链路
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct RoutingDryRunRequest {
    pub model: String,
    #[serde(default = "default_client_type")]
    pub client_type: String,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub user_email: Option<String>,
    #[serde(default)]
    pub auxiliary: bool,
    #[serde(default)]
    pub utc_hour: Option<u8>,
}

fn default_client_type() -> String {
    "chat".into()
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DryRunMatchedRule {
    pub id: Uuid,
    pub name: String,
    #[schema(value_type = serde_json::Value)]
    pub actions: RuleActions,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DryRunRouteCandidate {
    pub route_id: Uuid,
    pub provider_id: Uuid,
    pub provider_name: String,
    pub upstream_model: Option<String>,
    pub label: Option<String>,
    pub priority: u16,
    pub weight: u32,
    pub health_state: String,
    pub ewma_latency_ms: Option<f64>,
    pub error_pct: f64,
    pub eligible: bool,
    /// 选中概率（0.0–1.0），淘汰项为 0。
    pub probability: f64,
    /// 淘汰原因代码：`circuit_open` / `excluded_by_rule` / `lower_priority` / `not_preferred` / `zero_weight`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded_reason: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RoutingDryRunResponse {
    pub requested_model: String,
    pub effective_model_after_rule: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias_targets: Option<Vec<String>>,
    pub resolved_model: String,
    pub strategy: String,
    pub rejected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reject_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_rule: Option<DryRunMatchedRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_reasoning_effort: Option<String>,
    pub active_priority_tier: Option<u16>,
    pub candidates: Vec<DryRunRouteCandidate>,
}

/// POST /api/admin/routing/dry-run
/// 纯只读演练：复现条件规则、多目标别名展开、熔断器健康状态、优先级分组与策略权重概率。
pub async fn dry_run_routing(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RoutingDryRunRequest>,
) -> Result<Json<RoutingDryRunResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "models:read")
        .await?;
    let requested_model = req.model.trim().to_string();
    if requested_model.is_empty() {
        return Err(AppError::BadRequest("model is required".into()));
    }
    let utc_hour = req.utc_hour.unwrap_or_else(|| Utc::now().hour() as u8) % 24;

    let router = state.gateway_router.load();
    let rule_ctx = RuleEvalContext {
        model: &requested_model,
        client_type: &req.client_type,
        user_agent: req.user_agent.as_deref().filter(|s| !s.trim().is_empty()),
        user_email: req.user_email.as_deref().filter(|s| !s.trim().is_empty()),
        utc_hour,
        auxiliary: req.auxiliary,
    };
    let rule_match = router.evaluate_rules(&rule_ctx);
    let matched_rule = rule_match.as_ref().map(|hit| DryRunMatchedRule {
        id: hit.rule_id,
        name: hit.rule_name.clone(),
        actions: hit.actions.clone(),
    });

    if let Some(hit) = &rule_match
        && let Some(reject_msg) = hit
            .actions
            .reject_message
            .as_deref()
            .filter(|s| !s.trim().is_empty())
    {
        return Ok(Json(RoutingDryRunResponse {
            requested_model: requested_model.clone(),
            effective_model_after_rule: requested_model.clone(),
            alias_targets: None,
            resolved_model: requested_model,
            strategy: String::new(),
            rejected: true,
            reject_message: Some(reject_msg.to_string()),
            matched_rule,
            effective_reasoning_effort: None,
            active_priority_tier: None,
            candidates: Vec::new(),
        }));
    }

    let (effective_model, prefer_providers, exclude_providers, rule_effort) = match &rule_match {
        Some(hit) => (
            hit.actions
                .rewrite_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| requested_model.clone()),
            hit.actions.prefer_providers.clone(),
            hit.actions.exclude_providers.clone(),
            hit.actions.reasoning_effort.clone(),
        ),
        None => (requested_model.clone(), Vec::new(), Vec::new(), None),
    };

    let breaker = CircuitBreakerConfig::load(&state.dynamic_config).await;
    let health = HealthTracker::new(state.redis.clone());
    let discovery = ModelDiscovery::load_from(&state.dynamic_config, &router).await;
    let alias_targets = discovery
        .alias_targets(&effective_model)
        .map(|slice| slice.to_vec());
    let resolved_model = discovery
        .resolve_best(&effective_model, &router, &health, breaker, None)
        .await;

    let model_cfg = router.config_for(&resolved_model);
    let default_strategy_str = state.dynamic_config.default_routing_strategy().await;
    let strategy = model_cfg
        .strategy
        .or_else(|| RoutingStrategy::from_str(&default_strategy_str).ok())
        .unwrap_or(RoutingStrategy::Weighted);
    let latency_k = state.dynamic_config.latency_strategy_k().await;
    let effective_reasoning_effort =
        rule_effort.or_else(|| model_cfg.reasoning.map(|r| r.slug().to_string()));

    let Some(routes) = router.route(&resolved_model) else {
        return Ok(Json(RoutingDryRunResponse {
            requested_model,
            effective_model_after_rule: effective_model,
            alias_targets,
            resolved_model,
            strategy: strategy.as_str().to_string(),
            rejected: false,
            reject_message: None,
            matched_rule,
            effective_reasoning_effort,
            active_priority_tier: None,
            candidates: Vec::new(),
        }));
    };

    let group: Vec<_> = routes.iter().collect();
    let mut snapshots = Vec::with_capacity(group.len());
    let mut signals = Vec::with_capacity(group.len());
    let mut excluded = vec![false; group.len()];
    let mut reasons: Vec<Option<&'static str>> = vec![None; group.len()];

    for (i, entry) in group.iter().enumerate() {
        let h = health.snapshot(entry.route_id, breaker).await;
        if exclude_providers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&entry.provider_name))
        {
            excluded[i] = true;
            reasons[i] = Some("excluded_by_rule");
        } else if h.state == tw_breaker::State::Open {
            excluded[i] = true;
            reasons[i] = Some("circuit_open");
        }
        let success_rate = if h.total > 0 {
            Some((1.0 - h.error_pct / 100.0).clamp(0.0, 1.0))
        } else {
            None
        };
        signals.push(RouteSignal {
            configured_weight: entry.weight,
            ewma_latency_ms: h.ewma_latency_ms,
            success_rate,
        });
        snapshots.push(h);
    }

    let active_priority_tier = apply_priority_tier(&group, &mut excluded);
    for i in 0..group.len() {
        if excluded[i] && reasons[i].is_none() {
            reasons[i] = Some("lower_priority");
        }
    }

    if apply_provider_preferences(&group, &mut excluded, &prefer_providers) {
        for i in 0..group.len() {
            if excluded[i] && reasons[i].is_none() {
                reasons[i] = Some("not_preferred");
            }
        }
    }

    let weights = strategy::compute_weights(strategy, &signals, latency_k);
    let masked: Vec<f64> = weights
        .iter()
        .enumerate()
        .map(|(i, w)| if excluded[i] { 0.0 } else { *w })
        .collect();
    let total: f64 = masked.iter().sum();

    let candidates = group
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let h = &snapshots[i];
            let health_state = match h.state {
                tw_breaker::State::Closed => "closed",
                tw_breaker::State::HalfOpen => "half_open",
                tw_breaker::State::Open => "open",
            }
            .to_string();
            let probability = if excluded[i] {
                0.0
            } else if total > 0.0 {
                ((masked[i] / total) * 10000.0).round() / 10000.0
            } else {
                // 所有有效候选权重为 0 时，网关选路默认命中首个未排除候选
                let first_eligible = excluded.iter().position(|x| !*x);
                if first_eligible == Some(i) { 1.0 } else { 0.0 }
            };
            let excluded_reason = reasons[i].map(str::to_string).or_else(|| {
                if !excluded[i] && total > 0.0 && masked[i] <= 0.0 {
                    Some("zero_weight".to_string())
                } else {
                    None
                }
            });
            DryRunRouteCandidate {
                route_id: entry.route_id,
                provider_id: entry.provider_id,
                provider_name: entry.provider_name.clone(),
                upstream_model: entry.upstream_model.clone(),
                label: entry.label.clone(),
                priority: entry.priority,
                weight: entry.weight,
                health_state,
                ewma_latency_ms: h.ewma_latency_ms,
                error_pct: h.error_pct,
                eligible: !excluded[i] && probability > 0.0,
                probability,
                excluded_reason,
            }
        })
        .collect();

    Ok(Json(RoutingDryRunResponse {
        requested_model,
        effective_model_after_rule: effective_model,
        alias_targets,
        resolved_model,
        strategy: strategy.as_str().to_string(),
        rejected: false,
        reject_message: None,
        matched_rule,
        effective_reasoning_effort,
        active_priority_tier,
        candidates,
    }))
}
