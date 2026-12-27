//! Multi-route selection: strategy-driven weights + circuit-breaker
//! filter + per-route capacity caps (`crate::route_caps`) + per-model
//! session affinity (none / provider / route) — and, above all of them,
//! the provider that holds a conversation's encrypted history
//! (`super::sealed`).

use rand::RngExt;
use std::str::FromStr;
use tw_gateway::key_limits::Ask;
use uuid::Uuid;

use super::GatewayState;
use crate::call_ctx::CallCtx;
use crate::error::GatewayError;
use crate::health::{CircuitBreakerConfig, RouteHealth};
use crate::provider_quota;
use crate::provider_slots::{self, Slot};
use crate::provider_usage::{self, ActiveCharge, RequestCharge};
use crate::route_caps::{self, Admission, CappedRoutes, RouteCaps};
use crate::router::{AffinityMode, RouteEntry};
use crate::strategy::{self, RoutingStrategy};

use super::cooldown::{Attempt, Queue};
use super::retry::Budget;
use super::sealed::Pin;

/// What the affinity layer can pin a session to.
#[derive(Debug, Clone, Copy)]
enum AffinityHit {
    Provider(Uuid),
    Route(Uuid),
}

/// 构造会话级隔离的路由亲和 Redis Key：
/// - 若存在会话标识/内容指纹 `scope`，对 `scope` 做 SHA-256 取前 16 位十六进制后缀，
///   确保同一用户的并发多会话、多子代理在多账号池之间互不覆盖亲和、避免缓存乒乓；
/// - 仅在无会话特征的单轮请求上退化为用户+模型粒度。
pub(crate) fn affinity_key(
    mode: AffinityMode,
    uid: &str,
    model: &str,
    scope: Option<&str>,
) -> String {
    use sha2::{Digest, Sha256};
    match scope.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            let digest = hex::encode(Sha256::digest(s.as_bytes()));
            format!("affinity:{}:{uid}:{model}:{}", mode.as_str(), &digest[..16])
        }
        None => format!("affinity:{}:{uid}:{model}", mode.as_str()),
    }
}

/// 读取 `(mode, user, model, session_scope)` 对应的路由亲和。
async fn check_affinity(
    redis: &fred::clients::Client,
    user_id: Option<&str>,
    model: &str,
    scope: Option<&str>,
    mode: AffinityMode,
    entries: &[&RouteEntry],
) -> Option<AffinityHit> {
    use fred::interfaces::KeysInterface;
    if matches!(mode, AffinityMode::None) {
        return None;
    }
    let uid = user_id?;
    let key = affinity_key(mode, uid, model, scope);
    let val: Option<String> = redis.get(&key).await.ok().flatten();
    let id = val.and_then(|s| Uuid::parse_str(&s).ok())?;
    match mode {
        AffinityMode::Provider => entries
            .iter()
            .any(|e| e.provider_id == id)
            .then_some(AffinityHit::Provider(id)),
        AffinityMode::Route => entries
            .iter()
            .any(|e| e.route_id == id)
            .then_some(AffinityHit::Route(id)),
        AffinityMode::None => None,
    }
}

/// 记录本次会话在 `(mode, user, model, session_scope)` 下选中的路由亲和。TTL 为 0 时停用。
pub(super) async fn set_affinity(
    redis: &fred::clients::Client,
    user_id: Option<&str>,
    model: &str,
    scope: Option<&str>,
    mode: AffinityMode,
    entry: &RouteEntry,
    ttl_secs: u32,
) {
    use fred::interfaces::KeysInterface;
    if matches!(mode, AffinityMode::None) || ttl_secs == 0 {
        return;
    }
    let Some(uid) = user_id else { return };
    let id = match mode {
        AffinityMode::Provider => entry.provider_id,
        AffinityMode::Route => entry.route_id,
        AffinityMode::None => return,
    };
    let key = affinity_key(mode, uid, model, scope);
    let _: Result<(), _> = redis
        .set::<(), _, _>(
            &key,
            id.to_string(),
            Some(fred::types::Expiration::EX(ttl_secs as i64)),
            None,
            false,
        )
        .await;
}

/// 当某条流因生成过慢被切断时，精准清除该会话维度指向该路由/提供商的亲和，不影响同一用户的其他并发会话。
pub(crate) async fn forget_affinity(
    redis: &fred::clients::Client,
    user_id: Option<&str>,
    model: &str,
    scope: Option<&str>,
    provider_id: Uuid,
    route_id: Uuid,
) {
    use fred::interfaces::KeysInterface;
    let Some(uid) = user_id else { return };
    for (mode, id) in [
        (AffinityMode::Provider, provider_id),
        (AffinityMode::Route, route_id),
    ] {
        let key = affinity_key(mode, uid, model, scope);
        let held: Option<String> = redis.get(&key).await.ok().flatten();
        if held.as_deref() == Some(id.to_string().as_str()) {
            let _: Result<i64, _> = redis.del(&key).await;
        }
    }
}

