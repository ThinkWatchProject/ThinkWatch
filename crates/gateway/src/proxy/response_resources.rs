//! OpenAI resources belong to one caller and one upstream. No lookup by
//! arbitrary URL, and no failover after a file or response ID is issued.
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method};
use axum::{Extension, Json};
use fred::interfaces::KeysInterface;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use think_watch_common::resources;
use tw_dialect::ir::Dialect;
use uuid::Uuid;

use super::pipeline::{AiRound, run_preflight_stages};
use super::routing::{build_selection_ctx, select_route_for_stream};
use super::transport::Shape;
use super::{GatewayErrorResponse, GatewayRequestIdentity, GatewayState, ModelDiscovery};
use crate::call_ctx::CallCtx;
use crate::error::GatewayError;
use crate::router::RouteEntry;

pub(super) fn missing() -> GatewayError {
    GatewayError::ProviderHttpError {
        status: 404,
        message: "Unknown or expired resource.".into(),
        retry_after: None,
    }
}
pub(super) fn unavailable() -> GatewayError {
    GatewayError::ProviderError("Resource binding unavailable.".into())
}
pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub(super) fn key(
    identity: &GatewayRequestIdentity,
    kind: &str,
    id: &str,
) -> Result<String, GatewayError> {
    if !valid_id(id) {
        return Err(missing());
    }
    let user = identity.user_id.as_deref().ok_or_else(missing)?;
    let lineage = identity
        .api_key_lineage_id
        .as_ref()
        .or(identity.api_key_id.as_ref())
        .ok_or_else(missing)?;
    Ok(format!("responses:{kind}:{id}:{user}:{lineage}"))
}

// Older clients also supply IDs obtained outside this gateway. Only allow
// that fallback if no gateway caller has registered this ID.
fn marker(key: &str) -> String {
    format!("{}:managed", key.rsplitn(3, ':').last().unwrap_or(key))
}

pub(super) fn standard(entry: &RouteEntry) -> bool {
    entry.protocol.dialect() == Dialect::Responses
        && matches!(entry.upstream.shape, Shape::Standard)
}

#[derive(Serialize, Deserialize)]
pub(super) struct Binding {
    pub model: String,
    provider: Uuid,
    origin: String,
}

impl Binding {
    pub fn new(model: &str, entry: &RouteEntry) -> Self {
        Self {
            model: model.to_owned(),
            provider: entry.provider_id,
            origin: hex::encode(Sha256::digest(entry.upstream.base_url.as_bytes())),
        }
    }

    pub fn matches(&self, entry: &RouteEntry) -> bool {
        standard(entry)
            && entry.provider_id == self.provider
            && self.origin == hex::encode(Sha256::digest(entry.upstream.base_url.as_bytes()))
    }

    pub fn route(&self, state: &GatewayState) -> Result<RouteEntry, GatewayError> {
        state
            .router
            .load()
            .route(&self.model)
            .and_then(|routes| routes.iter().find(|r| self.matches(r)))
            .cloned()
            .ok_or_else(missing)
    }

    pub async fn save(
        &self,
        state: &GatewayState,
        key: &str,
        ttl: Option<i64>,
    ) -> Result<(), GatewayError> {
        state
            .redis
            .set::<(), _, _>(
                marker(key),
                1,
                ttl.map(fred::types::Expiration::EX),
                None,
                false,
            )
            .await
            .map_err(|_| unavailable())?;
        state
            .redis
            .set::<(), _, _>(
                key,
                serde_json::to_string(self).map_err(|_| unavailable())?,
                ttl.map(fred::types::Expiration::EX),
                None,
                false,
            )
            .await
            .map_err(|_| unavailable())
    }

    pub async fn load(
        state: &GatewayState,
        identity: &GatewayRequestIdentity,
        key: &str,
    ) -> Result<Self, GatewayError> {
        let value: Option<String> = state.redis.get(key).await.map_err(|_| unavailable())?;
        let binding: Self =
            serde_json::from_str(&value.ok_or_else(missing)?).map_err(|_| unavailable())?;
        if !identity.may_call(&binding.model) {
            return Err(missing());
        }
        Ok(binding)
    }
}

pub(super) fn context(identity: &GatewayRequestIdentity, headers: &HeaderMap) -> CallCtx {
    CallCtx::new(
        Some(super::headers::resolve_trace_id(headers)),
        identity.user_id.clone(),
        identity.user_email.clone(),
    )
}

