use std::collections::HashMap;
use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
};
use fred::clients::Client;
use fred::interfaces::{HashesInterface, KeysInterface};
use fred::types::{Expiration, SetOptions};
use serde::Serialize;
use serde_json::Value;
use think_watch_common::errors::AppError;
use think_watch_common::models::Provider;
use think_watch_gateway::chatgpt_account::{ACCOUNT_META_FIELD, AccountMeta};
use think_watch_gateway::provider_quota::{
    CachedStatusSnapshot, QuotaBlock, ReadingSource, STATUS_SNAPSHOT_HASH, save_status_snapshot,
};
use tw_gateway::balances::{self, Detection, Plan, Step};
use uuid::Uuid;

use crate::{app::AppState, middleware::auth_guard::AuthUser};

const STATUS_POLL_LOCK_KEY: &str = "provider:status_poll_lock";
const SETTING_POLL_ENABLED: &str = "gateway.provider_status_poll_enabled";
const SETTING_POLL_INTERVAL_SECS: &str = "gateway.provider_status_poll_interval_secs";
const DEFAULT_POLL_INTERVAL_SECS: u64 = 900;
const MIN_POLL_INTERVAL_SECS: u64 = 300;

/// 返回给管理端列表与总览页的提供商账号与额度/余额状态摘要。
#[derive(Debug, Clone, Serialize)]
pub struct ProviderStatusSummary {
    pub provider_id: Uuid,
    pub name: String,
    pub display_name: String,
    pub provider_type: String,
    pub is_active: bool,
    pub quota_exhausted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_meta: Option<AccountMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<tw_api::Balance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription: Option<tw_api::ChatgptUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn extract_account_meta(config: &Value) -> Option<AccountMeta> {
    config
        .get(ACCOUNT_META_FIELD)
        .and_then(|value| serde_json::from_value::<AccountMeta>(value.clone()).ok())
}

pub(crate) async fn status_revision(redis: &Client) -> Result<Option<String>, fred::error::Error> {
    redis.hget(STATUS_SNAPSHOT_HASH, "_revision").await
}

pub(crate) fn watch_account_quota(
    redis: Client,
    id: Uuid,
    account: &think_watch_gateway::chatgpt_account::Account,
) {
    let mut readings = account.subscribe_quota();
    // Dropping the old router drops its senders and terminates these workers.
    tokio::spawn(async move {
        while readings.changed().await.is_ok() {
            let reading = readings.borrow_and_update().clone();
            if let Some(reading) = reading {
                let usage = tw_api::ChatgptUsage {
                    windows: reading.windows,
                    reset_credits: None,
                };
                save_status_snapshot(
                    &redis,
                    id,
                    None,
                    Some(usage),
                    reading.observed_at_ms,
                    ReadingSource::Headers,
                )
                .await;
            }
        }
    });
}

/// 内部核心：读取单个提供商余额（不检查 HTTP 权限）。
async fn fetch_provider_balance(
    state: &AppState,
    provider: &Provider,
) -> Result<Option<tw_api::Balance>, AppError> {
    if matches!(provider.provider_type.as_str(), super::CHATGPT | "bedrock")
        || provider.config_json.get("signed_in").is_some()
    {
        return Ok(None);
    }
    let options = super::ProviderOptions::from_config(&provider.config_json);
    let Some(plan) = balances::plan(&options.balance, &provider.base_url) else {
        return Ok(None);
    };
    super::validate_base_url(
        &provider.provider_type,
        &provider.base_url,
        &state.url_validator,
    )?;
    let headers = super::decrypt_headers_from_config(
        &provider.config_json,
        &state.config.encryption_key,
        &provider.name,
    );
    let provider_config = tw_config::Provider {
        headers: tw_config::Headers::new(
            headers
                .into_iter()
                .map(|header| tw_config::Header {
                    name: header.key,
                    value: tw_config::Secret::new(header.value),
                })
                .collect(),
        ),
        ..Default::default()
    };
    let Some(authorization) = balances::authorization(&provider_config) else {
        return Ok(None);
    };
    let step = match plan {
        Plan::Known(source) => Step::Read(source),
        Plan::Custom(custom) => Step::Custom(custom),
        Plan::Detect => Step::Detect,
    };
    let client = super::outbound_client(state, options.proxy.as_deref())?;
    let started = now_ms();
    let result = balances::run(&client, step, &provider.base_url, &authorization).await;
    if let Some(Detection::Undecided(error)) = result.detection {
        return Err(AppError::ServiceUnavailable(error.text));
    }
    let fresh = result
        .read
        .map(|(source, reading)| balances::tracker::fresh(source, reading, now_ms()));
    if let Some(reading) = &fresh {
        let source = if reading.error.is_none()
            && (reading.wallet.is_some() || reading.quota.is_some() || !reading.windows.is_empty())
        {
            ReadingSource::Confirmed
        } else {
            ReadingSource::Inconclusive
        };
        save_status_snapshot(
            &state.redis,
            provider.id,
            fresh.clone(),
            None,
            started,
            source,
        )
        .await;
    }
    Ok(fresh)
}

/// Read the saved provider's balance using Core's source detection and parser.
pub async fn read_balance(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Option<tw_api::Balance>>, AppError> {
    auth.require_global_permission(&state.db, "providers:read")
        .await?;
    let provider = super::repo::find_live(&state.db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".into()))?;
    fetch_provider_balance(&state, &provider).await.map(Json)
}

/// 调用 ChatGPT 账号后端的 `wham/{path}` 接口（额度查询、重置卡列表与核销）。
/// 遇到 401 时刷新 access token 重发一次；核销请求携带相同幂等键，401 说明未被处理，重试安全。
async fn chatgpt_account_call(
    state: &AppState,
    provider_id: Uuid,
    proxy: Option<&str>,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
    unavailable_msg: &'static str,
) -> Result<Value, AppError> {
    use think_watch_gateway::chatgpt_account::Account;
    use tw_gateway::chatgpt;

    let client = super::outbound_client(state, proxy)?;
    let unavailable = || AppError::ServiceUnavailable(unavailable_msg.into());
    let account = Account::new(
        state.db.clone(),
        provider_id,
        state.config.encryption_key.clone(),
    );
    let url = chatgpt::wham_url(chatgpt::BASE_URL, path);
    let headers = account.headers(&client, None).await.map_err(|error| {
        tracing::warn!(%provider_id, path, %error, "获取 ChatGPT 账号凭据失败");
        unavailable()
    })?;
    let sent_at = std::time::Instant::now();
    let mut response = chatgpt::account_api::send(&client, method.clone(), &url, &headers, body)
        .await
        .map_err(|error| {
            tracing::warn!(%provider_id, path, code = error.code, "请求 ChatGPT 后端失败");
            unavailable()
        })?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        let fresh = account
            .headers_after_401(&client, &headers, sent_at)
            .await
            .map_err(|error| {
                tracing::warn!(%provider_id, path, %error, "401 后刷新 ChatGPT 账号凭据失败");
                unavailable()
            })?;
        if fresh != headers {
            drop(response);
            response = chatgpt::account_api::send(&client, method, &url, &fresh, body)
                .await
                .map_err(|error| {
                    tracing::warn!(%provider_id, path, code = error.code, "刷新凭据后重发 ChatGPT 后端请求失败");
                    unavailable()
                })?;
        }
    }
    chatgpt::account_api::decode(response)
        .await
        .map_err(|error| {
            tracing::warn!(%provider_id, path, code = error.code, "解析 ChatGPT 后端响应失败");
            unavailable()
        })
}

/// 校验核销重置卡的请求参数，并构造发往 ChatGPT 后端的请求体。
fn validate_reset_request(req: &tw_api::ResetCreditUse) -> Result<Value, AppError> {
    let key = req.idempotency_key.trim();
    if key.is_empty() || key.len() > 128 || key.chars().any(|c| c.is_control()) {
        return Err(AppError::BadRequest(
            "Idempotency key cannot be empty, longer than 128 characters, or contain control characters"
                .into(),
        ));
    }
    let mut body = serde_json::json!({ "redeem_request_id": key });
    if let Some(id) = req
        .credit_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        body["credit_id"] = Value::from(id);
    }
    Ok(body)
}

/// 解析 ChatGPT 后端返回的重置卡清单。
fn parse_reset_credits(value: Value) -> Result<tw_api::ResetCredits, AppError> {
    serde_json::from_value(value).map_err(|error| {
        tracing::warn!(%error, "无法识别 ChatGPT 重置卡清单");
        AppError::ServiceUnavailable("The list of reset credits could not be read".into())
    })
}

/// 解析 ChatGPT 后端返回的核销结果。
fn parse_reset_credit_used(value: &Value) -> Result<tw_api::ResetCreditUsed, AppError> {
    let code = value["code"]
        .as_str()
        .ok_or_else(|| {
            tracing::warn!("ChatGPT 核销重置卡响应缺少 code 字段");
            AppError::ServiceUnavailable(
                "The result of using the reset credit could not be read".into(),
            )
        })?
        .to_ascii_lowercase();
    Ok(tw_api::ResetCreditUsed {
        code,
        windows_reset: value["windows_reset"].as_i64().unwrap_or(0),
    })
}

/// 核销重置卡成功后，立即清除该提供商关联路由（含合成路由）的熔断状态与滚动错误窗口。
async fn recover_provider_routes(state: &AppState, provider_id: Uuid) {
    let route_ids: Vec<Uuid> =
        match sqlx::query_scalar("SELECT id FROM model_routes WHERE provider_id = $1")
            .bind(provider_id)
            .fetch_all(&state.db)
            .await
        {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(%provider_id, %error, "查询提供商路由列表以恢复熔断状态失败");
                Vec::new()
            }
        };
    let tracker = think_watch_gateway::health::HealthTracker::new(state.redis.clone());
    // 同步恢复无显式路由时使用的合成前缀路由（其 route_id 为 provider_id）
    tracker.recover(provider_id).await;
    for route_id in route_ids {
        tracker.recover(route_id).await;
    }
}