/// Resolve `(strategy, affinity_mode, affinity_ttl)` for a model:
/// per-model override falls through to gateway-wide defaults.
async fn resolve_routing_config(
    state: &GatewayState,
    model: &str,
) -> (RoutingStrategy, AffinityMode, u32) {
    let model_cfg = state.router.load().config_for(model);
    let strategy = match model_cfg.strategy {
        Some(s) => s,
        None => RoutingStrategy::from_str(&state.dynamic_config.default_routing_strategy().await)
            .unwrap_or_default(),
    };
    let mode = match model_cfg.affinity_mode {
        Some(m) => m,
        None => AffinityMode::parse_or_default(&state.dynamic_config.default_affinity_mode().await),
    };
    let ttl = match model_cfg.affinity_ttl_secs {
        Some(t) => t,
        None => state.dynamic_config.default_affinity_ttl_secs().await as u32,
    };
    (strategy, mode, ttl)
}

pub(super) async fn resolve_breaker_config(state: &GatewayState) -> CircuitBreakerConfig {
    CircuitBreakerConfig::load(&state.dynamic_config).await
}

/// Strategy/affinity/breaker context resolved once per request and
/// reused through the failover loop.
pub(super) struct SelectionCtx<'a> {
    pub(super) model_id: &'a str,
    pub(super) user_id: Option<&'a str>,
    /// 会话级亲和隔离键（来自会话头、`prompt_cache_key` 或内容指纹哈希），避免同用户多会话踩踏
    pub(super) affinity_scope: Option<&'a str>,
    pub(super) strategy: RoutingStrategy,
    pub(super) affinity_mode: AffinityMode,
    pub(super) affinity_ttl_secs: u32,
    pub(super) latency_k: f64,
    pub(super) breaker: CircuitBreakerConfig,
    /// `security.rate_limit_fail_closed`, for the route caps.
    pub(super) fail_closed: bool,
    /// The provider holding the conversation's encrypted history, when
    /// the request carries some (see `super::sealed::decide`). Overrides
    /// the strategy and the affinity.
    pub(super) pin: Option<Pin>,
    /// 条件路由规则指定的优先提供商名称集合。
    pub(super) prefer_providers: Vec<String>,
    /// 条件路由规则指定的排除提供商名称集合。
    pub(super) exclude_providers: Vec<String>,
    pub(super) state: &'a GatewayState,
}

pub(super) async fn build_selection_ctx<'a>(
    state: &'a GatewayState,
    model_id: &'a str,
    user_id: Option<&'a str>,
    affinity_scope: Option<&'a str>,
    pin: Option<Pin>,
    prefer_providers: Vec<String>,
    exclude_providers: Vec<String>,
) -> SelectionCtx<'a> {
    let (strategy, affinity_mode, affinity_ttl_secs) =
        resolve_routing_config(state, model_id).await;
    let latency_k = state.dynamic_config.latency_strategy_k().await;
    let breaker = resolve_breaker_config(state).await;
    let fail_closed = state.dynamic_config.rate_limit_fail_closed().await;
    SelectionCtx {
        model_id,
        user_id,
        affinity_scope,
        strategy,
        affinity_mode,
        affinity_ttl_secs,
        latency_k,
        breaker,
        fail_closed,
        pin,
        prefer_providers,
        exclude_providers,
        state,
    }
}

/// 每轮从健康、未尝试、未达上限且不在冷却中的候选里按策略挑选路由。
async fn pick_with_strategy<'a>(
    group: &[&'a RouteEntry],
    tried: &[Uuid],
    capped: &[Uuid],
    cooling: &[Uuid],
    ctx: &SelectionCtx<'_>,
) -> Option<&'a RouteEntry> {
    if group.is_empty() {
        return None;
    }
    let mut healths: Vec<RouteHealth> = Vec::with_capacity(group.len());
    for entry in group {
        let h = ctx.state.health.snapshot(entry.route_id, ctx.breaker).await;
        healths.push(h);
    }

    // Affinity check before breaker filter — a stale affinity to a
    // now-broken route degrades cleanly: we ignore the affinity in
    // that case and let the strategy pick fresh.
    let affinity = check_affinity(
        &ctx.state.redis,
        ctx.user_id,
        ctx.model_id,
        ctx.affinity_scope,
        ctx.affinity_mode,
        group,
    )
    .await;

    let mut signals: Vec<strategy::RouteSignal> = Vec::with_capacity(group.len());
    let mut excluded: Vec<bool> = Vec::with_capacity(group.len());
    for (i, entry) in group.iter().enumerate() {
        let h = &healths[i];
        // A provider that alone can read the history is asked even with
        // its breaker open: there is nowhere else to go.
        let broken = h.state == tw_breaker::State::Open && !matches!(ctx.pin, Some(Pin::Only(_)));
        let ruled_out = !matches!(ctx.pin, Some(Pin::Only(_)))
            && ctx
                .exclude_providers
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&entry.provider_name));
        let excl = broken
            || ruled_out
            || tried.contains(&entry.provider_id)
            || capped.contains(&entry.route_id);
        excluded.push(excl);
        let success_rate = if h.total > 0 {
            Some((1.0 - h.error_pct / 100.0).clamp(0.0, 1.0))
        } else {
            None
        };
        signals.push(strategy::RouteSignal {
            configured_weight: entry.weight,
            ewma_latency_ms: h.ewma_latency_ms,
            success_rate,
        });
    }

    let weights = strategy::compute_weights(ctx.strategy, &signals, ctx.latency_k);
    narrow_candidates(
        group,
        &mut excluded,
        cooling,
        ctx.pin,
        &ctx.prefer_providers,
    );

    // If affinity points to a still-eligible candidate, use it.
    if let Some(hit) = affinity {
        let idx_match = group.iter().enumerate().find(|(i, e)| {
            !excluded[*i]
                && match hit {
                    AffinityHit::Provider(pid) => e.provider_id == pid,
                    AffinityHit::Route(rid) => e.route_id == rid,
                }
        });
        if let Some((_, entry)) = idx_match {
            return Some(entry);
        }
    }

    // Mask out excluded entries' weights so weighted random can't
    // pick them.
    let masked: Vec<f64> = weights
        .iter()
        .enumerate()
        .map(|(i, w)| if excluded[i] { 0.0 } else { *w })
        .collect();

    let total: f64 = masked.iter().sum();
    let picked_idx = if total <= 0.0 {
        // No eligible candidate. Match the original `pick_weighted`
        // "all zeros" fallback: first un-excluded if any.
        (0..group.len()).find(|&i| !excluded[i])
    } else {
        let mut rng = rand::rng();
        let pick = rng.random_range(0.0..total);
        let mut acc = 0.0;
        let mut chosen = None;
        for (i, w) in masked.iter().enumerate() {
            acc += w;
            if pick < acc {
                chosen = Some(i);
                break;
            }
        }
        chosen
    };

    picked_idx.map(|i| group[i])
}

