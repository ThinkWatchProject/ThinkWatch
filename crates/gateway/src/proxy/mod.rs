//! Gateway proxy module: shared state, identity, and the AI surface
//! route handlers (`generate` for the four generation surfaces,
//! `responses_ws` for the Responses API over a WebSocket, `models` for
//! the listings). Splits across files for readability —
//! see the leaf modules' docs for what lives where.

use arc_swap::ArcSwap;
use axum::response::IntoResponse;
use sqlx::PgPool;
use std::sync::Arc;

use crate::cache::ResponseCache;
use crate::cost_tracker::CostTracker;
use crate::error::GatewayError;
use crate::health::HealthTracker;
use crate::router::ModelRouter;
use think_watch_common::dynamic_config::DynamicConfig;
use think_watch_common::limits::SurfaceConstraints;
use think_watch_common::limits::weight;

mod accounting;
mod background;
mod body_capture;
pub(crate) mod cache_marks;
mod early_cancel;
pub mod effort;
pub(crate) mod generate;
mod headers;
mod identity;
mod log_ctx;
pub mod min_speed;
mod model_discovery;
mod models;
mod native_responses;
mod pipeline;
mod protocol_relearn;
mod response_resources;
mod responses_ws;
pub(crate) mod retry;
mod routing;
pub(crate) mod sealed;
pub mod shaper;
pub mod transport;
mod web_tools;

// pub(crate) re-exports — `lifecycle` module reaches in for these.
pub(crate) use accounting::post_flight_account;
pub(crate) use body_capture::prepare_body_capture;
pub(crate) use log_ctx::emit_gateway_log_with_extra;
pub(crate) use routing::{
    Resend, SelectionRecord, fails as upstream_failed, finalize_health, forget_affinity,
};

// pub re-exports — `server::app` mounts these as route handlers.
pub use background::{cancel_response, retrieve_response};
pub use early_cancel::{EarlyCancel, EarlyCancelSlot};
pub use generate::{
    proxy_anthropic_messages, proxy_chat_completion, proxy_gemini, proxy_responses,
};
pub use identity::limits_for_ai_gateway;
pub use model_discovery::{ModelDiscovery, spawn_pricing_refresh};
pub use models::{list_codex_models_handler, list_gemini_models_handler, list_models_handler};
pub use response_resources::{delete_file, upload_file};
pub use responses_ws::proxy_responses_ws;
pub use routing::{apply_priority_tier, apply_provider_preferences};
pub use web_tools::{HostedWebRuntime, HostedWebSettings};

/// How long the gateway port gives a handler to produce its response
/// before answering 408 (the server's `TimeoutLayer`). A stream's body is
/// not bound by it — only the time to its head — but a whole answer is,
/// failover and retries included, so its retries stop by then too.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// When a request reached the gateway port, stamped just inside the
/// server's `TimeoutLayer` (see [`stamp_arrival`]): the moment its
/// [`REQUEST_TIMEOUT`] started counting, before authentication and the
/// body were read.
#[derive(Debug, Clone, Copy)]
pub struct Arrived(pub std::time::Instant);

/// Stamp [`Arrived`] on the request. Layered directly inside the gateway
/// port's `TimeoutLayer`.
pub async fn stamp_arrival(
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    req.extensions_mut()
        .insert(Arrived(std::time::Instant::now()));
    next.run(req).await
}

