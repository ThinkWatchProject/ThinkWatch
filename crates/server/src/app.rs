use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{HeaderValue, Method, header},
    routing::{delete, get, patch, post, put},
};
use fred::clients::Client;
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use think_watch_auth::jwt::JwtManager;
use think_watch_auth::oidc::OidcManager;
use think_watch_common::audit::AuditLogger;
use think_watch_common::config::AppConfig;
use think_watch_common::dynamic_config::DynamicConfig;
use think_watch_common::guard_policy::saved::SavedSecrets;
use think_watch_gateway::cache::ResponseCache;
use think_watch_gateway::proxy::{self as gateway_proxy, GatewayState};
use think_watch_gateway::router::{ModelRouter, RouteEntry};
use think_watch_mcp_gateway::proxy::McpProxy;
use think_watch_mcp_gateway::session::SessionManager;
use think_watch_mcp_gateway::transport::streamable_http::{self, McpGatewayState};

use crate::gateway_adapters::{ProviderMaterials, build_upstream};
use crate::handlers;

/// Shared state accessible by both gateway and console servers.
#[derive(Clone)]
pub struct AppState {
    pub(crate) provider_egress: crate::provider_egress::ProviderEgress,
    pub db: PgPool,
    pub redis: Client,
    pub jwt: Arc<JwtManager>,
    pub config: AppConfig,
    pub dynamic_config: Arc<DynamicConfig>,
    pub audit: AuditLogger,
    /// OIDC manager — wrapped in Arc<RwLock> so it can be reloaded when
    /// SSO settings change via the admin UI without restarting the server.
    pub oidc: Arc<tokio::sync::RwLock<Option<OidcManager>>>,
    pub started_at: chrono::DateTime<chrono::Utc>,
    /// ClickHouse client for log queries. `None` if ClickHouse is not configured.
    pub clickhouse: Option<clickhouse::Client>,
    /// The request guards (outbound redaction, the content filter,
    /// tool-call inspection), compiled from their policies. Swapped whole
    /// by [`reload_guards`] when a policy changes, on this instance and,
    /// through `config:changed`, on every other.
    pub guards: Arc<arc_swap::ArcSwap<think_watch_gateway::guards::Guards>>,
    /// In-memory registry of upstream MCP servers. Shared between the MCP
    /// gateway runtime and the console CRUD handlers so that adding/removing
    /// a server in the admin UI is reflected immediately, without restart.
    pub mcp_registry: think_watch_mcp_gateway::registry::Registry,
    /// Per-MCP-server circuit breakers. Lives in AppState so the console
    /// CRUD handlers can pre-register newly added servers.
    pub mcp_circuit_breakers: think_watch_mcp_gateway::circuit_breaker::McpCircuitBreakers,
    /// MCP connection pool. Wrapped in `ArcSwap` so the timeout can be
    /// changed at runtime via `perf.mcp_pool_secs` without restart.
    pub mcp_pool: Arc<arc_swap::ArcSwap<think_watch_mcp_gateway::pool::ConnectionPool>>,
    /// Shared HTTP client used by tool discovery and any future
    /// outbound calls. Wrapped in `ArcSwap` so the timeout can be
    /// changed at runtime via `perf.http_client_secs` without restart.
    pub http_client: Arc<arc_swap::ArcSwap<reqwest::Client>>,
    /// Gateway model router. Wrapped in `ArcSwap` so route changes
    /// (provider/model CRUD, sync) take effect without restart.
    pub gateway_router: Arc<arc_swap::ArcSwap<ModelRouter>>,
    pub hosted_web: Arc<gateway_proxy::HostedWebRuntime>,
    /// Shared model-weight cache (per-model `input_weight` /
    /// `output_weight` pulled from the `models` table). Lives on
    /// AppState so model CRUD handlers can invalidate it after a
    /// weight edit — otherwise rate-limit + cost arithmetic uses the
    /// stale cached weights for up to the 5-minute TTL.
    pub weight_cache: think_watch_common::limits::weight::WeightCache,
    /// Per-user MCP credential resolver. Shared with `McpProxy` so a
    /// single instance handles request-time credential lookup, OAuth
    /// refresh coalescing, and the console-driven "Test connection"
    /// probe.
    pub user_token_resolver: think_watch_mcp_gateway::user_token::UserTokenResolver,
    /// Pluggable SSRF guard for outbound URLs. Production code wires
    /// `production_url_validator()` here; tests can pass a permissive
    /// variant via `SpawnOptions::url_validator` so wiremock instances
    /// on 127.0.0.1 are reachable.
    pub url_validator: think_watch_common::validation::UrlValidator,

    /// CostTracker handle shared with the gateway. The platform-pricing
    /// PATCH handler calls `invalidate_baseline()` on this so the
    /// editing process picks the new baseline up immediately rather
    /// than waiting for the 60s TTL to expire.
    pub cost_tracker: Arc<think_watch_gateway::cost_tracker::CostTracker>,

    /// Body-offload store for the audit pipeline. Defaults to
    /// `InlineStore` when no `S3_BUCKET` is configured so the dev /
    /// minimal-deploy path works out of the box; production deploys
    /// (and the bundled docker-compose) wire in an `S3Store` pointing
    /// at the bundled RustFS container so oversize prompts /
    /// completions land in object storage instead of bloating CH.
    pub blob_store: Arc<dyn think_watch_common::blob_store::BlobStore>,

    /// Hot-swappable at-rest redactor for the MCP gateway's captured
    /// bodies (`audit.body_redact_pii`). Built from the same outbound
    /// redaction policy (`security.redact`) the AI gateway's guards are,
    /// and swapped with them, so a rule added in the console reaches both
    /// at once. A handle of its own because mcp-gateway cannot depend on
    /// the gateway crate without inverting the dep graph.
    pub blob_redactor: Arc<arc_swap::ArcSwap<think_watch_common::pii::BlobRedactor>>,

    /// The providers' credentials, which outbound redaction recognises by
    /// value. Collected whenever the providers are loaded
    /// ([`install_providers`]); the guards and the at-rest redactor are
    /// recompiled with them.
    pub saved_secrets: Arc<arc_swap::ArcSwap<SavedSecrets>>,
    /// 跨副本在途请求注册表与在线中止协调器。
    pub in_flight: Arc<think_watch_gateway::in_flight::InFlightRegistry>,
}

/// The request guards, compiled from the policies in `system_settings`
/// (`security.redact`, `security.inspect_tools`, `security.content`), with
/// the providers' credentials (`saved`) for outbound redaction to
/// recognise by value. A policy that is missing or unreadable runs as the
/// factory one, loudly.
pub async fn load_guards(
    dc: &DynamicConfig,
    saved: &SavedSecrets,
) -> think_watch_gateway::guards::Guards {
    let policy = think_watch_common::guard_policy::read(dc).await;
    think_watch_gateway::guards::Guards::new(&policy, saved)
}

/// The MCP gateway's at-rest redactor, from the same outbound redaction
/// policy and saved secrets the guards are compiled from.
pub async fn load_blob_redactor(
    dc: &DynamicConfig,
    saved: &SavedSecrets,
) -> think_watch_common::pii::BlobRedactor {
    let policy = think_watch_common::guard_policy::read(dc).await;
    think_watch_common::pii::BlobRedactor::from_policy(&policy.redact, saved)
}

/// Recompile the guards and the at-rest redactor from the dynamic config
/// and the saved secrets as they now stand, and swap them in together.
/// Call after the config was reloaded or the providers were.
pub async fn reload_guards(state: &AppState) {
    let saved = state.saved_secrets.load_full();
    state
        .guards
        .store(Arc::new(load_guards(&state.dynamic_config, &saved).await));
    state.blob_redactor.store(Arc::new(
        load_blob_redactor(&state.dynamic_config, &saved).await,
    ));
}