/// 先排除同一提供商下所有冷却路由，再处理会话锁定、优先级和偏好。
fn narrow_candidates(
    group: &[&RouteEntry],
    excluded: &mut [bool],
    cooling: &[Uuid],
    pin: Option<Pin>,
    preferred: &[String],
) {
    for (entry, skip) in group.iter().zip(excluded.iter_mut()) {
        *skip |= cooling.contains(&entry.provider_id);
    }
    pin_to_holder(group, excluded, pin);
    apply_priority_tier(group, excluded);
    apply_provider_preferences(group, excluded, preferred);
}

/// Narrow the candidates to the provider holding the conversation's
/// encrypted history: always for [`Pin::Only`], for [`Pin::First`] while
/// one of its routes is still eligible.
fn pin_to_holder(group: &[&RouteEntry], excluded: &mut [bool], pin: Option<Pin>) {
    let Some(pin) = pin else { return };
    let holder = pin.provider_id();
    let eligible = group
        .iter()
        .zip(excluded.iter())
        .any(|(e, x)| !*x && e.provider_id == holder);
    if matches!(pin, Pin::First(_)) && !eligible {
        return;
    }
    for (e, x) in group.iter().zip(excluded.iter_mut()) {
        if e.provider_id != holder {
            *x = true;
        }
    }
}

/// 路由优先级分组：仅保留当前可用候选中 `priority` 最小（优先级最高）的一组。
/// 当高优先级组全部熔断、达上限或失败被排除后，自动落入下一优先级组。
pub fn apply_priority_tier(group: &[&RouteEntry], excluded: &mut [bool]) -> Option<u16> {
    let best = group
        .iter()
        .zip(excluded.iter())
        .filter(|(_, x)| !**x)
        .map(|(e, _)| e.priority)
        .min()?;
    for (e, x) in group.iter().zip(excluded.iter_mut()) {
        if !*x && e.priority > best {
            *x = true;
        }
    }
    Some(best)
}

/// 若条件路由规则指定了偏好提供商且当前可用候选中存在至少一条匹配的路由，则优先在这些路由中分流。
pub fn apply_provider_preferences(
    group: &[&RouteEntry],
    excluded: &mut [bool],
    prefer_providers: &[String],
) -> bool {
    if prefer_providers.is_empty() {
        return false;
    }
    let has_preferred = group.iter().zip(excluded.iter()).any(|(e, x)| {
        !*x && prefer_providers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&e.provider_name))
    });
    if !has_preferred {
        return false;
    }
    for (e, x) in group.iter().zip(excluded.iter_mut()) {
        if !*x
            && !prefer_providers
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&e.provider_name))
        {
            *x = true;
        }
    }
    true
}

/// What the proxy handler needs back from a selection in order to
/// record health for the picked route after the request completes.
#[derive(Clone)]
pub(crate) struct SelectionRecord {
    pub picked_route_id: Uuid,
    pub started_at: std::time::Instant,
    /// 整包使用单次尝试耗时；流式由收尾钩子从实际发送时刻起算，不包含排队时间。
    pub picked_latency_ms: Option<u32>,
    /// 因短窗口限流或暂时性故障重发的次数。
    pub retries: u32,
    /// The hop that answered sent a different reasoning effort than the
    /// caller asked (see `super::effort`). Said on the log row as
    /// `"effort"`.
    pub effort: Option<super::effort::EffortChange>,
    /// 客户端在排队或退避时离开，不再为上一跳记健康状态。
    pub counted: bool,
    /// The stream was cut for generating too slowly (see
    /// `super::min_speed`), at this many tokens per second over its
    /// window. Said on the log row as `"tokens_per_sec"`.
    pub too_slow: Option<u32>,
}

/// Record health for the picked route once the request finishes.
/// Best-effort; failures are logged.
pub(crate) async fn finalize_health(state: &GatewayState, sel: &SelectionRecord, success: bool) {
    if sel.counted {
        return;
    }
    let total_latency_ms = sel.started_at.elapsed().as_millis().min(u32::MAX as u128) as u32;
    // For health, we want the picked route's *own* time, not the
    // cumulative including prior failed attempts. Non-stream sets
    // this explicitly when it picks a winner; stream falls back to
    // total elapsed, which is the picked route's time: a stream that
    // went out again starts `started_at` at the attempt that answered.
    let health_latency_ms = sel.picked_latency_ms.unwrap_or(total_latency_ms);
    let breaker = resolve_breaker_config(state).await;
    let _ = state
        .health
        .record(sel.picked_route_id, health_latency_ms, !success, breaker)
        .await;
}

