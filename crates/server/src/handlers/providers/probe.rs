//! 提供商 L1 线路连通诊断与 L3 模型真实流式测速（TTFT / 总耗时 / 速率 / 费用预估）。

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use think_watch_common::errors::AppError;
use think_watch_common::limits::weight::TokenCounts;
use think_watch_gateway::call_ctx::CallCtx;
use think_watch_gateway::chatgpt_account::PROVIDER_TYPE as CHATGPT;
use think_watch_gateway::protocol::UpstreamProtocol;
use tw_dialect::ir::{self, Dialect};
use tw_gateway::l1::{self, L1Result};
use uuid::Uuid;

use crate::app::AppState;
use crate::gateway_adapters::{ProviderMaterials, build_upstream};
use crate::middleware::auth_guard::AuthUser;
use crate::services::provider_repository as repo;

use super::{ProviderOptions, validate_base_url};

const L3_DEFAULT_MAX_TOKENS: u64 = 8;
const L3_REASONING_MAX_TOKENS: u64 = 512;
const L3_STREAM_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct L3ProbeRequest {
    pub model: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct L3EstimateResponse {
    pub provider_id: Uuid,
    pub provider_name: String,
    pub model: String,
    pub input_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_max_cost_usd: Option<String>,
    pub is_subscription: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct L3ProbeResponse {
    pub provider_id: Uuid,
    pub provider_name: String,
    pub model: String,
    pub ok: bool,
    pub connect_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    pub total_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_per_sec: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// POST /api/admin/providers/{id}/probe/l1
/// 零成本线路诊断：分段测量 DNS / TCP / 代理握手 / TLS 耗时，不发送业务请求。
pub(crate) async fn probe_l1(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<L1Result>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:read")
        .await?;
    let provider = repo::find_live(&state.db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".into()))?;

    let target_url = l1_target_url(
        &provider.provider_type,
        &provider.base_url,
        &state.url_validator,
    )?;
    let options = ProviderOptions::from_config(&provider.config_json);
    let proxies = state.provider_egress.core_proxies();
    let hop = match resolve_l1_proxy_hop(&provider.name, options.proxy.as_deref(), &proxies) {
        Ok(hop) => hop,
        Err(result) => return Ok(Json(*result)),
    };

    let result = l1::l1(&target_url, hop.as_ref()).await;
    Ok(Json(result))
}

/// POST /api/admin/providers/{id}/probe/l3/estimate
/// 测速前费用预估：按固定探测输入（10 token）与模型输出上限计算最高消耗。
pub(crate) async fn probe_l3_estimate(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<L3ProbeRequest>,
) -> Result<Json<L3EstimateResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:read")
        .await?;
    let model = normalize_model(&req.model)?;
    let provider = repo::find_live(&state.db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".into()))?;
    let materials =
        ProviderMaterials::from_provider(&provider, &state.config.encryption_key, Some(&state.db));
    let dialect = resolve_probe_dialect(&materials);
    let is_subscription =
        provider.provider_type == CHATGPT || provider.config_json.get("signed_in").is_some();
    let input_tokens = tw_gateway::l3::probe_input_tokens();
    let max_output_tokens = compute_l3_max_output_tokens(&provider.provider_type, dialect, &model);

    let estimated_max_cost_usd = if is_subscription {
        None
    } else {
        let counts = TokenCounts {
            input: input_tokens as i64,
            output: max_output_tokens.unwrap_or(0) as i64,
            ..Default::default()
        };
        let cost = state.cost_tracker.calculate_cost(&model, &counts).await;
        Some(cost.round_dp(6).normalize().to_string())
    };

    Ok(Json(L3EstimateResponse {
        provider_id: provider.id,
        provider_name: provider.name,
        model,
        input_tokens,
        max_output_tokens,
        estimated_max_cost_usd,
        is_subscription,
    }))
}

/// POST /api/admin/providers/{id}/probe/l3
/// 真实流式测速：复用企业版 Upstream 鉴权与出站代理，测量建连耗时、TTFT、总耗时与实际 token。
pub(crate) async fn probe_l3(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<L3ProbeRequest>,
) -> Result<Json<L3ProbeResponse>, AppError> {
    auth_user
        .require_global_permission(&state.db, "providers:update")
        .await?;
    let model = normalize_model(&req.model)?;
    let provider = repo::find_live(&state.db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".into()))?;
    validate_base_url(
        &provider.provider_type,
        &provider.base_url,
        &state.url_validator,
    )?;

    let materials =
        ProviderMaterials::from_provider(&provider, &state.config.encryption_key, Some(&state.db));
    let upstream = build_upstream(&materials, &state.provider_egress)?;
    let dialect = resolve_probe_dialect(&materials);
    let max_output_tokens = compute_l3_max_output_tokens(&provider.provider_type, dialect, &model);
    let core_provider = core_probe_provider(&materials, dialect);
    let probe = tw_gateway::l3::probe_request(&core_provider, &model, max_output_tokens, &[]);
    // ChatGPT 由 Upstream::send_chatgpt 内部固定拼 `/responses`，需要传入 `/v1/responses`
    let send_path = if provider.provider_type == CHATGPT {
        "/v1/responses"
    } else {
        probe.path.as_str()
    };

    let started = Instant::now();
    let call_ctx = CallCtx::default();
    let sent = tokio::time::timeout(
        L3_STREAM_TIMEOUT,
        upstream.send(
            probe.body,
            send_path,
            probe.query.as_deref(),
            dialect,
            &probe.headers,
            &call_ctx,
        ),
    )
    .await;

    let response = match sent {
        Ok(Ok(resp)) => resp,
        Ok(Err(error)) => {
            let res = L3ProbeResponse {
                provider_id: provider.id,
                provider_name: provider.name.clone(),
                model: model.clone(),
                ok: false,
                connect_ms: elapsed_ms(started),
                ttft_ms: None,
                total_ms: elapsed_ms(started),
                tokens_per_sec: None,
                input_tokens: None,
                output_tokens: None,
                error: Some(error.to_string()),
            };
            audit_l3_probe(&state, &auth_user, &res);
            return Ok(Json(res));
        }
        Err(_) => {
            let res = L3ProbeResponse {
                provider_id: provider.id,
                provider_name: provider.name.clone(),
                model: model.clone(),
                ok: false,
                connect_ms: elapsed_ms(started),
                ttft_ms: None,
                total_ms: elapsed_ms(started),
                tokens_per_sec: None,
                input_tokens: None,
                output_tokens: None,
                error: Some("L3 probe timed out waiting for upstream response".into()),
            };
            audit_l3_probe(&state, &auth_user, &res);
            return Ok(Json(res));
        }
    };

    let connect_ms = elapsed_ms(started);
    let mut reader = tw_dialect::convert::Reader::new(dialect);
    let mut unframe = (dialect == Dialect::Bedrock
        && response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .is_some_and(|v| {
                v.as_bytes()
                    .starts_with(tw_bedrock::eventstream::CONTENT_TYPE.as_bytes())
            }))
    .then(tw_bedrock::eventstream::Transcoder::new);

    let mut stream = response.bytes_stream();
    let mut events: Vec<(u64, ir::Event)> = Vec::new();
    let mut stream_error: Option<String> = None;

    let read_result = tokio::time::timeout(L3_STREAM_TIMEOUT, async {
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else {
                stream_error = Some("Upstream stream interrupted before completion".into());
                break;
            };
            let bytes = match unframe.as_mut() {
                None => chunk.to_vec(),
                Some(transcoder) => match transcoder.feed(&chunk) {
                    Ok(sse) => sse,
                    Err(error) => {
                        stream_error = Some(error.to_string());
                        break;
                    }
                },
            };
            let ts = elapsed_ms(started);
            events.extend(reader.feed(&bytes).into_iter().map(|ev| (ts, ev)));
        }
        let end_ts = elapsed_ms(started);
        events.extend(reader.finish().into_iter().map(|ev| (end_ts, ev)));
    })
    .await;

    if read_result.is_err() && stream_error.is_none() {
        stream_error = Some("L3 probe timed out while reading upstream stream".into());
    }

    let answered = !events.is_empty();
    let mut ttft_ms: Option<u64> = None;
    let mut usage: Option<ir::Usage> = None;
    for (ms, ev) in events {
        match ev {
            ir::Event::Delta { delta, .. } => {
                let has_content = match &delta {
                    ir::Delta::Text(text) | ir::Delta::Thinking(text) => !text.is_empty(),
                    _ => false,
                };
                if has_content && ttft_ms.is_none() {
                    ttft_ms = Some(ms);
                }
            }
            ir::Event::Usage(u) => usage.get_or_insert_with(Default::default).merge(&u),
            ir::Event::Error { message } => stream_error = Some(message),
            _ => {}
        }
    }

    let error = match (stream_error, answered) {
        (Some(detail), _) => Some(detail),
        (None, false) => Some(
            "The upstream did not return a streaming response, so TTFT could not be measured"
                .into(),
        ),
        (None, true) => None,
    };

    let total_ms = elapsed_ms(started);
    let input_tokens = usage.as_ref().map(|u| u.input);
    let output_tokens = usage.as_ref().map(|u| u.output);
    let tokens_per_sec = compute_tokens_per_sec(output_tokens, ttft_ms, total_ms);

    let res = L3ProbeResponse {
        provider_id: provider.id,
        provider_name: provider.name,
        model,
        ok: error.is_none(),
        connect_ms,
        ttft_ms,
        total_ms,
        tokens_per_sec,
        input_tokens,
        output_tokens,
        error,
    };
    audit_l3_probe(&state, &auth_user, &res);
    Ok(Json(res))
}

fn audit_l3_probe(state: &AppState, auth_user: &AuthUser, res: &L3ProbeResponse) {
    state.audit.log(
        auth_user
            .audit("provider.l3_probe")
            .resource("provider")
            .resource_id(res.provider_id.to_string())
            .detail(serde_json::json!({
                "provider": res.provider_name,
                "model": res.model,
                "ok": res.ok,
                "connect_ms": res.connect_ms,
                "ttft_ms": res.ttft_ms,
                "total_ms": res.total_ms,
                "input_tokens": res.input_tokens,
                "output_tokens": res.output_tokens,
            })),
    );
}

fn normalize_model(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 200 || trimmed.chars().any(char::is_control) {
        return Err(AppError::BadRequest("A valid model ID is required".into()));
    }
    Ok(trimmed.to_string())
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

fn l1_target_url(
    provider_type: &str,
    base_url: &str,
    validate: &think_watch_common::validation::UrlValidator,
) -> Result<String, AppError> {
    if provider_type == CHATGPT {
        return Ok(tw_gateway::chatgpt::BASE_URL.to_string());
    }
    validate_base_url(provider_type, base_url, validate)?;
    if provider_type == "bedrock" {
        return Ok(tw_bedrock::endpoint::runtime_url(base_url, ""));
    }
    Ok(base_url.to_string())
}

fn resolve_l1_proxy_hop(
    provider_name: &str,
    proxy: Option<&str>,
    proxies: &[tw_config::Proxy],
) -> Result<Option<l1::ProxyHop>, Box<L1Result>> {
    let effective = proxy.unwrap_or(tw_config::SYSTEM);
    let core_provider = tw_config::Provider {
        name: provider_name.to_string(),
        proxy: effective.to_string(),
        ..Default::default()
    };
    let core_config = tw_config::Config {
        proxies: proxies.to_vec(),
        ..Default::default()
    };
    l1::hop_for(&core_config, &core_provider).map_err(|why| {
        Box::new(L1Result {
            ok: false,
            segments: Vec::new(),
            total_ms: 0,
            skipped: Vec::new(),
            failed: Some(l1::Stage {
                step: l1::Step::Config,
                peer: l1::Peer::Proxy,
            }),
            error: Some(why),
        })
    })
}

fn resolve_probe_dialect(m: &ProviderMaterials) -> Dialect {
    match m.provider_type.as_str() {
        CHATGPT => Dialect::Responses,
        "bedrock" => Dialect::Bedrock,
        "anthropic" => Dialect::Anthropic,
        "google" => Dialect::Gemini,
        "azure_v1" => match m.protocol {
            Some(UpstreamProtocol::OpenAiChat) => Dialect::Chat,
            _ => Dialect::Responses,
        },
        _ => match m.protocol {
            Some(UpstreamProtocol::OpenAiResponses) => Dialect::Responses,
            Some(UpstreamProtocol::AnthropicMessages) => Dialect::Anthropic,
            Some(UpstreamProtocol::GoogleGenerate) => Dialect::Gemini,
            Some(UpstreamProtocol::BedrockNative) => Dialect::Bedrock,
            _ => Dialect::Chat,
        },
    }
}

fn core_probe_provider(m: &ProviderMaterials, dialect: Dialect) -> tw_config::Provider {
    let protocol = if m.provider_type == CHATGPT {
        Some(tw_config::Protocol::Chatgpt)
    } else {
        Some(match dialect {
            Dialect::Chat => tw_config::Protocol::OpenaiChat,
            Dialect::Responses => tw_config::Protocol::OpenaiResponses,
            Dialect::Anthropic => tw_config::Protocol::Anthropic,
            Dialect::Gemini => tw_config::Protocol::Gemini,
            Dialect::Bedrock => tw_config::Protocol::Bedrock,
        })
    };
    tw_config::Provider {
        name: m.name.clone(),
        base_url: if m.provider_type == CHATGPT {
            tw_gateway::chatgpt::BASE_URL.to_string()
        } else {
            m.base_url.clone()
        },
        protocol,
        ..Default::default()
    }
}

fn compute_l3_max_output_tokens(provider_type: &str, dialect: Dialect, model: &str) -> Option<u64> {
    if provider_type == CHATGPT {
        return None;
    }
    let lower = model.to_ascii_lowercase();
    let asks_to_think = match dialect {
        Dialect::Anthropic => true,
        Dialect::Bedrock => lower.contains("anthropic.claude"),
        _ => false,
    };
    if asks_to_think {
        return Some(L3_DEFAULT_MAX_TOKENS);
    }
    let is_reasoning = lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("gpt-5")
        || lower.contains("reasoner")
        || lower.contains("deepseek-r1")
        || lower.starts_with("qwq")
        || lower.starts_with("gemini-2.5")
        || lower.starts_with("gemini-3");
    Some(if is_reasoning {
        L3_REASONING_MAX_TOKENS
    } else {
        L3_DEFAULT_MAX_TOKENS
    })
}

fn compute_tokens_per_sec(
    output_tokens: Option<u64>,
    ttft_ms: Option<u64>,
    total_ms: u64,
) -> Option<f64> {
    let tokens = output_tokens.filter(|&n| n > 0)?;
    let gen_ms = match ttft_ms {
        Some(ttft) if total_ms > ttft => total_ms - ttft,
        _ => total_ms,
    };
    if gen_ms == 0 {
        return None;
    }
    let rate = (tokens as f64) * 1000.0 / (gen_ms as f64);
    Some((rate * 10.0).round() / 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_l1_proxy_handles_direct_named_and_system() {
        let proxies = vec![tw_config::Proxy {
            name: "corp".into(),
            kind: tw_config::ProxyKind::Socks5h,
            addr: "127.0.0.1:1080".into(),
            auth: None,
        }];
        assert!(
            resolve_l1_proxy_hop("p", Some("direct"), &proxies)
                .unwrap()
                .is_none()
        );
        let hop = resolve_l1_proxy_hop("p", Some("corp"), &proxies)
            .unwrap()
            .expect("应解析出命名代理");
        assert_eq!(hop.addr, "127.0.0.1:1080");

        let sys_err = resolve_l1_proxy_hop("p", None, &proxies).unwrap_err();
        assert!(!sys_err.ok);
        assert_eq!(
            sys_err.error.as_ref().map(|m| m.code.as_str()),
            Some("l1.config.system_proxy")
        );
    }

    #[test]
    fn l3_max_output_tokens_handles_chatgpt_and_reasoning_models() {
        assert_eq!(
            compute_l3_max_output_tokens(CHATGPT, Dialect::Responses, "gpt-5.4"),
            None
        );
        assert_eq!(
            compute_l3_max_output_tokens("openai", Dialect::Responses, "o3-mini"),
            Some(L3_REASONING_MAX_TOKENS)
        );
        assert_eq!(
            compute_l3_max_output_tokens("openai", Dialect::Chat, "gpt-4o-mini"),
            Some(L3_DEFAULT_MAX_TOKENS)
        );
        assert_eq!(
            compute_l3_max_output_tokens("anthropic", Dialect::Anthropic, "claude-opus-4-6"),
            Some(L3_DEFAULT_MAX_TOKENS)
        );
    }

    #[test]
    fn tokens_per_sec_uses_generation_window_after_ttft() {
        assert_eq!(
            compute_tokens_per_sec(Some(20), Some(500), 1500),
            Some(20.0)
        );
        assert_eq!(compute_tokens_per_sec(Some(0), Some(100), 500), None);
        assert_eq!(compute_tokens_per_sec(None, Some(100), 500), None);
    }
}