/// Load the providers from the database: rebuild the model router and
/// swap it in, and, when the providers' credentials changed, swap those in
/// and recompile the guards with them. On this instance only; see
/// [`rebuild_gateway_router`] for the fan-out.
pub async fn install_providers(state: &AppState) -> anyhow::Result<()> {
    let _reload = state.provider_egress.reload_lock.lock().await;
    state
        .provider_egress
        .reload(&state.db, &state.config.encryption_key)
        .await?;
    state
        .hosted_web
        .set_proxies(state.provider_egress.core_proxies())
        .await;
    let mut router = ModelRouter::new();
    let saved = load_providers_into_router(state, &mut router).await?;
    state.gateway_router.store(Arc::new(router));
    if **state.saved_secrets.load() != saved {
        tracing::info!(
            credentials = saved.len(),
            "Provider credentials changed — recompiling outbound redaction"
        );
        state.saved_secrets.store(Arc::new(saved));
        reload_guards(state).await;
    }
    Ok(())
}

/// Redis pub/sub channel that sibling replicas subscribe to so a
/// router rebuild on instance A fans out to B, C, … Without this,
/// only the local replica's `ArcSwap<ModelRouter>` got the new
/// catalog after a provider/model CRUD operation — siblings kept
/// routing on the stale router until process restart. Mirrors the
/// `config:changed` pattern in `dynamic_config.rs`.
pub const GATEWAY_ROUTER_CHANGED_CHANNEL: &str = "gateway_router:changed";

/// Rebuild the gateway model router from the database and hot-swap it in.
/// Called by provider/model CRUD handlers after changes.
pub async fn rebuild_gateway_router(state: &AppState) {
    if let Err(e) = install_providers(state).await {
        tracing::error!("Failed to rebuild gateway router: {e}");
        return;
    }
    tracing::info!("Gateway router hot-reloaded");

    // Notify sibling replicas so they reload too. Fire-and-forget:
    // a Redis hiccup means siblings stay stale until the next reload
    // (or until the next provider/model CRUD republishes), not that
    // this request fails.
    use fred::interfaces::PubsubInterface;
    let _: Result<(), _> = state
        .redis
        .publish(GATEWAY_ROUTER_CHANGED_CHANNEL, "reload")
        .await;
}

/// Common security layers applied to both servers.
fn security_layers<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    router
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("SAMEORIGIN"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::HeaderName::from_static("strict-transport-security"),
            HeaderValue::from_static("max-age=63072000; includeSubDomains; preload"),
        ))
        .layer(CatchPanicLayer::new())
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|request: &axum::http::Request<_>| {
                    tracing::info_span!(
                        "http",
                        method = %request.method(),
                        path = %request.uri().path(),
                    )
                })
                .on_failure(
                    |error: tower_http::classify::ServerErrorsFailureClass,
                     latency: std::time::Duration,
                     _span: &tracing::Span| {
                        tracing::error!(%error, latency_ms = latency.as_millis(), "request failed");
                    },
                ),
        )
}

// ---------------------------------------------------------------------------
// Gateway server (port 3000) — AI API + MCP, exposed to downstream clients
// ---------------------------------------------------------------------------