async fn validate_upload(content_type: &str, body: Bytes) -> Result<(), GatewayError> {
    let bad = || {
        GatewayError::TransformError(
            "Expected multipart/form-data with purpose=user_data and one file.".into(),
        )
    };
    let boundary = multer::parse_boundary(content_type).map_err(|_| bad())?;
    let mut form = multer::Multipart::new(
        futures::stream::once(async { Ok::<_, std::io::Error>(body) }),
        boundary,
    );
    let (mut file, mut purpose) = (false, false);
    while let Some(mut field) = form.next_field().await.map_err(|_| bad())? {
        match field.name() {
            Some("file") if !file && field.file_name().is_some() => {
                while let Some(chunk) = field.chunk().await.map_err(|_| bad())? {
                    file |= !chunk.is_empty();
                }
                if !file {
                    return Err(bad());
                }
            }
            Some("purpose") if !purpose => {
                if field.bytes().await.map_err(|_| bad())? != "user_data" {
                    return Err(bad());
                }
                purpose = true;
            }
            Some("expires_after[anchor]" | "expires_after[seconds]") => (),
            _ => return Err(bad()),
        }
    }
    if file && purpose { Ok(()) } else { Err(bad()) }
}

pub(super) async fn metadata(response: reqwest::Response) -> Result<Value, GatewayError> {
    let bytes = resources::read_response(response, 128 * 1024)
        .await
        .map_err(|_| unavailable())?;
    serde_json::from_slice(&bytes).map_err(|_| unavailable())
}

