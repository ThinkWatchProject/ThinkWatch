//! Server bootstrap helpers shared by the production binary
//! (`main.rs`) and integration tests (`crates/test-support`).
//!
//! `init_state` builds the full `AppState` from already-constructed
//! infra clients (Postgres, Redis, optional ClickHouse). Side effects
//! that are unsuitable for tests — installing the global circuit-
//! breaker listener, registering the Prometheus recorder, spawning
//! the long-lived background loops — are split into separate
//! `install_*` / `spawn_*` helpers so each caller can opt in.

use std::sync::Arc;

use anyhow::Context;
use fred::clients::Client as RedisClient;
use fred::interfaces::ClientLike;
use fred::types::Builder;
use sqlx::PgPool;
use think_watch_auth::oidc::OidcManager;
use think_watch_common::audit::{self, AuditConfig, AuditLogger};
use think_watch_common::config::AppConfig;
use think_watch_common::db;
use think_watch_common::dynamic_config::{self, DynamicConfig};
use think_watch_common::tasks::supervise;

use crate::app::{self, AppState};
use crate::handlers;
use crate::tasks;

/// Boot the dynamic config + audit pipeline + OIDC + every shared
/// arc-swap handle that lives on `AppState`. Caller is expected to
/// have already built the connection pool, redis client, and
/// (optionally) the ClickHouse client.
pub async fn init_state(
    config: AppConfig,
    pool: PgPool,
    redis: RedisClient,
    ch_client: Option<clickhouse::Client>,
) -> anyhow::Result<AppState> {
    // RBAC catalog + persisted limit invariants.
    handlers::roles::validate_seeded_roles(&pool)
        .await
        .context("seeded RBAC roles reference unknown permissions")?;
    think_watch_common::limits::validate_persisted(&pool)
        .await
        .context("persisted rate-limit / weight rows fail validation")?;

    // ClickHouse tables, when ClickHouse is configured.
    ensure_clickhouse_schema(&pool, &ch_client).await?;

    let dynamic_config = Arc::new(DynamicConfig::load(pool.clone()).await?);

    let audit_logger = AuditLogger::new(
        audit_config(&config),
        Some(pool.clone()),
        ch_client.clone(),
        Some(dynamic_config.clone()),
    )
    .await;

    let oidc_manager = build_oidc(&config, &dynamic_config).await;

    let jwt = Arc::new(think_watch_auth::jwt::JwtManager::with_leeway(
        &config.jwt_secret,
        think_watch_auth::jwt::JwtManager::leeway_from_env(),
    ));

    // No saved secrets yet: the providers are loaded with the router
    // (`app::install_providers`), which recompiles these with theirs.
    let saved_secrets = Arc::new(arc_swap::ArcSwap::from_pointee(
        think_watch_common::guard_policy::saved::SavedSecrets::default(),
    ));
    let guards = Arc::new(arc_swap::ArcSwap::from_pointee(
        app::load_guards(&dynamic_config, &saved_secrets.load()).await,
    ));
    let blob_redactor = Arc::new(arc_swap::ArcSwap::from_pointee(
        app::load_blob_redactor(&dynamic_config, &saved_secrets.load()).await,
    ));

    let init_http_secs = dynamic_config.perf_http_client_secs().await as u64;
    let init_mcp_pool_secs = dynamic_config.perf_mcp_pool_secs().await as u64;

    let gateway_router = Arc::new(arc_swap::ArcSwap::from_pointee(
        think_watch_gateway::router::ModelRouter::new(),
    ));

    let crypto_key = think_watch_common::crypto::parse_encryption_key(&config.encryption_key)
        .map_err(|e| anyhow::anyhow!("invalid ENCRYPTION_KEY: {e}"))?;
    // `redirect::Policy::none()` is the SSRF defense — without it
    // reqwest follows up to 10 redirects, which silently bypasses
    // any validate_url call we did at save time: admin saves a
    // safe-looking https://attacker.example.com URL, attacker
    // returns `302 Location: http://169.254.169.254/...`, we
    // follow into the AWS metadata endpoint. Force callers to
    // handle redirects explicitly (and re-validate each hop) by
    // disabling automatic follow.
    let init_http_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(init_http_secs))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        // Builder only fails on TLS-backend / runtime-init pathologies.
        // Boot must fail loudly so the operator investigates the TLS
        // stack rather than silently serving requests with no timeout.
        .expect("HTTP client must build — TLS/runtime init failed");
    let user_token_resolver = think_watch_mcp_gateway::user_token::UserTokenResolver::new(
        pool.clone(),
        crypto_key,
        init_http_client.clone(),
        think_watch_mcp_gateway::cache::McpResponseCache::new(redis.clone()),
    );

    // Build the cost tracker once and share it between AppState
    // (so the platform-pricing PATCH handler can invalidate the
    // baseline cache on edit) and the GatewayState assembled in
    // `build_gateway_state` (the actual cost-attribution hot path).
    let weight_cache = think_watch_common::limits::weight::WeightCache::new();
    let cost_tracker = Arc::new(think_watch_gateway::cost_tracker::CostTracker::new(
        pool.clone(),
        weight_cache.clone(),
    ));

    // Body-offload store. `build_from_env` returns InlineStore when
    // S3 vars are missing so the dev path works without RustFS; the
    // bundled docker-compose ships the env so production deploys
    // come up with offload enabled out of the box. Share the same
    // reqwest client the rest of init uses so we get the same TLS
    // config + connection pool reuse.
    let blob_store = think_watch_common::blob_store::build_from_env(init_http_client.clone());

    let state = AppState {
        provider_egress: crate::provider_egress::ProviderEgress::from_env()?,
        db: pool,
        redis,
        jwt,
        config,
        dynamic_config,
        audit: audit_logger,
        oidc: Arc::new(tokio::sync::RwLock::new(oidc_manager)),
        started_at: chrono::Utc::now(),
        clickhouse: ch_client,
        guards,
        mcp_registry: think_watch_mcp_gateway::registry::Registry::new(),
        mcp_circuit_breakers: think_watch_mcp_gateway::circuit_breaker::McpCircuitBreakers::new(),
        mcp_pool: Arc::new(arc_swap::ArcSwap::from_pointee(
            think_watch_mcp_gateway::pool::ConnectionPool::with_timeout(init_mcp_pool_secs),
        )),
        http_client: Arc::new(arc_swap::ArcSwap::from_pointee(init_http_client)),
        gateway_router,
        hosted_web: Default::default(),
        weight_cache,
        user_token_resolver,
        url_validator: think_watch_common::validation::production_url_validator(),
        cost_tracker,
        blob_store,
        blob_redactor,
        saved_secrets,
        in_flight: Arc::new(think_watch_gateway::in_flight::InFlightRegistry::new()),
    };

    Ok(state)
}