/// Shared application state for the gateway proxy handlers.
#[derive(Clone)]
pub struct GatewayState {
    pub response_key: Arc<[u8; 32]>,
    pub hosted_web: Arc<HostedWebRuntime>,
    pub router: Arc<ArcSwap<ModelRouter>>,
    /// The request guards — outbound redaction, the content filter and
    /// tool-call inspection. Hot-swapped whole when an admin changes a
    /// policy; each request runs on the snapshot it took on arrival.
    pub guards: Arc<ArcSwap<crate::guards::Guards>>,
    pub cache: Arc<ResponseCache>,
    pub cost_tracker: Arc<CostTracker>,
    /// PG pool — used to query enabled rate-limit rules and budget caps
    /// per request. Cached above the proxy via `WeightCache` for the
    /// model weights; raw rules go through a separate cache later.
    pub db: PgPool,
    /// Redis client used by the bucketed sliding-window engine and the
    /// natural-period budget counters. Same connection used by `cache`
    /// and the rest of the gateway.
    pub redis: fred::clients::Client,
    /// LRU cache mapping `model_id → (input_weight, output_weight)`.
    /// Looked up once per request to convert raw token counts into
    /// the weighted-token cost the engine consumes.
    pub weight_cache: weight::WeightCache,
    /// Dynamic system settings — read in the hot path to honor
    /// `security.rate_limit_fail_closed` (and other future toggles)
    /// without restarting the gateway. The cache is in-process so
    /// the lookup is a `RwLock::read` + `HashMap::get`.
    pub dynamic_config: Arc<DynamicConfig>,
    /// Audit sink — used to emit one `gateway_logs` row per completed
    /// request (trace_id, tokens, latency, status). Wired up from the
    /// server so the gateway crate doesn't have to build its own.
    pub audit: think_watch_common::audit::AuditLogger,
    /// Per-route rolling-window error / latency tracker. Drives the
    /// circuit-breaker filter at selection time and the `latency`
    /// strategy's weight calculation. Backed by Redis so all gateway
    /// replicas share the same view. See `crate::health` for details.
    pub health: Arc<HealthTracker>,
    /// 跨副本在途请求注册表，支持控制台在线中止单个请求或整个会话。
    pub in_flight: Arc<crate::in_flight::InFlightRegistry>,
    /// Body-offload store for the audit pipeline. Oversize request /
    /// response bodies get uploaded to S3-compatible storage instead
    /// of landing inline in CH; the audit row stores an `s3://...`
    /// pointer that the body-viewer endpoints dereference. Defaults
    /// to `InlineStore` (no-op) when no S3 backend is configured —
    /// see `think_watch_common::blob_store` for the policy.
    pub blob_store: Arc<dyn think_watch_common::blob_store::BlobStore>,
}

/// Identity information extracted from the auth middleware.
///
/// Carries the resolved subject IDs the proxy needs in order to
/// query the `rate_limit_rules` / `budget_caps` engine.
#[derive(Debug, Clone, Default)]
pub struct GatewayRequestIdentity {
    pub user_id: Option<String>,
    pub user_email: Option<String>,
    pub api_key_id: Option<String>,
    /// Stable identity that survives api-key rotation. Carries the
    /// `api_keys.lineage_id` of the row that authenticated this
    /// request. Stamped onto every `gateway_logs` emit so the
    /// "this logical key's usage" rollup never has to recurse on
    /// PG via `rotated_from_id`.
    pub api_key_lineage_id: Option<String>,
    pub allowed_models: Option<Vec<String>>,
    /// The user's limits: merged-across-roles inline limits (most
    /// restrictive per surface+metric+window / surface+period) with the
    /// user's own overrides on top. Computed once by the auth middleware
    /// via `rbac::compute_user_surface_constraints` and consumed directly
    /// here — no side-table lookups on the hot path. Counted on the
    /// user's counters.
    pub surface_constraints: SurfaceConstraints,
    /// The calling key's own limits (`rbac::compute_key_surface_constraints`),
    /// counted on the key lineage's counters. They apply on top of
    /// `surface_constraints`, never instead of them.
    pub key_constraints: SurfaceConstraints,
    /// Resolved client IP (honours `client_ip_source` + `trusted_proxies`).
    /// Populated by the API-key middleware via `extract_client_ip` so
    /// every `gateway_logs` row carries it without each handler reading
    /// headers themselves. `None` only if extraction failed.
    pub ip_address: Option<String>,
    /// When the calling key stops authenticating: its expiry, or the end
    /// of its rotation grace period, whichever comes first. `None` when
    /// it has neither.
    pub key_expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl GatewayRequestIdentity {
    /// Whether this caller may call `model` (the name after aliases).
    /// `allowed_models` is the key's list intersected with its owner's
    /// role grants: `None` is unrestricted; otherwise the model must
    /// match an entry exactly or start with it. An empty list allows
    /// nothing — it is what a key narrowed to models its owner's roles
    /// do not grant ends up with.
    ///
    /// The one decision behind both the request-time check
    /// (`check_access`) and the model listings: `/v1/models` lists only
    /// models a request would be let through for. It cannot list every
    /// one of them — a prefix entry allows names nobody enumerates — so it
    /// lists the routed names and the allow-list's own entries that pass
    /// (see `models::callable_models`).
    pub fn may_call(&self, model: &str) -> bool {
        self.allowed_models.as_ref().is_none_or(|allowed| {
            allowed
                .iter()
                .any(|m| model == m || model.starts_with(m.as_str()))
        })
    }
}

/// Thin wrapper kept for call-site readability; delegates to
/// `GatewayError::status_code` so the error-path `gateway_logs` row,
/// the streaming `StreamOutcome::UpstreamError` log row, and
/// `GatewayErrorResponse::into_response` all share one mapping.
pub(super) fn gateway_error_status(err: &GatewayError) -> i64 {
    err.status_code()
}

// ---------- Error adapter ----------

/// A `GatewayError` on its way to the caller, in the caller's format.
///
/// The body is the one the caller's own SDK knows how to read: an
/// Anthropic client gets `{"type":"error","error":{…}}`, a Gemini client
/// `{"error":{"code","status",…}}`, Chat and Responses clients OpenAI's
/// `{"error":{"message","type",…}}`. Before, every surface got the Chat
/// shape, and an Anthropic SDK reported a gateway refusal as an
/// unparseable response.
pub struct GatewayErrorResponse {
    error: GatewayError,
    client: tw_dialect::ir::Dialect,
}

impl From<GatewayError> for GatewayErrorResponse {
    /// In Chat's format until the surface says otherwise
    /// ([`GatewayErrorResponse::in_dialect`]).
    fn from(error: GatewayError) -> Self {
        Self {
            error,
            client: tw_dialect::ir::Dialect::Chat,
        }
    }
}

impl GatewayErrorResponse {
    /// Answer in `client`'s format.
    pub fn in_dialect(mut self, client: tw_dialect::ir::Dialect) -> Self {
        self.client = client;
        self
    }