/// 加载已启用的 ChatGPT 账号提供商；非 ChatGPT 类型直接拒绝。
async fn active_chatgpt_provider(
    state: &AppState,
    id: Uuid,
) -> Result<think_watch_common::models::Provider, AppError> {
    let provider = super::repo::find_live(&state.db, id)
        .await?
        .filter(|provider| provider.is_active)
        .ok_or_else(|| AppError::NotFound("Active provider not found".into()))?;
    if provider.provider_type != super::CHATGPT {
        return Err(AppError::BadRequest(
            "Only ChatGPT account providers support quota reset credits".into(),
        ));
    }
    Ok(provider)
}

/// 内部核心：读取单个提供商订阅额度（ChatGPT / Z.ai），并在成功时写入 Redis 快照缓存。
async fn fetch_provider_subscription_quota(
    state: &AppState,
    provider: &Provider,
) -> Result<Option<tw_api::ChatgptUsage>, AppError> {
    use tw_gateway::{chatgpt, glm};
    let started = now_ms();
    let options = super::ProviderOptions::from_config(&provider.config_json);
    let unavailable =
        || AppError::ServiceUnavailable("The subscription quota could not be read".into());
    if provider.provider_type == super::CHATGPT {
        let value = chatgpt_account_call(
            state,
            provider.id,
            options.proxy.as_deref(),
            reqwest::Method::GET,
            "usage",
            None,
            "The subscription quota could not be read",
        )
        .await?;
        let (usage, available) = chatgpt::account_api::usage(&value, now_ms());
        save_status_snapshot(
            &state.redis,
            provider.id,
            None,
            Some(usage.clone()),
            started,
            ReadingSource::chatgpt(&value, available),
        )
        .await;
        return Ok(Some(usage));
    }
    let client = super::outbound_client(state, options.proxy.as_deref())?;
    let Some(url) = glm::Sites::default().quota_url(&provider.base_url) else {
        return Ok(None);
    };
    let Some(key) = super::decrypt_headers_from_config(
        &provider.config_json,
        &state.config.encryption_key,
        &provider.name,
    )
    .into_iter()
    .find(|header| header.key.eq_ignore_ascii_case("x-api-key") && !header.value.is_empty()) else {
        return Ok(None);
    };
    match glm::read(&client, &url, &key.value).await {
        glm::Answer::Quota(quota) => {
            let usage = tw_api::ChatgptUsage {
                windows: quota
                    .windows
                    .iter()
                    .map(tw_api::QuotaWindow::from)
                    .collect(),
                reset_credits: None,
            };
            save_status_snapshot(
                &state.redis,
                provider.id,
                None,
                Some(usage.clone()),
                started,
                if usage.windows.is_empty() {
                    ReadingSource::Inconclusive
                } else {
                    ReadingSource::Confirmed
                },
            )
            .await;
            Ok(Some(usage))
        }
        glm::Answer::NoPlan => Ok(None),
        glm::Answer::Rejected | glm::Answer::Failed => Err(unavailable()),
    }
}