/// 只有上游故障计入熔断。短窗口 429 进入冷却队列，长期额度耗尽由配额门拦截。
pub(crate) fn is_upstream_failure(err: &GatewayError) -> bool {
    fails(err.error_tag(), err.status_code())
}

/// [`is_upstream_failure`] from what a stream records of its error: the
/// error's tag and status (see `StreamOutcome::UpstreamError`). A stream
/// broken off in transit is tagged `transport` and counts as a failure.
pub(crate) fn fails(error_tag: &str, status: i64) -> bool {
    match error_tag {
        "ProviderHttpError" => status >= 500 || status == 408,
        "TransformError"
        | "PolicyBlocked"
        | "UpstreamRateLimited"
        | "LocalRateLimited"
        | "SealedHistoryRefused"
        | "SealedHistoryUnavailable"
        | "Aborted" => false,
        _ => true,
    }
}

/// What a buffered request ends with: the route that answered, the
/// answer, the ledger that restores it (the one its hop went out with),
/// and what to record against the route.
pub(super) type Answered<'a> = (
    &'a RouteEntry,
    crate::lifecycle::Completed,
    tw_guard::redact::replace::Ledger,
    SelectionRecord,
);

struct Picked<'a> {
    attempt: Attempt,
    entry: &'a RouteEntry,
    slot: Option<Slot>,
    charge: Option<RequestCharge>,
}

async fn estimate_usage(routes: &[RouteEntry], ctx: &SelectionCtx<'_>, input: u64) -> Ask {
    let priced = routes.iter().any(|entry| {
        entry
            .upstream
            .usage_limits
            .iter()
            .any(|limit| limit.measure() == tw_config::LimitMeasure::Cost)
    });
    provider_usage::estimate(ctx.state, ctx.model_id, input, priced).await
}

/// Pick a candidate the request may be sent to: one the strategy picks
/// among those not excluded, and under its caps — the pick is counted
/// against them. A pick at a cap is added to `capped` and another is
/// picked. `None` when no candidate is left.
async fn pick_admitted<'a>(
    group: &[&'a RouteEntry],
    tried: &[Uuid],
    capped: &mut CappedRoutes,
    ctx: &SelectionCtx<'_>,
    ask: Ask,
    budget: &Budget,
) -> Result<Option<Picked<'a>>, GatewayError> {
    let mut queue = Queue::new(&ctx.state.throttles);
    let mut ready = None;
    loop {
        // 冷却中的提供商连同其所有兄弟路由一起暂时排除，重新应用优先级、软锁和亲和。
        let Some(entry) =
            pick_with_strategy(group, tried, capped.routes(), &queue.pending, ctx).await
        else {
            if queue.pending.is_empty() {
                return Ok(None);
            }
            drop(ready.take());
            let (id, attempt) = queue.wait(budget).await?;
            queue.pending.retain(|p| *p != id);
            ready = Some((id, attempt));
            continue;
        };
        // Quota is shared across routes and models, even for Pin::Only.
        // Exclude every sibling before reserving concurrency or usage.
        match provider_quota::retry_after(&ctx.state.redis, entry.provider_id).await {
            Ok(Some(wait)) => {
                for route in group.iter().filter(|r| r.provider_id == entry.provider_id) {
                    capped.add_limit(route.route_id, provider_quota::LABEL.into(), wait, true);
                }
                continue;
            }
            Err(_) if ctx.fail_closed => {
                return Err(GatewayError::limiter_unavailable(provider_quota::LABEL));
            }
            _ => {}
        }
        let attempt = match ready.take() {
            Some((id, attempt)) if id == entry.provider_id => attempt,
            _ => {
                let Some(attempt) = queue.try_now(entry.provider_id) else {
                    continue;
                };
                attempt
            }
        };
        let slot = if let Some(max) = entry.upstream.max_concurrent {
            match provider_slots::try_take(&ctx.state.redis, entry.provider_id, max).await {
                Ok(Some(slot)) => Some(slot),
                Ok(None) => {
                    capped.add(entry.route_id, "provider:concurrency".into(), 1);
                    continue;
                }
                Err(error) => {
                    tracing::warn!(provider = %entry.provider_name, %error, "Provider concurrency check failed");
                    if ctx.fail_closed {
                        return Err(GatewayError::limiter_unavailable("provider:concurrency"));
                    }
                    None
                }
            }
        } else {
            None
        };
        let usage = provider_usage::admit(
            &ctx.state.redis,
            entry.provider_id,
            &entry.upstream.usage_limits,
            ask,
            None,
            ctx.fail_closed,
            chrono::Utc::now().timestamp_millis(),
        )
        .await?;
        let charge = match usage {
            provider_usage::Admission::Admitted(charge) => charge,
            provider_usage::Admission::Capped {
                label,
                wait,
                calendar,
            } => {
                capped.add_limit(entry.route_id, label, wait, calendar);
                continue;
            }
        };
        match route_caps::admit(&ctx.state.redis, &RouteCaps::of(entry), ctx.fail_closed).await? {
            Admission::Admitted => {
                return Ok(Some(Picked {
                    attempt,
                    entry,
                    slot,
                    charge,
                }));
            }
            Admission::Capped {
                label,
                retry_after_secs,
            } => {
                tracing::info!(
                    provider = %entry.provider_name,
                    route_id = %entry.route_id,
                    cap = %label,
                    retry_after_secs,
                    "Route at its cap, trying next"
                );
                capped.add(entry.route_id, label, retry_after_secs);
                if let Some(charge) = charge {
                    charge.release().await;
                }
            }
        }
    }
}