pub async fn upload_file(
    State(state): State<GatewayState>,
    Extension(identity): Extension<GatewayRequestIdentity>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, GatewayErrorResponse> {
    let content_type = headers
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default();
    validate_upload(content_type, body.clone()).await?;
    let model = headers
        .get("x-thinkwatch-model")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("gpt-6.3-astra");
    let router = state.router.load_full();
    let actions = router
        .evaluate_rules(&crate::routing_rules::RuleEvalContext {
            model,
            client_type: "responses",
            user_agent: headers.get("user-agent").and_then(|h| h.to_str().ok()),
            user_email: identity.user_email.as_deref(),
            utc_hour: chrono::Timelike::hour(&chrono::Utc::now()) as u8,
            auxiliary: false,
        })
        .map(|hit| hit.actions)
        .unwrap_or_default();
    if let Some(reason) = actions.reject_message.filter(|v| !v.trim().is_empty()) {
        return Err(GatewayError::PolicyBlocked(reason).into());
    }
    let effective = actions
        .rewrite_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(model);
    let discovery = ModelDiscovery::load(&state).await;
    let breaker = super::routing::resolve_breaker_config(&state).await;
    let model = discovery
        .resolve_best(effective, &router, &state.health, breaker, Some(&identity))
        .await;
    let ctx = context(&identity, &headers);
    run_preflight_stages(
        &state,
        &identity,
        ctx.trace_id.as_deref().unwrap_or_default(),
        &model,
        AiRound::Client,
    )
    .await?;
    let routes: Vec<_> = router
        .route(&model)
        .into_iter()
        .flatten()
        .filter(|e| standard(e))
        .cloned()
        .collect();
    if routes.is_empty() {
        return Err(missing().into());
    }
    let selection = build_selection_ctx(
        &state,
        &model,
        identity.user_id.as_deref(),
        None,
        None,
        actions.prefer_providers,
        actions.exclude_providers,
    )
    .await;
    let (entry, selection, mut reservation) = select_route_for_stream(
        &routes,
        &selection,
        super::retry::Budget::new(std::time::Instant::now(), std::time::Duration::ZERO),
        0,
    )
    .await?;
    let active = crate::provider_usage::ActiveCharge::default();
    reservation.mark_provider_sent(&active);
    let response = entry
        .upstream
        .resource(Method::POST, "/v1/files", Some((content_type, body)), &ctx)
        .await;
    reservation.attempt.finish(&response);
    if let Err(e) = &response
        && crate::provider_usage::should_refund(e)
    {
        reservation.refund_provider_request(&active).await;
    }
    match &response {
        Err(e) if e.status_code() == 429 => (),
        Err(e) => {
            super::finalize_health(&state, &selection, !super::routing::is_upstream_failure(e))
                .await
        }
        Ok(_) => super::finalize_health(&state, &selection, true).await,
    }
    let file = metadata(response?).await?;
    let id = file["id"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or_else(unavailable)?;
    let ttl = file["expires_at"].as_i64().map(|expires| {
        expires
            .saturating_sub(chrono::Utc::now().timestamp())
            .max(1)
    });
    let binding = Binding::new(&model, entry);
    if let Err(error) = binding
        .save(&state, &key(&identity, "file", id)?, ttl)
        .await
    {
        let _ = entry
            .upstream
            .resource(Method::DELETE, &format!("/v1/files/{id}"), None, &ctx)
            .await;
        return Err(error.into());
    }
    Ok(Json(file))
}

pub async fn delete_file(
    State(state): State<GatewayState>,
    Extension(identity): Extension<GatewayRequestIdentity>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, GatewayErrorResponse> {
    let key = key(&identity, "file", &id)?;
    let binding = Binding::load(&state, &identity, &key).await?;
    let entry = binding.route(&state)?;
    let response = entry
        .upstream
        .resource(
            Method::DELETE,
            &format!("/v1/files/{id}"),
            None,
            &context(&identity, &headers),
        )
        .await?;
    let file = metadata(response).await?;
    if file["deleted"] == true && file["id"] == id {
        let _ = state.redis.del::<(), _>(&key).await;
        let _ = state.redis.del::<(), _>(marker(&key)).await;
    }
    Ok(Json(file))
}

pub(super) async fn binding_for_request(
    state: &GatewayState,
    identity: &GatewayRequestIdentity,
    body: &Value,
) -> Result<Option<Binding>, GatewayError> {
    let mut ids = std::collections::BTreeMap::new();
    if let Some(id) = body["previous_response_id"]
        .as_str()
        .filter(|id| valid_id(id))
    {
        ids.insert(("job", id), false);
    }
    for item in body["input"].as_array().into_iter().flatten() {
        let content = match item["type"].as_str() {
            Some("function_call_output" | "custom_tool_call_output") => &item["output"],
            Some("message") | None => &item["content"],
            _ => continue,
        };
        for part in content.as_array().into_iter().flatten() {
            if let Some(id) = part["file_id"].as_str() {
                let required = matches!(
                    part["type"].as_str(),
                    Some("input_audio" | "input_video_reference")
                );
                *ids.entry(("file", id)).or_insert(false) |= required;
            }
        }
    }
    let mut bound: Option<Binding> = None;
    for ((kind, id), required) in ids {
        let k = key(identity, kind, id)?;
        if !required
            && !state
                .redis
                .exists::<bool, _>(marker(&k))
                .await
                .map_err(|_| unavailable())?
        {
            continue;
        }
        let binding = Binding::load(state, identity, &k).await?;
        if bound
            .as_ref()
            .is_some_and(|b| b.provider != binding.provider || b.origin != binding.origin)
        {
            return Err(GatewayError::TransformError(
                "The previous response and media files must belong to the same upstream.".into(),
            ));
        }
        bound = Some(binding);
    }
    Ok(bound)
}

/// A stored foreground response can start another native turn after the
/// client stops resending its media. Only the route is remembered.
pub(super) async fn remember(
    state: &GatewayState,
    identity: &GatewayRequestIdentity,
    binding: &Binding,
    id: &str,
) {
    if let Ok(key) = key(identity, "job", id)
        && let Err(e) = binding
            .save(state, &key, Some(super::sealed::BINDING_TTL_SECS))
            .await
    {
        tracing::warn!(error=%e,"Could not remember the provider holding the response");
    }
}

pub(super) fn remember_stream(
    response: axum::response::Response,
    state: GatewayState,
    identity: GatewayRequestIdentity,
    binding: Binding,
) -> axum::response::Response {
    use futures::StreamExt;
    let (parts, body) = response.into_parts();
    let mut source = body.into_data_stream();
    let stream = async_stream::stream! {
        let mut decoder = tw_dialect::frame::Decoder::default();
        let mut registered = false;
        while let Some(chunk) = source.next().await {
            if let Ok(bytes) = &chunk && !registered {
                for frame in decoder.feed(bytes) {
                    if let Ok(v) = serde_json::from_str::<Value>(&frame.data)
                        && let Some(id) = v["response"]["id"].as_str() {
                        remember(&state,&identity,&binding,id).await;
                        registered = true;
                        break;
                    }
                }
            }
            yield chunk;
        }
    };
    axum::response::Response::from_parts(parts, axum::body::Body::from_stream(stream))
}
