use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Semaphore};
#[cfg(test)]
use tw_config::ReasoningEffort;
use tw_config::{ModelSpec, ReasoningLevel, ReportedSpec};
use tw_gateway::agent_catalog::reported;
use uuid::Uuid;

use super::transport::Shape;
use super::{GatewayRequestIdentity, GatewayState};
use crate::call_ctx::{CallCtx, substitute_template};
use crate::health::{CircuitBreakerConfig, HealthTracker};
use crate::model_mapping::ModelMapper;
use crate::router::{ModelRouter, RouteEntry};
use think_watch_common::resources;
use tw_gateway::codex_stock::{self, Stock};

#[derive(Default, Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelDiscovery {
    aliases: BTreeMap<String, Alias>,
    profiles: BTreeMap<Uuid, BTreeMap<String, ModelSpec>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Alias {
    pub targets: Vec<String>,
    #[serde(default)]
    pub hide_original: bool,
}

impl ModelDiscovery {
    pub const KEY: &str = "gateway.model_discovery";

    pub fn parse(value: Value) -> Result<Self, String> {
        let cfg: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        let valid_name = |name: &str| {
            !name.is_empty()
                && name.len() <= 256
                && !name.contains(char::is_whitespace)
                && !name.contains('*')
                && !name.contains(char::is_control)
        };
        if cfg.aliases.len() > 256 || cfg.profiles.values().map(BTreeMap::len).sum::<usize>() > 1024
        {
            return Err("Model discovery supports at most 256 aliases and 1024 profiles".into());
        }
        for (name, alias) in &cfg.aliases {
            if !valid_name(name) || alias.targets.is_empty() || alias.targets.len() > 16 {
                return Err("Aliases require an exact name and 1 to 16 target models".into());
            }
            let mut seen = std::collections::HashSet::new();
            for target in &alias.targets {
                if !valid_name(target) || cfg.aliases.contains_key(target) {
                    return Err(
                        "Alias targets require exact model IDs and cannot point to another alias"
                            .into(),
                    );
                }
                if !seen.insert(target.as_str()) {
                    return Err(format!(
                        "Alias '{name}' contains duplicate target '{target}'"
                    ));
                }
            }
        }
        for (provider, models) in &cfg.profiles {
            let provider = provider.to_string();
            for (name, spec) in models {
                if !valid_name(name) {
                    return Err("Model capability profiles require exact upstream model IDs".into());
                }
                tw_config::check_model_spec(&provider, name, Some(spec))
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(cfg)
    }

    pub fn validate_aliases(
        &self,
        router: &ModelRouter,
        existing: &std::collections::HashSet<String>,
    ) -> Result<(), String> {
        for (name, alias) in &self.aliases {
            if existing.contains(name) || router.has_model_name(name) {
                return Err(format!("Alias '{name}' conflicts with an existing model"));
            }
            for target in &alias.targets {
                if !router.can_route_alias_target(target) {
                    return Err(format!(
                        "Alias '{name}' target '{target}' has no active route"
                    ));
                }
            }
        }
        Ok(())
    }

    pub async fn load_from(
        dynamic_config: &think_watch_common::dynamic_config::DynamicConfig,
        router: &ModelRouter,
    ) -> Self {
        let mut cfg = dynamic_config
            .get(Self::KEY)
            .await
            .and_then(|v| Self::parse(v).ok())
            .unwrap_or_default();
        // A model created after an alias was saved always keeps its name.
        cfg.aliases.retain(|name, alias| {
            if router.has_model_name(name) {
                return false;
            }
            alias
                .targets
                .retain(|target| router.can_route_alias_target(target));
            !alias.targets.is_empty()
        });
        cfg
    }

    pub(super) async fn load(state: &GatewayState) -> Self {
        let router = state.router.load();
        Self::load_from(&state.dynamic_config, &router).await
    }

    /// 返回别名配置的有序候选目标列表；非别名返回 `None`。
    pub fn alias_targets(&self, model: &str) -> Option<&[String]> {
        self.aliases.get(model).map(|a| a.targets.as_slice())
    }

    /// 返回首选解析目标（供无状态列表/映射使用）。
    pub fn resolve(&self, model: &str) -> String {
        self.aliases
            .get(model)
            .and_then(|a| a.targets.first())
            .cloned()
            .unwrap_or_else(|| model.into())
    }

    /// 按候选顺序解析多目标别名：优先选择首个调用者有权限且至少存在一条未熔断路由的目标模型；
    /// 若全部候选目标均已熔断，则回落到首个有权限且存在路由的目标模型。
    pub async fn resolve_best(
        &self,
        model: &str,
        router: &ModelRouter,
        health: &HealthTracker,
        breaker: CircuitBreakerConfig,
        identity: Option<&GatewayRequestIdentity>,
    ) -> String {
        let Some(alias) = self.aliases.get(model) else {
            return model.into();
        };
        let mut first_routed: Option<&str> = None;
        for target in &alias.targets {
            if identity.is_some_and(|id| !id.may_call(target)) {
                continue;
            }
            let Some(routes) = router.route(target) else {
                continue;
            };
            if first_routed.is_none() {
                first_routed = Some(target.as_str());
            }
            for route in routes {
                let snap = health.snapshot(route.route_id, breaker).await;
                if snap.state != tw_breaker::State::Open
                    && !health.quota_exhausted(route.provider_id).await
                {
                    return target.clone();
                }
            }
        }
        first_routed
            .or_else(|| alias.targets.first().map(String::as_str))
            .unwrap_or(model)
            .to_string()
    }

    pub(super) fn mapper(&self) -> ModelMapper {
        ModelMapper::from_config(
            self.aliases
                .iter()
                .filter_map(|(name, a)| a.targets.first().map(|t| (name.clone(), t.clone())))
                .collect(),
        )
    }

    pub(super) fn apply_visibility(
        &self,
        models: &mut Vec<String>,
        router: &ModelRouter,
        identity: &GatewayRequestIdentity,
    ) {
        for (name, alias) in &self.aliases {
            let callable = alias
                .targets
                .iter()
                .any(|target| identity.may_call(target) && router.route(target).is_some());
            if callable {
                models.push(name.clone());
            }
        }
        models.retain(|name| {
            !self
                .aliases
                .values()
                .any(|a| a.hide_original && a.targets.iter().any(|target| target == name))
        });
        models.sort_unstable();
        models.dedup();
    }

    pub(super) fn profile(&self, provider: Uuid, model: &str) -> Option<&ModelSpec> {
        self.profiles.get(&provider)?.get(model)
    }
}

pub(super) struct ModelMetadata {
    lite_disabled: bool,
    pub(super) reported: ReportedSpec,
    pub(super) hints: tw_gateway::agent_catalog::AgentHints,
    native: Option<Value>,
}

type Metadata = BTreeMap<String, ModelMetadata>;
type MetadataKey = (String, String);
type MetadataEntry = (Instant, Arc<Metadata>);

#[derive(Default)]
pub(crate) struct MetadataCache(Mutex<HashMap<MetadataKey, MetadataEntry>>);

impl MetadataCache {
    async fn lookup(&self, key: &MetadataKey) -> Option<Arc<Metadata>> {
        let mut cache = self.0.lock().await;
        cache.retain(|_, (expires, _)| *expires > Instant::now());
        cache.get(key).map(|(_, specs)| specs.clone())
    }

    async fn store(&self, key: MetadataKey, specs: Arc<Metadata>, ttl: Duration) {
        if ttl.is_zero() {
            return;
        }
        let mut cache = self.0.lock().await;
        if cache.len() < 16 {
            cache.insert(key, (Instant::now() + ttl, specs));
        }
    }
}

static CATALOG_FETCHES: Semaphore = Semaphore::const_new(8);

/// LiteLLM 价目表定期刷新间隔：成功后每 6 小时刷新，失败后 30 分钟重试。
const PRICING_REFRESH_INTERVAL: Duration = Duration::from_secs(6 * 3600);
const PRICING_RETRY_INTERVAL: Duration = Duration::from_secs(30 * 60);
const PRICING_FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const PRICING_MAX_BYTES: usize = 16 * 1024 * 1024;

/// 进程级可热替换的 LiteLLM 价目表，启动先用内置快照，后台定期联网拉取最新数据覆盖。
fn price_book_store() -> &'static arc_swap::ArcSwap<tw_pricing::PriceBook> {
    static BOOK: std::sync::OnceLock<arc_swap::ArcSwap<tw_pricing::PriceBook>> =
        std::sync::OnceLock::new();
    BOOK.get_or_init(|| {
        let book = tw_pricing::PriceBook::builtin().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "内置 LiteLLM 价目表加载失败，降级为空价目表");
            tw_pricing::PriceBook::new(
                Arc::new(tw_pricing::Table::empty()),
                tw_pricing::PricingConfig::default(),
                std::iter::empty::<(String, String)>(),
            )
        });
        arc_swap::ArcSwap::from_pointee(book)
    })
}