    pub(crate) fn error(&self) -> &GatewayError {
        &self.error
    }
}

impl IntoResponse for GatewayErrorResponse {
    fn into_response(self) -> axum::response::Response {
        use axum::http::{HeaderValue, StatusCode, header};

        let status = StatusCode::from_u16(self.error.status_code() as u16)
            .unwrap_or(StatusCode::BAD_GATEWAY);
        let body =
            tw_dialect::convert::error_body(self.client, status.as_u16(), &self.error.to_string());
        let mut response = (
            status,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )],
            body,
        )
            .into_response();
        // Echo the upstream's Retry-After (or when our own limit frees)
        // so well-behaved clients back off the right amount instead of
        // burning quota with tight 3× retries that all hit the same
        // open window.
        if let Some(secs) = self.error.retry_after_secs()
            && let Ok(v) = HeaderValue::from_str(&secs.to_string())
        {
            response.headers_mut().insert(header::RETRY_AFTER, v);
        }
        // A spent budget: the OpenAI and Anthropic SDKs retry a 429 by
        // themselves unless told not to.
        if self.error.should_retry() == Some(false) {
            response.headers_mut().insert(
                header::HeaderName::from_static("x-should-retry"),
                HeaderValue::from_static("false"),
            );
        }
        response
    }
}

#[cfg(test)]
mod helper_tests {
    use super::*;