/// 整包请求先跨提供商分流，只有候选都在冷却时才等待；普通暂时错误按轮次退避。
pub(super) async fn select_route_with_failover<'a>(
    routes: &'a [RouteEntry],
    outbound: &super::generate::Outbound,
    call_ctx: &CallCtx,
    ctx: &SelectionCtx<'_>,
    caller_model: &str,
    budget: &mut Budget,
) -> Result<Answered<'a>, GatewayError> {
    let started_at = std::time::Instant::now();
    let candidates: Vec<&RouteEntry> = routes.iter().collect();
    let ask = estimate_usage(routes, ctx, outbound.input_estimate).await;

    let mut last_error: Option<GatewayError> = None;
    let mut tried: Vec<Uuid> = Vec::new();
    let mut capped = CappedRoutes::default();
    // The providers whose last failure in this request was transient, in
    // the order they failed: the ones a retry goes back to.
    let mut transient: Vec<Uuid> = Vec::new();
    // How long the last attempt took: under a hard deadline, a retry
    // starts only when one as long fits after its wait.
    let mut last_took = std::time::Duration::ZERO;

    loop {
        let mut attempted = false;
        let mut limited = Vec::new();
        loop {
            let Some(Picked {
                entry,
                slot,
                mut charge,
                mut attempt,
            }) = pick_admitted(&candidates, &tried, &mut capped, ctx, ask, budget).await?
            else {
                break;
            };
            if !attempt.ready() {
                continue;
            }
            if limited.contains(&entry.provider_id) {
                if !budget.open() {
                    break;
                }
                budget.sent();
            }
            attempted = true;
            if budget.retries() > 0 {
                super::retry::count(&entry.provider_name);
            }

            let upstream_model = entry.upstream_model.as_deref().unwrap_or(caller_model);

            // Per-attempt clock: record latency against this route as
            // *its* time, not "everything since the request started"
            // (which would double-count earlier failed attempts in
            // a failover chain and skew the latency strategy).
            let attempt_started_at = std::time::Instant::now();
            // A rejected dialect is retried inside `send`, on this same route.
            let provider_started_ms = charge
                .as_ref()
                .map_or_else(|| chrono::Utc::now().timestamp_millis(), RequestCharge::at);
            if let Some(charge) = &mut charge {
                charge.mark_sent();
            }
            attempt.sent();
            let send = async {
                match super::generate::send(
                    entry,
                    outbound,
                    call_ctx,
                    &ctx.state.db,
                    &ctx.state.redis,
                    upstream_model,
                )
                .await
                {
                    Ok((resp, wire)) => super::generate::read_whole(
                        resp,
                        &wire,
                        caller_model,
                        outbound.input_estimate,
                    )
                    .await
                    .map(|answer| (answer, wire.ledger, wire.effort)),
                    Err(e) => Err(e),
                }
            };
            // Cut at the hard deadline, so that the answer is an error the
            // client and the log are told, not the request timeout's 408.
            let result = match budget.hard_deadline() {
                Some(hard) => {
                    tokio::time::timeout_at(tokio::time::Instant::from_std(hard), send).await
                }
                None => Ok(send.await),
            };

            drop(slot);
            last_took = attempt_started_at.elapsed();
            let attempt_latency_ms = last_took.as_millis().min(u32::MAX as u128) as u32;

            let Ok(result) = result else {
                tracing::warn!(
                    provider = %entry.provider_name,
                    provider_id = %entry.provider_id,
                    "Route still had not answered at the gateway's request timeout"
                );
                let _ = ctx
                    .state
                    .health
                    .record(entry.route_id, attempt_latency_ms, true, ctx.breaker)
                    .await;
                // An earlier failure says more than the cut; with none,
                // the upstream simply took too long.
                return Err(last_error.unwrap_or_else(|| {
                    GatewayError::ProviderTimeout(format!(
                        "{} did not answer within the gateway's request timeout",
                        entry.provider_name
                    ))
                }));
            };

            attempt.finish(&result);
            if let Err(error) = &result
                && let Some(charge) = charge.take()
            {
                if provider_usage::should_refund(error) {
                    charge.refund().await;
                } else {
                    charge.release().await;
                }
            }
            if let Err(e @ GatewayError::UpstreamRateLimited { .. }) = result {
                transient.retain(|p| *p != entry.provider_id);
                if !limited.contains(&entry.provider_id) {
                    limited.push(entry.provider_id);
                }
                if !budget.open() {
                    tried.push(entry.provider_id);
                }
                last_error = Some(e);
                continue;
            }
            tried.push(entry.provider_id);
            match result {
                Ok((response, ledger, effort)) => {
                    provider_usage::settle(
                        ctx.state,
                        entry.provider_id,
                        &entry.upstream.usage_limits,
                        ctx.model_id,
                        provider_started_ms,
                        &response.usage,
                        charge,
                    )
                    .await;
                    set_affinity(
                        &ctx.state.redis,
                        ctx.user_id,
                        ctx.model_id,
                        ctx.affinity_scope,
                        ctx.affinity_mode,
                        entry,
                        ctx.affinity_ttl_secs,
                    )
                    .await;
                    return Ok((
                        entry,
                        response,
                        ledger,
                        SelectionRecord {
                            picked_route_id: entry.route_id,
                            started_at,
                            picked_latency_ms: Some(attempt_latency_ms),
                            retries: budget.retries(),
                            effort,
                            counted: false,
                            too_slow: None,
                        },
                    ));
                }
                Err(GatewayError::LocalRateLimited {
                    label,
                    retry_after_secs,
                    ..
                }) if label == provider_quota::LABEL => {
                    // 这次探路确认额度已用尽，不再把上一次短窗口限流当作最终拒绝。
                    if limited.contains(&entry.provider_id)
                        && matches!(last_error, Some(GatewayError::UpstreamRateLimited { .. }))
                    {
                        last_error = None;
                    }
                    capped.add_limit(entry.route_id, label, retry_after_secs.into(), true);
                    continue;
                }
                Err(e) if is_upstream_failure(&e) => {
                    tracing::warn!(
                        provider = %entry.provider_name,
                        provider_id = %entry.provider_id,
                        error = %e,
                        "Route failed, trying next"
                    );
                    metrics::counter!(
                        "gateway_provider_fallback_total",
                        "from" => crate::metrics_labels::normalize_provider_label(&entry.provider_name),
                    )
                    .increment(1);
                    // Record the failed attempt in health so the
                    // breaker can trip mid-failover.
                    let _ = ctx
                        .state
                        .health
                        .record(entry.route_id, attempt_latency_ms, true, ctx.breaker)
                        .await;
                    transient.retain(|p| *p != entry.provider_id);
                    if super::retry::is_transient(&e) {
                        transient.push(entry.provider_id);
                    }
                    last_error = Some(e);
                    continue;
                }
                Err(e) => {
                    // The request itself was refused. Sibling routes would
                    // refuse it the same way, so it goes back to the caller.
                    // An upstream that answered with a refusal is working:
                    // it counts as a success for the route, as it does on
                    // the desktop.
                    if matches!(
                        e,
                        GatewayError::ProviderHttpError { .. }
                            | GatewayError::SealedHistoryRefused { .. }
                    ) {
                        let _ = ctx
                            .state
                            .health
                            .record(entry.route_id, attempt_latency_ms, false, ctx.breaker)
                            .await;
                    }
                    return Err(e);
                }
            }
        }

        // Every candidate is exhausted. Go round again only when this
        // round sent something, its last failure was transient, and the
        // wait fits before the deadline.
        let wait = match &last_error {
            Some(e) if attempted && !transient.is_empty() => budget.wait_after_taking(e, last_took),
            _ => None,
        };
        let Some(wait) = wait else { break };
        tracing::info!(
            model = ctx.model_id,
            retry = budget.retries() + 1,
            wait_ms = wait.as_millis() as u64,
            error = ?last_error.as_ref().map(GatewayError::error_tag),
            "Every route failed for the moment, sending again after a wait"
        );
        tokio::time::sleep(wait).await;
        budget.sent();
        // Only the providers that failed for the moment are asked again.
        // Caps are counted afresh: a window full then may have room now.
        tried = candidates
            .iter()
            .map(|e| e.provider_id)
            .filter(|p| !transient.contains(p))
            .collect();
        capped = CappedRoutes::default();
    }

    // An upstream that failed is the answer's cause even when the rest
    // were capped; with no failure, the caps are.
    Err(last_error.or_else(|| capped.refusal()).unwrap_or_else(|| {
        GatewayError::ProviderError(format!("All routes failed for model: {}", ctx.model_id))
    }))
}