pub async fn create_gateway_app(_config: &AppConfig, state: AppState) -> anyhow::Result<Router> {
    // AI Gateway: /v1/*
    // Load providers from database. Failure is logged loudly but
    // does NOT abort startup — that would block the chicken-and-egg
    // case of a fresh deployment that has zero providers and needs
    // the console (port 3001) to be reachable so the admin can add
    // the first one. The `/health/ready` probe checks the providers
    // table directly, so K8s won't route AI traffic to a pod with
    // an empty router.
    // Build the initial router and swap it into the shared handle, and
    // compile the guards with the providers' credentials.
    if let Err(e) = install_providers(&state).await {
        metrics::counter!("gateway_provider_load_failed_total").increment(1);
        tracing::error!(
            "Failed to load providers from database; gateway will start with empty router \
             and /health/ready will return 503 until providers are configured: {e}"
        );
    }

    // Reuse AppState's WeightCache so the limits engine, cost tracker,
    // AND the model CRUD handlers all reference the SAME cache — the
    // CRUD handlers need a handle to invalidate after weight edits.
    let weight_cache = state.weight_cache.clone();

    let gateway_state = GatewayState {
        throttles: gateway_proxy::new_throttles(),
        response_key: Arc::new(think_watch_common::crypto::parse_encryption_key(
            &state.config.encryption_key,
        )?),
        hosted_web: state.hosted_web.clone(),
        router: state.gateway_router.clone(),
        // Share the hot-swappable guards with the gateway state.
        guards: state.guards.clone(),
        cache: Arc::new(ResponseCache::new(
            state.redis.clone(),
            state.dynamic_config.clone(),
        )),
        // Share AppState's cost tracker so the platform-pricing PATCH
        // handler's `invalidate_baseline()` call is observed by THIS
        // process's hot path (gateway request handling) — without the
        // share, the PATCH would invalidate a different CostTracker
        // instance and the gateway would keep using the stale 60s-TTL
        // baseline for up to a minute on the editing process.
        cost_tracker: state.cost_tracker.clone(),
        // Share the same offload store the body-viewer endpoints read
        // through so writes and reads go to the same bucket — without
        // this the proxy would PUT into one configuration and the
        // viewer would try to GET from another.
        blob_store: state.blob_store.clone(),
        db: state.db.clone(),
        redis: state.redis.clone(),
        weight_cache,
        dynamic_config: state.dynamic_config.clone(),
        audit: state.audit.clone(),
        health: Arc::new(think_watch_gateway::health::HealthTracker::new(
            state.redis.clone(),
        )),
        in_flight: state.in_flight.clone(),
    };
    let ai_routes = Router::new()
        .route(
            "/v1/chat/completions",
            post(gateway_proxy::proxy_chat_completion),
        )
        .route(
            "/v1/messages",
            post(gateway_proxy::proxy_anthropic_messages),
        )
        // GET is the Responses API over a WebSocket (an upgrade).
        .route(
            "/v1/responses",
            post(gateway_proxy::proxy_responses).get(gateway_proxy::proxy_responses_ws),
        )
        .route("/v1/responses/{id}", get(gateway_proxy::retrieve_response))
        .route(
            "/v1/responses/{id}/cancel",
            post(gateway_proxy::cancel_response),
        )
        .route("/v1/files", post(gateway_proxy::upload_file))
        .route("/v1/files/{id}", delete(gateway_proxy::delete_file))
        .route("/v1/models", get(gateway_proxy::list_models_handler))
        .route(
            "/codex/models",
            get(gateway_proxy::list_codex_models_handler),
        )
        // Gemini: `{model}:generateContent` / `:streamGenerateContent`.
        // Its SDKs call v1beta; some clients call v1.
        .route("/v1beta/models", get(gateway_proxy::list_models_handler))
        .route(
            "/v1beta/models/{target}",
            post(gateway_proxy::proxy_gemini).get(gateway_proxy::get_model_handler),
        )
        .route(
            "/v1/models/{target}",
            post(gateway_proxy::proxy_gemini).get(gateway_proxy::get_model_handler),
        )
        .layer(axum::middleware::from_fn(
            think_watch_common::resources::http::admit,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::api_key_auth::require_api_key("ai_gateway"),
        ))
        .with_state(gateway_state);

    // Reads about the calling key itself: the same key checks as the
    // routes above, but not a use of the key — nothing is charged, and
    // neither `last_used_at` nor the request log moves.
    let key_routes = Router::new()
        .route("/v1/usage", get(handlers::key_usage::get_key_usage))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::api_key_auth::require_api_key_to_read("ai_gateway"),
        ))
        .with_state(state.clone());

    // MCP Gateway: /mcp
    //
    // Use the shared registry + circuit breakers from AppState so that the
    // console CRUD handlers can sync runtime state when admins add/remove
    // servers, and so the dashboard can reflect real CB state.
    let registry = state.mcp_registry.clone();
    let pool = (**state.mcp_pool.load()).clone();

    // Initial load: hydrate the in-memory registry from Postgres so the
    // gateway can actually proxy to configured upstream servers without a
    // manual restart-time setup. CRUD handlers keep it in sync afterwards.
    if let Err(e) = crate::mcp_runtime::load_mcp_servers_into_registry(&state, &registry).await {
        tracing::error!("Failed to load MCP servers: {e}");
    }

    // Pre-register a CB for every loaded server so the dashboard upstream
    // health panel shows them as `Closed` immediately on first paint.
    for server in registry.list().await {
        state.mcp_circuit_breakers.register(server.id, &server.name);
    }

    // Background health check loop — keeps the in-memory registry status
    // fresh AND mirrors the result back to `mcp_servers.status` so the
    // admin UI sees real liveness without a manual probe.
    crate::mcp_runtime::spawn_mcp_health_loop(state.clone(), registry.clone(), pool.clone());
    // Daily catalog refresh — keeps `cached_tools_jsonb` from drifting
    // away from upstream reality. Independent of the health loop so
    // tool-discovery failures don't pollute health status.
    crate::mcp_runtime::spawn_mcp_catalog_refresh_loop(state.clone(), registry.clone());
    // 可选后台巡检提供商余额与订阅额度（默认关闭，开启后多副本互斥限速刷新）
    handlers::providers::spawn_provider_status_loop(state.clone());

    let session_manager =
        SessionManager::with_redis(state.redis.clone(), state.dynamic_config.clone());
    session_manager
        .clone()
        .start_cleanup_task(std::time::Duration::from_secs(60));
    let mut mcp_proxy = McpProxy::new(
        registry,
        pool,
        session_manager,
        state.db.clone(),
        state.redis.clone(),
        state.dynamic_config.clone(),
        state.audit.clone(),
        state.user_token_resolver.clone(),
        state.blob_store.clone(),
        state.blob_redactor.clone(),
    );
    // Wire the shared CB registry into the proxy so per-server breakers
    // are visible to the dashboard handler.
    mcp_proxy.circuit_breakers = state.mcp_circuit_breakers.clone();
    let mcp_state = Arc::new(McpGatewayState { proxy: mcp_proxy });
    let mcp_routes = Router::new()
        .route("/mcp", post(streamable_http::handle_post))
        .route("/mcp", delete(streamable_http::handle_delete))
        .layer(axum::middleware::from_fn(
            think_watch_common::resources::http::admit,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::api_key_auth::require_api_key("mcp_gateway"),
        ))
        .with_state(mcp_state);

    // Health check routes
    let health = Router::new()
        .route("/health", get(handlers::health::health_check))
        .route("/health/live", get(handlers::health::liveness))
        .route(
            "/health/ready",
            get(handlers::health::readiness).with_state(state.clone()),
        );

    // Prometheus `/metrics` endpoint — fully opt-in via env.
    //
    // When `METRICS_BEARER_TOKEN` is set:
    //   - install the Prometheus recorder (`metrics::*!` macros
    //     start writing into a real backend)
    //   - mount the `/metrics` route gated on bearer auth
    //
    // When unset:
    //   - DO NOT install the recorder. The `metrics` crate's
    //     macros become silent no-ops at the call site, so we
    //     waste neither memory nor CPU collecting samples that
    //     would never be read.
    //   - DO NOT mount the route (404 instead of leaking signals).
    //
    // Metrics live on the console server (port 3001), not the public
    // gateway port — see `mount_metrics_on_console`. This function
    // installs the recorder (failure aborts startup, OBS-15) and the
    // route is attached inside `create_console_app`.
    //
    // When METRICS_BEARER_TOKEN is unset: don't install the recorder
    // at all. The `metrics` crate's macros become silent no-ops at
    // call sites, wasting neither memory nor CPU on samples that
    // would never be read — and the /metrics route isn't mounted.

    // CORS for gateway — allow configured origins (same as console)
    let gateway_cors = {
        let origins: Vec<HeaderValue> = _config
            .cors_origins
            .iter()
            .filter_map(|o| o.parse().ok())
            .collect();

        CorsLayer::new()
            .allow_origin(origins)
            .allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS])
            .allow_headers([
                header::AUTHORIZATION,
                header::CONTENT_TYPE,
                header::ACCEPT,
                header::HeaderName::from_static("x-thinkwatch-model"),
            ])
            .allow_credentials(true)
    };

    let app = Router::new()
        .merge(health)
        .merge(ai_routes)
        .merge(key_routes)
        .merge(mcp_routes)
        // 禁用 Axum 内置的 2MB 默认提取器限制，统一由 RequestBodyLimitLayer 控制为 100MB
        .layer(DefaultBodyLimit::disable())
        .layer(RequestBodyLimitLayer::new(100 * 1024 * 1024)) // 100MB 支持长上下文与多模态请求
        // When the timeout below starts counting: a whole answer's retries
        // stop in time for its error to be written (see `gateway_proxy::retry`).
        .layer(axum::middleware::from_fn(gateway_proxy::stamp_arrival))
        .layer(TimeoutLayer::with_status_code(
            axum::http::StatusCode::REQUEST_TIMEOUT,
            gateway_proxy::REQUEST_TIMEOUT,
        ))
        .layer(gateway_cors)
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
        ))
        .layer(crate::middleware::access_log::AccessLogLayer::new(
            state.audit.clone(),
            state.dynamic_config.clone(),
            _config.gateway_port,
            _config.trusted_proxy_secret.as_deref().map(Arc::from),
        ))
        .with_state(state.clone());

    Ok(security_layers(app))
}

// ---------------------------------------------------------------------------
// Console server (port 3001) — Web UI + management API, internal only
// ---------------------------------------------------------------------------