/// 读取当前生效的 LiteLLM 价目表（内置快照或最新后台拉取结果）。
pub(crate) fn price_book() -> Arc<tw_pricing::PriceBook> {
    price_book_store().load_full()
}

/// 用拉取到的 LiteLLM JSON 字节流解析并热替换全局价目表，返回模型总数。
pub(crate) fn refresh_price_book_from_bytes(
    raw: &[u8],
    date: String,
) -> Result<usize, tw_pricing::PricingError> {
    let table = tw_pricing::Table::fetched(raw, date)?;
    let count = table.len();
    let book = tw_pricing::PriceBook::new(
        Arc::new(table),
        tw_pricing::PricingConfig::default(),
        std::iter::empty::<(String, String)>(),
    );
    price_book_store().store(Arc::new(book));
    Ok(count)
}

static PRICE_CHECK: std::sync::Mutex<Option<(String, bool)>> = std::sync::Mutex::new(None);

pub async fn model_data() -> Vec<tw_api::ModelDataSource> {
    let mut data = tw_gateway::agent_catalog::status().await;
    let book = price_book();
    let check = PRICE_CHECK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    data.push(tw_api::ModelDataSource {
        id: "litellm".to_string(),
        models: book.table().len(),
        version: Some(book.table().date.clone()),
        stale: check.as_ref().is_some_and(|(_, ok)| !*ok),
        checked: check.map(|(at, _)| at),
    });
    data
}