    /// `gateway_error_status` must agree with the HTTP status that
    /// `GatewayErrorResponse::into_response` returns — drift between
    /// them would make the gateway_logs `status_code` field disagree
    /// with the actual response code, and trace UI users would chase
    /// phantom 502s for what was actually a 429.
    #[test]
    fn gateway_error_status_matches_response_status() {
        for (err, expected) in [
            (GatewayError::ProviderError("x".into()), 502),
            (
                GatewayError::ProviderHttpError {
                    status: 418,
                    message: "teapot".into(),
                    retry_after: None,
                },
                418,
            ),
            (GatewayError::ProviderTimeout("x".into()), 504),
            (GatewayError::ProviderInvalidResponse("x".into()), 502),
            (GatewayError::TransformError("x".into()), 400),
            (GatewayError::NetworkError("x".into()), 502),
            (
                GatewayError::UpstreamRateLimited {
                    retry_after_secs: None,
                },
                429,
            ),
            (
                GatewayError::UpstreamRateLimited {
                    retry_after_secs: Some(45),
                },
                429,
            ),
            (GatewayError::rate_limited("rule", 5), 429),
            (
                GatewayError::UpstreamAuthError {
                    status: 401,
                    message: "bad key".into(),
                },
                401,
            ),
            (GatewayError::PolicyBlocked("rule".into()), 403),
        ] {
            assert_eq!(
                gateway_error_status(&err),
                expected,
                "gateway_error_status mismatch for {err:?}"
            );
            // The wire-status path goes through IntoResponse — exercise
            // it so the two stay in lock-step even after either side is
            // refactored.
            let wire_status = GatewayErrorResponse::from(err)
                .into_response()
                .status()
                .as_u16() as i64;
            assert_eq!(
                wire_status, expected,
                "IntoResponse wire status disagrees with gateway_error_status"
            );
        }
    }

    /// The streaming on_done path historically hard-coded 502 for any
    /// mid-stream upstream failure, so a 429 from OpenRouter would
    /// land in gateway_logs as 502 and the dashboard would paint a
    /// healthy-but-throttled upstream red. Lock in that
    /// `StreamOutcome::UpstreamError` carries the underlying
    /// GatewayError's canonical status verbatim.
    #[test]
    fn stream_outcome_upstream_error_preserves_status() {
        use crate::lifecycle::StreamOutcome;
        for err in [
            GatewayError::UpstreamRateLimited {
                retry_after_secs: Some(12),
            },
            GatewayError::UpstreamAuthError {
                status: 401,
                message: "bad key".into(),
            },
            GatewayError::ProviderTimeout("slow".into()),
            GatewayError::ProviderError("boom".into()),
            GatewayError::ProviderHttpError {
                status: 503,
                message: "down".into(),
                retry_after: None,
            },
        ] {
            let expected = err.status_code();
            let outcome = StreamOutcome::UpstreamError {
                error_type: err.error_tag().to_string(),
                message: err.to_string(),
                status_code: err.status_code(),
            };
            let (logged_status, detail) = outcome.logged_status_and_detail();
            assert_eq!(
                logged_status, expected,
                "stream-path status drift for {err:?}: got {logged_status}, expected {expected}"
            );
            assert!(
                detail.as_ref().and_then(|v| v.get("error_type")).is_some(),
                "stream outcome detail must carry error_type label"
            );
        }
    }

    #[test]
    fn stream_outcome_natural_and_cancelled_have_canonical_status() {
        use crate::lifecycle::StreamOutcome;
        assert_eq!(StreamOutcome::Natural.logged_status_and_detail().0, 200);
        assert_eq!(
            StreamOutcome::ClientCancelled.logged_status_and_detail().0,
            499
        );
    }

    /// 429 responses MUST carry a `Retry-After` header. Without one,
    /// naive SDKs (the field-observed case that triggered this fix)
    /// retry tightly and re-burn quota that was about to refill —
    /// turning a brief throttle into sustained pain. The upstream's
    /// own value wins; we fall back to a conservative default for
    /// local-limited responses.
    #[test]
    fn rate_limit_responses_carry_retry_after_header() {
        // Upstream provided a hint — echo it.
        let resp = GatewayErrorResponse::from(GatewayError::UpstreamRateLimited {
            retry_after_secs: Some(45),
        })
        .into_response();
        assert_eq!(resp.status().as_u16(), 429);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("45")
        );

        // Upstream silent — we still echo nothing, because we don't
        // know when the quota window opens. (The local-default only
        // applies to OUR own rate limiter, where we DO know.)
        let resp = GatewayErrorResponse::from(GatewayError::UpstreamRateLimited {
            retry_after_secs: None,
        })
        .into_response();
        assert!(
            resp.headers()
                .get(axum::http::header::RETRY_AFTER)
                .is_none(),
            "no header when upstream didn't tell us — guessing would mislead clients"
        );