/// Create or bring up to date the ClickHouse tables, and backfill the
/// rollups that are still empty. Retried with a backoff; a ClickHouse
/// that stays unreachable is logged, not fatal.
///
/// One instance at a time, under [`db::CLICKHOUSE_SETUP_LOCK`] in
/// Postgres: a rollup is backfilled when it is found empty, and two
/// instances starting together both found it empty and each copied the
/// whole log into it, counting every request twice. The lock is held for
/// an attempt, not across the backoff, so that instances starting while
/// ClickHouse is down don't wait out each other's retries — longer than
/// the chart's startup probe allows.
pub async fn ensure_clickhouse_schema(
    pool: &PgPool,
    ch_client: &Option<clickhouse::Client>,
) -> anyhow::Result<()> {
    if ch_client.is_none() {
        return Ok(());
    }
    let mut attempt = 0u32;
    loop {
        let lock = db::StartupLock::acquire(
            pool,
            db::CLICKHOUSE_SETUP_LOCK,
            "setting up the ClickHouse tables",
        )
        .await?;
        let result = audit::ensure_clickhouse_tables(ch_client).await;
        lock.release().await;
        match result {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 4 => {
                let backoff_ms = 1_500u64 * 2u64.pow(attempt);
                tracing::warn!(
                    attempt = attempt + 1,
                    backoff_ms,
                    "ClickHouse table init failed, retrying: {e}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                attempt += 1;
            }
            Err(e) => {
                tracing::error!(
                    "ClickHouse table init failed after {} attempts: {e}",
                    attempt + 1
                );
                return Ok(());
            }
        }
    }
}

fn audit_config(config: &AppConfig) -> AuditConfig {
    config.audit_config()
}

async fn build_oidc(config: &AppConfig, dc: &DynamicConfig) -> Option<OidcManager> {
    let oidc_config = match crate::oidc_helpers::active_config(dc, config).await {
        Ok(Some(c)) => c,
        Ok(None) => return None,
        Err(e) => {
            tracing::error!("Failed to assemble OIDC config at startup: {e}");
            return None;
        }
    };
    match OidcManager::discover(&oidc_config).await {
        Ok(mgr) => Some(mgr),
        Err(e) => {
            tracing::error!(issuer = %oidc_config.issuer_url, "OIDC discovery failed; SSO disabled: {e}");
            None
        }
    }
}

/// Install the **process-global** circuit-breaker open listener so
/// CB transitions get recorded as audit events. Production calls this
/// exactly once. Integration tests that spawn multiple in-process
/// instances must NOT call it (the inner registry is a `OnceLock`).
pub fn install_cb_listener(state: &AppState) {
    let audit_for_cb = state.audit.clone();
    think_watch_common::cb_registry::set_open_listener(move |key, kind| {
        use think_watch_common::audit::{AuditActor, SystemActor};
        audit_for_cb.log(
            SystemActor
                .audit("provider.circuit_open")
                .resource(format!("{kind}_provider:{key}"))
                .detail(serde_json::json!({
                    "kind": kind,
                    "provider": key,
                })),
        );
    });
}

/// Subscribe to Redis `config:changed` and hot-reload the in-memory
/// dynamic config / request guards / HTTP client / MCP
/// pool whenever any instance flips a setting.
pub async fn spawn_config_subscriber(state: &AppState) -> anyhow::Result<()> {
    // Multi-instance config sync (`system_settings.value` updates → Pub/Sub).
    let sub_main = state.config.redis_config()?;
    let sub_main_redis: fred::clients::SubscriberClient =
        Builder::from_config(sub_main).build_subscriber_client()?;
    sub_main_redis.init().await?;
    dynamic_config::spawn_config_subscriber(sub_main_redis, state.dynamic_config.clone());

    // Hot-reload the per-state arc-swap handles on the same channel.
    let sub_filters_cfg = state.config.redis_config()?;
    let sub_filters: fred::clients::SubscriberClient =
        Builder::from_config(sub_filters_cfg).build_subscriber_client()?;
    sub_filters.init().await?;
    let dc_clone = state.dynamic_config.clone();
    let guards_clone = state.guards.clone();
    let blob_clone = state.blob_redactor.clone();
    let saved_clone = state.saved_secrets.clone();
    let http_clone = state.http_client.clone();
    let pool_clone = state.mcp_pool.clone();
    let audit_clone = state.audit.clone();
    // Wrap in `supervise()` so a panic inside the reload (e.g.
    // load_guards blowing up on a malformed
    // system_settings.value blob) emits a metric +
    // `supervised_task_panics_total{task=…}` instead of silently
    // killing multi-instance config sync until the pod restarts.
    // Full re-spawn isn't trivial here because the closure moves
    // ownership of the SubscriberClient — the supervisor would need
    // a fresh subscription per attempt — so this is panic-observability
    // only, not auto-recovery. Restart is still the operator's job.
    supervise("config_filter_reload_subscriber", async move {
        use fred::interfaces::{EventInterface, PubsubInterface};
        let mut rx = sub_filters.message_rx();
        if let Err(e) = sub_filters.subscribe("config:changed").await {
            tracing::warn!("Filter reload subscriber failed: {e}");
            return;
        }
        // `while let Ok(...)` would silently kill this task on the
        // first broadcast `Lagged` or transient `Closed` — filters /
        // HTTP / MCP-pool hot-reload would silently break until
        // restart. Loop forever, treat Lagged as "reload now to catch
        // up", exit cleanly only on a final Closed.
        let do_reload = async |dc: &Arc<DynamicConfig>,
                               guards: &arc_swap::ArcSwap<think_watch_gateway::guards::Guards>,
                               blob: &arc_swap::ArcSwap<think_watch_common::pii::BlobRedactor>,
                               http: &arc_swap::ArcSwap<reqwest::Client>,
                               pool: &arc_swap::ArcSwap<
            think_watch_mcp_gateway::pool::ConnectionPool,
        >| {
            if let Err(e) = dc.reload().await {
                tracing::warn!("Failed to reload dynamic config: {e}");
                return;
            }
            audit_clone.refresh_policy(dc).await;
            guards.store(Arc::new(app::load_guards(dc, &saved_clone.load()).await));
            // Same policy, swapped alongside — the MCP gateway's at-rest
            // redactor must stay in lockstep with the AI gateway's, or
            // operators get the surprise "I added a rule in the console
            // and one of two redaction surfaces still leaks it".
            blob.store(Arc::new(
                app::load_blob_redactor(dc, &saved_clone.load()).await,
            ));
            let http_secs = dc.perf_http_client_secs().await as u64;
            match reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(http_secs))
                .redirect(reqwest::redirect::Policy::none())
                .build()
            {
                Ok(new_http) => {
                    http.store(Arc::new(new_http));
                }
                Err(e) => {
                    // Hot-reload path — we can't crash the live server
                    // for a config edit, so keep the previous client
                    // and surface the failure. Operator sees the metric
                    // / log and fixes the config; existing requests
                    // keep working under the prior client.
                    metrics::counter!("hot_reload_http_client_failed_total").increment(1);
                    tracing::error!(
                        error = %e,
                        "Hot-reload of HTTP client failed; keeping previous client. \
                         Check TLS / proxy config."
                    );
                }
            }
            let pool_secs = dc.perf_mcp_pool_secs().await as u64;
            let new_pool = think_watch_mcp_gateway::pool::ConnectionPool::with_timeout(pool_secs);
            pool.store(Arc::new(new_pool));
            tracing::info!("Hot-reloaded filters, HTTP client, and MCP pool");
        };

        loop {
            match rx.recv().await {
                Ok(msg) => {
                    if msg.channel == "config:changed" {
                        do_reload(
                            &dc_clone,
                            &guards_clone,
                            &blob_clone,
                            &http_clone,
                            &pool_clone,
                        )
                        .await;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("filter reload subscriber lagged by {n} messages; reloading");
                    do_reload(
                        &dc_clone,
                        &guards_clone,
                        &blob_clone,
                        &http_clone,
                        &pool_clone,
                    )
                    .await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    tracing::info!("filter reload subscriber channel closed; exiting task");
                    return;
                }
            }
        }
    });

    // Gateway router cross-instance reload. Provider / model / route
    // CRUD on any replica publishes on this channel; every other
    // replica's subscriber rebuilds its local `ArcSwap<ModelRouter>`.
    // Without this, multi-instance deployments had per-replica stale
    // routers between CRUD time and the next process restart.
    let sub_router_cfg = state.config.redis_config()?;
    let sub_router: fred::clients::SubscriberClient =
        Builder::from_config(sub_router_cfg).build_subscriber_client()?;
    sub_router.init().await?;
    let router_state = state.clone();
    // Same `supervise()` rationale as the filter subscriber above: a
    // panic inside the router rebuild (malformed provider row,
    // bad ModelRouter::insert input) would otherwise silently kill
    // cross-instance routing sync.
    supervise("config_router_reload_subscriber", async move {
        use fred::interfaces::{EventInterface, PubsubInterface};
        let mut rx = sub_router.message_rx();
        if let Err(e) = sub_router
            .subscribe(app::GATEWAY_ROUTER_CHANGED_CHANNEL)
            .await
        {
            tracing::warn!("Gateway-router reload subscriber failed: {e}");
            return;
        }
        if let Err(e) = sub_router
            .subscribe(think_watch_gateway::in_flight::GATEWAY_ABORT_CHANNEL)
            .await
        {
            tracing::warn!("Gateway abort subscriber failed: {e}");
        }
        loop {
            match rx.recv().await {
                Ok(msg) if msg.channel == app::GATEWAY_ROUTER_CHANGED_CHANNEL => {
                    // Build a new router locally; don't re-publish so a
                    // single CRUD doesn't fan out into a publish storm.
                    // The providers' credentials come along, and the
                    // guards are recompiled when they changed.
                    if let Err(e) = app::install_providers(&router_state).await {
                        tracing::error!(
                            "Failed to rebuild gateway router after pub/sub notify: {e}"
                        );
                        continue;
                    }
                    tracing::info!("Gateway router hot-reloaded via pub/sub");
                }
                Ok(msg) if msg.channel == think_watch_gateway::in_flight::GATEWAY_ABORT_CHANNEL => {
                    if let Some(payload) = msg.value.as_str() {
                        router_state.in_flight.handle_pubsub_message(&payload);
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(
                        "gateway_router:changed subscriber lagged by {n}; reloading anyway"
                    );
                    if let Err(e) = app::install_providers(&router_state).await {
                        tracing::error!("Failed to rebuild gateway router on lag: {e}");
                        continue;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    tracing::info!(
                        "gateway_router:changed subscriber channel closed; exiting task"
                    );
                    return;
                }
            }
        }
    });

    Ok(())
}

/// Spawn the long-running periodic background workers: API-key
/// lifecycle (expiry sweep) and data retention (log purge). Production
/// calls this once after `init_state`. Tests usually skip it and
/// invoke the underlying functions directly when they want
/// deterministic timing.
pub fn spawn_background_tasks(state: &AppState) {
    tasks::api_key_lifecycle::spawn_api_key_lifecycle_task(
        state.db.clone(),
        state.dynamic_config.clone(),
        state.audit.clone(),
    );
    tasks::data_retention::spawn_data_retention_task(
        state.db.clone(),
        state.dynamic_config.clone(),
        state.audit.clone(),
    );
    think_watch_gateway::in_flight::spawn_heartbeat_loop(
        state.in_flight.clone(),
        state.redis.clone(),
    );
}