/// Fetch only the subscription's quota fields. Credentials, email and
/// upstream account metadata stay on the server.
pub async fn read_subscription_quota(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Option<tw_api::ChatgptUsage>>, AppError> {
    auth.require_global_permission(&state.db, "providers:read")
        .await?;
    let provider = super::repo::find_live(&state.db, id)
        .await?
        .filter(|provider| provider.is_active)
        .ok_or_else(|| AppError::NotFound("Active provider not found".into()))?;
    fetch_provider_subscription_quota(&state, &provider)
        .await
        .map(Json)
}

/// 批量返回全部活跃提供商的脱敏账号状态与 Redis 缓存中的余额/订阅额度快照。
pub async fn list_provider_status_summary(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<ProviderStatusSummary>>, AppError> {
    auth.require_global_permission(&state.db, "providers:read")
        .await?;
    let providers = super::repo::list_live(&state.db).await?;
    let raw_map: HashMap<String, String> = state
        .redis
        .hgetall(STATUS_SNAPSHOT_HASH)
        .await
        .unwrap_or_default();
    let summaries = providers
        .into_iter()
        .map(|provider| {
            let cached = raw_map
                .get(&provider.id.to_string())
                .and_then(|raw| serde_json::from_str::<CachedStatusSnapshot>(raw).ok());
            ProviderStatusSummary {
                provider_id: provider.id,
                name: provider.name,
                display_name: provider.display_name,
                provider_type: provider.provider_type,
                is_active: provider.is_active,
                quota_exhausted: cached
                    .as_ref()
                    .is_some_and(|c| c.block_at(now_ms()).is_some()),
                account_meta: extract_account_meta(&provider.config_json),
                balance: cached.as_ref().and_then(|c| c.balance.clone()),
                subscription: cached.as_ref().and_then(|c| c.subscription.clone()),
                fetched_at_ms: cached.and_then(|c| c.fetched_at_ms),
            }
        })
        .collect();
    Ok(Json(summaries))
}

/// 立即刷新单个提供商的余额或订阅额度，更新 Redis 快照并返回最新摘要。
pub async fn refresh_provider_status(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ProviderStatusSummary>, AppError> {
    auth.require_global_permission(&state.db, "providers:read")
        .await?;
    let provider = super::repo::find_live(&state.db, id)
        .await?
        .filter(|provider| provider.is_active)
        .ok_or_else(|| AppError::NotFound("Active provider not found".into()))?;

    let started = now_ms();
    let (balance, subscription) = if subscription_provider(&provider) {
        let sub = fetch_provider_subscription_quota(&state, &provider).await?;
        (None, sub)
    } else {
        let bal = fetch_provider_balance(&state, &provider).await?;
        (bal, None)
    };
    if balance.is_none() && subscription.is_none() {
        save_status_snapshot(
            &state.redis,
            id,
            None,
            None,
            started,
            ReadingSource::Inconclusive,
        )
        .await;
    }
    // Honor a concurrent observation or a block retained on an incomplete read.
    let cached: Option<String> = state
        .redis
        .hget(STATUS_SNAPSHOT_HASH, id.to_string())
        .await
        .ok()
        .flatten();
    let snapshot = cached
        .and_then(|v| serde_json::from_str::<CachedStatusSnapshot>(&v).ok())
        .unwrap_or(CachedStatusSnapshot {
            balance,
            subscription,
            fetched_at_ms: Some(started),
            blocked: None,
        });
    let quota_exhausted = snapshot.block_at(now_ms()).is_some();
    // 刷新可能触发令牌更新并改写 account_meta，因此重读数据库以反映最新账号元数据
    let latest_meta = super::repo::find_live(&state.db, id)
        .await?
        .and_then(|row| extract_account_meta(&row.config_json))
        .or_else(|| extract_account_meta(&provider.config_json));
    Ok(Json(ProviderStatusSummary {
        provider_id: provider.id,
        name: provider.name,
        display_name: provider.display_name,
        provider_type: provider.provider_type,
        is_active: provider.is_active,
        quota_exhausted,
        account_meta: latest_meta,
        balance: snapshot.balance,
        subscription: snapshot.subscription,
        fetched_at_ms: snapshot.fetched_at_ms,
    }))
}

fn subscription_provider(provider: &Provider) -> bool {
    provider.provider_type == super::CHATGPT
        || provider.config_json.get("signed_in").is_some()
        || provider.config_json.get("preset").and_then(Value::as_str) == Some("zai")
}

/// Check reset deadlines every minute. Regular reads are only due after
/// a full interval without an observation. A reset bypasses that interval.
fn poll_reason(snapshot: &CachedStatusSnapshot, now: u64, interval_secs: u64) -> Option<u64> {
    let reset = snapshot.subscription.as_ref().and_then(|usage| {
        usage
            .windows
            .iter()
            .filter_map(|w| w.resets_at_ms)
            .filter(|&at| at <= now)
            .max()
    });
    let reset = reset.max(snapshot.blocked.and_then(|block| match block {
        QuotaBlock::Until(at) if at <= now => Some(at),
        _ => None,
    }));
    if reset.is_some() {
        return reset;
    }
    let stale = snapshot
        .fetched_at_ms
        .is_none_or(|at| now.saturating_sub(at) >= interval_secs * 1000);
    stale.then_some(0)
}

pub fn spawn_provider_status_loop(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let enabled = state
                .dynamic_config
                .get(SETTING_POLL_ENABLED)
                .await
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if !enabled {
                continue;
            }
            let interval_secs = state
                .dynamic_config
                .get(SETTING_POLL_INTERVAL_SECS)
                .await
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_POLL_INTERVAL_SECS)
                .max(MIN_POLL_INTERVAL_SECS);
            let lock_ttl = 50;
            let acquired: Result<Option<String>, _> = state
                .redis
                .set(
                    STATUS_POLL_LOCK_KEY,
                    Uuid::new_v4().to_string(),
                    Some(Expiration::EX(lock_ttl)),
                    Some(SetOptions::NX),
                    false,
                )
                .await;
            if !matches!(acquired, Ok(Some(_))) {
                continue;
            }
            let providers = match super::repo::list_live(&state.db).await {
                Ok(list) => list,
                Err(error) => {
                    tracing::warn!(%error, "后台巡检读取提供商列表失败");
                    continue;
                }
            };
            let Ok(snapshots): Result<HashMap<String, String>, _> =
                state.redis.hgetall(STATUS_SNAPSHOT_HASH).await
            else {
                continue;
            };
            let now = now_ms();
            let mut due: Vec<_> = providers
                .into_iter()
                .filter(|p| p.is_active)
                .filter_map(|provider| {
                    let snapshot = snapshots
                        .get(&provider.id.to_string())
                        .and_then(|raw| serde_json::from_str::<CachedStatusSnapshot>(raw).ok())
                        .unwrap_or_default();
                    let reset = poll_reason(&snapshot, now, interval_secs)?;
                    Some((provider, reset, snapshot.fetched_at_ms))
                })
                .collect();
            // Resets first, then accounts with the oldest or missing readings.
            due.sort_by_key(|(_, reset, at)| (*reset == 0, *at));
            for (provider, reset, _) in due {
                // Per-provider leases cover overlapping sweeps, failed reads
                // and unsupported balance sources. A new reset has its own key.
                let key = format!("provider:poll:{}:{}", provider.id, reset);
                let lease: Result<Option<String>, _> = state
                    .redis
                    .set(
                        key,
                        "1",
                        Some(Expiration::EX(interval_secs as i64)),
                        Some(SetOptions::NX),
                        false,
                    )
                    .await;
                if !matches!(lease, Ok(Some(_))) {
                    continue;
                }
                let res = if subscription_provider(&provider) {
                    fetch_provider_subscription_quota(&state, &provider)
                        .await
                        .map(|_| ())
                } else {
                    fetch_provider_balance(&state, &provider).await.map(|_| ())
                };
                if let Err(error) = res {
                    tracing::debug!(provider = %provider.name, %error, "后台巡检刷新提供商状态跳过");
                }
                // 逐个提供商限速间隔，降低触发上游风控风险
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    });
}

/// 查询 ChatGPT 账号上的额度重置卡清单（`GET /api/admin/providers/{id}/subscription-resets`）。
pub async fn list_subscription_resets(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<tw_api::ResetCredits>, AppError> {
    auth.require_global_permission(&state.db, "providers:read")
        .await?;
    let provider = active_chatgpt_provider(&state, id).await?;
    let options = super::ProviderOptions::from_config(&provider.config_json);
    let value = chatgpt_account_call(
        &state,
        id,
        options.proxy.as_deref(),
        reqwest::Method::GET,
        "rate-limit-reset-credits",
        None,
        "The list of reset credits could not be read",
    )
    .await?;
    parse_reset_credits(value).map(Json)
}

/// 使用一张 ChatGPT 额度重置卡（`POST /api/admin/providers/{id}/subscription-resets`）。
/// 重置卡消耗后无法撤回，仅在管理员明确触发时调用，网关自身从不自动使用。
pub async fn use_subscription_reset(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<tw_api::ResetCreditUse>,
) -> Result<Json<tw_api::ResetCreditUsed>, AppError> {
    auth.require_global_permission(&state.db, "providers:update")
        .await?;
    let body = validate_reset_request(&req)?;
    let provider = active_chatgpt_provider(&state, id).await?;
    let options = super::ProviderOptions::from_config(&provider.config_json);
    let value = chatgpt_account_call(
        &state,
        id,
        options.proxy.as_deref(),
        reqwest::Method::POST,
        "rate-limit-reset-credits/consume",
        Some(&body),
        "The reset credit could not be used",
    )
    .await?;
    let used = parse_reset_credit_used(&value)?;
    tracing::info!(
        provider_id = %id,
        provider = %provider.name,
        code = %used.code,
        windows_reset = used.windows_reset,
        "管理员请求使用 ChatGPT 额度重置卡"
    );
    state.audit.log(
        auth.audit("provider.subscription_reset_used")
            .resource("provider")
            .resource_id(id.to_string())
            .detail(serde_json::json!({
                "name": &provider.name,
                "code": &used.code,
                "windows_reset": used.windows_reset,
                "credit_id": req.credit_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            })),
    );
    if matches!(used.code.as_str(), "reset" | "already_redeemed") {
        recover_provider_routes(&state, id).await;
        // 核销成功后顺带同步更新 Redis 额度缓存，让列表与总览即时反映最新额度
        let _ = fetch_provider_subscription_quota(&state, &provider).await;
    }
    Ok(Json(used))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traffic_postpones_polling_but_resets_are_due_immediately() {
        let mut snapshot = CachedStatusSnapshot::default();
        assert_eq!(poll_reason(&snapshot, 1000, 900), Some(0));
        snapshot.fetched_at_ms = Some(1000);
        assert_eq!(poll_reason(&snapshot, 900_999, 900), None);
        assert_eq!(poll_reason(&snapshot, 901_000, 900), Some(0));
        snapshot.subscription = Some(
            serde_json::from_value(serde_json::json!({
                "windows": [
                    {"window": "weekly", "used_percent": 5, "resets_at_ms": 3000},
                    {"window": "5h", "used_percent": 100, "resets_at_ms": 2000}
                ]
            }))
            .unwrap(),
        );
        assert_eq!(poll_reason(&snapshot, 1999, 900), None);
        assert_eq!(poll_reason(&snapshot, 2000, 900), Some(2000));
        assert_eq!(poll_reason(&snapshot, 3000, 900), Some(3000));
    }

    #[test]
    fn validate_reset_request_accepts_valid_key_and_optional_credit_id() {
        let with_id = validate_reset_request(&tw_api::ResetCreditUse {
            idempotency_key: "  prov-1:credit-1:100  ".into(),
            credit_id: Some("  credit-1 ".into()),
        })
        .expect("合法参数应通过校验");
        assert_eq!(
            with_id,
            serde_json::json!({
                "redeem_request_id": "prov-1:credit-1:100",
                "credit_id": "credit-1",
            })
        );

        let without_id = validate_reset_request(&tw_api::ResetCreditUse {
            idempotency_key: "key-only".into(),
            credit_id: Some("   ".into()),
        })
        .expect("空白 credit_id 应自动忽略");
        assert_eq!(
            without_id,
            serde_json::json!({ "redeem_request_id": "key-only" })
        );
    }

    #[test]
    fn validate_reset_request_rejects_empty_long_or_control_keys() {
        for bad in ["", "   ", &"a".repeat(129), "bad\nkey", "bad\tkey"] {
            let err = validate_reset_request(&tw_api::ResetCreditUse {
                idempotency_key: bad.to_string(),
                credit_id: None,
            })
            .expect_err("非法幂等键必须拒绝");
            assert!(matches!(err, AppError::BadRequest(_)));
        }
    }

    #[test]
    fn parse_reset_credits_reads_list_and_rejects_malformed_payload() {
        let parsed = parse_reset_credits(serde_json::json!({
            "available_count": 1,
            "credits": [
                {
                    "id": "rc-1",
                    "reset_type": "codex",
                    "status": "available",
                    "granted_at": "2026-10-01T00:00:00Z",
                    "expires_at": "2026-12-31T00:00:00Z",
                    "title": "额度重置卡"
                }
            ]
        }))
        .expect("合法重置卡清单应正常解析");
        assert_eq!(parsed.available_count, 1);
        assert_eq!(parsed.credits.len(), 1);
        assert_eq!(parsed.credits[0].id, "rc-1");
        assert_eq!(parsed.credits[0].status, "available");

        let err = parse_reset_credits(serde_json::json!({ "unexpected": true }))
            .expect_err("缺少必要字段应返回错误");
        assert!(matches!(err, AppError::ServiceUnavailable(_)));
    }

    #[test]
    fn parse_reset_credit_used_normalizes_code_and_defaults_windows_reset() {
        let reset = parse_reset_credit_used(&serde_json::json!({
            "code": "RESET",
            "windows_reset": 2
        }))
        .expect("合法核销结果应正常解析");
        assert_eq!(reset.code, "reset");
        assert_eq!(reset.windows_reset, 2);

        let no_op = parse_reset_credit_used(&serde_json::json!({
            "code": "Nothing_To_Reset"
        }))
        .expect("缺少 windows_reset 时默认应为 0");
        assert_eq!(no_op.code, "nothing_to_reset");
        assert_eq!(no_op.windows_reset, 0);

        let err = parse_reset_credit_used(&serde_json::json!({ "windows_reset": 1 }))
            .expect_err("缺少 code 字段必须返回错误");
        assert!(matches!(err, AppError::ServiceUnavailable(_)));
    }
}