pub async fn refresh_model_data() {
    let _ = tokio::join!(
        tw_gateway::agent_catalog::refresh(),
        fetch_latest_price_book()
    );
}

async fn fetch_latest_price_book() -> Result<usize, String> {
    static SINGLE: Mutex<()> = Mutex::const_new(());
    let Ok(_lock) = SINGLE.try_lock() else {
        let _wait = SINGLE.lock().await;
        let check = PRICE_CHECK.lock().unwrap_or_else(|e| e.into_inner());
        return if check.as_ref().is_some_and(|(_, ok)| *ok) {
            Ok(price_book().table().len())
        } else {
            Err("LiteLLM update failed".into())
        };
    };
    let result = download_prices().await;
    *PRICE_CHECK.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((chrono::Utc::now().to_rfc3339(), result.is_ok()));
    result
}

async fn download_prices() -> Result<usize, String> {
    let client = reqwest::Client::builder()
        .timeout(PRICING_FETCH_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let mut resp = client
        .get(tw_pricing::UPDATE_URL)
        .send()
        .await
        .map_err(|e| format!("请求 LiteLLM 价目表失败: {e}"))?
        .error_for_status()
        .map_err(|e| format!("LiteLLM 价目表返回异常状态码: {e}"))?;
    if resp
        .content_length()
        .is_some_and(|n| n > PRICING_MAX_BYTES as u64)
    {
        return Err("LiteLLM 价目表体积超过 16 MiB 上限".into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("读取 LiteLLM 价目表响应体失败: {e}"))?
    {
        if body.len() + chunk.len() > PRICING_MAX_BYTES {
            return Err("LiteLLM 价目表体积超过 16 MiB 上限".into());
        }
        body.extend_from_slice(&chunk);
    }
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    refresh_price_book_from_bytes(&body, today).map_err(|e| format!("解析 LiteLLM 价目表失败: {e}"))
}

/// 启动后台定期刷新 LiteLLM 价目表的任务：启动时立即拉取一次，之后定期更新直至收到停机信号。
pub fn spawn_pricing_refresh(mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut stopping = shutdown.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = tw_gateway::agent_catalog::refresh_loop(|| true) => {},
            _ = stopping.wait_for(|&stop| stop) => {},
        }
    });
    tokio::spawn(async move {
        loop {
            let wait = match fetch_latest_price_book().await {
                Ok(count) => {
                    tracing::info!(
                        models = count,
                        url = tw_pricing::UPDATE_URL,
                        "LiteLLM 价目表后台刷新成功"
                    );
                    PRICING_REFRESH_INTERVAL
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        retry_secs = PRICING_RETRY_INTERVAL.as_secs(),
                        "LiteLLM 价目表后台刷新失败，稍后重试"
                    );
                    PRICING_RETRY_INTERVAL
                }
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                res = shutdown.wait_for(|&v| v) => {
                    let _ = res;
                    tracing::debug!("收到停机信号，停止 LiteLLM 价目表后台刷新任务");
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
static TEST_PRICE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 测试辅助：串行临时替换全局价目表并在回调结束后恢复，避免并行测试互相污染。
#[cfg(test)]
pub(crate) fn with_test_price_book<R>(raw: &[u8], f: impl FnOnce() -> R) -> R {
    let _guard = TEST_PRICE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous = price_book();
    refresh_price_book_from_bytes(raw, "2026-12-09".into()).expect("测试价目表解析失败");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    price_book_store().store(previous);
    match result {
        Ok(val) => val,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// 复用 Core 唯一的「手动能力覆盖 > 上游目录上报 > LiteLLM 价目表」三级解析逻辑。
pub(super) fn resolve_route_spec(
    manual: Option<&ModelSpec>,
    reported: Option<&ReportedSpec>,
    upstream_model: &str,
) -> ReportedSpec {
    let mut provider = tw_config::Provider::default();
    if let Some(spec) = manual {
        provider
            .model_specs
            .insert(upstream_model.to_owned(), spec.clone());
    }
    let book = price_book();
    let resolved = provider.model_spec_with_metadata(&book, upstream_model, reported);
    tw_gateway::agent_catalog::capabilities(upstream_model, resolved)
}

fn metadata_url(
    base: &str,
    dialect: tw_dialect::ir::Dialect,
    version: Option<&str>,
) -> (String, bool) {
    use tw_dialect::ir::Dialect;
    let query = version.map(|v| format!("client_version={v}"));
    let path = if dialect == Dialect::Gemini && !base.trim_end_matches('/').ends_with("/v1") {
        "/v1beta/models"
    } else {
        "/v1/models"
    };
    let Some(versioned) = query
        .as_deref()
        .filter(|_| matches!(dialect, Dialect::Chat | Dialect::Responses))
    else {
        return (tw_dialect::url::upstream_url(base, path, None), false);
    };
    let parsed = reqwest::Url::parse(base).ok();
    let known = |host, paths: &[&str]| {
        parsed.as_ref().is_some_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some(host)
                && url.port_or_known_default() == Some(443)
                && paths.contains(&url.path().trim_end_matches('/'))
                && url.username().is_empty()
                && url.password().is_none()
        })
    };
    if known("api.openai.com", &["", "/v1"]) {
        return (
            tw_dialect::url::upstream_url(
                tw_gateway::chatgpt::BASE_URL,
                "/models",
                Some(versioned),
            ),
            true,
        );
    }
    if known("chatgpt.com", &["/backend-api/codex"]) {
        return (
            tw_dialect::url::upstream_url(base, "/models", Some(versioned)),
            false,
        );
    }
    (
        tw_dialect::url::upstream_url(base, path, Some(versioned)),
        false,
    )
}

async fn read_metadata(resp: reqwest::Response) -> Option<(Metadata, Duration)> {
    let ttl = metadata_ttl(resp.headers());
    let (body, _memory): (Value, _) = resources::read_json(resp, 1024 * 1024).await.ok()?;
    let rows = body
        .get("data")
        .or_else(|| body.get("models"))?
        .as_array()?;
    Some((
        rows.iter()
            .take(4096)
            .filter_map(|item| {
                let native = is_native(item);
                let name = if native {
                    item["slug"].as_str()?
                } else {
                    item["id"].as_str().or_else(|| item["name"].as_str())?
                };
                let id = name.strip_prefix("models/").unwrap_or(name);
                (id.len() <= 256).then(|| {
                    (
                        id.to_owned(),
                        ModelMetadata {
                            lite_disabled: item["use_responses_lite"] == false,
                            reported: reported(item),
                            hints: tw_gateway::agent_catalog::AgentHints::read(item),
                            native: native.then(|| item.clone()),
                        },
                    )
                })
            })
            .collect::<Metadata>(),
        ttl,
    ))
}

// ChatGPT has its own fixed catalog endpoint. Use the actual Codex version
// for native tools and instructions, not the provider inventory version.
fn chatgpt_catalog_request(
    client: &reqwest::Client,
    version: &str,
    headers: &[(String, String)],
) -> (MetadataKey, reqwest::RequestBuilder) {
    use sha2::{Digest, Sha256};

    let url = tw_dialect::url::upstream_url(
        tw_gateway::chatgpt::BASE_URL,
        "/models",
        Some(&format!("client_version={version}")),
    );
    // A provider can be reauthorized without rebuilding its routes. Scope
    // cached definitions to the current account and token, without storing either.
    let digest = Sha256::digest(serde_json::to_vec(headers).expect("string pairs are JSON"));
    let request = tw_gateway::forward::apply_headers(client.get(&url), headers);
    ((hex::encode(digest), url), request)
}

async fn chatgpt_metadata(
    upstream: &super::transport::Upstream,
    account: &crate::chatgpt_account::Account,
    version: &str,
) -> Option<Arc<Metadata>> {
    let client = &upstream.client;
    let headers = account.headers(client, None).await.ok()?;
    let (mut key, request) = chatgpt_catalog_request(client, version, &headers);
    if let Some(specs) = upstream.model_metadata.lookup(&key).await {
        return Some(specs);
    }

    let sent_at = Instant::now();
    let mut response = request.send().await.ok()?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        drop(response);
        let fresh = account
            .headers_after_401(client, &headers, sent_at)
            .await
            .ok()?;
        if fresh == headers {
            return None;
        }
        let (fresh_key, retry) = chatgpt_catalog_request(client, version, &fresh);
        key = fresh_key;
        response = retry.send().await.ok()?;
    }
    let (specs, ttl) = read_metadata(response.error_for_status().ok()?).await?;
    let specs = Arc::new(specs);
    upstream.model_metadata.store(key, specs.clone(), ttl).await;
    Some(specs)
}

async fn metadata(route: &RouteEntry, ctx: &CallCtx, version: Option<&str>) -> Arc<Metadata> {
    let upstream = &route.upstream;
    match &upstream.shape {
        Shape::Chatgpt(account) => {
            let Some(version) = version else {
                return Default::default();
            };
            let Ok(_slot) = CATALOG_FETCHES.try_acquire() else {
                return Default::default();
            };
            return tokio::time::timeout(
                Duration::from_secs(3),
                chatgpt_metadata(upstream, account, version),
            )
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        }
        Shape::Standard => {}
        _ => return Default::default(),
    }
    let dialect = route.protocol.dialect();
    let (url, official_cross_origin) = metadata_url(&upstream.base_url, dialect, version);
    let key = (
        upstream.negotiation_provider(route.provider_id, ctx).name,
        url.clone(),
    );
    if let Some(specs) = upstream.model_metadata.lookup(&key).await {
        return specs;
    }
    let Ok(_slot) = CATALOG_FETCHES.try_acquire() else {
        return Default::default();
    };
    let fetch = |url: String, official_cross_origin: bool| async move {
        let mut req = upstream.client.get(url);
        for (name, template) in &upstream.headers {
            // The fixed OpenAI catalog host only needs OpenAI auth, never
            // headers intended solely for the configured origin.
            if official_cross_origin && !name.eq_ignore_ascii_case("authorization") {
                continue;
            }
            req = req.header(name, substitute_template(template, &ctx.attrs));
        }
        if route.protocol.dialect() == tw_dialect::ir::Dialect::Anthropic
            && !upstream
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("anthropic-version"))
        {
            req = req.header("anthropic-version", tw_dialect::official::ANTHROPIC_VERSION);
        }
        let resp = req.send().await.ok()?.error_for_status().ok()?;
        read_metadata(resp).await
    };
    let (specs, ttl) = tokio::time::timeout(Duration::from_secs(3), async {
        let result = fetch(url, official_cross_origin).await;
        if result.is_none()
            && (official_cross_origin
                || version.is_some()
                    && matches!(
                        dialect,
                        tw_dialect::ir::Dialect::Chat | tw_dialect::ir::Dialect::Responses
                    ))
        {
            let (ordinary_url, _) = metadata_url(&upstream.base_url, dialect, None);
            fetch(ordinary_url, false).await
        } else {
            result
        }
    })
    .await
    .ok()
    .flatten()
    .unwrap_or((Metadata::new(), Duration::from_secs(15)));
    let specs = Arc::new(specs);
    upstream.model_metadata.store(key, specs.clone(), ttl).await;
    specs
}

fn metadata_ttl(headers: &reqwest::header::HeaderMap) -> Duration {
    use reqwest::header::{AGE, CACHE_CONTROL};
    let mut ttl = 60;
    for directive in headers
        .get_all(CACHE_CONTROL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
    {
        if directive.eq_ignore_ascii_case("no-cache") || directive.eq_ignore_ascii_case("no-store")
        {
            return Duration::ZERO;
        }
        if let Some((key, value)) = directive.split_once('=')
            && key.trim().eq_ignore_ascii_case("max-age")
            && let Ok(seconds) = value.trim().trim_matches('"').parse::<u64>()
        {
            ttl = ttl.min(seconds);
        }
    }
    let age = headers
        .get(AGE)
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .unwrap_or(0);
    Duration::from_secs(ttl.saturating_sub(age))
}

fn is_native(model: &Value) -> bool {
    model["slug"].as_str().is_some_and(|slug| !slug.is_empty())
        && model["display_name"].is_string()
        && model["supported_reasoning_levels"].is_array()
        && model["shell_type"].is_string()
        && model["truncation_policy"].is_object()
        && (model["base_instructions"].is_string() || model["model_messages"].is_object())
}

pub(super) type RouteMetadata = HashMap<(Uuid, String), Arc<Metadata>>;

/// A failover alias can select any authorized target. Discovery must not
/// fetch a denied provider or promise a feature available on one route only.
pub(super) fn catalog_routes<'a>(
    router: &'a ModelRouter,
    cfg: &'a ModelDiscovery,
    name: &'a str,
    identity: &GatewayRequestIdentity,
) -> Vec<(&'a RouteEntry, &'a str)> {
    let mut routes = Vec::new();
    let mut add = |model: &'a str| {
        if !identity.may_call(model) {
            return;
        }
        for route in router.route(model).into_iter().flatten() {
            routes.push((route, route.upstream_model.as_deref().unwrap_or(model)));
        }
    };
    if let Some(targets) = cfg.alias_targets(name) {
        for target in targets {
            add(target);
        }
    } else {
        add(name);
    }
    routes
}

fn profiles<'a>(
    routes: &[(&'a RouteEntry, &'a str)],
    specs: &'a RouteMetadata,
) -> Vec<codex_stock::Route<'a>> {
    routes
        .iter()
        .map(|&(route, slug)| {
            let dialect = route.protocol.dialect();
            let metadata = specs
                .get(&(route.provider_id, dialect.slug().to_owned()))
                .and_then(|m| m.get(slug));
            codex_stock::Route {
                slug,
                responses: dialect == tw_dialect::ir::Dialect::Responses,
                native: metadata.and_then(|m| m.native.as_ref()),
                lite_disabled: metadata.is_some_and(|m| m.lite_disabled),
            }
        })
        .collect()
}

