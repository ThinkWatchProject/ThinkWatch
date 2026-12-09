use fred::prelude::*;
use fred::types::Builder;
use think_watch_common::config::AppConfig;
use think_watch_common::db;
use think_watch_server::{app, handlers, init, tracing_ch};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // A process-local policy, inherited by subsequently created threads.
        // Sparse small-object heaps should not pin entire 2 MiB huge pages.
        // SAFETY: PR_SET_THP_DISABLE only consumes integer arguments.
        unsafe {
            libc::prctl(
                libc::PR_SET_THP_DISABLE,
                1 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            )
        };
    }
    let policy = think_watch_common::resources::policy();
    let workers = match std::env::var("TOKIO_WORKER_THREADS") {
        Ok(value) => value.parse::<std::num::NonZeroUsize>()?.get(),
        Err(std::env::VarError::NotPresent) => policy.io_workers,
        Err(error) => return Err(error.into()),
    };
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_keep_alive(think_watch_common::resources::IDLE_TIMEOUT)
        .enable_all()
        .build()?
        .block_on(serve())
}

async fn serve() -> anyhow::Result<()> {
    // Container healthcheck. The runtime image is distroless/static —
    // no shell, no curl — so the only executable available to Docker's
    // healthcheck is this binary. `think-watch-server healthcheck`
    // probes the gateway liveness route and exits 0 (healthy) / 1.
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        let port = std::env::var("GATEWAY_PORT").unwrap_or_else(|_| "3000".to_string());
        let url = format!("http://127.0.0.1:{port}/health/live");
        let ok = matches!(reqwest::get(&url).await, Ok(r) if r.status().is_success());
        std::process::exit(if ok { 0 } else { 1 });
    }

    // Phase 1: stdout-only tracing (before ClickHouse is available).
    // The CH layer slot starts as None and gets swapped in after AuditLogger init.
    let (ch_layer, ch_layer_reload) =
        tracing_subscriber::reload::Layer::new(None::<tracing_ch::ClickHouseLayer>);
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::registry()
        .with(env_filter)
        .with(tracing_subscriber::fmt::layer().json())
        .with(ch_layer)
        .init();

    tracing::info!(policy = ?think_watch_common::resources::policy(), allocator = "mimalloc", "Automatic resource admission enabled");

    let config = AppConfig::from_env()?;
    if let Err(e) = config.validate() {
        tracing::error!("Configuration validation failed: {e}");
        std::process::exit(1);
    }
    tracing::info!("Starting ThinkWatch");

    // Startup dependency validation
    let pool = match db::create_pool(&config.database_url).await {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("Failed to connect to PostgreSQL: {e}");
            tracing::error!("Check DATABASE_URL and ensure PostgreSQL is running");
            std::process::exit(1);
        }
    };
    if let Err(e) = db::run_migrations(&pool).await {
        tracing::error!("Database migration failed: {e}");
        std::process::exit(1);
    }

    let redis_config = match config.redis_config() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("Invalid Redis configuration: {e:#}");
            std::process::exit(1);
        }
    };
    let redis = Builder::from_config(redis_config).build()?;
    if let Err(e) = redis.init().await {
        tracing::error!("Failed to connect to Redis: {e}");
        tracing::error!(
            "Check REDIS_URL (and REDIS_CA_CERT for a rediss:// URL) and ensure Redis is running"
        );
        std::process::exit(1);
    }
    tracing::info!("Redis connected");

    let ch_client = think_watch_common::clickhouse_client::create_client(&config.audit_config());
    if ch_client.is_some() {
        tracing::info!("ClickHouse client initialized");
    }

    let state = init::init_state(config.clone(), pool, redis, ch_client).await?;

    // Phase 2: swap in ClickHouse tracing layer now that AuditLogger is ready
    let _ = ch_layer_reload
        .modify(|layer| *layer = Some(tracing_ch::ClickHouseLayer::new(state.audit.clone())));
    tracing::info!("ClickHouse tracing layer activated");

    // Process-global side effects: only the binary installs them.
    init::install_cb_listener(&state);
    init::spawn_config_subscriber(&state).await?;
    init::spawn_background_tasks(&state);
    tracing::info!("Background tasks started");

    // Reconcile ClickHouse log table TTLs with the persisted settings on
    // startup. This ensures retention values configured via the admin UI
    // survive server restarts even if the table was created with different
    // defaults.
    handlers::admin::reconcile_clickhouse_ttls(&state).await;

    // Push the persisted `audit.body_s3_lifecycle_days` to the
    // blob-store bucket so a fresh deploy gets the default
    // 60-day expiration installed automatically and any subsequent
    // admin-UI change survives restarts. No-op when offload isn't
    // configured.
    handlers::admin::reconcile_blob_lifecycle(&state).await;

    // Smoke-test the body-offload backend so misconfig surfaces
    // immediately in operator logs instead of waiting for the first
    // oversize body to silently degrade to truncation. Fail-OPEN
    // (server still starts) because S3 being transiently unreachable
    // at boot shouldn't cascade into the AI gateway being down — but
    // emit a loud WARN + a metric so an operator dashboard can
    // alert on `blob_store_smoke_failed_total` separately from a
    // genuine startup failure. InlineStore's smoke_test is a no-op,
    // so deployments without offload pay nothing here.
    if let Err(e) = state.blob_store.smoke_test().await {
        tracing::warn!(
            error = %e,
            "blob-store smoke test failed at startup — body offload will likely fall back \
             to truncation; check S3_ENDPOINT_URL / S3_ACCESS_KEY_ID / bucket existence"
        );
        metrics::counter!("blob_store_smoke_failed_total").increment(1);
    } else if state.blob_store.can_offload() {
        tracing::info!("blob-store smoke test passed (body offload ready)");
    }

    // Cross-check `audit.body_retention_days` against the bucket
    // lifecycle. The two TTLs are administered separately (CH
    // column TTL vs bucket lifecycle rule) and an operator can
    // raise CH retention above the bucket horizon, in which case
    // `s3://...` URLs in CH rows 404 silently after the bucket GCs.
    handlers::admin::check_body_retention_vs_lifecycle(&state).await;

    // --- Start Gateway server (AI API + MCP) ---
    let gateway_app = app::create_gateway_app(&config, state.clone()).await?;
    let gateway_addr = config.gateway_addr();
    let gateway_listener = tokio::net::TcpListener::bind(&gateway_addr).await?;
    tracing::info!("Gateway listening on {gateway_addr} (AI API + MCP)");

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    // 启动后台定期刷新 LiteLLM 价目表，确保新发布模型的能力与思考档位自动生效。
    think_watch_gateway::proxy::spawn_pricing_refresh(shutdown_rx.clone());

    // First Ctrl+C / SIGTERM → graceful shutdown.
    // Second Ctrl+C → force exit (covers long-lived SSE / keep-alive connections).
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        tracing::info!("Graceful shutdown started — press Ctrl+C again to force quit");
        let _ = shutdown_tx.send(true);

        wait_for_shutdown_signal().await;
        tracing::warn!("Forced shutdown");
        std::process::exit(1);
    });

    let mut gw_rx = shutdown_rx.clone();
    let gateway_handle = tokio::spawn(async move {
        if let Err(e) = axum::serve(
            gateway_listener,
            gateway_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = gw_rx.wait_for(|&v| v).await;
        })
        .await
        {
            tracing::error!("Gateway server crashed: {e}");
        }
    });

    // --- Start Console server (Web UI + management API) ---
    let console_app = app::create_console_app(&config, state)?;
    let console_addr = config.console_addr();
    let console_listener = tokio::net::TcpListener::bind(&console_addr).await?;
    tracing::info!("Console listening on {console_addr} (Web UI + Admin API)");

    let mut con_rx = shutdown_rx.clone();
    let console_handle = tokio::spawn(async move {
        if let Err(e) = axum::serve(
            console_listener,
            console_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = con_rx.wait_for(|&v| v).await;
        })
        .await
        {
            tracing::error!("Console server crashed: {e}");
        }
    });

    let _ = tokio::join!(gateway_handle, console_handle);
    tracing::info!("Both servers stopped, exiting");

    Ok(())
}

/// Resolve when the process receives SIGTERM (Kubernetes rolling
/// restart, `kubectl delete pod`, container stop) or SIGINT
/// (operator Ctrl+C in a terminal). On non-unix platforms only the
/// ctrl_c future is wired up — SIGTERM is unix-specific.
async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!("failed to install ctrl_c handler: {e}");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(e) => {
                tracing::error!("failed to install SIGTERM handler: {e}");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => tracing::info!("SIGINT received, starting graceful shutdown"),
        _ = terminate => tracing::info!("SIGTERM received, starting graceful shutdown"),
    }
}
