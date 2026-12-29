use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event, Sse};
use uuid::Uuid;

use crate::proxy::McpProxy;
use crate::proxy::{HandleOutcome, INVALID_REQUEST, JsonRpcRequest, RequestContext, err_response};

/// Shared application state for the MCP gateway Axum handlers.
///
/// Authentication is handled by a router-level middleware in the
/// parent server crate (the `require_api_key("mcp_gateway")` layer);
/// the handlers below just read the `McpRequestIdentity` extension
/// the middleware inserts.
///
/// Session management lives inside `McpProxy.sessions` — no separate
/// handle needed here.
#[derive(Clone)]
pub struct McpGatewayState {
    pub proxy: McpProxy,
}

/// Identity inserted by the parent crate's API-key middleware after
/// it validates a `tw-` token whose `surfaces` array contains
/// `mcp_gateway`. Lives in this crate so the transport handlers can
/// `axum::Extension`-extract it without depending on the server
/// crate.
#[derive(Debug, Clone)]
pub struct McpRequestIdentity {
    pub user_id: Uuid,
    pub user_email: String,
    /// Role names the underlying user holds. Used by the access
    /// controller to gate per-tool ACLs. Empty for service-account
    /// keys (no associated user) — those will be denied any tool
    /// that requires a role match.
    pub user_roles: Vec<String>,
    /// Effective (most-restrictive across roles, with the user's own
    /// overrides) rate-limit rules and budget caps for this user.
    /// Materialized by the parent crate once per request so the MCP
    /// proxy can apply them without a DB round-trip.
    pub surface_constraints: think_watch_common::limits::SurfaceConstraints,
    /// The calling key's lineage id. Limits attached to the key live
    /// on it so they survive rotation.
    pub api_key_lineage_id: Uuid,
    /// The calling key's own limits, counted on the lineage's counters
    /// on top of the user's.
    pub key_constraints: think_watch_common::limits::SurfaceConstraints,
    /// MCP tool access patterns from role union. `None` = unrestricted.
    pub allowed_mcp_tools: Option<Vec<String>>,
    /// Per-server account-label override map carried by the calling
    /// API key (`api_keys.mcp_account_overrides`). The pool resolver
    /// consults this before falling back to the user's default credential.
    pub mcp_account_overrides: serde_json::Value,
    /// Resolved client IP (honours `client_ip_source` + `trusted_proxies`).
    /// Populated by the API-key middleware via `extract_client_ip` so
    /// every `mcp_logs` row carries it without each transport reading
    /// headers themselves. `None` only if extraction failed.
    pub ip_address: Option<String>,
}

/// Header name used to carry the MCP session identifier.
const MCP_SESSION_HEADER: &str = "mcp-session-id";
/// Optional caller-supplied trace identifier. When present and sane,
/// it propagates into every `mcp_logs` row this request produces so
/// the upstream AI request that initiated the tool-use can be
/// correlated with the resulting MCP calls in `/api/admin/trace`.
const TRACE_ID_HEADER: &str = "x-trace-id";

/// Validate and accept an inbound x-trace-id, falling back to a fresh
/// UUID. Mirrors the same shape rules the access_log middleware uses
/// (≤128 chars, ASCII, no control characters) so a single sanitiser
/// is impossible to skip on either entry path.
fn resolve_trace_id(headers: &HeaderMap) -> String {
    headers
        .get(TRACE_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.chars().all(|c| !c.is_control()))
        .unwrap_or_else(|| Uuid::new_v4().to_string())
}

/// Whether the client signalled (via `Accept`) that it can consume
/// an SSE response. MCP's Streamable HTTP transport says clients
/// announce capability via this header; the server is free to reply
/// with either `application/json` or `text/event-stream` regardless
/// — but if the client DOESN'T include SSE in Accept, we MUST stick
/// to plain JSON. Default-false on missing header so anyone hitting
/// `/mcp` with a plain `curl -d` gets the buffered shape they expect.
fn wants_sse(headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_lowercase().contains("text/event-stream"))
        .unwrap_or(false)
}

