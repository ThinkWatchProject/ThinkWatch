//! Native Responses background jobs. Creation owns the provider slot and
//! accounts once, even if the caller never polls. Reads only see the
//! gateway-filtered response. Redis holds ciphertext for a short window.
use std::time::Duration;

use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method};
use axum::response::Response;
use fred::interfaces::KeysInterface;
use fred::types::Expiration;
use futures::StreamExt;
use serde_json::{Value, json};
use think_watch_common::{crypto, resources};
use tw_dialect::ir::Dialect;

use super::generate::{self, Outbound, UpstreamReply, json_response, read_whole};
use super::response_resources::{Binding, context, key, missing, unavailable, valid_id};
use super::{GatewayErrorResponse, GatewayRequestIdentity, GatewayState, Resend};
use crate::call_ctx::CallCtx;
use crate::error::GatewayError;
use crate::in_flight::InFlightGuard;
use crate::lifecycle::ChatPostInvokeDeps;
use crate::provider_usage::{self, ActiveCharge};
use crate::router::RouteEntry;

const RUNNING_TTL: i64 = 25 * 3600;
const RESULT_TTL: i64 = 600;

fn status(v: &Value) -> Result<(&str, &str), GatewayError> {
    let id = v["id"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or_else(unavailable)?;
    let status = v["status"].as_str().ok_or_else(unavailable)?;
    if !matches!(
        status,
        "queued" | "in_progress" | "completed" | "failed" | "incomplete" | "cancelled"
    ) {
        return Err(unavailable());
    }
    Ok((id, status))
}

fn summary(id: &str, model: &str, status: &str) -> Bytes {
    json!({"id":id,"object":"response","background":true,"model":model,"status":status,"output":[]})
        .to_string()
        .into()
}

async fn store(state: &GatewayState, key: &str, body: &[u8], ttl: i64) -> Result<(), GatewayError> {
    if body.len() > resources::policy().max_body_bytes {
        return Err(unavailable());
    }
    let encrypted = resources::cpu(body.len(), || crypto::encrypt(body, &state.response_key))
        .await
        .map_err(|_| unavailable())?;
    state
        .redis
        .set::<(), _, _>(
            format!("{key}:result"),
            encrypted,
            Some(Expiration::EX(ttl)),
            None,
            false,
        )
        .await
        .map_err(|_| unavailable())
}

async fn load(state: &GatewayState, key: &str) -> Result<Bytes, GatewayError> {
    let encrypted: Option<Vec<u8>> = state
        .redis
        .get(format!("{key}:result"))
        .await
        .map_err(|_| unavailable())?;
    let encrypted = encrypted.ok_or_else(missing)?;
    resources::cpu(encrypted.len(), || {
        crypto::decrypt(&encrypted, &state.response_key)
    })
    .await
    .map(Bytes::from)
    .map_err(|_| unavailable())
}

pub async fn retrieve_response(
    State(state): State<GatewayState>,
    Extension(identity): Extension<GatewayRequestIdentity>,
    Path(id): Path<String>,
) -> Result<Response, GatewayErrorResponse> {
    let key = key(&identity, "job", &id)?;
    Binding::load(&state, &identity, &key).await?;
    Ok(json_response(load(&state, &key).await?))
}

pub async fn cancel_response(
    State(state): State<GatewayState>,
    Extension(identity): Extension<GatewayRequestIdentity>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, GatewayErrorResponse> {
    let key = key(&identity, "job", &id)?;
    let binding = Binding::load(&state, &identity, &key).await?;
    let current = load(&state, &key).await?;
    if !matches!(
        status(&serde_json::from_slice(&current).map_err(|_| unavailable())?)?.1,
        "queued" | "in_progress"
    ) {
        return Ok(json_response(current));
    }
    let entry = binding.route(&state)?;
    let response = entry
        .upstream
        .resource(
            Method::POST,
            &format!("/v1/responses/{id}/cancel"),
            None,
            &context(&identity, &headers),
        )
        .await?;
    let (v, _) = resources::read_json::<Value>(response, resources::policy().max_body_bytes)
        .await
        .map_err(|_| unavailable())?;
    let (cancelled, phase) = status(&v)?;
    if cancelled != id {
        return Err(unavailable().into());
    }
    // Partial output must pass the same guards as the final GET.
    Ok(json_response(summary(&id, &binding.model, phase)))
}

pub(super) async fn create(
    deps: ChatPostInvokeDeps,
    entry: RouteEntry,
    outbound: Outbound,
    mut ctx: CallCtx,
    mut reservation: Resend,
    guard: InFlightGuard,
) -> Result<Response, GatewayError> {
    let state = &deps.state;
    let req = &deps.request;
    let model = &req.mapped_model;
    let active = ActiveCharge::default();
    let started = reservation.mark_provider_sent(&active);
    let sent = generate::send(
        &entry,
        &outbound,
        &ctx,
        &state.db,
        &state.redis,
        entry.upstream_model.as_deref().unwrap_or(model),
    )
    .await;
    reservation.attempt.finish(&sent);
    let (response, mut wire) = match sent {
        Ok(sent) => sent,
        Err(e) => {
            if provider_usage::should_refund(&e) {
                reservation.refund_provider_request(&active).await;
            }
            if e.status_code() == 429 {
                return Err(e);
            }
            super::finalize_health(
                state,
                &deps.route.sel_record,
                !super::routing::is_upstream_failure(&e),
            )
            .await;
            return Err(e);
        }
    };
    drop(outbound);
    wire.body = Vec::new();
    ctx.client_headers.clear();
    let initial = read_whole(response, &wire, model, req.input_estimate).await?;
    let v: Value = serde_json::from_slice(&initial.body).map_err(|_| unavailable())?;
    let (id, phase) = status(&v)?;
    let key = key(&req.identity, "job", id)?;
    let binding = Binding::new(model, &entry);
    let pending = matches!(phase, "queued" | "in_progress");
    let ack = summary(id, model, phase);
    let register = async {
        binding.save(state, &key, Some(RUNNING_TTL)).await?;
        if pending {
            store(state, &key, &ack, RUNNING_TTL).await?;
        }
        Ok::<_, GatewayError>(())
    }
    .await;
    let path = format!("/v1/responses/{id}");
    if let Err(error) = register {
        if pending {
            let _ = entry
                .upstream
                .resource(Method::POST, &format!("{path}/cancel"), None, &ctx)
                .await;
        }
        return Err(error);
    }
    let id = id.to_owned();
    let run = async move {
        let _slot = reservation;
        let req = &deps.request;
        let model = &req.mapped_model;
        let state = &deps.state;
        let terminal = async {
            if !pending {
                return Ok(initial);
            }
            drop(initial);
            let switch = guard.switch();
            let mut failures = 0;
            let mut interval = 1;
            let mut progress = false;
            loop {
                let stopped = tokio::select! {
                    _ = switch.wait() => true,
                    _ = tokio::time::sleep(Duration::from_secs(interval)) => false,
                };
                let stopped = stopped
                    || req.request_started_at.elapsed() >= super::transport::PERSISTENT_TIMEOUT;
                let answer = if stopped {
                    entry
                        .upstream
                        .resource(Method::POST, &format!("{path}/cancel"), None, &ctx)
                        .await?
                } else {
                    match entry
                        .upstream
                        .resource(Method::GET, &path, None, &ctx)
                        .await
                    {
                        Ok(reply) => reply,
                        Err(e)
                            if failures < 5
                                && (super::retry::is_transient(&e)
                                    || matches!(
                                        e,
                                        GatewayError::ProviderTimeout(_)
                                            | GatewayError::UpstreamRateLimited { .. }
                                    )) =>
                        {
                            failures += 1;
                            interval = (interval * 2).min(30);
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                };
                let answer = read_whole(
                    UpstreamReply::Http(answer),
                    &wire,
                    model,
                    req.input_estimate,
                )
                .await?;
                let v: Value = serde_json::from_slice(&answer.body).map_err(|_| unavailable())?;
                let (returned, phase) = status(&v)?;
                if returned != id {
                    return Err(unavailable());
                }
                if !matches!(phase, "queued" | "in_progress") {
                    return Ok(answer);
                }
                if stopped {
                    return Err(GatewayError::Aborted);
                }
                if !progress && phase == "in_progress" {
                    // Losing a status update must not lose the job or its usage.
                    progress = store(state, &key, &summary(&id, model, phase), RUNNING_TTL)
                        .await
                        .is_ok();
                }
                failures = 0;
                interval = (interval + 1).min(10);
            }
        }
        .await;
        let mut completed = match terminal {
            Ok(answer) => answer,
            Err(e) => {
                let _ = store(state, &key, &summary(&id, model, "failed"), RESULT_TTL).await;
                if e.status_code() != 429 {
                    super::finalize_health(state, &deps.route.sel_record, false).await;
                }
                let ctx = super::log_ctx::LogCtx::new(
                    &state.audit,
                    &req.identity,
                    &req.trace_id,
                    req.session_id.as_deref(),
                    model,
                    req.request_started_at,
                );
                return Err(ctx.emit(e));
            }
        };
        // A cancelled or failed job may carry no usage. Never bill an
        // invented completion for an empty output or a status envelope.
        if completed.usage_estimated
            && let Ok(v) = serde_json::from_slice::<Value>(&completed.body)
            && matches!(v["status"].as_str(), Some("cancelled" | "failed"))
            && v["usage"].is_null()
            && v["output"].as_array().is_none_or(Vec::is_empty)
        {
            completed.usage = Default::default();
            completed.usage_estimated = false;
        }
        provider_usage::settle(
            state,
            entry.provider_id,
            &entry.upstream.usage_limits,
            model,
            started,
            &completed.usage,
            active.into_inner().unwrap_or_else(|e| e.into_inner()),
        )
        .await;
        let result =
            generate::finish_buffered(&deps, completed, &wire.ledger, Dialect::Responses).await;
        let failed = summary(&id, model, "failed");
        store(state, &key, result.as_ref().unwrap_or(&failed), RESULT_TTL).await?;
        result
    };
    if pending {
        tokio::spawn(async move {
            if let Err(e) = run.await {
                tracing::warn!(error=%e,"Background response failed");
            }
        });
        Ok(json_response(ack))
    } else {
        run.await.map(json_response)
    }
}

/// Drain a background SSE stream independently of the original HTTP/WS
/// reader. Slow readers are disconnected rather than buffering a 24h stream.
pub(super) fn detach(
    response: Response,
    state: GatewayState,
    identity: &GatewayRequestIdentity,
    entry: &RouteEntry,
    model: &str,
) -> Response {
    let (parts, body) = response.into_parts();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let binding = Binding::new(model, entry);
    let identity = identity.clone();
    tokio::spawn(async move {
        let mut tx = Some(tx);
        let mut decoder = tw_dialect::frame::Decoder::default();
        let mut stream = body.into_data_stream();
        let mut registered = None;
        let mut done = false;
        while let Some(Ok(chunk)) = stream.next().await {
            for frame in decoder.feed(&chunk) {
                let Ok(event) = serde_json::from_str::<Value>(&frame.data) else {
                    continue;
                };
                let v = &event["response"];
                let Ok((id, phase)) = status(v) else {
                    continue;
                };
                let Ok(k) = key(&identity, "job", id) else {
                    continue;
                };
                if registered.is_none() {
                    if binding.save(&state, &k, Some(RUNNING_TTL)).await.is_err() {
                        break;
                    }
                    registered = Some((k.clone(), id.to_owned()));
                }
                if registered.as_ref().is_none_or(|(r, _)| *r != k) {
                    continue;
                }
                if matches!(phase, "queued" | "in_progress") {
                    let _ =
                        store(&state, &k, &summary(id, &binding.model, phase), RUNNING_TTL).await;
                } else {
                    done = store(&state, &k, v.to_string().as_bytes(), RESULT_TTL)
                        .await
                        .is_ok();
                }
            }
            if let Some(sender) = &tx
                && !matches!(
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        sender.send(Ok::<_, std::io::Error>(chunk))
                    )
                    .await,
                    Ok(Ok(()))
                )
            {
                tx = None;
            }
            if done {
                break;
            }
        }
        if !done && let Some((k, id)) = registered {
            let _ = store(
                &state,
                &k,
                &summary(&id, &binding.model, "failed"),
                RESULT_TTL,
            )
            .await;
        }
    });
    Response::from_parts(
        parts,
        Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)),
    )
}