        // Local limit — when the window has room again, and nothing
        // that stops an SDK's own retries.
        let resp = GatewayErrorResponse::from(GatewayError::rate_limited("user:requests/1m", 42))
            .into_response();
        assert_eq!(resp.status().as_u16(), 429);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("42")
        );
        assert!(resp.headers().get("x-should-retry").is_none());

        // A spent budget — the end of its period, and no retries.
        let resp = GatewayErrorResponse::from(GatewayError::budget_exhausted(
            "user:budget/monthly",
            1_234_567,
        ))
        .into_response();
        assert_eq!(resp.status().as_u16(), 429);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("1234567")
        );
        assert_eq!(
            resp.headers()
                .get("x-should-retry")
                .and_then(|v| v.to_str().ok()),
            Some("false")
        );

        // Non-429 responses must NOT carry Retry-After — would
        // confuse SDKs that special-case the header.
        let resp =
            GatewayErrorResponse::from(GatewayError::ProviderError("boom".into())).into_response();
        assert_eq!(resp.status().as_u16(), 502);
        assert!(
            resp.headers()
                .get(axum::http::header::RETRY_AFTER)
                .is_none()
        );
    }

    /// Each client gets the error in the shape its SDK reads.
    #[tokio::test]
    async fn the_error_body_is_in_the_callers_format() {
        use tw_dialect::ir::Dialect;
        async fn body(d: Dialect) -> serde_json::Value {
            let resp = GatewayErrorResponse::from(GatewayError::budget_exhausted("rule", 60))
                .in_dialect(d)
                .into_response();
            assert_eq!(resp.status().as_u16(), 429);
            assert_eq!(resp.headers()["x-should-retry"], "false");
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }
        let chat = body(Dialect::Chat).await;
        assert_eq!(chat["error"]["type"], "rate_limit_error");
        assert_eq!(chat["error"]["message"], "Rate limited: rule");
        let anthropic = body(Dialect::Anthropic).await;
        assert_eq!(anthropic["type"], "error");
        assert_eq!(anthropic["error"]["type"], "rate_limit_error");
        let gemini = body(Dialect::Gemini).await;
        assert_eq!(gemini["error"]["code"], 429);
        assert_eq!(gemini["error"]["status"], "RESOURCE_EXHAUSTED");
    }

    #[test]
    fn retry_after_parser_handles_delta_seconds_and_garbage() {
        use crate::error::parse_retry_after_seconds;
        assert_eq!(parse_retry_after_seconds("30"), Some(30));
        assert_eq!(parse_retry_after_seconds("  45  "), Some(45));
        assert_eq!(parse_retry_after_seconds("0"), Some(0));
        // HTTP-date form — intentionally unsupported (rare in practice
        // for LLM providers). Treated as "no hint".
        assert_eq!(
            parse_retry_after_seconds("Wed, 21 Oct 2025 07:28:00 GMT"),
            None
        );
        assert_eq!(parse_retry_after_seconds(""), None);
        assert_eq!(parse_retry_after_seconds("abc"), None);
    }

    #[test]
    fn upstream_rate_limit_hint_is_capped() {
        // An upstream that claims "retry in 2 hours" mostly means "we
        // gave up estimating" — capping at one hour keeps the header
        // useful for retries while not promising to come back in 24h.
        let err = GatewayError::UpstreamRateLimited {
            retry_after_secs: Some(7200),
        };
        assert_eq!(err.retry_after_secs(), Some(3600));
    }

    #[test]
    fn a_model_is_callable_when_an_entry_matches_it_exactly_or_as_a_prefix() {
        let with = |allowed: Option<&[&str]>| GatewayRequestIdentity {
            allowed_models: allowed.map(|a| a.iter().map(|m| m.to_string()).collect()),
            ..Default::default()
        };
        assert!(with(None).may_call("anything"));
        let narrowed = with(Some(&["gpt-4o", "claude-"]));
        assert!(narrowed.may_call("gpt-4o"));
        assert!(narrowed.may_call("gpt-4o-mini"));
        assert!(narrowed.may_call("claude-sonnet-4-5"));
        assert!(!narrowed.may_call("gpt-4"));
        assert!(!narrowed.may_call("gemini-2.5-pro"));
        // An empty list allows nothing.
        assert!(!with(Some(&[])).may_call("gpt-4o"));
    }
}