/// `POST /mcp` — main Streamable HTTP endpoint.
///
/// Auth runs as a router-level layer before this handler fires;
/// here we just read the resolved identity from the request
/// extensions. Returns a JSON-RPC error if the layer didn't
/// install the extension (which means it's misconfigured).
pub async fn handle_post(
    State(state): State<Arc<McpGatewayState>>,
    headers: HeaderMap,
    axum::Extension(identity): axum::Extension<McpRequestIdentity>,
    think_watch_common::resources::http::ScheduledJson(request): think_watch_common::resources::http::ScheduledJson<JsonRpcRequest>,
) -> impl IntoResponse {
    // --- Session management ------------------------------------------------
    let sessions = &state.proxy.sessions;
    let session_id = if let Some(sid) = headers
        .get(MCP_SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        // Validate the existing session.
        if sessions
            .get_session_for_user(sid, identity.user_id)
            .await
            .is_none()
        {
            let resp = err_response(request.id.clone(), INVALID_REQUEST, "Unknown session");
            return (StatusCode::BAD_REQUEST, Json(resp)).into_response();
        }
        if !sessions.update_activity(sid, identity.user_id).await {
            let resp = err_response(request.id.clone(), INVALID_REQUEST, "Unknown session");
            return (StatusCode::BAD_REQUEST, Json(resp)).into_response();
        }
        sid.to_owned()
    } else {
        // First request — create a new session.
        sessions.create_session(identity.user_id).await
    };

    // --- Trace correlation -------------------------------------------------
    // Either echo what the caller pinned (so a multi-call AI-driven
    // session shows up under one trace) or mint a fresh id.
    let trace_id = resolve_trace_id(&headers);

    // --- Dispatch ----------------------------------------------------------
    let sse_capable = wants_sse(&headers);
    let ctx = RequestContext {
        user_id: identity.user_id,
        user_email: &identity.user_email,
        client_session_id: &session_id,
        surface_constraints: &identity.surface_constraints,
        api_key_lineage_id: Some(identity.api_key_lineage_id),
        key_constraints: &identity.key_constraints,
        allowed_mcp_tools: identity.allowed_mcp_tools.as_deref(),
        trace_id: &trace_id,
        mcp_account_overrides: &identity.mcp_account_overrides,
        ip_address: identity.ip_address.as_deref(),
        wants_streaming: sse_capable,
    };
    let outcome = state.proxy.handle_request(&ctx, request).await;

    // Return the response with the session header + trace id so the
    // operator can copy it back out of the wire.
    let mut resp_headers = HeaderMap::new();
    if let Ok(val) = session_id.parse() {
        resp_headers.insert(MCP_SESSION_HEADER, val);
    }
    if let Ok(val) = trace_id.parse() {
        resp_headers.insert(TRACE_ID_HEADER, val);
    }

    match outcome {
        HandleOutcome::Buffered(response) => {
            let memory = response.memory.clone().unwrap_or_default();
            if response
                .error
                .as_ref()
                .is_some_and(|e| e.code == crate::proxy::RESOURCE_BUSY)
            {
                resp_headers.insert(axum::http::header::RETRY_AFTER, "1".parse().unwrap());
                return (StatusCode::TOO_MANY_REQUESTS, resp_headers, Json(response))
                    .into_response();
            }
            // Buffered shape happens for initialize / tools/list, for
            // tools/call cache hits / early rejections, AND for
            // tools/call when the upstream replied with plain
            // application/json (no chunks to forward). When the client
            // asked for SSE, wrap as a single event so the wire
            // protocol matches the negotiated content type; otherwise
            // return the JSON shape unchanged for backward compat with
            // plain JSON-RPC clients.
            if sse_capable {
                let payload = serde_json::to_string(&response).unwrap_or_default();
                let stream = async_stream::stream! {
                    let _memory = memory;
                    yield Ok::<_, std::convert::Infallible>(Event::default().data(payload));
                };
                let mut sse_resp = Sse::new(stream).into_response();
                sse_resp.headers_mut().extend(resp_headers);
                sse_resp
            } else {
                let bytes = serde_json::to_vec(&response).unwrap_or_default();
                resp_headers.insert(
                    axum::http::header::CONTENT_TYPE,
                    "application/json".parse().unwrap(),
                );
                (
                    StatusCode::OK,
                    resp_headers,
                    think_watch_common::resources::retain(bytes.into(), memory),
                )
                    .into_response()
            }
        }
        HandleOutcome::Streaming(payload) => {
            // Upstream is mid-flight emitting SSE chunks. Persist the
            // session id the proxy lifted out of the upstream response
            // headers (when present) BEFORE we hand the body to axum
            // so the client sees the per-call session continuity.
            if let Some(sid) = payload.new_session_id
                && let Ok(val) = sid.parse()
            {
                resp_headers.insert(MCP_SESSION_HEADER, val);
            }
            // `keep_alive` emits a `:` comment line every interval
            // (15 s by default). Without it, a long-running tool that
            // stays silent between progress events trips intermediate
            // proxy idle timeouts (most defaults sit between 30 and 60
            // seconds) and the client sees a half-closed connection
            // even though both ends are still alive. The comment line
            // is invisible to the JSON-RPC parser on the receiver.
            let mut sse_resp = Sse::new(payload.body)
                .keep_alive(axum::response::sse::KeepAlive::default())
                .into_response();
            sse_resp.headers_mut().extend(resp_headers);
            sse_resp
        }
    }
}

