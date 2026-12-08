//! 控制台在途请求实时监控与跨副本在线中止管理接口。

use axum::Json;
use axum::extract::{Path, State};
use serde::Serialize;
use think_watch_common::errors::AppError;
use think_watch_gateway::in_flight::{AbortCommand, InFlightRecord};

use crate::app::AppState;
use crate::middleware::auth_guard::AuthUser;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct InFlightListResponse {
    #[schema(value_type = Vec<serde_json::Value>)]
    pub items: Vec<InFlightRecord>,
    pub total: usize,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AbortRequestResponse {
    pub trace_id: String,
    pub aborted: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AbortSessionResponse {
    pub session_id: String,
    pub aborted_count: usize,
    pub trace_ids: Vec<String>,
}

/// GET /api/admin/gateway/in-flight
/// 列出集群当前所有正在进行的 AI 网关请求（跨副本汇总）。
pub async fn list_in_flight(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<InFlightListResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "logs:read_all")
        .await?;
    let items = state.in_flight.list_all(&state.redis).await;
    let total = items.len();
    Ok(Json(InFlightListResponse { items, total }))
}

/// POST /api/admin/gateway/in-flight/{trace_id}/abort
/// 广播跨副本中止指令，立即中断指定在途请求。
pub async fn abort_in_flight_request(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(trace_id): Path<String>,
) -> Result<Json<AbortRequestResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:update")
        .await?;
    let trace_id = trace_id.trim().to_string();
    if trace_id.is_empty() || trace_id.len() > 128 {
        return Err(AppError::BadRequest("Invalid trace_id".into()));
    }

    let running = state
        .in_flight
        .list_all(&state.redis)
        .await
        .into_iter()
        .any(|r| r.trace_id == trace_id);
    if !running {
        return Err(AppError::NotFound("Request is no longer running".into()));
    }

    state
        .in_flight
        .broadcast_abort(
            &state.redis,
            &AbortCommand::Request {
                trace_id: trace_id.clone(),
            },
        )
        .await
        .map_err(|error| {
            AppError::Internal(anyhow::anyhow!("Failed to broadcast abort: {error}"))
        })?;

    state.audit.log(
        auth_user
            .audit("gateway.request_aborted")
            .resource("gateway_request")
            .resource_id(trace_id.clone())
            .detail(serde_json::json!({ "trace_id": trace_id })),
    );

    Ok(Json(AbortRequestResponse {
        trace_id,
        aborted: true,
    }))
}

/// POST /api/admin/gateway/sessions/{session_id}/abort
/// 广播跨副本会话中止指令，中断该会话下所有正在运行的请求。
pub async fn abort_in_flight_session(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<AbortSessionResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:update")
        .await?;
    let session_id = session_id.trim().to_string();
    if session_id.is_empty() || session_id.len() > 128 {
        return Err(AppError::BadRequest("Invalid session_id".into()));
    }

    let trace_ids: Vec<String> = state
        .in_flight
        .list_all(&state.redis)
        .await
        .into_iter()
        .filter(|r| r.session_id.as_deref() == Some(session_id.as_str()))
        .map(|r| r.trace_id)
        .collect();

    if !trace_ids.is_empty() {
        state
            .in_flight
            .broadcast_abort(
                &state.redis,
                &AbortCommand::Session {
                    session_id: session_id.clone(),
                },
            )
            .await
            .map_err(|error| {
                AppError::Internal(anyhow::anyhow!(
                    "Failed to broadcast session abort: {error}"
                ))
            })?;
    }

    let aborted_count = trace_ids.len();
    state.audit.log(
        auth_user
            .audit("gateway.session_aborted")
            .resource("gateway_session")
            .resource_id(session_id.clone())
            .detail(serde_json::json!({
                "session_id": session_id,
                "aborted_count": aborted_count,
                "trace_ids": trace_ids,
            })),
    );

    Ok(Json(AbortSessionResponse {
        session_id,
        aborted_count,
        trace_ids,
    }))
}