/// 流式请求先选路和排队，再把发送名额交给流式泵。心跳和开场帧不算已交付的回答。
pub(super) async fn select_route_for_stream<'a>(
    routes: &'a [RouteEntry],
    ctx: &SelectionCtx<'_>,
    budget: Budget,
    input_estimate: u64,
) -> Result<(&'a RouteEntry, SelectionRecord, Resend), GatewayError> {
    let candidates: Vec<&RouteEntry> = routes.iter().collect();
    let ask = estimate_usage(routes, ctx, input_estimate).await;
    let mut capped = CappedRoutes::default();

    if let Some(picked) = pick_admitted(&candidates, &[], &mut capped, ctx, ask, &budget).await? {
        let entry = picked.entry;
        return Ok((
            entry,
            SelectionRecord {
                picked_route_id: entry.route_id,
                started_at: std::time::Instant::now(),
                picked_latency_ms: None,
                retries: 0,
                effort: None,
                counted: false,
                too_slow: None,
            },
            Resend::new(picked, ctx, budget, ask),
        ));
    }

    Err(capped.refusal().unwrap_or_else(|| {
        GatewayError::ProviderError(format!("No provider found for model: {}", ctx.model_id))
    }))
}

/// What a stream needs to go out again to its route after a transient
/// failure before any of the answer reached the client (see
/// `super::retry`). A stream is sent to the one route it picked, so that
/// is where it goes again, under the pin and affinity it was picked with.
pub(crate) struct Resend {
    state: GatewayState,
    route_id: Uuid,
    provider: String,
    caps: RouteCaps,
    breaker: CircuitBreakerConfig,
    fail_closed: bool,
    /// The route's provider alone can read the conversation's encrypted
    /// history: asked again with its breaker open, as it was picked.
    pinned_only: bool,
    pub(crate) budget: Budget,
    pub(crate) attempt: Attempt,
    slot: Option<Slot>,
    max_concurrent: Option<u32>,
    provider_id: Uuid,
    limits: std::sync::Arc<[tw_config::KeyLimit]>,
    charge: Option<RequestCharge>,
    ask: Ask,
}