pub(super) async fn route_metadata(
    router: &ModelRouter,
    cfg: &ModelDiscovery,
    names: &[String],
    identity: &GatewayRequestIdentity,
    version: Option<&str>,
) -> RouteMetadata {
    let ctx = CallCtx::new(None, identity.user_id.clone(), identity.user_email.clone());
    let mut routes = BTreeMap::new();
    for (route, _) in names
        .iter()
        .flat_map(|name| catalog_routes(router, cfg, name, identity))
    {
        let key = (
            route.provider_id,
            route.protocol.dialect().slug().to_owned(),
        );
        routes.entry(key).or_insert_with(|| route.clone());
    }
    let mut requests = stream::iter(routes.into_iter().take(64).map(|(key, route)| {
        let ctx = ctx.clone();
        let version = version.map(str::to_owned);
        async move { (key, metadata(&route, &ctx, version.as_deref()).await) }
    }))
    .buffer_unordered(8);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut specs = HashMap::new();
    while let Ok(Some((key, reported))) = tokio::time::timeout_at(deadline, requests.next()).await {
        specs.insert(key, reported);
    }

    specs
}

pub(super) async fn codex_catalog(
    router: &ModelRouter,
    cfg: &ModelDiscovery,
    names: &[String],
    identity: &GatewayRequestIdentity,
    version: Option<&str>,
) -> Value {
    let specs = route_metadata(router, cfg, names, identity, version).await;
    let needed = names.iter().any(|name| {
        codex_stock::needs_stock(&profiles(
            &catalog_routes(router, cfg, name, identity),
            &specs,
        ))
    });
    let stock = Stock::load(version, needed, true).await;
    let models: Vec<_> = names
        .iter()
        .map(|name| {
            let routes = catalog_routes(router, cfg, name, identity);
            let mut capabilities = Vec::new();
            let (native, fallback) = stock.select(&profiles(&routes, &specs));
            let defaults = native.filter(|_| fallback).map(reported);
            for (route, upstream_model) in routes {
                let dialect = route.protocol.dialect();
                let metadata = specs
                    .get(&(route.provider_id, dialect.slug().to_owned()))
                    .and_then(|m| m.get(upstream_model));
                let mut reported = metadata.map(|metadata| metadata.reported.clone());
                if let Some(stock) = &defaults {
                    reported = Some(codex_stock::supplement(reported.unwrap_or_default(), stock));
                }
                let manual = cfg.profile(route.provider_id, upstream_model);
                let mut spec = resolve_route_spec(manual, reported.as_ref(), upstream_model);
                if let Some(effort) = &mut spec.reasoning_effort
                    && dialect != tw_dialect::ir::Dialect::Responses
                {
                    effort
                        .supported_levels
                        .retain(|level| tw_dialect::think::parse_openai(level.slug()).is_some());
                }
                capabilities.push(spec);
            }
            project(name, &capabilities, native)
        })
        .collect();
    json!({"models": models})
}