pub fn create_console_app(config: &AppConfig, state: AppState) -> anyhow::Result<Router> {
    let cors = {
        let origins: Vec<HeaderValue> = config
            .cors_origins
            .iter()
            .filter_map(|o| o.parse().ok())
            .collect();

        CorsLayer::new()
            .allow_origin(origins)
            .allow_methods([
                Method::GET,
                Method::POST,
                Method::DELETE,
                Method::PATCH,
                Method::OPTIONS,
            ])
            .allow_headers([
                header::AUTHORIZATION,
                header::CONTENT_TYPE,
                header::ACCEPT,
                header::HeaderName::from_static("x-thinkwatch-browser-session"),
                header::HeaderName::from_static(
                    crate::services::browser_sessions::PUBLIC_KEY_HEADER,
                ),
                header::HeaderName::from_static("x-signature"),
                header::HeaderName::from_static("x-signature-timestamp"),
                header::HeaderName::from_static("x-signature-nonce"),
            ])
            .allow_credentials(true)
    };

    // Public auth routes
    let public_routes = Router::new()
        .route("/api/auth/login", post(handlers::auth::login))
        .route(
            "/api/auth/pow-challenge",
            post(handlers::auth::issue_pow_challenge),
        )
        .route("/api/auth/register", post(handlers::auth::register))
        .route("/api/auth/refresh", post(handlers::auth::refresh))
        .route("/api/auth/sso/authorize", get(handlers::sso::sso_authorize))
        .route("/api/auth/sso/callback", get(handlers::sso::sso_callback))
        .route("/api/auth/sso/status", get(handlers::health::sso_status))
        // MCP OAuth callback — public because the upstream OAuth
        // provider redirects the user's browser here without a
        // ThinkWatch session cookie. Authentication is via the
        // single-use Redis state token, which carries the user_id.
        .route(
            "/api/mcp/oauth/callback",
            get(handlers::mcp_oauth::oauth_callback),
        )
        // Public client-error sink — frontend ErrorBoundary posts here
        // when a render crashes. Auth-free because a logged-out user
        // hitting a buggy login page should still produce a server-
        // side trace; rate-limiting is handled in the boundary itself.
        .route(
            "/api/client-errors",
            post(handlers::client_errors::report_client_error),
        )
        // Setup routes (public, guarded by initialization check)
        .route("/api/setup/status", get(handlers::setup::setup_status))
        .route(
            "/api/setup/initialize",
            post(handlers::setup::setup_initialize),
        )
        // Dashboard live WebSocket — auth is performed by atomically
        // consuming a single-use ticket that the client minted via
        // POST /api/dashboard/ws-ticket (which IS authenticated). The
        // ticket lives for 30s and is bound to the user_id.
        .route("/api/dashboard/ws", get(handlers::dashboard::dashboard_ws));

    // Browser sessions sign logout to prove possession of the bound key.
    let logout_route = Router::new()
        .route("/api/auth/logout", post(handlers::auth::logout))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::verify_signature::verify_signature,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth_guard::require_auth,
        ));

    // Register-key needs auth but NOT signature verification (chicken-and-egg:
    // the client has no key pair until this endpoint completes).
    // The verify_signature middleware skips /api/auth/register-key explicitly.
    let register_key_route = Router::new()
        .route("/api/auth/register-key", post(handlers::auth::register_key))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::verify_signature::verify_signature,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth_guard::require_auth,
        ));

    let user_routes = Router::new()
        .route("/api/auth/me", get(handlers::auth::me))
        .route("/api/auth/password", post(handlers::auth::change_password))
        .route("/api/auth/account", delete(handlers::auth::delete_account))
        .route(
            "/api/auth/revoke-sessions",
            post(handlers::auth::revoke_sessions),
        )
        // TOTP management
        .route("/api/auth/totp/status", get(handlers::auth::totp_status))
        .route("/api/auth/totp/setup", post(handlers::auth::totp_setup))
        .route(
            "/api/auth/totp/verify-setup",
            post(handlers::auth::totp_verify_setup),
        )
        .route("/api/auth/totp/disable", post(handlers::auth::totp_disable))
        .route(
            "/api/keys",
            get(handlers::api_keys::list_keys).post(handlers::api_keys::create_key),
        )
        .route(
            "/api/keys/expiring",
            get(handlers::api_keys::list_expiring_keys),
        )
        .route(
            "/api/keys/cost-centers",
            get(handlers::api_keys::list_cost_centers),
        )
        .route(
            "/api/keys/policy-scope",
            get(handlers::api_keys::get_policy_scope),
        )
        .route(
            "/api/keys/{id}",
            get(handlers::api_keys::get_key)
                .patch(handlers::api_keys::update_key)
                .delete(handlers::api_keys::revoke_key),
        )
        .route(
            "/api/keys/{id}/rotate",
            post(handlers::api_keys::rotate_key),
        )
        // Per-user MCP credential management — listing connections,
        // starting OAuth, revoking, switching default, pasting PATs.
        // All gated by the `mcp:connect` permission inside each
        // handler.
        .route(
            "/api/mcp/connections",
            get(handlers::mcp_oauth::list_connections),
        )
        .route(
            "/api/mcp/connections/{server_id}/authorize",
            post(handlers::mcp_oauth::start_authorize),
        )
        .route(
            "/api/mcp/connections/{server_id}/{account_label}",
            delete(handlers::mcp_oauth::revoke_connection),
        )
        .route(
            "/api/mcp/connections/{server_id}/{account_label}/default",
            put(handlers::mcp_oauth::set_default_connection),
        )
        .route(
            "/api/mcp/connections/{server_id}/{account_label}/static-token",
            put(handlers::mcp_oauth::paste_static_token),
        )
        .route(
            "/api/mcp/connections/{server_id}/{account_label}/test",
            post(handlers::mcp_oauth::test_connection),
        )
        // NOTE: `/api/admin/keys/{id}/force-revoke` lives in
        // `admin_routes` further down — keep this comment so a
        // future "alphabetise the routes" pass doesn't move it
        // back to user_routes. The handler enforces
        // `caller_has_global("api_keys:delete")` either way, but
        // mounting an admin URL on `user_routes` would mislead
        // readers about its protection model.
        .route(
            "/api/dashboard/stats",
            get(handlers::dashboard::get_dashboard_stats),
        )
        .route(
            "/api/dashboard/live",
            get(handlers::dashboard::get_dashboard_live),
        )
        .route(
            "/api/dashboard/top-users",
            get(handlers::dashboard::get_top_active_users),
        )
        .route(
            "/api/dashboard/ws-ticket",
            post(handlers::dashboard::create_dashboard_ws_ticket),
        )
        .route(
            "/api/dashboard/layout",
            get(handlers::dashboard::get_dashboard_layout)
                .put(handlers::dashboard::put_dashboard_layout),
        )
        .route("/api/mcp/tools", get(handlers::mcp_tools::list_tools))
        .route("/api/mcp/store", get(handlers::mcp_store::list_templates))
        .route(
            "/api/mcp/store/categories",
            get(handlers::mcp_store::list_categories),
        )
        .route(
            "/api/mcp/store/{slug}",
            get(handlers::mcp_store::get_template),
        )
        .route("/api/mcp/logs", get(handlers::mcp_logs::list_mcp_logs))
        .route(
            "/api/gateway/info",
            get(handlers::gateway_info::get_gateway_info),
        )
        .route(
            "/api/gateway/logs",
            get(handlers::gateway_logs::list_gateway_logs),
        )
        .route("/api/audit/logs", get(handlers::audit::list_audit_logs))
        .route(
            "/api/analytics/keys",
            get(handlers::analytics::list_analytics_keys),
        )
        .route(
            "/api/analytics/keys/summary",
            get(handlers::analytics::list_key_usage_summary),
        )
        .route(
            "/api/analytics/filters",
            get(handlers::analytics::list_analytics_filters),
        )
        .route(
            "/api/analytics/statistics",
            get(handlers::analytics::statistics::statistics),
        )
        .route("/api/analytics/usage", get(handlers::analytics::get_usage))
        .route(
            "/api/analytics/usage/stats",
            get(handlers::analytics::get_usage_stats),
        )
        .route("/api/analytics/costs", get(handlers::analytics::get_costs))
        .route(
            "/api/analytics/costs/stats",
            get(handlers::analytics::get_cost_stats),
        )
        .route("/api/health", get(handlers::health::api_health_check))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::verify_signature::verify_signature,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth_guard::require_auth,
        ));

    // Admin routes (admin/super_admin role required)
    let admin_routes = Router::new()
        .route(
            "/api/admin/keys/{id}/force-revoke",
            post(handlers::api_keys::force_revoke_key),
        )
        .route(
            "/api/admin/usage-license",
            get(handlers::usage_license::get_usage_license),
        )
        .route(
            "/api/admin/trace/{trace_id}",
            get(handlers::trace::get_trace),
        )
        // Request/response body viewers. Live in admin_routes (not the
        // user_routes that host /api/gateway/logs) because the perm
        // story is strictly stronger: `logs:read_all` lets you see the
        // metadata row, but only `logs:read_bodies` reveals the user's
        // actual prompt + the AI's completion. Each call emits an
        // `audit.body_viewed` row so the access itself is auditable.
        .route(
            "/api/admin/gateway/logs/{id}/body",
            get(handlers::gateway_logs::get_gateway_log_body),
        )
        .route(
            "/api/admin/mcp/logs/{id}/body",
            get(handlers::mcp_logs::get_mcp_log_body),
        )
        .route("/api/admin/slo", get(handlers::slo::get_slo_snapshot))
        .route(
            "/api/analytics/cost-forecast",
            get(handlers::cost_forecast::get_cost_forecast),
        )
        .route(
            "/api/admin/chargeback.csv",
            get(handlers::chargeback::export_chargeback_csv),
        )
        .route(
            "/api/admin/webhook-outbox",
            get(handlers::webhook_outbox::list_outbox),
        )
        .route(
            "/api/admin/webhook-outbox/counts",
            get(handlers::webhook_outbox::outbox_counts),
        )
        .route(
            "/api/admin/webhook-outbox/{id}",
            delete(handlers::webhook_outbox::delete_outbox_row),
        )
        .route(
            "/api/admin/webhook-outbox/{id}/retry",
            post(handlers::webhook_outbox::retry_outbox_row),
        )
        .route(
            "/api/admin/providers",
            get(handlers::providers::list_providers).post(handlers::providers::create_provider),
        )
        .route(
            "/api/admin/providers/model-data",
            get(handlers::providers::model_data::catalog),
        )
        .route(
            "/api/admin/providers/model-data/refresh",
            post(handlers::providers::model_data::refresh),
        )
        .route(
            "/api/admin/providers/model-data/fingerprint",
            post(handlers::providers::model_data::fingerprint),
        )
        .route(
            "/api/admin/providers/proxies",
            get(handlers::provider_proxies::list_names),
        )
        .route(
            "/api/admin/providers/proxy-configs",
            get(handlers::provider_proxies::list).post(handlers::provider_proxies::create),
        )
        .route(
            "/api/admin/providers/proxy-configs/{id}",
            put(handlers::provider_proxies::update).delete(handlers::provider_proxies::remove),
        )
        .route(
            "/api/admin/providers/account-login",
            post(handlers::providers::account::start),
        )
        .route(
            "/api/admin/providers/chatgpt-import",
            post(handlers::providers::account::import_chatgpt),
        )
        .route(
            "/api/admin/providers/account-login/{id}",
            get(handlers::providers::account::status).delete(handlers::providers::account::cancel),
        )
        .route(
            "/api/admin/providers/ws-ticket",
            post(handlers::dashboard::ws::create_provider_ws_ticket),
        )
        .route(
            "/api/admin/providers/status-summary",
            get(handlers::providers::list_provider_status_summary),
        )
        .route(
            "/api/admin/providers/{id}/refresh-status",
            post(handlers::providers::refresh_provider_status),
        )
        .route(
            "/api/admin/providers/{id}/balance",
            get(handlers::providers::read_balance),
        )
        .route(
            "/api/admin/providers/{id}/subscription-quota",
            get(handlers::providers::read_subscription_quota),
        )
        .route(
            "/api/admin/providers/{id}/subscription-resets",
            get(handlers::providers::list_subscription_resets)
                .post(handlers::providers::use_subscription_reset),
        )
        .route(
            "/api/admin/providers/{id}/probe/l1",
            post(handlers::providers::probe_l1),
        )
        .route(
            "/api/admin/providers/{id}/probe/l3/estimate",
            post(handlers::providers::probe_l3_estimate),
        )
        .route(
            "/api/admin/providers/{id}/probe/l3",
            post(handlers::providers::probe_l3),
        )
        .route(
            "/api/admin/gateway/in-flight",
            get(handlers::gateway_in_flight::list_in_flight),
        )
        .route(
            "/api/admin/gateway/in-flight/{trace_id}/abort",
            post(handlers::gateway_in_flight::abort_in_flight_request),
        )
        .route(
            "/api/admin/gateway/sessions/{session_id}/abort",
            post(handlers::gateway_in_flight::abort_in_flight_session),
        )
        .route(
            "/api/admin/providers/test",
            post(handlers::providers::test_provider),
        )
        .route(
            "/api/admin/providers/{id}",
            get(handlers::providers::get_provider)
                .patch(handlers::providers::update_provider)
                .delete(handlers::providers::delete_provider),
        )
        .route(
            "/api/admin/models",
            get(handlers::models::list_models).post(handlers::models::create_model),
        )
        .route(
            "/api/admin/models/unrouted",
            axum::routing::delete(handlers::models::delete_unrouted_models),
        )
        .route(
            "/api/admin/models/bulk-delete",
            post(handlers::models::bulk_delete_models),
        )
        .route(
            "/api/admin/models/bulk-set-enabled",
            post(handlers::models::bulk_set_enabled_models),
        )
        .route(
            "/api/admin/models/ids",
            get(handlers::models::list_model_ids),
        )
        .route(
            "/api/admin/models/discovery",
            get(handlers::admin::get_model_discovery).put(handlers::admin::update_model_discovery),
        )
        .route(
            "/api/admin/models/web-tools",
            get(handlers::admin::get_model_web_tools).put(handlers::admin::update_model_web_tools),
        )
        .route(
            "/api/admin/models/web-tools/test",
            post(handlers::admin::test_model_web_tool),
        )
        .route(
            "/api/admin/models/{id}",
            patch(handlers::models::update_model).delete(handlers::models::delete_model),
        )
        .route(
            "/api/admin/models/{model_id}/routes",
            get(handlers::models::list_model_routes).post(handlers::models::create_model_route),
        )
        .route(
            "/api/admin/models/{model_id}/route-history",
            get(handlers::models::get_route_history),
        )
        .route(
            "/api/admin/models/{model_id}/route-health",
            get(handlers::route_observability::list_route_health),
        )
        .route(
            "/api/admin/model-routes",
            get(handlers::models::list_all_routes),
        )
        .route(
            "/api/admin/model-routes/batch",
            post(handlers::models::batch_create_routes),
        )
        .route(
            "/api/admin/model-routes/batch-delete",
            post(handlers::models::batch_delete_routes),
        )
        .route(
            "/api/admin/model-routes/batch-update",
            post(handlers::models::batch_update_routes),
        )
        .route(
            "/api/admin/model-routes/batch-weights",
            patch(handlers::models::batch_update_route_weights),
        )
        .route(
            "/api/admin/model-routes/{route_id}",
            patch(handlers::models::update_model_route)
                .delete(handlers::models::delete_model_route),
        )
        .route(
            "/api/admin/routing/rules",
            get(handlers::routing_rules::list_routing_rules)
                .post(handlers::routing_rules::create_routing_rule),
        )
        .route(
            "/api/admin/routing/rules/reorder",
            post(handlers::routing_rules::reorder_routing_rules),
        )
        .route(
            "/api/admin/routing/rules/{id}",
            patch(handlers::routing_rules::update_routing_rule)
                .delete(handlers::routing_rules::delete_routing_rule),
        )
        .route(
            "/api/admin/routing/dry-run",
            post(handlers::routing_rules::dry_run_routing),
        )
        .route(
            "/api/admin/providers/{provider_id}/remote-models",
            get(handlers::models::list_remote_models),
        )
        .route(
            "/api/admin/providers/{provider_id}/recheck-models",
            post(handlers::models::recheck_provider_models),
        )
        .route(
            "/api/admin/platform-pricing",
            get(handlers::platform_pricing::get_platform_pricing)
                .patch(handlers::platform_pricing::update_platform_pricing),
        )
        .route(
            "/api/admin/teams",
            get(handlers::teams::list_teams).post(handlers::teams::create_team),
        )
        .route(
            "/api/admin/teams/{id}",
            get(handlers::teams::get_team)
                .patch(handlers::teams::update_team)
                .delete(handlers::teams::delete_team),
        )
        .route(
            "/api/admin/teams/{id}/members",
            get(handlers::teams::list_members).post(handlers::teams::add_member),
        )
        .route(
            "/api/admin/teams/{id}/members/{user_id}",
            delete(handlers::teams::remove_member),
        )
        .route(
            "/api/admin/teams/{id}/roles",
            get(handlers::teams::list_team_roles).post(handlers::teams::assign_team_role),
        )
        .route(
            "/api/admin/teams/{id}/roles/{role_id}",
            delete(handlers::teams::remove_team_role),
        )
        .route(
            "/api/mcp/servers",
            get(handlers::mcp_servers::list_servers).post(handlers::mcp_servers::create_server),
        )
        .route(
            "/api/mcp/servers/test",
            post(handlers::mcp_servers::test_mcp_server),
        )
        // Bulk delete uses POST (not DELETE) because most HTTP
        // clients/browsers don't reliably allow request bodies on
        // DELETE. Permission stack matches single-server delete via
        // the handler's `require_permission` + `assert_scope_global`.
        .route(
            "/api/mcp/servers/bulk-delete",
            post(handlers::mcp_servers::bulk_delete_servers),
        )
        .route(
            "/api/mcp/servers/{id}",
            get(handlers::mcp_servers::get_server)
                .patch(handlers::mcp_servers::update_server)
                .delete(handlers::mcp_servers::delete_server),
        )
        .route(
            "/api/mcp/servers/{id}/discover",
            post(handlers::mcp_tools::discover_tools),
        )
        // Admin-shared credentials for the server. Reads use the
        // generic `mcp_servers:read` permission so the wizard can
        // show "configured / not configured"; writes need
        // `mcp_servers:update`.
        .route(
            "/api/admin/mcp/servers/{id}/shared-credential",
            get(handlers::mcp_oauth::shared_credential_status)
                .delete(handlers::mcp_oauth::revoke_shared_credential),
        )
        .route(
            "/api/admin/mcp/servers/{id}/shared-credential/static-token",
            put(handlers::mcp_oauth::paste_shared_static_token),
        )
        .route(
            "/api/admin/mcp/servers/{id}/shared-credential/authorize",
            post(handlers::mcp_oauth::start_shared_authorize),
        )
        // Wizard pre-creation OAuth flow. The admin starts an
        // admin_shared OAuth dance before the server row exists; the
        // resulting credential lives in Redis under the
        // wizard_session_id until create_server transfers it.
        .route(
            "/api/admin/mcp/oauth-wizard-authorize",
            post(handlers::mcp_oauth::start_wizard_authorize),
        )
        .route(
            "/api/admin/mcp/wizards/{wizard_session_id}/credential-status",
            get(handlers::mcp_oauth::wizard_credential_status)
                .delete(handlers::mcp_oauth::discard_wizard_credential),
        )
        .route(
            "/api/admin/mcp-store/sync",
            post(handlers::mcp_store::sync_registry),
        )
        // RFC 8414 / OIDC discovery proxy. Browsers can't fetch
        // .well-known directly because most upstreams don't allow
        // CORS to their metadata endpoint, so the admin form calls
        // this from the backend instead. Permission-checked inside
        // the handler.
        .route(
            "/api/admin/mcp/oauth-discover",
            post(handlers::mcp_oauth::oauth_discover),
        )
        // Full RFC 9728 + 8414 + 7591 chain — given an MCP wire endpoint,
        // discovers issuer, fills out endpoints, and (when the AS
        // supports it) dynamically registers a client. Reduces the
        // OAuth wizard to a single field for compliant servers.
        .route(
            "/api/admin/mcp/oauth-probe",
            post(handlers::mcp_oauth::oauth_probe),
        )
        .route(
            "/api/admin/users",
            get(handlers::admin::list_users).post(handlers::admin::create_user),
        )
        // Surface-area mirror of the quorum guard: tells the UI who the
        // active super admins are so destructive row actions can go
        // disabled instead of red-toast-on-click. Must come BEFORE the
        // `/api/admin/users/{id}` route — axum is order-sensitive on
        // path overlap, and `super-admin-ids` would otherwise be
        // parsed as an id.
        .route(
            "/api/admin/users/super-admin-ids",
            get(handlers::admin::list_super_admin_ids),
        )
        .route(
            "/api/admin/users/{id}",
            patch(handlers::admin::update_user).delete(handlers::admin::delete_user),
        )
        .route(
            "/api/admin/users/{id}/force-logout",
            post(handlers::admin::force_logout_user),
        )
        .route(
            "/api/admin/users/{id}/reset-password",
            post(handlers::admin::reset_user_password),
        )
        .route(
            "/api/admin/settings/system",
            get(handlers::admin::get_system_settings),
        )
        .route(
            "/api/admin/settings/oidc",
            get(handlers::admin::get_oidc_settings).patch(handlers::admin::toggle_oidc_active),
        )
        .route(
            "/api/admin/settings/oidc/draft",
            patch(handlers::admin::update_oidc_draft).delete(handlers::admin::delete_oidc_draft),
        )
        .route(
            "/api/admin/settings/oidc/discover",
            post(handlers::admin::discover_oidc_draft),
        )
        .route(
            "/api/admin/settings/oidc/test-login",
            post(handlers::admin::start_oidc_test_login),
        )
        .route(
            "/api/admin/settings/oidc/activate",
            post(handlers::admin::activate_oidc_draft),
        )
        .route(
            "/api/admin/settings/audit",
            get(handlers::admin::get_audit_settings),
        )
        // Dynamic settings CRUD
        .route(
            "/api/admin/settings",
            get(handlers::admin::get_all_settings).patch(handlers::admin::update_settings),
        )
        .route(
            "/api/admin/settings/web-tools/test",
            post(handlers::admin::test_web_tool),
        )
        .route(
            "/api/admin/settings/category/{category}",
            get(handlers::admin::get_settings_by_category),
        )
        // Request guards: every rule of each, and a sample tried against
        // them. Policies are written through `PATCH /api/admin/settings`.
        .route("/api/admin/security", get(handlers::admin::get_security))
        .route(
            "/api/admin/security/{guard}/test",
            post(handlers::admin::test_security),
        )
        // Redaction's exception values: their own endpoints, since the
        // console writes the rest of the policy back whole.
        .route(
            "/api/admin/security/redact/exceptions",
            get(handlers::admin::list_exceptions).post(handlers::admin::add_exception),
        )
        .route(
            "/api/admin/security/redact/exceptions/{sha256}",
            delete(handlers::admin::remove_exception),
        )
        // Log forwarders CRUD
        .route(
            "/api/admin/log-forwarders",
            get(handlers::log_forwarders::list_forwarders)
                .post(handlers::log_forwarders::create_forwarder),
        )
        .route(
            "/api/admin/log-forwarders/{id}",
            patch(handlers::log_forwarders::update_forwarder)
                .delete(handlers::log_forwarders::delete_forwarder),
        )
        .route(
            "/api/admin/log-forwarders/{id}/toggle",
            post(handlers::log_forwarders::toggle_forwarder),
        )
        .route(
            "/api/admin/log-forwarders/{id}/test",
            post(handlers::log_forwarders::test_forwarder),
        )
        .route(
            "/api/admin/log-forwarders/{id}/reset-stats",
            post(handlers::log_forwarders::reset_stats),
        )
        // Access logs
        .route(
            "/api/admin/access-logs",
            get(handlers::access_logs::list_access_logs),
        )
        // Application runtime logs
        .route(
            "/api/admin/app-logs",
            get(handlers::app_logs::list_app_logs),
        )
        // Custom roles CRUD
        .route(
            "/api/admin/roles",
            get(handlers::roles::list_roles).post(handlers::roles::create_role),
        )
        .route(
            "/api/admin/roles/{id}",
            patch(handlers::roles::update_role).delete(handlers::roles::delete_role),
        )
        .route(
            "/api/admin/roles/{id}/members",
            get(handlers::roles::list_role_members),
        )
        .route(
            "/api/admin/roles/{id}/history",
            get(handlers::roles::list_role_history),
        )
        .route(
            "/api/admin/roles/{id}/reset",
            post(handlers::roles::reset_role),
        )
        .route(
            "/api/admin/permissions",
            get(handlers::roles::list_permissions),
        )
        // Limits CRUD: rate-limit rules + budget caps + current usage,
        // keyed by (subject_kind, subject_id). All gated by
        // `rate_limits:read` / `rate_limits:write` inside the handler.
        .route(
            "/api/admin/limits/{kind}/{id}/rules",
            get(handlers::limits::list_rules).post(handlers::limits::upsert_rule),
        )
        .route(
            "/api/admin/limits/{kind}/{id}/rules/{rule_id}",
            delete(handlers::limits::delete_rule),
        )
        .route(
            "/api/admin/limits/{kind}/{id}/budgets",
            get(handlers::limits::list_caps).post(handlers::limits::upsert_cap),
        )
        .route(
            "/api/admin/limits/{kind}/{id}/budgets/{cap_id}",
            delete(handlers::limits::delete_cap),
        )
        .route(
            "/api/admin/limits/{kind}/{id}/usage",
            get(handlers::limits::get_usage),
        )
        // Bulk override operations — single action across N subjects
        // or N row ids. Each row is evaluated independently and the
        // response carries per-row outcomes.
        .route(
            "/api/admin/limits/bulk/rules",
            post(handlers::limits_bulk::bulk_apply_rule),
        )
        .route(
            "/api/admin/limits/bulk/budgets",
            post(handlers::limits_bulk::bulk_apply_cap),
        )
        .route(
            "/api/admin/limits/bulk/rules/disable",
            post(handlers::limits_bulk::bulk_disable_rules),
        )
        .route(
            "/api/admin/limits/bulk/rules/delete",
            post(handlers::limits_bulk::bulk_delete_rules),
        )
        .route(
            "/api/admin/limits/bulk/budgets/disable",
            post(handlers::limits_bulk::bulk_disable_caps),
        )
        .route(
            "/api/admin/limits/bulk/budgets/delete",
            post(handlers::limits_bulk::bulk_delete_caps),
        )
        // Per-user limits dashboard + counter reset. Grouped with the
        // other limits admin endpoints because they share the
        // `rate_limits:write` perm and the same request-verification
        // middleware stack.
        .route(
            "/api/admin/users/{user_id}/limits-dashboard",
            get(handlers::user_limits::get_limits_dashboard),
        )
        .route(
            "/api/admin/users/{user_id}/limits/reset",
            post(handlers::user_limits::reset_user_counter),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::verify_signature::verify_signature,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth_guard::require_auth,
        ));

    // Public health check (no internal details)
    let health = Router::new()
        .route("/health", get(handlers::health::health_check))
        .route("/health/live", get(handlers::health::liveness))
        .route(
            "/health/ready",
            get(handlers::health::readiness).with_state(state.clone()),
        );

    // Docs routes — require_auth + iframe_only (no verify_signature).
    // Swagger UI is accessed via normal browser GET navigation; the browser
    // sends the access_token cookie automatically, but it cannot compute
    // HMAC request signatures. The spec itself (/api/openapi.json) is
    // also protected — unauthenticated callers get 401.
    // iframe_only blocks direct browser navigation (Sec-Fetch-Dest: document)
    // so the Swagger UI can only be opened embedded in the admin console.
    let docs_routes = crate::openapi::openapi_router()
        .layer(axum::middleware::from_fn(crate::openapi::iframe_only))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth_guard::require_auth,
        ));

    let app = Router::new()
        .merge(health)
        .merge(docs_routes)
        .merge(logout_route)
        .merge(register_key_route)
        .merge(public_routes)
        .merge(user_routes)
        .merge(admin_routes)
        // gzip console JSON responses — the dashboard initial snapshot
        // and the analytics/cost endpoints ship 50-200 KB JSON blobs
        // that compress 3-5x. Negotiates per Accept-Encoding so curl /
        // Postman without compression support still gets the raw form.
        // WebSocket upgrades are NOT compressed by this layer (axum's
        // upgrade path bypasses tower-http body transforms); permessage-
        // deflate negotiation belongs at the reverse-proxy layer.
        .layer(CompressionLayer::new())
        .layer(axum::middleware::from_fn(think_watch_common::resources::http::admit))
        // 统一由 RequestBodyLimitLayer 控制上限
        .layer(DefaultBodyLimit::disable())
        .layer(RequestBodyLimitLayer::new(1024 * 1024)) // 1MB for console API
        .layer(TimeoutLayer::with_status_code(
            axum::http::StatusCode::REQUEST_TIMEOUT,
            std::time::Duration::from_secs(30), // default; runtime tuning via perf.console_request_secs
        ))
        .layer(cors)
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static(
                "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'",
            ),
        ))
        .layer(crate::middleware::access_log::AccessLogLayer::new(
            state.audit.clone(),
            state.dynamic_config.clone(),
            config.console_port,
            config.trusted_proxy_secret.as_deref().map(Arc::from),
        ))
        .with_state(state);

    // /metrics lives on the CONSOLE port (internal, bearer-gated) so
    // the public gateway port 3000 never exposes cost / token-usage /
    // error signals, even behind a bearer check. Recorder install
    // happens here so we only pay the cost when the route is mounted.
    let mut app = security_layers(app);
    if let Some(token) = config.metrics_bearer_token.clone() {
        let prom_handle = handlers::metrics::install_prometheus_recorder()?;
        tracing::info!("/metrics endpoint enabled on console port (bearer auth required)");
        let metrics_state = handlers::metrics::MetricsState {
            handle: prom_handle,
            bearer_token: token,
        };
        app = app.merge(
            Router::new()
                .route("/metrics", get(handlers::metrics::prometheus_metrics))
                .with_state(metrics_state),
        );
    } else {
        tracing::info!(
            "/metrics endpoint disabled — set METRICS_BEARER_TOKEN to enable Prometheus scraping"
        );
    }
    Ok(app)
}