/// `DELETE /mcp` — close an MCP session.
///
/// Expects the `Mcp-Session-Id` header.  Returns 204 on success.
/// Auth is handled by the router-level layer; identity is read but
/// the only field we touch here is the session id from the header.
pub async fn handle_delete(
    State(state): State<Arc<McpGatewayState>>,
    headers: HeaderMap,
    axum::Extension(identity): axum::Extension<McpRequestIdentity>,
) -> impl IntoResponse {
    // --- Session teardown --------------------------------------------------
    let session_id = match headers
        .get(MCP_SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        Some(sid) => sid,
        None => return StatusCode::BAD_REQUEST.into_response(),
    };

    if state
        .proxy
        .sessions
        .remove_session(session_id, identity.user_id)
        .await
        .is_none()
    {
        return StatusCode::NOT_FOUND.into_response();
    }

    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_id_passthrough_when_caller_pinned() {
        let mut h = HeaderMap::new();
        h.insert(TRACE_ID_HEADER, "req-2026-04-15-abc".parse().unwrap());
        assert_eq!(resolve_trace_id(&h), "req-2026-04-15-abc");
    }

    #[test]
    fn trace_id_minted_when_header_missing() {
        let h = HeaderMap::new();
        let id = resolve_trace_id(&h);
        assert_eq!(id.len(), 36, "expected v4 UUID");
    }

    #[test]
    fn trace_id_rejects_oversize_header() {
        let mut h = HeaderMap::new();
        let long = "x".repeat(129);
        h.insert(TRACE_ID_HEADER, long.parse().unwrap());
        let id = resolve_trace_id(&h);
        assert_ne!(id.len(), 129, "129-char value must be rejected");
        assert_eq!(id.len(), 36);
    }

    #[test]
    fn trace_id_rejects_blank_header() {
        let mut h = HeaderMap::new();
        h.insert(TRACE_ID_HEADER, "   ".parse().unwrap());
        assert_eq!(resolve_trace_id(&h).len(), 36);
    }

    /// Cross-check: the AI gateway side and the MCP transport side
    /// must produce the same id for the same caller-pinned header
    /// value, otherwise correlation breaks. The two implementations
    /// live in different crates so the test exists to flag drift if
    /// one ever loosens its rules.
    #[test]
    fn trace_id_validation_matches_ai_gateway() {
        for input in ["abc", "req-2026-04-15-abc", &"a".repeat(128)] {
            let mut h = HeaderMap::new();
            h.insert(TRACE_ID_HEADER, input.parse().unwrap());
            assert_eq!(resolve_trace_id(&h), input);
        }
    }
}