fn project(name: &str, candidates: &[ReportedSpec], native: Option<&Value>) -> Value {
    let profiles: Option<Vec<_>> = candidates
        .iter()
        .map(|c| c.reasoning_effort.as_ref())
        .collect();
    let levels: Vec<_> = profiles.as_ref().map_or_else(Vec::new, |profiles| {
        ReasoningLevel::ALL
            .iter()
            .copied()
            .filter(|level| {
                !profiles.is_empty() && profiles.iter().all(|p| p.supported_levels.contains(level))
            })
            .collect()
    });
    let default = profiles.as_ref().and_then(|p| {
        let first = p.first()?.default_level?;
        (levels.contains(&first) && p.iter().all(|p| p.default_level == Some(first)))
            .then_some(first)
    });
    let image = !candidates.is_empty() && candidates.iter().all(|s| s.image_input == Some(true));
    let mut out = native.cloned().unwrap_or_else(|| json!({
        "slug": name, "display_name": name, "description": "Available through ThinkWatch",
        "base_instructions": "You are a coding assistant. Inspect relevant files before editing, use the provided tools when needed, and explain changes and verification clearly.",
        "shell_type": "shell_command", "visibility": "list", "supported_in_api": true,
        "priority": 0, "support_verbosity": false, "experimental_supported_tools": [],
        "truncation_policy": {"mode":"tokens", "limit":10000}, "upgrade": null,
        "supports_search_tool": false, "node_repl_disabled": true,
        "service_tiers": [], "additional_speed_tiers": [], "default_service_tier": null,
    }));
    if out["slug"] != name {
        out["display_name"] = json!(name);
        out["upgrade"] = Value::Null;
    }
    out["slug"] = json!(name);
    out["visibility"] = json!("list");
    out["supported_in_api"] = json!(true);
    let native_levels = out["supported_reasoning_levels"].as_array();
    out["supported_reasoning_levels"] = json!(
        levels
            .iter()
            .map(|level| {
                native_levels
                    .and_then(|values| values.iter().find(|v| v["effort"] == level.slug()).cloned())
                    .unwrap_or_else(|| json!({"effort":level.slug(), "description":level.slug()}))
            })
            .collect::<Vec<_>>()
    );
    out["default_reasoning_level"] = json!(default.map(ReasoningLevel::slug));
    out["input_modalities"] = if image {
        json!(["text", "image"])
    } else {
        json!(["text"])
    };
    if let Some(window) = candidates
        .iter()
        .map(|s| s.context_window)
        .collect::<Option<Vec<_>>>()
        .and_then(|v| v.into_iter().min())
    {
        if out["context_window"] != window || !out["max_context_window"].is_u64() {
            out["max_context_window"] = json!(window);
        }
        out["context_window"] = json!(window);
    }
    if let Some(maximum) = candidates
        .iter()
        .map(|s| s.max_output_tokens)
        .collect::<Option<Vec<_>>>()
        .and_then(|v| v.into_iter().min())
    {
        out["max_output_tokens"] = json!(maximum);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chatgpt_catalog_uses_the_codex_version_and_partitions_accounts() {
        let client = super::super::transport::client();
        let request = |version: &str, account: &str, token: &str| {
            chatgpt_catalog_request(
                &client,
                version,
                &[
                    ("authorization".into(), format!("Bearer {token}")),
                    (tw_gateway::chatgpt::ACCOUNT_HEADER.into(), account.into()),
                ],
            )
        };
        let (key, builder) = request("0.177.4", "account-a", "test-token");
        let req = builder.build().unwrap();
        assert_eq!(
            req.url().as_str(),
            "https://chatgpt.com/backend-api/codex/models?client_version=0.177.4"
        );
        assert_eq!(req.headers()["authorization"], "Bearer test-token");
        assert_eq!(
            req.headers()[tw_gateway::chatgpt::ACCOUNT_HEADER],
            "account-a"
        );
        assert!(!key.0.contains("test-token"));
        assert_eq!(key, request("0.177.4", "account-a", "test-token").0);
        assert_ne!(key, request("0.177.3", "account-a", "test-token").0);
        assert_ne!(key, request("0.177.4", "account-b", "test-token").0);
        assert_ne!(key, request("0.177.4", "account-a", "rotated").0);
    }

    #[tokio::test]
    async fn astra_63_preserves_native_codex_tools_and_efforts() {
        let model = "gpt-6.3-astra";
        let levels = ["low", "medium", "high", "xhigh", "max", "ultra"]
            .map(|effort| json!({"effort":effort, "description":format!("Native {effort}")}));
        let native = json!({
            "slug": model, "display_name":"GPT-6.3-Astra",
            "model_messages":{"instructions_template":"Native instructions"},
            "shell_type":"unified_exec", "truncation_policy":{"mode":"tokens","limit":10000},
            "context_window":272000, "max_context_window":872000,
            "supported_reasoning_levels":levels, "default_reasoning_level":"medium",
            "input_modalities":["text","image"], "use_responses_lite":true,
            "node_repl_disabled":false, "tool_mode":"code_mode_only",
            "experimental_supported_tools":["clock","request_user_input_async"]
        });
        let response = http_1x::Response::builder()
            .header("cache-control", "private, max-age=30")
            .body(json!({"models":[native]}).to_string())
            .unwrap();
        let (catalog, ttl) = read_metadata(response.into()).await.unwrap();
        assert_eq!(ttl, Duration::from_secs(30));
        let row = &catalog[model];
        let spec = resolve_route_spec(None, Some(&row.reported), model);
        let projected = project(model, &[spec], row.native.as_ref());
        for (field, value) in native.as_object().unwrap() {
            assert_eq!(&projected[field], value, "{field}");
        }
    }

    #[test]
    fn publishes_only_capabilities_shared_by_every_route() {
        let a = reported(
            &json!({"context_window":10000,"supported_reasoning_levels":["low","high"],"default_reasoning_level":"high","input_modalities":["text","image"]}),
        );
        let b = reported(&json!({"context_window":12000,"effort":{"supported_levels":["high"]}}));
        let answer = project("alias", &[a.clone(), b], None);
        assert_eq!(answer["context_window"], 10000);
        assert_eq!(answer["supported_reasoning_levels"][0]["effort"], "high");
        assert_eq!(answer["input_modalities"], json!(["text"]));
        assert!(answer["default_reasoning_level"].is_null());
        assert_eq!(
            project("alias", &[a, ReportedSpec::default()], None)["supported_reasoning_levels"],
            json!([])
        );
    }

    #[test]
    fn resolve_route_spec_falls_back_to_litellm_pricing_effort_and_respects_precedence() {
        use ReasoningLevel::*;

        let _guard = TEST_PRICE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 1. 无手工覆盖、无上游上报时，自动命中 LiteLLM 内置价目表的档位解析
        let from_table = resolve_route_spec(None, None, "gpt-5");
        assert_eq!(
            from_table.reasoning_effort,
            Some(ReasoningEffort {
                supported_levels: vec![Minimal, Low, Medium, High],
                default_level: Some(Medium),
            })
        );
        assert_eq!(from_table.image_input, Some(true));

        // 2. 上游上报优先于价目表
        let upstream = ReportedSpec {
            reasoning_effort: Some(ReasoningEffort {
                supported_levels: vec![Low, High],
                default_level: Some(High),
            }),
            ..Default::default()
        };
        let from_upstream = resolve_route_spec(None, Some(&upstream), "gpt-5");
        assert_eq!(from_upstream.reasoning_effort, upstream.reasoning_effort);

        // 3. 手工能力覆盖优先于上游上报和价目表
        let manual = ModelSpec {
            reasoning_effort: Some(ReasoningEffort {
                supported_levels: vec![High, Max],
                default_level: Some(Max),
            }),
            ..Default::default()
        };
        let from_manual = resolve_route_spec(Some(&manual), Some(&upstream), "gpt-5");
        assert_eq!(
            from_manual.reasoning_effort,
            Some(ReasoningEffort {
                supported_levels: vec![High, Max],
                default_level: Some(Max),
            })
        );
    }

    #[test]
    fn refreshed_price_book_immediately_supplies_effort_for_new_models() {
        use ReasoningLevel::*;

        let sample = br#"{
            "gpt-6.2-sol-refresh-test": {
                "input_cost_per_token": 2e-6,
                "output_cost_per_token": 10e-6,
                "max_input_tokens": 922000,
                "supports_reasoning": true,
                "supports_low_reasoning_effort": true,
                "supports_xhigh_reasoning_effort": true,
                "supports_max_reasoning_effort": true
            }
        }"#;
        with_test_price_book(sample, || {
            let spec = resolve_route_spec(None, None, "gpt-6.2-sol-refresh-test");
            assert_eq!(spec.context_window, Some(922_000));
            assert_eq!(
                spec.reasoning_effort,
                Some(ReasoningEffort {
                    supported_levels: vec![Low, Medium, High, Xhigh, Max],
                    default_level: Some(Medium),
                })
            );
        });
    }
}