// ---------------------------------------------------------------------------
// Provider loading from database
// ---------------------------------------------------------------------------

/// Default model prefix patterns for known provider types.
fn default_model_prefixes(provider_type: &str) -> Vec<&'static str> {
    match provider_type {
        "openai" => vec!["gpt-", "o1-", "o3-", "o4-", "chatgpt-"],
        "anthropic" => vec!["claude-"],
        "google" => vec!["gemini-"],
        "azure_openai" => vec![], // Azure uses deployment names, must register specific models
        "bedrock" => vec![], // Bedrock uses full model IDs like "anthropic.claude-3-5-sonnet-20241022-v2:0"
        _ => vec![],
    }
}

/// Load all active providers from the database, instantiate the appropriate
/// provider implementation, and register them in the model router.
/// Load the active providers and their routes into `router`, and collect
/// the providers' credentials for outbound redaction.
async fn load_providers_into_router(
    state: &AppState,
    router: &mut ModelRouter,
) -> anyhow::Result<SavedSecrets> {
    use std::collections::HashMap;

    let providers = sqlx::query_as::<_, think_watch_common::models::Provider>(
        "SELECT * FROM providers WHERE is_active = true AND deleted_at IS NULL",
    )
    .fetch_all(&state.db)
    .await?;

    // Decrypted, ready-to-use inputs for building an adapter. Adapters
    // themselves are built per `(provider, protocol)` further down —
    // one provider can serve several wire dialects because a route
    // carries its own `upstream_protocol`.
    //
    // `name` rides through to RouteEntry and onto every `gateway_logs`
    // row we emit, so the audit pipeline can snapshot "which provider
    // handled this request" without a second DB hit per call.
    let mut provider_map: HashMap<uuid::Uuid, ProviderMaterials> = HashMap::new();

    for provider in &providers {
        let materials = ProviderMaterials::from_provider(
            provider,
            &state.config.encryption_key,
            Some(&state.db),
        );
        if let Some(account) = &materials.chatgpt {
            handlers::providers::watch_account_quota(state.redis.clone(), provider.id, account);
        }
        provider_map.insert(provider.id, materials);
        tracing::info!(
            provider = %provider.name,
            provider_type = %provider.provider_type,
            "Provider loaded"
        );
    }

    // Load per-model routing overrides. Strategy and affinity columns
    // are nullable — `None` ⇒ use the global default from
    // system_settings. Router holds the snapshot; the proxy resolves
    // the fallback at request time.
    #[derive(sqlx::FromRow)]
    struct ModelRow {
        model_id: String,
        routing_strategy: Option<String>,
        affinity_mode: Option<String>,
        affinity_ttl_secs: Option<i32>,
        max_output_tokens: Option<i32>,
        reasoning_effort: Option<String>,
    }
    let model_rows = sqlx::query_as::<_, ModelRow>(
        r#"SELECT model_id, routing_strategy, affinity_mode, affinity_ttl_secs,
                  max_output_tokens, reasoning_effort
             FROM models"#,
    )
    .fetch_all(&state.db)
    .await?;

    use std::str::FromStr;
    use think_watch_gateway::router::{AffinityMode, ModelRoutingConfig};
    use think_watch_gateway::strategy::RoutingStrategy;
    for m in &model_rows {
        router.register_model_name(&m.model_id);
        let cfg = ModelRoutingConfig {
            strategy: m
                .routing_strategy
                .as_deref()
                .and_then(|s| RoutingStrategy::from_str(s).ok()),
            affinity_mode: m
                .affinity_mode
                .as_deref()
                .map(AffinityMode::parse_or_default),
            affinity_ttl_secs: m
                .affinity_ttl_secs
                .and_then(|v| if v >= 0 { Some(v as u32) } else { None }),
            max_output_tokens: m
                .max_output_tokens
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0),
            reasoning: m
                .reasoning_effort
                .as_deref()
                .and_then(think_watch_gateway::proxy::effort::ReasoningSetting::parse),
        };
        // Skip storing the all-default config (saves a HashMap entry
        // per model that's just inheriting global defaults).
        if cfg.strategy.is_some()
            || cfg.affinity_mode.is_some()
            || cfg.affinity_ttl_secs.is_some()
            || cfg.max_output_tokens.is_some()
            || cfg.reasoning.is_some()
        {
            router.set_model_config(&m.model_id, cfg);
        }
    }

    // Load all enabled routes from the model_routes table
    #[derive(sqlx::FromRow)]
    struct RouteRow {
        id: uuid::Uuid,
        model_id: String,
        provider_id: uuid::Uuid,
        upstream_model: String,
        weight: i32,
        priority: i16,
        label: Option<String>,
        rpm_cap: Option<i32>,
        tpm_cap: Option<i32>,
        upstream_protocol: Option<String>,
    }

    let route_rows = sqlx::query_as::<_, RouteRow>(
        r#"SELECT mr.id, mr.model_id, mr.provider_id, mr.upstream_model,
                  mr.weight, mr.priority, mr.label, mr.rpm_cap, mr.tpm_cap,
                  mr.upstream_protocol
           FROM model_routes mr
           JOIN providers p ON p.id = mr.provider_id
           JOIN models    m ON m.model_id = mr.model_id
           WHERE mr.enabled = true
             AND m.enabled = true
             AND p.is_active = true
             AND p.deleted_at IS NULL
           ORDER BY mr.model_id, mr.priority ASC, mr.weight DESC"#,
    )
    .fetch_all(&state.db)
    .await?;

    let mut route_count = 0usize;
    let mut providers_with_routes: std::collections::HashSet<uuid::Uuid> =
        std::collections::HashSet::new();

    // One upstream per provider: the host and credentials are the same
    // whatever format a route speaks to it in.
    use think_watch_gateway::protocol::UpstreamProtocol;
    let upstreams: HashMap<_, _> = provider_map.iter().filter_map(|(id, materials)| {
        match build_upstream(materials, state, *id) {
            Ok(upstream) => Some((*id, upstream)),
            Err(error) => {
                tracing::warn!(provider = %materials.name, %error, "Provider egress unavailable");
                None
            }
        }
    }).collect();

    for row in &route_rows {
        if let Some(materials) = provider_map.get(&row.provider_id) {
            // 协议优先级：路由级显式/探测协议 > 提供商级默认协议 > 提供商类型默认协议
            let route_protocol = row
                .upstream_protocol
                .as_deref()
                .and_then(UpstreamProtocol::parse);
            let protocol = route_protocol.or(materials.protocol).unwrap_or_else(|| {
                UpstreamProtocol::default_for_provider_type(&materials.provider_type)
            });
            let Some(upstream) = upstreams.get(&row.provider_id).cloned() else {
                continue;
            };
            // 未锁定提供商级协议时，保留备选方言列表供运行时自动纠偏
            let alternates = match materials.protocol {
                Some(_) => Vec::new(),
                None => {
                    UpstreamProtocol::candidates_for(&materials.provider_type, &row.upstream_model)
                        .into_iter()
                        .filter(|p| *p != protocol)
                        .collect()
                }
            };
            let provider_name = &materials.name;
            router.register_route(
                &row.model_id,
                RouteEntry {
                    upstream,
                    provider_id: row.provider_id,
                    route_id: row.id,
                    provider_name: provider_name.clone(),
                    upstream_model: Some(row.upstream_model.clone()),
                    weight: row.weight as u32,
                    priority: row.priority.clamp(1, 1000) as u16,
                    label: row.label.clone(),
                    rpm_cap: row
                        .rpm_cap
                        .and_then(|v| if v > 0 { Some(v as u32) } else { None }),
                    tpm_cap: row
                        .tpm_cap
                        .and_then(|v| if v > 0 { Some(v as u32) } else { None }),
                    protocol,
                    alternates,
                },
            );
            providers_with_routes.insert(row.provider_id);
            route_count += 1;
        }
    }

    // Default prefix fallback for providers with no specific model
    // routes. No route row means nothing was ever probed, so these run
    // on the provider type's default dialect.
    for (provider_id, materials) in &provider_map {
        if !providers_with_routes.contains(provider_id) {
            let provider_type = &materials.provider_type;
            let provider_name = &materials.name;
            let protocol = materials
                .protocol
                .unwrap_or_else(|| UpstreamProtocol::default_for_provider_type(provider_type));
            let Some(upstream) = upstreams.get(provider_id) else {
                continue;
            };
            let prefixes = default_model_prefixes(provider_type);
            for prefix in &prefixes {
                router.register_route(
                    prefix,
                    RouteEntry {
                        upstream: Arc::clone(upstream),
                        provider_id: *provider_id,
                        // Synthetic route — derive a stable id from
                        // the provider so health entries cluster
                        // correctly across reloads.
                        route_id: *provider_id,
                        provider_name: provider_name.clone(),
                        upstream_model: None,
                        weight: 100,
                        priority: 100,
                        label: None,
                        rpm_cap: None,
                        tpm_cap: None,
                        protocol,
                        // Synthetic prefix routes exist only for
                        // providers with no configured routes; there is
                        // no route row to write a relearned protocol
                        // back to, so leave them on the default dialect.
                        alternates: Vec::new(),
                    },
                );
            }
            if !prefixes.is_empty() {
                tracing::info!(
                    provider_type = %provider_type,
                    prefix_count = prefixes.len(),
                    "Provider has no routes — using default prefix fallback"
                );
            }
        }
    }

    // 按优先级升序、权重降序排列所有模型路由，并装载有序条件路由规则。
    router.sort_routes();
    let routing_rules = handlers::routing_rules::load_rules_for_router(&state.db).await?;
    let total_rules = routing_rules.len();
    router.set_rules(routing_rules);

    tracing::info!(
        total_providers = providers.len(),
        total_routes = route_count,
        total_models = router.list_models().len(),
        total_rules,
        "All providers and routing rules loaded into model router"
    );

    Ok(SavedSecrets::collect(
        provider_map.values().map(ProviderMaterials::credentials),
    ))
}