impl Resend {
    fn new(picked: Picked<'_>, ctx: &SelectionCtx<'_>, budget: Budget, ask: Ask) -> Self {
        let Picked {
            entry,
            slot,
            charge,
            attempt,
        } = picked;
        Self {
            state: ctx.state.clone(),
            route_id: entry.route_id,
            provider: entry.provider_name.clone(),
            caps: RouteCaps::of(entry),
            breaker: ctx.breaker,
            fail_closed: ctx.fail_closed,
            pinned_only: matches!(ctx.pin, Some(Pin::Only(p)) if p == entry.provider_id),
            budget,
            attempt,
            slot,
            max_concurrent: entry.upstream.max_concurrent,
            provider_id: entry.provider_id,
            limits: entry.upstream.usage_limits.clone(),
            charge,
            ask,
        }
    }

    pub(crate) fn mark_provider_sent(&mut self, active: &ActiveCharge) -> i64 {
        self.attempt.sent();
        let Some(mut charge) = self.charge.take() else {
            return chrono::Utc::now().timestamp_millis();
        };
        charge.mark_sent();
        let at = charge.at();
        *active.lock().unwrap_or_else(|e| e.into_inner()) = Some(charge);
        at
    }

    pub(crate) async fn block_quota(&self, block: provider_quota::QuotaBlock) {
        block.record(&self.state.redis, self.provider_id).await;
    }

    pub(crate) async fn refund_provider_request(&self, active: &ActiveCharge) {
        let charge = active.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(charge) = charge {
            charge.refund().await;
        }
    }

    /// 普通退避期间其他请求可能触发过限流，睡醒后也必须按队序领取探路名额。
    pub(crate) fn after_backoff(&mut self) -> bool {
        let Some(attempt) = Queue::new(&self.state.throttles).try_now(self.provider_id) else {
            return false;
        };
        self.attempt = attempt;
        true
    }

    /// 流式重发仍使用原路由，保留会话密文归属及计费上下文。排队时不占并发槽。
    pub(crate) async fn after_limit(
        &mut self,
        active: &ActiveCharge,
        retry: bool,
    ) -> Result<(), GatewayError> {
        loop {
            self.slot = None;
            if let Some(unused) = self.charge.take() {
                unused.release().await;
            }
            let mut queue = Queue::new(&self.state.throttles);
            self.attempt = match queue.try_now(self.provider_id) {
                Some(attempt) => attempt,
                None => queue.wait(&self.budget).await?.1,
            };
            if !self.budget.open() || !self.reserve(active).await? || !self.budget.open() {
                return Err(GatewayError::UpstreamRateLimited { retry_after: None });
            }
            if self.attempt.ready() {
                // 首次发送前临时排队、已计数的普通重试都不重复计数。
                if retry {
                    self.budget.sent();
                    super::retry::count(&self.provider);
                }
                return Ok(());
            }
        }
    }

    /// 普通暂时故障沿用原来的退避和熔断记账，不能绕过并发请求刚触发的冷却。
    pub(crate) async fn admit(&mut self, failed_ms: u32, active: &ActiveCharge) -> bool {
        self.attempt.released();
        if !matches!(self.reserve(active).await, Ok(true)) {
            return false;
        }
        let _ = self
            .state
            .health
            .record(self.route_id, failed_ms, true, self.breaker)
            .await;
        self.budget.sent();
        super::retry::count(&self.provider);
        true
    }

    async fn reserve(&mut self, active: &ActiveCharge) -> Result<bool, GatewayError> {
        let health = self
            .state
            .health
            .snapshot(self.route_id, self.breaker)
            .await;
        if health.state == tw_breaker::State::Open && !self.pinned_only {
            return Ok(false);
        }
        match provider_quota::retry_after(&self.state.redis, self.provider_id).await {
            Ok(Some(wait)) => {
                return Err(GatewayError::budget_exhausted(provider_quota::LABEL, wait));
            }
            Err(_) if self.fail_closed => return Ok(false),
            _ => {}
        }
        if self.slot.is_none()
            && let Some(max) = self.max_concurrent
        {
            match provider_slots::try_take(&self.state.redis, self.provider_id, max).await {
                Ok(Some(slot)) => self.slot = Some(slot),
                Err(_) if !self.fail_closed => (),
                _ => return Ok(false),
            }
        }
        // Assess the retry without the failed attempt's input estimate.
        // Its hold stays live if the retry cannot be sent.
        let replaces = active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(RequestCharge::id);
        let usage = provider_usage::admit(
            &self.state.redis,
            self.provider_id,
            &self.limits,
            self.ask,
            replaces,
            self.fail_closed,
            chrono::Utc::now().timestamp_millis(),
        )
        .await;
        let Ok(provider_usage::Admission::Admitted(charge)) = usage else {
            return Ok(false);
        };
        match route_caps::admit(&self.state.redis, &self.caps, self.fail_closed).await {
            Ok(Admission::Admitted) => {}
            Ok(Admission::Capped { .. }) | Err(_) => {
                if let Some(charge) = charge {
                    charge.release().await;
                }
                return Ok(false);
            }
        }
        let previous = active.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(previous) = previous {
            previous.release().await;
        }
        self.charge = charge;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn entry(provider_id: Uuid) -> RouteEntry {
        RouteEntry {
            upstream: Arc::new(crate::proxy::transport::Upstream::new(
                "https://example.invalid",
                Vec::new(),
                crate::proxy::transport::Shape::Standard,
                "p",
            )),
            provider_id,
            route_id: Uuid::new_v4(),
            provider_name: "p".into(),
            upstream_model: None,
            weight: 100,
            priority: 100,
            label: None,
            rpm_cap: None,
            tpm_cap: None,
            protocol: crate::protocol::UpstreamProtocol::OpenAiResponses,
            alternates: Vec::new(),
        }
    }

    /// Which of `a`, `b`, `a` (a second route of the holder) are left.
    fn left(pin: Option<Pin>, a: Uuid, excluded: [bool; 3]) -> [bool; 3] {
        let routes = [entry(a), entry(Uuid::new_v4()), entry(a)];
        let group: Vec<&RouteEntry> = routes.iter().collect();
        let mut excluded = excluded;
        pin_to_holder(&group, &mut excluded, pin);
        excluded.map(|x| !x)
    }

    #[tokio::test]
    async fn a_cooling_provider_yields_to_a_backup_unless_history_is_locked() {
        let throttles = super::super::new_throttles();
        let primary = Uuid::new_v4();
        let mut backup = entry(Uuid::new_v4());
        backup.priority = 200;
        backup.provider_name = "backup".into();
        let group = [&entry(primary), &backup, &entry(primary)];
        let mut queue = Queue::new(&throttles);
        let mut first = queue.try_now(primary).unwrap();
        first.sent();
        first.limited(None);
        assert!(queue.try_now(primary).is_none());
        for pin in [None, Some(Pin::First(primary)), Some(Pin::Only(primary))] {
            let mut excluded = [false; 3];
            narrow_candidates(&group, &mut excluded, &queue.pending, pin, &["p".into()]);
            assert_eq!(excluded, [true, matches!(pin, Some(Pin::Only(_))), true]);
        }
        assert!(queue.try_now(backup.provider_id).is_some());
    }

    #[test]
    fn a_pin_narrows_the_candidates_to_the_holders_routes() {
        let a = Uuid::new_v4();
        let none = [false; 3];
        assert_eq!(left(None, a, none), [true, true, true]);
        assert_eq!(left(Some(Pin::Only(a)), a, none), [true, false, true]);
        assert_eq!(left(Some(Pin::First(a)), a, none), [true, false, true]);
    }

    #[test]
    fn only_sealed_reasoning_falls_over_once_the_holder_is_out() {
        let a = Uuid::new_v4();
        // The holder tried (or capped, or broken): reasoning moves on…
        let out = [true, false, true];
        assert_eq!(left(Some(Pin::First(a)), a, out), [false, true, false]);
        // …anything else sealed has nowhere to go.
        assert_eq!(left(Some(Pin::Only(a)), a, out), [false, false, false]);
    }

    #[test]
    fn sealed_refusals_and_refusing_up_front_do_not_count_against_the_route() {
        assert!(!fails("SealedHistoryRefused", 400));
        assert!(!fails("SealedHistoryUnavailable", 409));
        assert!(!fails("Aborted", 499));
        assert!(fails("ProviderHttpError", 500));
    }

    #[test]
    fn affinity_key_isolates_concurrent_sessions_of_same_user() {
        let s1 = affinity_key(AffinityMode::Provider, "u1", "gpt-5.4", Some("tws-sess-a"));
        let s2 = affinity_key(AffinityMode::Provider, "u1", "gpt-5.4", Some("tws-sess-b"));
        let s1_again = affinity_key(
            AffinityMode::Provider,
            "u1",
            "gpt-5.4",
            Some("  tws-sess-a  "),
        );
        let unscoped = affinity_key(AffinityMode::Provider, "u1", "gpt-5.4", None);

        assert_eq!(s1, s1_again, "同一会话必须映射到同一亲和 Key");
        assert_ne!(s1, s2, "同用户并发多会话必须相互隔离，避免缓存乒乓");
        assert_ne!(s1, unscoped);
        assert!(s1.starts_with("affinity:provider:u1:gpt-5.4:"));
        assert_eq!(unscoped, "affinity:provider:u1:gpt-5.4");
    }

    #[test]
    fn priority_tier_keeps_highest_available_and_falls_over_when_broken() {
        let mut r1 = entry(Uuid::new_v4());
        r1.priority = 10;
        r1.provider_name = "primary-a".into();
        let mut r2 = entry(Uuid::new_v4());
        r2.priority = 10;
        r2.provider_name = "primary-b".into();
        let mut r3 = entry(Uuid::new_v4());
        r3.priority = 50;
        r3.provider_name = "backup".into();
        let group = [&r1, &r2, &r3];

        let mut excluded = [false, false, false];
        assert_eq!(apply_priority_tier(&group, &mut excluded), Some(10));
        assert_eq!(excluded, [false, false, true]);

        assert!(apply_provider_preferences(
            &group,
            &mut excluded,
            &["primary-b".into()]
        ));
        assert_eq!(excluded, [true, false, true]);

        let mut excluded_down = [true, true, false];
        assert_eq!(apply_priority_tier(&group, &mut excluded_down), Some(50));
        assert_eq!(excluded_down, [true, true, false]);
    }
}
