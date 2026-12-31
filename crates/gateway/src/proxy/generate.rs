//! The four generation surfaces — `/v1/chat/completions`, `/v1/messages`,
//! `/v1/responses` and Gemini's `/v1beta/models/{model}:generateContent`
//! (`:streamGenerateContent`) — as one pipeline.
//!
//! # Forward what can be forwarded, convert what must be
//!
//! A request that reaches an upstream speaking its own format goes out
//! **as the caller sent it**: only the model name changes, the model's
//! output cap is applied, and in enforce mode redacted values are swapped
//! for placeholders. That is not a shortcut. The intermediate
//! representation the conversion layer uses has no place for Anthropic's
//! `cache_control` breakpoints, server-side tools, or `metadata`, and a
//! same-format request rebuilt through it loses all three — the prompt
//! cache turns back into full-price input on every turn.
//!
//! Only a request crossing formats is decoded and re-encoded, and there
//! the conversion layer reports what it had no way to carry.
//!
//! The previous design rebuilt every request as a chat-shaped DTO. It
//! read an Anthropic `system` with `as_str()`, which is `None` for the
//! array form Claude Code sends, so its whole system prompt was dropped —
//! along with every tool and every cache breakpoint.
//!
//! # The guards, on the bytes the caller sent
//!
//! The content filter reads the caller's text where the request's own
//! format puts it, and a rule that deletes or replaces text does so there:
//! the request goes on as the changed one, decoded again. Outbound redaction
//! then searches the text written in the request, numbers what it finds
//! once, and every hop — forwarded or converted — goes out through it,
//! searched as the format it is sent in (see `crate::redaction`). Both
//! are thinkwatch-core's, shared with the desktop gateway.

use std::convert::Infallible;
use think_watch_common::resources;

use crate::call_ctx::CallCtx;
use crate::error::GatewayError;
use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::IntoResponse;
use rust_decimal::Decimal;
use serde_json::Value;
use tw_dialect::convert::Session;
use tw_dialect::history::{HistoryFormat, HistoryTarget};
use tw_dialect::ir::{Dialect, Target};

use super::body_capture::prepare_body_capture;
use super::early_cancel::EarlyCancelSlot;
use super::effort::{self, EffortChange, Reason};
use super::headers::{
    request_id_header, resolve_conversation_id, resolve_session_id, resolve_trace_id,
};
use super::log_ctx::{LogCtx, emit_gateway_error_log, emit_gateway_log};
use super::pipeline::{
    AiRound, launch_stream_pump, run_buffered_post_invoke, run_preflight_stages,
};
use super::retry::{Budget, SelectionWait};
use super::routing::{
    build_selection_ctx, finalize_health, select_route_for_stream, select_route_with_failover,
    set_affinity,
};
use super::sealed::Conversation;
use super::shaper::{StreamShaper, rewrite_model};
use super::{GatewayErrorResponse, GatewayRequestIdentity, GatewayState, ModelDiscovery};
use tw_dialect::params::WrittenEffort;
use tw_dialect::think::EffortFix;

use crate::cache::ResponseCache;
use crate::guards::Caller;
use crate::lifecycle::Completed;
use crate::metadata::RequestMetadata;
use crate::protocol::UpstreamProtocol;
use crate::redaction::{Redaction, Shape};
use crate::router::RouteEntry;
use tw_guard::redact::replace::Ledger;

use think_watch_common::audit::BodyCaptureStatus;
use think_watch_common::limits::weight::TokenCounts;

/// What a client-facing endpoint speaks.
#[derive(Clone, Copy)]
pub(crate) struct ClientSurface {
    pub dialect: Dialect,
    /// Only chat completions caches, as before. The other formats never
    /// did, and turning it on for them is its own decision.
    pub caches: bool,
}

const CHAT: ClientSurface = ClientSurface {
    dialect: Dialect::Chat,
    caches: true,
};
const MESSAGES: ClientSurface = ClientSurface {
    dialect: Dialect::Anthropic,
    caches: false,
};
pub(crate) const RESPONSES: ClientSurface = ClientSurface {
    dialect: Dialect::Responses,
    caches: false,
};
const GEMINI: ClientSurface = ClientSurface {
    dialect: Dialect::Gemini,
    caches: false,
};

/// The query a Gemini request is read with inside the gateway.
///
/// **Inside, a Gemini stream is always SSE**, whatever the caller asked
/// for: upstreams are asked for `alt=sse`, and the shaper, the tool-call
/// inspection, the usage sniffer and the error frames all read and write
/// SSE. A caller that asked for Gemini's other stream form — one JSON
/// array, an element per chunk — gets the SSE reframed as that on the
/// way out (`shaper::JsonArrayFramer`).
const GEMINI_SSE: &str = "alt=sse";

/// POST /v1/chat/completions
pub async fn proxy_chat_completion(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::Extension(identity): axum::Extension<GatewayRequestIdentity>,
    cancel: Option<axum::Extension<EarlyCancelSlot>>,
    arrived: Option<axum::Extension<super::Arrived>>,
    body_lease: Option<axum::Extension<resources::http::RequestBodyLease>>,
    body: Bytes,
) -> Result<axum::response::Response, GatewayErrorResponse> {
    generate(
        state,
        headers,
        identity,
        cancel.map(|c| c.0),
        arrived.map(|a| a.0.0),
        body_lease.map(|l| l.0),
        body,
        CHAT,
        "/v1/chat/completions",
        None,
    )
    .await
}

/// POST /v1/messages
pub async fn proxy_anthropic_messages(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::Extension(identity): axum::Extension<GatewayRequestIdentity>,
    cancel: Option<axum::Extension<EarlyCancelSlot>>,
    arrived: Option<axum::Extension<super::Arrived>>,
    body_lease: Option<axum::Extension<resources::http::RequestBodyLease>>,
    body: Bytes,
) -> Result<axum::response::Response, GatewayErrorResponse> {
    generate(
        state,
        headers,
        identity,
        cancel.map(|c| c.0),
        arrived.map(|a| a.0.0),
        body_lease.map(|l| l.0),
        body,
        MESSAGES,
        "/v1/messages",
        None,
    )
    .await
}

/// POST /v1/responses
pub async fn proxy_responses(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::Extension(identity): axum::Extension<GatewayRequestIdentity>,
    cancel: Option<axum::Extension<EarlyCancelSlot>>,
    arrived: Option<axum::Extension<super::Arrived>>,
    body_lease: Option<axum::Extension<resources::http::RequestBodyLease>>,
    body: Bytes,
) -> Result<axum::response::Response, GatewayErrorResponse> {
    generate(
        state,
        headers,
        identity,
        cancel.map(|c| c.0),
        arrived.map(|a| a.0.0),
        body_lease.map(|l| l.0),
        body,
        RESPONSES,
        "/v1/responses",
        None,
    )
    .await
}

/// POST /v1beta/models/{model}:generateContent, and `:streamGenerateContent`
/// for a stream. `/v1/models/…` too: some Gemini clients use that version.
///
/// The model and whether to stream are in the path, not the body.
#[allow(clippy::too_many_arguments)] // Each argument is an Axum request extractor.
pub async fn proxy_gemini(
    State(state): State<GatewayState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    axum::Extension(identity): axum::Extension<GatewayRequestIdentity>,
    cancel: Option<axum::Extension<EarlyCancelSlot>>,
    arrived: Option<axum::Extension<super::Arrived>>,
    body_lease: Option<axum::Extension<resources::http::RequestBodyLease>>,
    body: Bytes,
) -> Result<axum::response::Response, GatewayErrorResponse> {
    generate(
        state,
        headers,
        identity,
        cancel.map(|c| c.0),
        arrived.map(|a| a.0.0),
        body_lease.map(|l| l.0),
        body,
        GEMINI,
        uri.path(),
        uri.query(),
    )
    .await
}

/// `/v1beta/models/gemini-2.5-pro:streamGenerateContent` → the model, and
/// whether it is a stream. Only the two generation actions; anything else
/// (`:countTokens`, `:embedContent`) has no counterpart in another format.
fn gemini_target(path: &str) -> Option<(String, bool)> {
    let (_, rest) = path.split_once("/models/")?;
    let (model, action) = rest.rsplit_once(':')?;
    let stream = match action {
        "streamGenerateContent" => true,
        "generateContent" => false,
        _ => return None,
    };
    (!model.is_empty()).then(|| (model.to_string(), stream))
}

// ───────────────────────────────────────────── addressing one upstream

/// The caller's request after inspection, ready to be addressed to any
/// route.
#[derive(Clone)]
pub(crate) struct Outbound {
    pub surface: ClientSurface,
    /// The path the caller called. A Gemini request's model and action
    /// are in it.
    pub path: String,
    /// What the caller sent — after the content filter and, in enforce
    /// mode, with redacted values swapped for placeholders — otherwise
    /// exactly as sent.
    pub body: Value,
    /// 与 `body` 语义一致的原始 JSON 字节（经过内容过滤/脱敏后未重排对象键序），
    /// 供同格式直通路径通过 `tw_gateway::splice::rewrite` 局部修改顶层字段，
    /// 避免整包重序列化导致 `tools`/`system`/`messages` 键序变化破坏前缀缓存。
    pub raw_body: Option<Bytes>,
    pub stream: bool,
    /// The caller's headers that belong to its format — `anthropic-beta`
    /// and `anthropic-version`. They travel with a request forwarded as
    /// sent: its body can use a beta feature, and without the header that
    /// turns it on the upstream refuses a request that used to work. A
    /// converted request leaves them behind; they mean nothing in
    /// another format.
    pub dialect_headers: Vec<(String, String)>,
    /// The request's input in tokens, estimated — billed only when the
    /// upstream does not report its own (see `crate::usage_estimate`).
    pub input_estimate: u64,
    /// Outbound redaction for this request: every hop goes out through it.
    pub redaction: Redaction,
    /// The placeholders the caller's request was numbered with.
    pub ledger: Ledger,
    /// The model's output cap (`models.max_output_tokens`), applied to each
    /// hop as it is addressed (see [`Outbound::cap_output`]).
    pub max_output_tokens: Option<u32>,
    /// The request's reasoning: the model's setting, applied to each hop
    /// as it is addressed, and what the caller asked (see `super::effort`).
    pub reasoning: effort::Asked,
    pub adapt_response_mode: bool,
    pub discovery: ModelDiscovery,
}

/// The request as it goes out to one upstream, and what it takes to read
/// the answer back.
#[derive(Clone)]
pub(crate) struct Wire {
    pub body: Vec<u8>,
    pub path: String,
    pub query: Option<String>,
    pub dialect: Dialect,
    /// Headers that go with this particular request (see
    /// [`Outbound::dialect_headers`]).
    pub headers: Vec<(String, String)>,
    /// Converts the upstream's answer to the caller's format. `None` when
    /// the request went out in the caller's own format.
    pub convert: Option<Session>,
    /// Assembles a streamed answer into a whole one, for the cache and
    /// the audit row. Always present: a same-format stream still needs
    /// assembling.
    pub collect: Session,
    /// Restores this hop's answer: the request's ledger, and any value
    /// only this hop carried.
    pub ledger: Ledger,
    /// The body's prompt-cache breakpoints are ones the conversion added:
    /// the caller marked none. An upstream that refuses them gets the
    /// request again without them (see `proxy::cache_marks`).
    pub auto_cache: bool,
    /// 跨协议转换后请求体里带有自动注入或保留的 `prompt_cache_key` / `prompt_cache_retention`：
    /// 第三方兼容中转拒收时自动剥离原地重试并记入 6 小时冷却表（见 `proxy::cache_marks`）。
    pub auto_cache_key: bool,
    /// This hop sends another reasoning effort than it would have, and why
    /// (see `super::effort`).
    pub effort: Option<EffortChange>,
    /// The effort written before the memory rewrote it: what a refusal of
    /// the rewritten one is remembered under. `None`: not rewritten.
    pub pre: Option<WrittenEffort>,
    /// The memory rewrote the effort.
    pub remembered: bool,
}

impl Wire {
    /// Take out the cache breakpoints the conversion added. False when
    /// there were none to take out.
    fn drop_added_marks(&mut self) -> bool {
        if !std::mem::take(&mut self.auto_cache) {
            return false;
        }
        match tw_dialect::cache::strip_marks(self.dialect, &self.body) {
            Some(body) => {
                self.body = body;
                true
            }
            None => false,
        }
    }

    /// 剥离跨协议转换自动注入或保留的 `prompt_cache_key` / `prompt_cache_retention` 字段。
    fn drop_added_cache_key(&mut self) -> bool {
        if !std::mem::take(&mut self.auto_cache_key) {
            return false;
        }
        match tw_gateway::cache_marks::strip_prompt_cache_fields(&self.body) {
            Some(body) => {
                self.body = body;
                true
            }
            None => false,
        }
    }

    /// The reasoning effort this hop writes, as its own format writes it.
    fn written_effort(&self) -> Option<WrittenEffort> {
        effort::written(self.dialect, &self.body)
    }

    /// Rewrite the written effort as `fix` says, in place of `replaced`.
    /// False when nothing changed.
    fn fix_effort(&mut self, fix: EffortFix, replaced: WrittenEffort, reason: Reason) -> bool {
        let Some(sent) = effort::apply_fix(self.dialect, &mut self.body, fix) else {
            return false;
        };
        self.effort = Some(EffortChange {
            asked: replaced.slug(),
            sent,
            reason,
        });
        true
    }

    /// This hop with the effort `memory` says the upstream takes instead
    /// of the one it writes.
    fn remembered(mut self, memory: &effort::Memory) -> Wire {
        if memory.is_empty() {
            return self;
        }
        if let Some(written) = self.written_effort()
            && let Some(fix) = memory.instead_of(written, effort::now())
            && self.fix_effort(fix, written, Reason::Remembered)
        {
            self.pre = Some(written);
            self.remembered = true;
        }
        self
    }

    async fn send_to(
        &self,
        upstream: &super::transport::Upstream,
        call_ctx: &CallCtx,
    ) -> Result<reqwest::Response, GatewayError> {
        upstream
            .send(
                self.body.clone(),
                &self.path,
                self.query.as_deref(),
                self.dialect,
                &self.headers,
                call_ctx,
            )
            .await
    }

    async fn send_with_refusal(
        &self,
        upstream: &super::transport::Upstream,
        call_ctx: &CallCtx,
    ) -> Result<reqwest::Response, super::transport::Refusal> {
        upstream
            .send_with_refusal(
                self.body.clone(),
                &self.path,
                self.query.as_deref(),
                self.dialect,
                &self.headers,
                call_ctx,
            )
            .await
    }

    fn omit_history(
        &mut self,
        outbound: &Outbound,
        fields: &[tw_gateway::history_memory::HistoryField],
    ) -> bool {
        let Some(body) = tw_gateway::history_memory::omit(&self.body, fields) else {
            return false;
        };
        (self.body, self.ledger) =
            outbound
                .redaction
                .replace(body, &self.ledger, Shape::Generate(self.dialect));
        true
    }

    /// 结合目标上游的缓存能力记忆与会话缓存键，调整这一跳真正发出的字节：
    /// - 跳过冷却期内拒收自动缓存断点的上游断点；
    /// - 跨协议发往 ChatGPT / OpenAI Responses / 官方 OpenAI Chat（或显式开启
    ///   `use_client_prompt_cache_key`）时默认注入统一推导的匿名稳定 `prompt_cache_key`；
    /// - 处于 `prompt_cache_key` 拒收冷却期的上游提前剥离该字段避免白挨 400。
    fn for_upstream(
        mut self,
        upstream: &super::transport::Upstream,
        model: &str,
        call_ctx: &CallCtx,
    ) -> Wire {
        if self.auto_cache && upstream.cache_marks.refused(model) {
            self.drop_added_marks();
        }
        if self.convert.is_some() && matches!(self.dialect, Dialect::Responses | Dialect::Chat) {
            let key_refused = upstream.cache_marks.cache_key_refused(model);
            if key_refused {
                if let Some(stripped) =
                    tw_gateway::cache_marks::strip_prompt_cache_fields(&self.body)
                {
                    tracing::debug!(
                        provider = %upstream.label,
                        model,
                        "跳过该上游冷却期内的 prompt_cache_key/prompt_cache_retention 字段"
                    );
                    self.body = stripped;
                }
                self.auto_cache_key = false;
            } else {
                let default_target = upstream.is_chatgpt()
                    || self.dialect == Dialect::Responses
                    || (self.dialect == Dialect::Chat && upstream.is_official());
                if (default_target || upstream.use_client_prompt_cache_key)
                    && let Some(cache_key) = call_ctx.client_prompt_cache_key.as_deref()
                {
                    let bytes = Bytes::from(std::mem::take(&mut self.body));
                    let updated = tw_gateway::forward::apply_extra_body_fields(
                        &bytes,
                        Some(cache_key),
                        &serde_json::Map::new(),
                    );
                    self.body = updated.into();
                }
                self.auto_cache_key = memchr_contains(&self.body, b"prompt_cache_key")
                    || memchr_contains(&self.body, b"prompt_cache_retention");
            }
        }
        self
    }
}

impl Outbound {
    /// 替换请求体并同步维护 `raw_body` 字节快照，确保 `sealed_history` 等清理逻辑
    /// 生效的同时仍保留未变动顶层字段（如 `instructions` / `tools`）的原始键序。
    fn with_body(&self, cleaned: Value) -> Self {
        let mut request = self.clone();
        request.raw_body = request.raw_body.as_deref().and_then(|raw| {
            match tw_gateway::splice::rewrite(raw, &self.body, &cleaned) {
                tw_gateway::splice::Rewrite::Changed(updated) => Some(Bytes::from(updated)),
                tw_gateway::splice::Rewrite::Same => Some(Bytes::copy_from_slice(raw)),
                _ => None,
            }
        });
        request.body = cleaned;
        request
    }

    /// A Chat stream whose caller did not ask for the usage chunk. The
    /// request goes out asking for it anyway — without it the upstream
    /// reports no usage and the request is billed as zero — and the
    /// shaper takes it back out of what the caller receives.
    pub(crate) fn hides_usage(&self) -> bool {
        self.surface.dialect == Dialect::Chat
            && self.stream
            && self.body.pointer("/stream_options/include_usage") != Some(&Value::Bool(true))
    }

    /// The model's output cap, on what one hop sends: `body`, in `dialect`,
    /// to `model`.
    ///
    /// A limit the request carries (the caller's, or the one a conversion
    /// to Anthropic writes) is lowered to the cap. One it does not carry is
    /// filled in only when the cap is no more than what the gateway knows
    /// the model's family to take (`fallback_max_output_tokens`: 32,000 for
    /// Claude, 8,192 otherwise). Above that, a filled-in limit could be one
    /// the model refuses outright, and the model's own limit applies
    /// instead.
    ///
    /// `official` is whether the hop goes to the vendor's own endpoint, the
    /// same flag the conversion gets: a Chat request with no limit is given
    /// `max_completion_tokens` there (OpenAI's reasoning models refuse
    /// `max_tokens`) and `max_tokens` elsewhere, where compatible servers
    /// mostly read only that.
    fn cap_output(&self, dialect: Dialect, body: &mut Value, model: &str, official: bool) {
        let Some(cap) = self.max_output_tokens.map(u64::from) else {
            return;
        };
        if tw_dialect::params::max_output_tokens(dialect, body).is_none()
            && cap > tw_dialect::official::fallback_max_output_tokens(model)
        {
            return;
        }
        tw_dialect::params::cap_max_output_tokens(dialect, body, cap, official);
    }

    /// What assembles an answer forwarded in the caller's own format, for
    /// the cache and the audit row.
    ///
    /// It is made from the request alone. Decoding also notes how the
    /// caller wants a converted answer written — for a Codex compaction,
    /// as one item carrying the summary the upstream wrote — and a
    /// forwarded answer is the upstream's own: assembled that way, OpenAI's
    /// compaction would be recorded as a failed one. A request the
    /// conversion layer cannot read at all can still be forwarded, and its
    /// answer is assembled knowing only the model and whether it streams.
    ///
    /// A Chat upstream can write a tool call into its answer text instead
    /// of `tool_calls`. A converted answer turns such a call, when the
    /// request defined the tool, into a structured one (see
    /// `tw_dialect::chat::text_calls`); a forwarded answer reaches the
    /// caller as the upstream wrote it, text included, and is assembled as
    /// that (`Session::keep_text_calls`).
    fn forwarded_session(&self, body: &Value, model: &str, target: &Target) -> Session {
        let client = self.surface.dialect;
        let request =
            match tw_dialect::convert::decode(client, body, &self.path, internal_query(client)) {
                Ok(decoded) => decoded.request,
                Err(_) => tw_dialect::ir::Request {
                    model: model.to_string(),
                    stream: self.stream,
                    ..Default::default()
                },
            };
        tw_dialect::convert::encode(&request, target)
            .session
            .keep_text_calls()
    }

    /// Address the request to `protocol`, naming `model` upstream.
    #[cfg(test)]
    fn address(
        &self,
        protocol: UpstreamProtocol,
        model: &str,
        official: bool,
    ) -> Result<Wire, GatewayError> {
        self.address_with_context(protocol, model, official, &HistoryTarget::default(), None)
    }

    fn address_with_context(
        &self,
        protocol: UpstreamProtocol,
        model: &str,
        official: bool,
        history: &HistoryTarget,
        provider: Option<&tw_config::Provider>,
    ) -> Result<Wire, GatewayError> {
        let client = self.surface.dialect;
        let book = super::model_discovery::price_book();
        let priced = book.resolve(None, model);
        // 输出上限兜底顺序与 Core 保持一致：手工模型规格 > LiteLLM 价目表 > 按模型名前缀推算。
        let default_max_tokens = match provider {
            Some(p) => tw_gateway::translate::default_max_tokens(&book, p, model),
            None => priced
                .as_ref()
                .and_then(|r| r.price.max_output_tokens)
                .unwrap_or_else(|| tw_dialect::official::fallback_max_output_tokens(model)),
        };
        let target_caps = tw_dialect::ir::TargetCapabilities {
            sampling_params: priced
                .as_ref()
                .and_then(|r| r.price.supports_sampling_params),
            adaptive_thinking: priced
                .as_ref()
                .and_then(|r| r.price.supports_adaptive_thinking),
        };
        let target = |dialect| Target {
            dialect,
            official,
            default_max_tokens,
        };
        let decode = |v: &Value| {
            tw_dialect::convert::decode(client, v, &self.path, internal_query(client))
                .map_err(|r| GatewayError::TransformError(r.0))
        };

        // The model's reasoning setting, for the model named upstream, on
        // the caller's request in its own format — except `off` on a hop
        // converted for another format, which is applied to the conversion
        // (see `effort::turn_off_converted`).
        let converted = protocol.dialect() != client;
        if converted && super::native_responses::requires_native(client, &self.body) {
            return Err(GatewayError::TransformError(
                "This request needs an upstream supporting the native Responses API.".into(),
            ));
        }
        let off_converted =
            converted && self.reasoning.setting == Some(effort::ReasoningSetting::Off);
        let mut source = std::borrow::Cow::Borrowed(&self.body);
        let mut setting_change = None;
        let mut level_applied = false;
        if let Some(setting) = self.reasoning.setting.filter(|_| !off_converted) {
            let mut body = self.body.clone();
            if setting.apply(client, &mut body, model) {
                setting_change = self.reasoning.change(client, &body);
                level_applied = true;
                source = std::borrow::Cow::Owned(body);
            }
        }

        if !converted {
            // Forwarded as sent. Only the model changes, and a Chat
            // stream always asks for its usage (see `hides_usage`).
            let mut body = source.into_owned();
            let (path, query) = if client == Dialect::Gemini {
                // Gemini names the model in the path, and is always asked
                // for SSE (see `GEMINI_SSE`).
                let action = if self.stream {
                    "streamGenerateContent"
                } else {
                    "generateContent"
                };
                let model = model.strip_prefix("models/").unwrap_or(model);
                (
                    format!("/v1beta/models/{model}:{action}"),
                    self.stream.then(|| GEMINI_SSE.to_string()),
                )
            } else {
                (self.path.clone(), None)
            };
            if client != Dialect::Gemini
                && let Some(obj) = body.as_object_mut()
            {
                obj.insert("model".into(), Value::String(model.to_string()));
                if self.hides_usage() {
                    let opts = obj
                        .entry("stream_options")
                        .or_insert_with(|| Value::Object(Default::default()));
                    if !opts.is_object() {
                        *opts = Value::Object(Default::default());
                    }
                    opts["include_usage"] = Value::Bool(true);
                }
            }
            self.cap_output(client, &mut body, model, official);
            let collect = self.forwarded_session(&body, model, &target(client));
            // 优先使用字节级 splice 仅替换变动的顶层字段（如 model / stream_options / max_tokens），
            // 保持客户端原始 tools / system / messages / input 对象键序零重排，守住前缀缓存
            let mut bytes = match self
                .raw_body
                .as_deref()
                .map(|raw| tw_gateway::splice::rewrite(raw, &self.body, &body))
            {
                Some(tw_gateway::splice::Rewrite::Changed(out)) => out,
                Some(tw_gateway::splice::Rewrite::Same) => {
                    self.raw_body.as_deref().unwrap_or_default().to_vec()
                }
                _ => serde_json::to_vec(&body).unwrap_or_default(),
            };
            if client == Dialect::Chat && history.format != HistoryFormat::Auto {
                if let Ok(decoded) = decode(&body)
                    && tw_dialect::history::incompatible(&decoded.request, history, true)
                {
                    return Err(incompatible_history());
                }
                if let Some(shaped) = tw_dialect::history::shape_chat(&bytes, history.format) {
                    bytes = shaped;
                }
            }
            // Reasoning signatures a conversion wrote earlier in this
            // conversation (`tw1.`-prefixed) were not issued by this
            // upstream, and Anthropic refuses the whole request over
            // them. That reasoning did not come from here anyway.
            if let Some(stripped) = tw_dialect::convert::strip_carried(client, &bytes) {
                bytes = stripped;
            }
            // Sent in the caller's own format: its written text is where
            // the caller's format puts it.
            let (bytes, ledger) =
                self.redaction
                    .replace(bytes, &self.ledger, Shape::Generate(client));
            return Ok(Wire {
                body: bytes,
                path,
                query,
                dialect: client,
                headers: self.dialect_headers.clone(),
                convert: None,
                collect,
                ledger,
                auto_cache: false,
                auto_cache_key: false,
                effort: setting_change,
                pre: None,
                remembered: false,
            });
        }

        let mut decoded = decode(&source)?;
        decoded.request.model = model.to_string();
        let turned_off =
            off_converted && effort::turn_off_converted(&mut decoded.request, protocol.dialect());
        let prepared =
            decoded.encode_with_capabilities(&target(protocol.dialect()), history, &target_caps);
        if prepared.incompatible_history {
            return Err(incompatible_history());
        }
        if !prepared.dropped.is_empty() {
            tracing::info!(
                from = client.slug(),
                to = protocol.dialect().slug(),
                dropped = ?prepared.dropped,
                "Fields the upstream's format cannot carry were left out"
            );
        }
        let mut body = prepared.body;
        if (self.max_output_tokens.is_some() || turned_off || level_applied)
            && let Ok(mut v) = serde_json::from_slice::<Value>(&body)
        {
            self.cap_output(protocol.dialect(), &mut v, model, official);
            if turned_off {
                tw_dialect::params::write_reasoning_none(protocol.dialect(), &mut v);
            }
            // Said against what the converted request really carries.
            if turned_off || level_applied {
                setting_change = self.reasoning.change(protocol.dialect(), &v);
            }
            body = serde_json::to_vec(&v).unwrap_or(body);
        }
        // The conversion moved the placeholders along with the text; one it
        // assembled from two pieces is numbered here. The text is searched
        // where the upstream's format puts it.
        let (mut body, ledger) =
            self.redaction
                .replace(body, &self.ledger, Shape::Generate(protocol.dialect()));
        // 价目表明确标明模型不支持 prompt caching 时跳过自动注入缓存断点（与 Core hop.rs 对齐）。
        let caching_unsupported = priced
            .as_ref()
            .is_some_and(|r| r.price.supports_prompt_caching == Some(false));
        let mut auto_cache = decoded.request.cache.is_empty()
            && tw_dialect::cache::may_have_marks(protocol.dialect(), &body);
        if auto_cache && caching_unsupported {
            if let Some(stripped) = tw_dialect::cache::strip_marks(protocol.dialect(), &body) {
                tracing::debug!(
                    model,
                    dialect = protocol.dialect().slug(),
                    "跳过价目表声明不支持的自动提示缓存断点"
                );
                body = stripped;
            }
            auto_cache = false;
        }
        Ok(Wire {
            body,
            path: prepared.path,
            query: prepared.query,
            dialect: protocol.dialect(),
            headers: Vec::new(),
            convert: Some(prepared.session.clone()),
            collect: prepared.session,
            ledger,
            auto_cache,
            auto_cache_key: false,
            effort: setting_change,
            pre: None,
            remembered: false,
        })
    }
}

fn memchr_contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn incompatible_history() -> GatewayError {
    GatewayError::TransformError(
        "The selected upstream cannot replay this conversation's signed reasoning history.".into(),
    )
}

pub(crate) enum UpstreamReply {
    Http(reqwest::Response),
    Adapted {
        body: Bytes,
        memory: Bytes,
        usage: Option<tw_dialect::usage::Usage>,
    },
}

/// Send to `entry`, and if the upstream rejects the dialect this route
/// is configured for, try its alternates and remember whichever answers.
///
/// An upstream that refuses the prompt-cache breakpoints the conversion
/// added gets the request once more without them, and is remembered as
/// refusing them for this model (see `proxy::cache_marks`).
///
/// An upstream that refuses the reasoning effort gets the request once
/// more with the one it named, or without one, and is remembered as
/// refusing it for this model when that is answered (see `proxy::effort`).
/// A level it refused before goes out as what worked then.
///
/// A rejected dialect, breakpoint or effort is known before a single byte
/// of body arrives — the status check happens inside `send` — so a stream
/// needs no special handling: nothing has reached the client yet when the
/// retry happens. None of these count as a retry (`proxy::retry`): the
/// upstream did not fail, it refused something that can be left out.
pub(crate) async fn send(
    entry: &RouteEntry,
    outbound: &Outbound,
    call_ctx: &CallCtx,
    db: &sqlx::PgPool,
    redis: &fred::clients::Client,
    model: &str,
) -> Result<(UpstreamReply, Wire), GatewayError> {
    // Each send can include protocol negotiation and a streaming adapter.
    // Avoid embedding that entire future in every caller's retry loop.
    let Some(replay) = &call_ctx.replay else {
        return Box::pin(send_once(entry, outbound, call_ctx, db, redis, model)).await;
    };
    let mut retry = false;
    loop {
        let filtered = resources::cpu(usize::MAX, || {
            let cleaned = replay.filter(entry.provider_id, &outbound.body, retry)?;
            Some(outbound.with_body(cleaned))
        })
        .await;
        let request = filtered.as_ref().unwrap_or(outbound);
        let result = match Box::pin(send_once(entry, request, call_ctx, db, redis, model)).await {
            Ok((UpstreamReply::Http(resp), wire))
                if !retry
                    && wire.dialect == Dialect::Responses
                    && (request.stream || call_ctx.steering.is_some()) =>
            {
                super::sealed::opening(resp, &entry.provider_name)
                    .await
                    .map(|r| (UpstreamReply::Http(r), wire))
            }
            other => other,
        };
        if !retry
            && result.as_ref().is_err_and(is_sealed_refusal)
            && replay.repair(redis, entry.provider_id).await
        {
            retry = true;
            continue;
        }
        return result;
    }
}

fn is_sealed_refusal(error: &GatewayError) -> bool {
    match error {
        GatewayError::SealedHistoryRefused { status: 400, .. } => true,
        GatewayError::ProviderHttpError {
            status: 400,
            message,
            ..
        } => super::sealed::refused(Dialect::Responses, message),
        _ => false,
    }
}

async fn send_once(
    entry: &RouteEntry,
    outbound: &Outbound,
    call_ctx: &CallCtx,
    db: &sqlx::PgPool,
    redis: &fred::clients::Client,
    model: &str,
) -> Result<(UpstreamReply, Wire), GatewayError> {
    use tw_gateway::{history_memory, stream_mode};
    let upstream = &entry.upstream;
    let official = upstream.is_official();
    let mut provider = upstream.negotiation_provider(entry.provider_id, call_ctx);
    if let Some(spec) = outbound.discovery.profile(entry.provider_id, model) {
        if let Some(format) = spec.reasoning_history {
            provider.reasoning_history = format;
        }
        provider.model_specs.insert(model.to_string(), spec.clone());
    }
    let history = tw_gateway::translate::history_target(&provider, model);
    let first = resources::cpu(usize::MAX, || {
        outbound
            .address_with_context(entry.protocol, model, official, &history, Some(&provider))
            .map(|wire| wire.for_upstream(upstream, model, call_ctx))
    })
    .await?;
    // Only a request that can carry an effort asks the memory.
    let memory = if outbound.reasoning.any {
        effort::recall(redis, entry.provider_id, first.dialect, model).await
    } else {
        effort::Memory::default()
    };
    let mut first = first.remembered(&memory);
    if first.remembered {
        tracing::info!(
            provider = %entry.provider_name,
            model,
            effort = %first.effort.map(|c| c.detail()).unwrap_or_default(),
            "Sending the reasoning effort the upstream took before instead of one it refused"
        );
    }
    // The format of the last request sent, to read its refusal in.
    let mut wire_dialect = first.dialect;
    let now = history_memory::now_ms();
    let history_key = (first.dialect == Dialect::Chat
        && history_memory::automatic(&provider, model)
        && history.format != HistoryFormat::ReasoningContent
        && tw_dialect::convert::decode(
            outbound.surface.dialect,
            &outbound.body,
            &outbound.path,
            internal_query(outbound.surface.dialect),
        )
        .is_ok_and(|decoded| history_memory::unsigned(&decoded.request)))
    .then(|| history_memory::Key::of(&provider, model, &first.path, &first.body))
    .flatten();
    let prior = history_key
        .as_ref()
        .map(|key| upstream.history.policy(key, now));
    if let Some(prior) = &prior {
        first.omit_history(outbound, &prior.fields);
    }
    if upstream.is_chatgpt() && !outbound.stream {
        return send_alternate_mode(&first, outbound, upstream, call_ctx, true)
            .await?
            .ok_or_else(|| {
                GatewayError::ProviderInvalidResponse(
                    "The ChatGPT stream could not be converted to a buffered response".into(),
                )
            });
    }
    let mode_key = outbound
        .adapt_response_mode
        .then(|| stream_mode::Key::of(&provider, model, first.dialect, &first.path, &first.body))
        .flatten();
    let learned = mode_key
        .as_ref()
        .and_then(|key| upstream.response_modes.lookup(key, now));
    if let Some(mode) = learned.filter(|mode| *mode != outbound.stream) {
        match send_alternate_mode(&first, outbound, upstream, call_ctx, mode).await {
            Ok(Some(adapted)) => return Ok(adapted),
            Err(e)
                if e.status_code() == 429
                    || (first.dialect == Dialect::Responses && is_sealed_refusal(&e)) =>
            {
                return Err(e);
            }
            _ => {}
        }
    }
    if let Some(channel) = &call_ctx.steering
        && let Some(stream) =
            super::responses_ws::open_persistent(upstream, call_ctx, &first, channel).await?
    {
        return Ok((UpstreamReply::Http(stream), first));
    }
    let refusal = match first.send_with_refusal(upstream, call_ctx).await {
        Ok(resp) => return Ok((UpstreamReply::Http(resp), first)),
        Err(refusal) => refusal,
    };
    let mut last = refusal.error;
    let mut evidence = refusal.repair;
    let mut wire = first;

    // A sealed-history error says nothing about stream support. Let the
    // caller repair the history before any alternate-mode probe.
    if wire_dialect == Dialect::Responses && is_sealed_refusal(&last) {
        return Err(super::sealed::explain_refusal(
            wire_dialect,
            &entry.provider_name,
            &upstream.label,
            last,
        ));
    }
    if wire.auto_cache
        && super::cache_marks::is_refusal(&last, &upstream.label)
        && wire.drop_added_marks()
    {
        evidence = None;
        upstream.cache_marks.note(model);
        tracing::info!(
            provider = %entry.provider_name,
            model,
            "Upstream refused the cache breakpoints added on conversion — sending again without them"
        );
        match wire.send_to(upstream, call_ctx).await {
            Ok(resp) => return Ok((UpstreamReply::Http(resp), wire)),
            Err(e) => last = e,
        }
    }
    if wire.auto_cache_key
        && super::cache_marks::is_cache_key_refusal(&last, &upstream.label)
        && wire.drop_added_cache_key()
    {
        evidence = None;
        upstream.cache_marks.note_cache_key(model);
        tracing::info!(
            provider = %entry.provider_name,
            model,
            "上游拒绝了自动注入的 prompt_cache_key/prompt_cache_retention，剥离后原地重试"
        );
        match wire.send_to(upstream, call_ctx).await {
            Ok(resp) => return Ok((UpstreamReply::Http(resp), wire)),
            Err(e) => last = e,
        }
    }

    // Read only off a 400: the body is parsed for it. A budget is no
    // written effort, and never refused as one.
    if matches!(last, GatewayError::ProviderHttpError { status: 400, .. })
        && let Some(sent) = wire.written_effort()
        && let Some(fix) = effort::rejection(&last, &upstream.label, sent)
    {
        // What is remembered is keyed on what was written before the
        // memory rewrote it.
        let pre = wire.pre.unwrap_or(sent);
        let remembered = wire.remembered;
        if wire.fix_effort(fix, pre, Reason::Rejected) {
            evidence = None;
            tracing::info!(
                provider = %entry.provider_name,
                model,
                effort = %wire.effort.map(|c| c.detail()).unwrap_or_default(),
                "Upstream refused the reasoning effort — sending again with one it takes"
            );
            let resent = wire.send_to(upstream, call_ctx).await;
            // Answered: remembered, in place of a remembered fix that was
            // refused itself. Refused again: that fix is forgotten.
            let (redis, provider_id, dialect, model) = (
                redis.clone(),
                entry.provider_id,
                wire.dialect,
                model.to_string(),
            );
            match resent {
                Ok(resp) => {
                    tokio::spawn(async move {
                        effort::remember(&redis, provider_id, dialect, &model, pre, fix).await;
                    });
                    return Ok((UpstreamReply::Http(resp), wire));
                }
                Err(e) => {
                    if remembered {
                        tokio::spawn(async move {
                            effort::forget(&redis, provider_id, dialect, &model, pre).await;
                        });
                    }
                    last = e;
                }
            }
        }
    }

    if super::protocol_relearn::is_protocol_mismatch(&last) {
        evidence = None;
        for protocol in &entry.alternates {
            tracing::info!(
                provider = %entry.provider_name,
                model,
                from = %entry.protocol,
                to = %protocol,
                "Upstream rejected the configured protocol — retrying with an alternate"
            );
            let wire = resources::cpu(usize::MAX, || {
                outbound
                    .address_with_context(*protocol, model, official, &history, Some(&provider))
                    .map(|wire| wire.for_upstream(upstream, model, call_ctx))
            })
            .await?;
            let wire = if outbound.reasoning.any {
                let memory = effort::recall(redis, entry.provider_id, wire.dialect, model).await;
                wire.remembered(&memory)
            } else {
                wire
            };
            wire_dialect = wire.dialect;
            match wire.send_to(upstream, call_ctx).await {
                Ok(resp) => {
                    super::protocol_relearn::persist(db, entry.route_id, *protocol).await;
                    // What it refused was said in another format.
                    effort::forget_provider(redis, entry.provider_id).await;
                    return Ok((UpstreamReply::Http(resp), wire));
                }
                Err(e) => {
                    let keep_going = super::protocol_relearn::is_protocol_mismatch(&e);
                    last = e;
                    if !keep_going {
                        break;
                    }
                }
            }
        }
    }
    if let Some(evidence) = evidence {
        let verdict =
            tw_gateway::failure::classify(evidence.status, &evidence.headers, &evidence.body, now);
        if let Some(key) = history_key
            && matches!(verdict, tw_gateway::failure::Verdict::ClientError)
            && let Some(mut fields) =
                history_memory::refusal(evidence.status, &evidence.body, &wire.body)
        {
            let old_fields = prior
                .as_ref()
                .map_or(&[][..], |policy| policy.fields.as_slice());
            if wire.omit_history(outbound, &fields) {
                let resp = match wire.send_to(upstream, call_ctx).await {
                    Ok(resp) => resp,
                    Err(e) if e.status_code() == 429 => return Err(e),
                    Err(_) => return Err(last),
                };
                for &field in old_fields {
                    if !fields.contains(&field) {
                        fields.push(field);
                    }
                }
                upstream
                    .history
                    .accepted(key, history_memory::Policy { fields }, now);
                return Ok((UpstreamReply::Http(resp), wire));
            }
        } else if let Some(key) = mode_key
            && learned.is_none_or(|mode| mode == outbound.stream)
            && stream_mode::can_probe(evidence.status, &evidence.headers, &evidence.body, verdict)
        {
            match send_alternate_mode(&wire, outbound, upstream, call_ctx, !outbound.stream).await {
                Ok(Some(adapted)) => {
                    upstream.response_modes.accepted(key, !outbound.stream, now);
                    return Ok(adapted);
                }
                Err(e) if e.status_code() == 429 => return Err(e),
                _ => (),
            }
        }
    }
    // A refusal of the conversation's encrypted history, said plainly.
    Err(super::sealed::explain_refusal(
        wire_dialect,
        &entry.provider_name,
        &upstream.label,
        last,
    ))
}

async fn stream_limit(
    upstream: &super::transport::Upstream,
    limit: crate::lifecycle::StreamLimit,
) -> GatewayError {
    use crate::lifecycle::StreamLimit;
    match limit {
        StreamLimit::Quota(block) => block.rejection(upstream.quota.as_ref()).await,
        StreamLimit::Short(retry_after) => GatewayError::UpstreamRateLimited { retry_after },
    }
}

async fn send_alternate_mode(
    wire: &Wire,
    outbound: &Outbound,
    upstream: &super::transport::Upstream,
    call_ctx: &CallCtx,
    stream: bool,
) -> Result<Option<(UpstreamReply, Wire)>, GatewayError> {
    use futures::StreamExt;
    use tw_gateway::stream_mode;
    let mut wire = wire.clone();
    let Some(body) = stream_mode::rewrite(
        wire.dialect,
        &mut wire.path,
        &mut wire.query,
        &wire.body,
        stream,
    ) else {
        return Ok(None);
    };
    wire.body = body;
    let resp = wire.send_to(upstream, call_ctx).await?;
    let resp = if stream && wire.dialect == Dialect::Responses && call_ctx.replay.is_some() {
        super::sealed::opening(resp, &upstream.label).await?
    } else {
        resp
    };
    let mut sniffer = tw_dialect::usage::Sniffer::new();
    let (body, memory) = if stream {
        let mut raw = resp.bytes_stream();
        let mut lease = resources::body_budget().reserve_for(resources::BudgetScope::UpstreamRead);
        let mut bytes = Vec::new();
        let mut unframe =
            (wire.dialect == Dialect::Bedrock).then(tw_bedrock::eventstream::Transcoder::new);
        let mut watch = crate::lifecycle::ErrorWatch::new(wire.dialect);
        loop {
            let Some(chunk) = raw.next().await else {
                if let Some(limit) = watch.limit_error(None) {
                    return Err(stream_limit(upstream, limit).await);
                }
                break;
            };
            let chunk = chunk.map_err(super::transport::transport_error)?;
            let chunk = if let Some(unframe) = &mut unframe {
                Bytes::from(
                    unframe
                        .feed(&chunk)
                        .map_err(|e| GatewayError::ProviderInvalidResponse(e.to_string()))?,
                )
            } else {
                chunk
            };
            let size = bytes.len().saturating_add(chunk.len());
            if size > resources::policy().max_body_bytes
                || !lease.grow(size.saturating_mul(resources::BODY_HEADROOM))
            {
                return Ok(None);
            }
            if let Some(limit) = watch.limit_error(Some(&chunk)) {
                return Err(stream_limit(upstream, limit).await);
            }
            bytes.extend_from_slice(&chunk);
        }
        let memory = lease.wrap(bytes.into());
        let body = resources::cpu(memory.len(), || {
            let mut complete = stream_mode::Completion::new(wire.dialect);
            complete.feed(&memory);
            if !complete.finish() {
                return None;
            }
            sniffer.feed(&memory);
            let mut collector = wire.collect.collector();
            collector.process(&memory);
            collector.finish().ok()
        })
        .await;
        let Some(body) = body else { return Ok(None) };
        (body, memory)
    } else {
        let memory = match resources::read_response(resp, resources::policy().max_body_bytes).await
        {
            Ok(bytes) => bytes,
            Err(_) => return Ok(None),
        };
        let body = resources::cpu(memory.len(), || {
            if !stream_mode::whole_answer(wire.dialect, &memory) {
                return None;
            }
            sniffer.feed(&memory);
            wire.collect.stream_from_whole(&memory)
        })
        .await;
        let Some(body) = body else { return Ok(None) };
        wire.dialect = outbound.surface.dialect;
        let model = outbound.body["model"].as_str().unwrap_or_default();
        wire.collect = outbound.forwarded_session(
            &outbound.body,
            model,
            &Target {
                dialect: wire.dialect,
                official: false,
                default_max_tokens: 8192,
            },
        );
        wire.convert = None;
        (body, memory)
    };
    Ok(Some((
        UpstreamReply::Adapted {
            body: resources::retain(body.into(), memory.clone()),
            memory,
            usage: sniffer.finish(),
        },
        wire,
    )))
}

/// Read a whole answer and put it in the caller's format.
///
/// When the upstream reports no usage, the count is estimated from the
/// request (`input_estimate`) and the answer.
pub(crate) async fn read_whole(
    resp: UpstreamReply,
    wire: &Wire,
    caller_model: &str,
    input_estimate: u64,
) -> Result<Completed, GatewayError> {
    let resp = match resp {
        UpstreamReply::Http(resp) => resp,
        UpstreamReply::Adapted {
            body,
            memory,
            usage,
        } => {
            let (usage, usage_estimated) =
                crate::usage_estimate::complete(usage, true, input_estimate, Some(&body));
            if usage_estimated {
                metrics::counter!("gateway_usage_estimated_total").increment(1);
            }
            return Ok(Completed {
                memory: Some(memory),
                body: rewrite_model(&body, caller_model),
                logged: None,
                usage,
                usage_estimated,
            });
        }
    };
    let upstream = resources::read_response(resp, resources::policy().max_body_bytes)
        .await
        .map_err(|error| match error {
            resources::ReadError::Busy => GatewayError::rate_limited("gateway_memory", 1),
            resources::ReadError::Transport(error) => super::transport::transport_error(error),
            resources::ReadError::TooLarge => {
                GatewayError::ProviderInvalidResponse(error.to_string())
            }
        })?;
    let memory = upstream.clone();
    resources::cpu(upstream.len(), || {
        let mut sniffer = tw_dialect::usage::Sniffer::new();
        sniffer.feed(&upstream);
        let (usage, usage_estimated) = crate::usage_estimate::complete(
            sniffer.finish(),
            true,
            input_estimate,
            Some(&upstream),
        );
        if usage_estimated {
            metrics::counter!("gateway_usage_estimated_total").increment(1);
        }

        let body = match &wire.convert {
            Some(session) => session.response(&upstream).ok_or_else(|| {
                GatewayError::ProviderInvalidResponse(
                    "The upstream answered with something that is not JSON.".into(),
                )
            })?,
            None => upstream.to_vec(),
        };
        Ok(Completed {
            memory: Some(memory),
            body: rewrite_model(&body, caller_model),
            logged: None,
            usage,
            usage_estimated,
        })
    })
    .await
}

// ───────────────────────────────────────────── the pipeline

/// Every error on the way out is in the caller's own format.
///
/// `path` and `query` are the caller's: Gemini puts the model, whether to
/// stream and which stream form in them.
///
/// `cancel` is the middleware's record of a request whose client leaves
/// before the response exists (see `early_cancel`); `None` on a
/// WebSocket turn, whose connection records its own end. `arrived` is
/// when the gateway port's request timeout started counting (see
/// [`super::Arrived`]); `None` on a WebSocket turn, which it does not
/// bound.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn generate(
    state: GatewayState,
    headers: HeaderMap,
    identity: GatewayRequestIdentity,
    cancel: Option<EarlyCancelSlot>,
    arrived: Option<std::time::Instant>,
    body_lease: Option<resources::http::RequestBodyLease>,
    body: Bytes,
    surface: ClientSurface,
    path: &str,
    query: Option<&str>,
) -> Result<axum::response::Response, GatewayErrorResponse> {
    if matches!(surface.dialect, Dialect::Anthropic | Dialect::Responses)
        && let Some(result) = (super::web_tools::HostedRequest {
            state: &state,
            headers: &headers,
            identity: &identity,
            cancel: cancel.clone(),
            arrived,
            body: &body,
            surface,
            path,
            query,
        })
        .execute()
        .await
    {
        return result.map_err(|e| e.in_dialect(surface.dialect));
    }
    run(
        state,
        headers,
        identity,
        cancel,
        arrived,
        body_lease,
        body,
        surface,
        path,
        query,
        AiRound::Client,
    )
    .await
    .map_err(|e| e.in_dialect(surface.dialect))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    state: GatewayState,
    headers: HeaderMap,
    identity: GatewayRequestIdentity,
    cancel: Option<EarlyCancelSlot>,
    arrived: Option<std::time::Instant>,
    body_lease: Option<resources::http::RequestBodyLease>,
    body: Bytes,
    surface: ClientSurface,
    path: &str,
    query: Option<&str>,
    round: AiRound,
) -> Result<axum::response::Response, GatewayErrorResponse> {
    let selection = std::sync::Arc::new(SelectionWait::default());
    let notify = selection.clone();
    let path = path.to_owned();
    let query = query.map(str::to_owned);
    let mut request = Box::pin(async move {
        run_inner(
            state,
            headers,
            identity,
            cancel,
            arrived,
            body_lease,
            body,
            surface,
            &path,
            query.as_deref(),
            round,
            notify,
        )
        .await
    });
    tokio::select! {
        biased;
        response = &mut request => response,
        _ = selection.queued.notified() => awaiting_route(request, surface.dialect, selection.clone()).await,
    }
}

/// 选路尚无结果时只发送 SSE 注释；短等待仍保留正常的 HTTP 状态码。
/// 等待随响应体一起被取消，不在后台继续排队或发起上游请求。
async fn awaiting_route(
    request: impl Future<Output = Result<axum::response::Response, GatewayErrorResponse>>
    + Send
    + Unpin
    + 'static,
    dialect: Dialect,
    selection: std::sync::Arc<SelectionWait>,
) -> Result<axum::response::Response, GatewayErrorResponse> {
    use super::retry::{KEEP_ALIVE, KEEP_ALIVE_FRAME};
    use futures::StreamExt;
    let mut request = request;
    selection.tick();
    if let Ok(result) = tokio::time::timeout(KEEP_ALIVE, &mut request).await {
        return result;
    }
    let body = async_stream::stream! {
        let result = loop {
            selection.tick();
            yield Ok::<_, axum::Error>(Bytes::from_static(KEEP_ALIVE_FRAME));
            tokio::select! {
                result = &mut request => break result,
                _ = tokio::time::sleep(KEEP_ALIVE) => (),
            }
        };
        match result {
            Ok(response) => {
                let mut stream = response.into_body().into_data_stream();
                while let Some(bytes) = stream.next().await { yield bytes; }
            }
            Err(error) => {
                let e = error.error();
                yield Ok(Bytes::from(tw_dialect::convert::error_frame(dialect, e.status_code() as u16, &e.to_string())));
            }
        }
    };
    Ok((
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        axum::body::Body::from_stream(body),
    )
        .into_response())
}

#[allow(clippy::too_many_arguments)]
async fn run_inner(
    state: GatewayState,
    headers: HeaderMap,
    identity: GatewayRequestIdentity,
    cancel: Option<EarlyCancelSlot>,
    arrived: Option<std::time::Instant>,
    body_lease: Option<resources::http::RequestBodyLease>,
    body: Bytes,
    surface: ClientSurface,
    path: &str,
    query: Option<&str>,
    round: AiRound,
    selection: std::sync::Arc<SelectionWait>,
) -> Result<axum::response::Response, GatewayErrorResponse> {
    let trace_id = resolve_trace_id(&headers);
    let session_id = resolve_session_id(&headers);
    let request_started_at = std::time::Instant::now();
    if let Some(c) = &cancel {
        c.request(&trace_id, session_id.as_deref());
    }

    // A row even for a body we cannot read: an operator chasing a 400
    // should find it.
    let early_ctx = LogCtx::new(
        &state.audit,
        &identity,
        &trace_id,
        session_id.as_deref(),
        "(unknown)",
        request_started_at,
    );
    let original_body = body.clone();
    let raw: Value = resources::cpu(body.len(), || serde_json::from_slice(&body))
        .await
        .map_err(|_| {
            early_ctx.emit(GatewayError::TransformError(
                "The request body is not valid JSON.".into(),
            ))
        })?;
    let (model, is_stream) = if surface.dialect == Dialect::Gemini {
        gemini_target(path).ok_or_else(|| {
            early_ctx.emit(GatewayError::TransformError(format!(
                "The path {path} does not name a Gemini model and one of \
                 :generateContent or :streamGenerateContent."
            )))
        })?
    } else {
        let model = raw
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                early_ctx.emit(GatewayError::TransformError("Missing 'model' field".into()))
            })?
            .to_string();
        (
            model,
            raw.get("stream").and_then(Value::as_bool).unwrap_or(false),
        )
    };
    // Whether the caller reads a stream as SSE. Gemini's does only with
    // `alt=sse`; without it, the stream is one JSON array.
    let client_sse = surface.dialect != Dialect::Gemini
        || query.is_some_and(|q| q.split('&').any(|kv| kv == GEMINI_SSE));

    // 1. 条件路由规则求值 + 多目标模型别名解析
    let router_snapshot = state.router.load();
    let client_type = match surface.dialect {
        Dialect::Chat => "chat",
        Dialect::Responses => "responses",
        Dialect::Anthropic => "anthropic",
        Dialect::Gemini => "gemini",
        Dialect::Bedrock => "bedrock",
    };
    let rule_ctx = crate::routing_rules::RuleEvalContext {
        model: &model,
        client_type,
        user_agent: headers.get("user-agent").and_then(|v| v.to_str().ok()),
        user_email: identity.user_email.as_deref(),
        utc_hour: chrono::Timelike::hour(&chrono::Utc::now()) as u8,
        auxiliary: crate::routing_rules::detect_auxiliary_request(&headers, &raw),
    };
    let rule_match = router_snapshot.evaluate_rules(&rule_ctx);
    let (effective_model, rule_prefer_providers, rule_exclude_providers, rule_reasoning_override) =
        if let Some(hit) = rule_match {
            if let Some(reject_msg) = hit
                .actions
                .reject_message
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                return Err(early_ctx
                    .emit(GatewayError::PolicyBlocked(reject_msg.to_string()))
                    .into());
            }
            let rewritten = hit
                .actions
                .rewrite_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| model.clone());
            let reasoning_override = hit
                .actions
                .reasoning_effort
                .as_deref()
                .and_then(effort::ReasoningSetting::parse);
            (
                rewritten,
                hit.actions.prefer_providers,
                hit.actions.exclude_providers,
                reasoning_override,
            )
        } else {
            (model.clone(), Vec::new(), Vec::new(), None)
        };

    let discovery = ModelDiscovery::load(&state).await;
    let breaker_cfg = super::routing::resolve_breaker_config(&state).await;
    let mapped_model = discovery
        .resolve_best(
            &effective_model,
            &router_snapshot,
            &state.health,
            breaker_cfg,
            Some(&identity),
        )
        .await;
    if let Some(c) = &cancel {
        c.model(&mapped_model);
    }
    let ctx = LogCtx::new(
        &state.audit,
        &identity,
        &trace_id,
        session_id.as_deref(),
        &mapped_model,
        request_started_at,
    );

    // 2. Budget, model access, rate limits — each stage writes its own
    //    audit row on short-circuit.
    let preflight =
        run_preflight_stages(&state, &identity, &trace_id, &mapped_model, round).await?;

    let mut metadata = RequestMetadata::extract(&headers, &raw);
    // One id for the request: the one its error rows and the guards'
    // events carry too. Two ids drawn apart for a caller that sent no
    // `x-trace-id` would leave a refusal's audit events pointing at no
    // log row.
    if trace_id.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        metadata.request_id = trace_id.clone();
    }

    // The guards this request runs under, whatever an admin changes while
    // it is in flight.
    let guards = state.guards.load_full();
    let caller = Caller::of(&identity, &metadata.request_id, &mapped_model);

    // 3. Content filter, on the caller's text where its own format puts
    //    it. Every hit is an audit event (without the text); a refusal is
    //    the caller's 403, quoting their words (masked). The rules that
    //    check answers run on the way back (the shaper for a stream, below
    //    for a whole answer).
    let screening =
        resources::cpu(body.len(), || guards.content.screen(surface.dialect, &body)).await;
    crate::content_filter::record(&state.audit, &caller, guards.content.mode, &screening);
    if let Some(hit) = screening.refusal() {
        return Err(ctx
            .emit(crate::content_filter::refusal(hit, &guards.redaction))
            .into());
    }
    // Text was deleted or replaced: from here on — decoding, redaction,
    // every hop, the audit row — the request is the changed one.
    let (body, raw) = match screening.body {
        Some(stripped) => {
            let raw = resources::cpu(stripped.len(), || serde_json::from_slice(&stripped))
                .await
                .map_err(|_| {
                    ctx.emit(GatewayError::TransformError(
                    "The request could not be read after the content filter changed text in it."
                        .into(),
                ))
                })?;
            (stripped, raw)
        }
        None => (body, raw),
    };

    // 4. Decode once, for the input estimate and to know whether the
    //    request can be converted at all. One that cannot — it continues a
    //    conversation kept on OpenAI's servers (`previous_response_id`), or
    //    carries a compaction only OpenAI can read — can still be forwarded
    //    to an upstream of its own format, so that is where it goes (step 8).
    let binding = if surface.dialect == Dialect::Responses {
        super::response_resources::binding_for_request(&state, &identity, &raw)
            .await
            .map_err(|e| ctx.emit(e))?
    } else {
        None
    };
    let native =
        binding.is_some() || super::native_responses::requires_native(surface.dialect, &raw);
    let remember_response = native && raw["store"] != false;
    let persistent =
        native && super::native_responses::long_running(&raw).map_err(|e| ctx.emit(e))?;
    let decoded = resources::cpu(body.len(), || {
        if native {
            return Err(tw_dialect::ir::Rejection(
                "This request needs an upstream supporting the native Responses API.".into(),
            ));
        }
        tw_dialect::convert::decode(surface.dialect, &raw, path, internal_query(surface.dialect))
    })
    .await;

    // 5. Outbound redaction: the text written in the request — located by
    //    the structure of the caller's format, never its ids, types or
    //    names — is searched and what is found numbered once, in the order
    //    the caller wrote it.
    //    Placeholders are stable per value, so two callers sending the same
    //    structure redact to the same bytes and share a cache slot; each
    //    restores their own values on the way out.
    //
    //    The audit row keeps what the caller wrote (their at-rest
    //    redaction setting applies on top).
    let shape = Shape::Generate(surface.dialect);
    let (findings, ledger) =
        resources::cpu(body.len(), || guards.redaction.look(&body, shape)).await;
    crate::redaction::record(&state.audit, &caller, &guards.redaction, &findings);
    let request_for_audit = resources::retain(body.clone(), original_body);
    let (outbound_body, outbound_raw) = resources::cpu(body.len(), || {
        if ledger.is_empty() {
            Ok::<_, GatewayErrorResponse>((raw, body.clone()))
        } else {
            let (replaced, _) = guards.redaction.replace(body.to_vec(), &ledger, shape);
            let parsed = serde_json::from_slice(&replaced)
                .map_err(|_| {
                    ctx.emit(GatewayError::TransformError(
                        "The request could not be read after redaction.".into(),
                    ))
                })
                .map_err(GatewayErrorResponse::from)?;
            Ok((parsed, Bytes::from(replaced)))
        }
    })
    .await?;

    // 6. The model's settings. The output cap is applied to each hop as it
    //    is addressed (`Outbound::cap_output`): whether to fill one in
    //    depends on the upstream model, and the field on the upstream's
    //    format. The upstream stops there by itself; the answer is not
    //    measured. The reasoning setting is applied to each hop too, for
    //    the model named upstream, on the caller's request in its own format
    //    (see `super::effort`): a hop converted for another format carries
    //    the changed effort the way that one writes it. `off` on such a hop
    //    is applied to the conversion.
    let router = state.router.load();
    let model_config = router.config_for(&mapped_model);
    let max_output_tokens = model_config.max_output_tokens;
    let setting = rule_reasoning_override.or(model_config.reasoning);
    if persistent && setting == Some(effort::ReasoningSetting::Off) {
        return Err(ctx
            .emit(GatewayError::PolicyBlocked(
                "Reasoning is disabled for this route.".into(),
            ))
            .into());
    }
    let reasoning = effort::Asked::of(
        if persistent { None } else { setting },
        surface.dialect,
        &outbound_body,
    );

    let mut call_ctx = CallCtx::new(
        Some(trace_id.clone()),
        identity.user_id.clone(),
        identity.user_email.clone(),
    );
    call_ctx.persistent = persistent;
    call_ctx.client_headers = headers.clone();
    // 统一按会话头、请求体 prompt_cache_key、私有会话头单向哈希与内容指纹派生稳定缓存键：
    // 同步服务于 ChatGPT session-id、跨协议 prompt_cache_key 注入以及会话级路由亲和隔离
    call_ctx.client_prompt_cache_key =
        tw_gateway::session::outbound_cache_key(&headers, Some(&outbound_body));
    let affinity_scope = call_ctx.client_prompt_cache_key.clone();

    // 7. Cache. A hit counts its tokens toward the token limits and
    //    budgets like a real call would — the caller received them, and
    //    otherwise repeating a cached prompt would get round every token
    //    limit.
    let route_changes_request = router.route(&mapped_model).is_some_and(|routes| {
        routes.iter().any(|route| {
            route.upstream.forward_client_identity
                || !route.upstream.extra_body.is_empty()
                || route.upstream.use_client_prompt_cache_key
        })
    });
    let cache_fingerprint = resources::cpu(body.len(), || {
        if surface.caches && !route_changes_request {
            ResponseCache::fingerprint(&outbound_body).map(|mut fp| {
                // The cap and the reasoning setting are applied after this, per
                // hop: an answer made under one must not be served under
                // another.
                if let Some(cap) = max_output_tokens {
                    fp.extend_from_slice(format!("\nmax_output_tokens={cap}").as_bytes());
                }
                if let Some(setting) = reasoning.setting {
                    fp.extend_from_slice(
                        format!("\nreasoning_effort={}", setting.slug()).as_bytes(),
                    );
                }
                fp
            })
        } else {
            None
        }
    })
    .await;
    if let Some(fp) = &cache_fingerprint
        && let Some(cached) = state.cache.get(fp).await
    {
        metrics::counter!("gateway_cache_total", "result" => "hit").increment(1);
        // With this caller's values in it: what they would run. A stored
        // answer passed the content rules and the inspection in force when
        // it was stored, not necessarily the ones in force now.
        let restored = resources::cpu(cached.body.len(), || {
            crate::redaction::restore_body(&ledger, &cached.body)
        })
        .await;
        let restored = resources::cpu(restored.len(), || {
            crate::content_filter::whole(
                &guards.content,
                &state.audit,
                &caller,
                "cache",
                surface.dialect,
                restored,
            )
        })
        .await;
        if let Some(e) = resources::cpu(restored.len(), || {
            crate::tool_inspection::check_whole(
                &guards.tools,
                &guards.redaction,
                &state.audit,
                &caller,
                "cache",
                &restored,
            )
        })
        .await
        {
            return Err(ctx.emit(e).into());
        }
        // The tokens the stored answer records, weighted for this model,
        // to the same rules and caps the pre-flight checked. No route
        // answered, so no route cap counts them.
        super::post_flight_account(
            state.db.clone(),
            state.redis.clone(),
            state.dynamic_config.clone(),
            state.weight_cache.clone(),
            mapped_model.clone(),
            cached_tokens(&cached),
            &preflight.limits,
            None,
            identity.user_id.clone(),
            identity.user_email.clone(),
            identity.api_key_id.clone(),
            identity.ip_address.clone(),
            state.audit.clone(),
        )
        .await;

        // Same capture pipeline as a fresh request — redaction toggle,
        // byte cap and offload all apply — with the status marked. The row
        // gets what this client was shown, its values masked again.
        let logged = if guards.content.answer.is_some() {
            guards.redaction.mask_for_storage(restored.clone(), &ledger)
        } else {
            cached.body.clone()
        };
        let mut capture = prepare_body_capture(
            &state.dynamic_config,
            &guards.redaction,
            &state.blob_store,
            &metadata.request_id,
            &request_for_audit,
            Some(&logged),
        )
        .await;
        capture.status = Some(BodyCaptureStatus::FromCache.as_str());
        emit_gateway_log(
            &state.audit,
            &metadata.request_id,
            session_id.as_deref(),
            identity.user_id.as_deref(),
            identity.user_email.as_deref(),
            identity.api_key_id.as_deref(),
            identity.api_key_lineage_id.as_deref(),
            identity.ip_address.as_deref(),
            &mapped_model,
            None,
            None,
            cached.prompt_tokens,
            cached.completion_tokens,
            Decimal::ZERO,
            request_started_at.elapsed().as_millis() as i64,
            200,
            capture,
        );

        let mut response = if is_stream {
            // The stored answer is whole; replay it as one event so the
            // client gets the framing it asked for.
            let body = String::from_utf8_lossy(&restored).into_owned();
            let events = async_stream::stream! {
                let _memory = cached.memory;
                yield Ok::<_, Infallible>(axum::response::sse::Event::default().data(body));
                yield Ok::<_, Infallible>(axum::response::sse::Event::default().data("[DONE]"));
            };
            axum::response::sse::Sse::new(events).into_response()
        } else {
            json_response(resources::retain(restored.into(), cached.memory))
        };
        response
            .headers_mut()
            .insert("X-Cache", HeaderValue::from_static("HIT"));
        response.headers_mut().insert(
            "X-Metadata-Request-Id",
            request_id_header(&metadata.request_id),
        );
        return Ok(response);
    }
    if surface.caches {
        metrics::counter!("gateway_cache_total", "result" => "miss").increment(1);
    }

    // 8. Route.
    let routes = router.route(&mapped_model).ok_or_else(|| {
        ctx.emit(GatewayError::ProviderError(format!(
            "No provider found for model: {mapped_model}"
        )))
    })?;
    // A request the conversion layer cannot read goes only to routes that
    // forward it as sent. With none, the reason it cannot be converted is
    // the answer, as it would be from any of the routes.
    let background = surface.dialect == Dialect::Responses && outbound_body["background"] == true;
    let forwarding: Vec<RouteEntry>;
    let (routes, input_estimate) = match &decoded {
        Ok(decoded) => (
            routes.as_slice(),
            crate::usage_estimate::request_tokens(&decoded.request),
        ),
        Err(rejection) => {
            forwarding = routes
                .iter()
                .filter(|r| r.protocol.dialect() == surface.dialect)
                .filter(|r| !background || super::response_resources::standard(r))
                .filter(|r| binding.as_ref().is_none_or(|b| b.matches(r)))
                .cloned()
                .collect();
            if forwarding.is_empty() {
                return Err(ctx
                    .emit(GatewayError::TransformError(rejection.0.clone()))
                    .into());
            }
            (
                forwarding.as_slice(),
                crate::usage_estimate::raw_request_tokens(&outbound_body),
            )
        }
    };
    // A conversation's encrypted history goes back to the provider that
    // can read it (see `super::sealed`). Only Responses seals history, and
    // only a request that names its conversation belongs to one.
    let conversation = (surface.dialect == Dialect::Responses)
        .then(|| {
            Conversation::of(
                identity.user_id.as_deref(),
                resolve_conversation_id(&headers, call_ctx.client_prompt_cache_key.as_deref())
                    .as_deref(),
            )
        })
        .flatten();
    let holder = match &conversation {
        Some(c) => c.holder(&state.redis).await,
        None => None,
    };
    use tw_gateway::seal::{ResponsesHistory, portable_reasoning, responses_history};
    let sealed = if surface.dialect == Dialect::Responses {
        match responses_history(&outbound_body) {
            ResponsesHistory::Reasoning(ids) => {
                call_ctx.replay = Some(
                    super::sealed::Replay::prepare(
                        &state.redis,
                        conversation.as_ref(),
                        holder.as_ref(),
                        ids,
                    )
                    .await,
                );
                Some(tw_dialect::sealed::Sealed::Reasoning)
            }
            ResponsesHistory::Bound => {
                // 即使请求包含不可剥离密文（如多代理消息或压缩摘要），仍准备 Replay
                // 以剔除早期跨账号迁移残留的旧推理项，避免当前账号因旧推理拒收。
                let ids = portable_reasoning(&outbound_body);
                if !ids.is_empty() {
                    call_ctx.replay = Some(
                        super::sealed::Replay::prepare(
                            &state.redis,
                            conversation.as_ref(),
                            holder.as_ref(),
                            ids,
                        )
                        .await,
                    );
                }
                Some(tw_dialect::sealed::Sealed::Content)
            }
            ResponsesHistory::Independent => None,
        }
    } else {
        None
    };
    let pin = match (&conversation, sealed) {
        (Some(_), Some(sealed)) => {
            let pin = super::sealed::decide(
                Some(sealed),
                holder.as_ref(),
                routes.iter().map(|r| r.provider_id),
                &mapped_model,
            )
            .map_err(|e| ctx.emit(e))?;
            if let (Some(pin), Some(h)) = (pin, &holder) {
                tracing::info!(
                    request_id = %metadata.request_id,
                    provider = %h.provider_name,
                    ?sealed,
                    ?pin,
                    "Routing to the provider holding the conversation's encrypted history"
                );
            }
            pin
        }
        _ => holder
            .as_ref()
            .map(|h| super::sealed::Pin::First(h.provider_id)),
    };
    let mut route_pin = pin;
    if routes.iter().any(|r| r.upstream.is_chatgpt())
        && let (Some(uid), Some(session)) = (identity.user_id.as_deref(), affinity_scope.as_deref())
    {
        let principal = serde_json::to_string(&(
            uid,
            identity
                .api_key_lineage_id
                .as_ref()
                .or(identity.api_key_id.as_ref()),
        ))
        .expect("string tuple");
        if let Some(turn) = tw_gateway::turn_state::Turn::new(
            surface.dialect,
            &principal,
            session,
            &headers,
            &outbound_body,
        ) {
            let context = super::turn::Context::prepare(&state, turn).await;
            if route_pin.is_none()
                && let Some(provider) = context.provider()
                && routes
                    .iter()
                    .any(|r| r.provider_id == provider && r.upstream.is_chatgpt())
            {
                route_pin = Some(super::sealed::Pin::First(provider));
            }
            call_ctx.turn = Some(context);
        }
    }
    let collect_persistent = persistent && !background && !is_stream;
    let mut outbound_body = outbound_body;
    let mut outbound_raw = Some(outbound_raw);
    if collect_persistent {
        let before = outbound_body.clone();
        outbound_body["stream"] = Value::Bool(true);
        if let Some(raw_bytes) = outbound_raw.as_deref()
            && let tw_gateway::splice::Rewrite::Changed(updated) =
                tw_gateway::splice::rewrite(raw_bytes, &before, &outbound_body)
        {
            outbound_raw = Some(Bytes::from(updated));
        } else {
            outbound_raw = None;
        }
    }
    let outbound = Outbound {
        surface,
        path: path.to_string(),
        body: outbound_body,
        raw_body: outbound_raw,
        stream: is_stream || collect_persistent,
        dialect_headers: dialect_headers(&headers),
        input_estimate,
        redaction: guards.redaction.clone(),
        ledger: ledger.clone(),
        max_output_tokens,
        reasoning,
        adapt_response_mode: arrived.is_some() && !persistent && !background,
        discovery,
    };
    let snapshot = |route: &RouteEntry, sel_record| crate::lifecycle::ChatPostInvokeDeps {
        state: state.clone(),
        guards: guards.clone(),
        request: crate::lifecycle::ChatRequestSnapshot {
            memory: resources::stream_budget(),
            identity: identity.clone(),
            trace_id: metadata.request_id.clone(),
            session_id: session_id.clone(),
            mapped_model: mapped_model.clone(),
            request_for_audit: request_for_audit.clone(),
            cache_fingerprint: cache_fingerprint.clone(),
            request_started_at,
            input_estimate,
            affinity_scope: affinity_scope.clone(),
            conversation: conversation.clone(),
        },
        preflight: crate::lifecycle::ChatPreflightLists {
            limits: preflight.limits.clone(),
        },
        route: crate::lifecycle::ChatPickedRoute {
            provider_id: route.provider_id,
            provider_name: route.provider_name.clone(),
            pinned: pin.is_some_and(|p| p.provider_id() == route.provider_id),
            upstream_model: route.upstream_model.clone(),
            sel_record,
            caps: crate::route_caps::RouteCaps::of(route),
            min_speed: route.upstream.min_speed,
            usage_limits: route.upstream.usage_limits.clone(),
        },
        cache_enabled: surface.caches,
    };

    // How long after it arrived the request may still go out again to
    // upstreams that failed for the moment (see `super::retry`).
    let retry_wait = std::time::Duration::from_secs(state.dynamic_config.retry_wait_secs().await);

    // 登记在途请求以支持跨副本在线中止（Drop 时自动清理本地表与 Redis）。
    let in_flight_guard = state.in_flight.enter(
        metadata.request_id.clone(),
        session_id.clone(),
        mapped_model.clone(),
        None,
        identity.user_id.clone(),
        identity.user_email.clone(),
        Some(state.redis.clone()),
    );
    let abort_switch = in_flight_guard.switch();

    if outbound.stream || background {
        // 选路时优先避开冷却中的提供商。选定后只在交付内容前重试原路由。
        let sel_ctx = build_selection_ctx(
            &state,
            &mapped_model,
            identity.user_id.as_deref(),
            affinity_scope.as_deref(),
            route_pin,
            rule_prefer_providers,
            rule_exclude_providers,
        )
        .await;
        let mut budget = Budget::new(
            arrived.unwrap_or(request_started_at),
            if background || persistent {
                std::time::Duration::ZERO
            } else {
                retry_wait
            },
        );
        if is_stream && surface.dialect != Dialect::Gemini && budget.open() {
            budget.selection = Some(selection);
        }
        let (entry, sel_record, resend) = tokio::select! {
            biased;
            _ = abort_switch.wait() => Err(GatewayError::Aborted),
            result = select_route_for_stream(routes, &sel_ctx, budget, input_estimate) => result,
        }
        .map_err(|e| GatewayErrorResponse::from(ctx.emit(e)))?;
        in_flight_guard.set_provider(&entry.provider_name);

        set_affinity(
            &state.redis,
            identity.user_id.as_deref(),
            &mapped_model,
            affinity_scope.as_deref(),
            sel_ctx.affinity_mode,
            entry,
            sel_ctx.affinity_ttl_secs,
        )
        .await;

        let mut deps = snapshot(entry, sel_record);
        if background && !is_stream {
            if !state.dynamic_config.audit_capture_request_bodies().await {
                deps.request.request_for_audit = Bytes::new();
            }
            return super::background::create(
                deps,
                entry.clone(),
                outbound,
                call_ctx,
                resend,
                in_flight_guard,
            )
            .await
            .map_err(|e| ctx.emit(e).into());
        }
        // HTTP handlers are stamped at ingress. Only a WS turn has a
        // live peer that can send further input before it completes.
        let steering = (persistent
            && arrived.is_none()
            && !background
            && super::response_resources::standard(entry))
        .then(|| super::responses_ws::Steering::new(&state, &guards, caller.clone()));
        call_ctx.steering = steering.as_ref().map(|s| s.channel.clone());
        let reply = call_ctx
            .turn
            .as_ref()
            .filter(|_| {
                is_stream
                    && !background
                    && arrived.is_some()
                    && surface.dialect == Dialect::Responses
                    && entry.upstream.is_chatgpt()
            })
            .map(|t| t.reply.clone());
        let hide_usage = outbound.hides_usage();
        // Started on the stream's first poll — see `build_chat_pump` for
        // why it must not be awaited here — and again for each retry.
        let open: crate::lifecycle::OpenUpstream = {
            let entry = entry.clone();
            let outbound = std::sync::Arc::new(outbound);
            let call_ctx = call_ctx.clone();
            let db = state.db.clone();
            let redis = state.redis.clone();
            let model = entry
                .upstream_model
                .clone()
                .unwrap_or_else(|| mapped_model.clone());
            Box::new(move || {
                let (entry, outbound, call_ctx, db, redis, model) = (
                    entry.clone(),
                    outbound.clone(),
                    call_ctx.clone(),
                    db.clone(),
                    redis.clone(),
                    model.clone(),
                );
                Box::pin(async move {
                    if let Some(t) = &call_ctx.turn {
                        t.reply.record(None);
                    }
                    send(&entry, &outbound, &call_ctx, &db, &redis, &model).await
                })
            })
        };

        // 两阶段降级：请求解析与脱敏已完成，进入长流转发阶段时收缩入站请求体预算；
        // 未开启请求体审计时不再保留原始请求字节，预算直接归 0，开启审计时按 1x 原始字节留存。
        let capture_req = state.dynamic_config.audit_capture_request_bodies().await;
        if !capture_req {
            deps.request.request_for_audit = Bytes::new();
        }
        if let Some(lease) = &body_lease {
            lease.shrink_to(if capture_req {
                deps.request.request_for_audit.len()
            } else {
                0
            });
        }
        let shaper = StreamShaper::new(mapped_model.clone(), &ledger, surface.dialect)
            .hiding_usage(hide_usage)
            .filtering(guards.content.stream(surface.dialect));
        let mut response = launch_stream_pump(
            deps,
            open,
            resend,
            shaper,
            surface.dialect,
            client_sse,
            in_flight_guard,
        );
        if let Some(reply) = reply {
            response = reply.attach(response).await;
        }
        if let Some(steering) = steering {
            response.extensions_mut().insert(steering);
        }
        if background {
            return Ok(super::background::detach(
                response,
                state.clone(),
                &identity,
                entry,
                &mapped_model,
            ));
        }
        let response = if remember_response && super::response_resources::standard(entry) {
            super::response_resources::remember_stream(
                response,
                state.clone(),
                identity.clone(),
                super::response_resources::Binding::new(&mapped_model, entry),
            )
        } else {
            response
        };
        return Ok(if collect_persistent {
            super::native_responses::collect(response)
        } else {
            response
        });
    }

    // Buffered: full failover across healthy candidates.
    let sel_ctx = build_selection_ctx(
        &state,
        &mapped_model,
        identity.user_id.as_deref(),
        affinity_scope.as_deref(),
        route_pin,
        rule_prefer_providers,
        rule_exclude_providers,
    )
    .await;
    // Built before failover so the synchronous error closure can move it
    // in. Error paths capture the request only — nothing succeeded.
    let error_capture = prepare_body_capture(
        &state.dynamic_config,
        &guards.redaction,
        &state.blob_store,
        &metadata.request_id,
        &request_for_audit,
        None,
    )
    .await;
    // A whole answer must be back within the gateway port's request
    // timeout, which started counting before this handler did (auth, the
    // body): past it the client gets an empty 408 and the request no log
    // row. Each attempt is cut a little before it, and a retry starts only
    // when it fits (see `super::retry`).
    let mut budget = Budget::new(arrived.unwrap_or(request_started_at), retry_wait);
    if let Some(arrived) = arrived {
        budget = budget.within(super::retry::hard_deadline(arrived));
    }
    let failover_res = tokio::select! {
        biased;
        _ = abort_switch.wait() => Err(GatewayError::Aborted),
        res = select_route_with_failover(
            routes,
            &outbound,
            &call_ctx,
            &sel_ctx,
            &mapped_model,
            &mut budget,
        ) => res,
    };
    let (entry, completed, answer_ledger, sel_record) = failover_res.map_err(|e| {
        // Every candidate failed — no winning provider to name.
        emit_gateway_error_log(
            &state.audit,
            &metadata.request_id,
            session_id.as_deref(),
            identity.user_id.as_deref(),
            identity.user_email.as_deref(),
            identity.api_key_id.as_deref(),
            identity.api_key_lineage_id.as_deref(),
            identity.ip_address.as_deref(),
            &mapped_model,
            None,
            request_started_at.elapsed().as_millis() as i64,
            &e,
            budget.retries(),
            error_capture,
        );
        GatewayErrorResponse::from(e)
    })?;

    let deps = snapshot(entry, sel_record);
    let result = finish_buffered(&deps, completed, &answer_ledger, surface.dialect).await?;
    if remember_response
        && super::response_resources::standard(entry)
        && let Ok(v) = serde_json::from_slice::<Value>(&result)
        && let Some(id) = v["id"].as_str()
    {
        let binding = super::response_resources::Binding::new(&mapped_model, entry);
        super::response_resources::remember(&state, &identity, &binding, id).await;
    }
    tracing::info!(
        request_id = %metadata.request_id,
        metadata = %metadata.to_json(),
        "Audit log: request completed"
    );

    let mut response = json_response(result);
    if surface.dialect == Dialect::Responses
        && entry.upstream.is_chatgpt()
        && let Some(turn) = &call_ctx.turn
    {
        turn.reply.apply(response.headers_mut());
    }
    response
        .headers_mut()
        .insert("X-Cache", HeaderValue::from_static("MISS"));
    response.headers_mut().insert(
        "X-Metadata-Request-Id",
        request_id_header(&metadata.request_id),
    );
    Ok(response)
}

/// For a background request this runs once, when the provider has a
/// terminal answer. Polling a stored answer never runs the billing hooks.
pub(super) async fn finish_buffered(
    deps: &crate::lifecycle::ChatPostInvokeDeps,
    completed: Completed,
    answer_ledger: &Ledger,
    dialect: Dialect,
) -> Result<Bytes, GatewayError> {
    let state = &deps.state;
    let guards = &deps.guards;
    let req = &deps.request;
    let caller = Caller::of(&req.identity, &req.trace_id, &req.mapped_model);
    let ctx = LogCtx::new(
        &state.audit,
        &req.identity,
        &req.trace_id,
        req.session_id.as_deref(),
        &req.mapped_model,
        req.request_started_at,
    );
    // The answer as the caller will receive it: their values restored,
    // then its text through the content rules that check answers.
    let response_memory = completed.memory.clone();
    let restored = resources::cpu(completed.body.len(), || {
        crate::redaction::restore_body(answer_ledger, &completed.body)
    })
    .await;
    let restored = resources::cpu(restored.len(), || {
        crate::content_filter::whole(
            &guards.content,
            &state.audit,
            &caller,
            &deps.route.provider_name,
            dialect,
            restored,
        )
    })
    .await;

    // Tool calls, on the whole answer before any of it has gone out — in
    // the form the caller would run them. A refusal is the gateway's
    // policy, not the upstream failing, so the route's health counts it as
    // a success; the answer is neither cached nor billed.
    if let Some(e) = resources::cpu(restored.len(), || {
        crate::tool_inspection::check_whole(
            &guards.tools,
            &guards.redaction,
            &state.audit,
            &caller,
            &deps.route.provider_name,
            &restored,
        )
    })
    .await
    {
        finalize_health(state, &deps.route.sel_record, true).await;
        return Err(ctx.emit(e));
    }

    // Cache fill, audit, breaker and budget debit — the same hooks the
    // stream runs in its tail. The cache keeps the placeholder form,
    // unfiltered: the content rules run on the restored text of every hit.
    // The log row gets what the client was shown, its values masked again.
    let completed = Completed {
        logged: guards.content.answer.is_some().then(|| {
            guards
                .redaction
                .mask_for_storage(restored.clone(), answer_ledger)
        }),
        ..completed
    };
    run_buffered_post_invoke(deps, completed).await;

    Ok(resources::retain(
        restored.into(),
        response_memory.unwrap_or_default(),
    ))
}

/// `(prompt, completion)` for billing and limits.
///
/// The prompt count is the whole input — plain, cache read and cache
/// written — which is what OpenAI reports and what most upstreams here
/// reported before. Anthropic's own `input_tokens` excludes the cached
/// part; counting it the same way everywhere keeps one route from
/// looking cheaper than another for the same work.
pub(crate) fn tokens(u: &tw_dialect::usage::Usage) -> (u32, u32) {
    (
        u32::try_from(u.prompt_total()).unwrap_or(u32::MAX),
        u32::try_from(u.output).unwrap_or(u32::MAX),
    )
}

/// What a cache hit counts toward token limits and budgets: the tokens
/// its stored answer records. The store keeps only the input and output
/// totals, so all of the input counts as plain input.
fn cached_tokens(cached: &crate::cache::Cached) -> TokenCounts {
    TokenCounts {
        input: i64::from(cached.prompt_tokens),
        cache_read: 0,
        cache_write: 0,
        cache_write_1h: false,
        output: i64::from(cached.completion_tokens),
    }
}

/// The same usage split the way it is priced: cache reads and writes
/// apart from plain input (see `cost_tracker`).
pub(crate) fn priced(u: &tw_dialect::usage::Usage) -> TokenCounts {
    let n = |x: u64| i64::try_from(x).unwrap_or(i64::MAX);
    TokenCounts {
        input: n(u.input),
        cache_read: n(u.cache_read),
        cache_write: n(u.cache_write),
        cache_write_1h: u.cache_1h,
        output: n(u.output),
    }
}

/// The query a request in `client`'s format is decoded with (see
/// [`GEMINI_SSE`]).
fn internal_query(client: Dialect) -> Option<&'static str> {
    (client == Dialect::Gemini).then_some(GEMINI_SSE)
}

/// The caller's `anthropic-*` headers, to go with a request forwarded in
/// its own format.
fn dialect_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(k, _)| k.as_str().starts_with("anthropic-"))
        .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
        .collect()
}

pub(super) fn json_response(body: impl Into<Bytes>) -> axum::response::Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body.into(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tw_dialect::ir::Effort;

    #[tokio::test(start_paused = true)]
    async fn waiting_for_selection_keeps_sse_alive_then_delivers_one_answer() {
        use futures::StreamExt;
        let start = tokio::time::Instant::now();
        let selection = std::sync::Arc::new(SelectionWait::default());
        let mut budget = Budget::new(
            std::time::Instant::now(),
            std::time::Duration::from_secs(60),
        );
        budget.selection = Some(selection.clone());
        let response = awaiting_route(
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_secs(32)).await;
                assert_eq!(budget.start_pump().elapsed().as_secs(), 2);
                Ok("data: done\n\n".into_response())
            }),
            Dialect::Chat,
            selection,
        )
        .await
        .ok()
        .unwrap();
        let mut stream = response.into_body().into_data_stream();
        for at in [15, 30] {
            assert_eq!(stream.next().await.unwrap().unwrap(), ": keep-alive\n\n");
            assert_eq!(start.elapsed().as_secs(), at);
        }
        assert_eq!(stream.next().await.unwrap().unwrap(), "data: done\n\n");
        assert_eq!(start.elapsed().as_secs(), 32);
        assert!(stream.next().await.is_none());
    }

    #[test]
    fn a_gemini_path_names_the_model_and_whether_to_stream() {
        assert_eq!(
            gemini_target("/v1beta/models/gemini-2.5-pro:streamGenerateContent"),
            Some(("gemini-2.5-pro".into(), true))
        );
        assert_eq!(
            gemini_target("/v1/models/gemini-2.5-flash:generateContent"),
            Some(("gemini-2.5-flash".into(), false))
        );
        // Not a generation: nothing to convert it to.
        assert_eq!(gemini_target("/v1beta/models/g:countTokens"), None);
        assert_eq!(gemini_target("/v1beta/models/:generateContent"), None);
    }

    fn outbound(surface: ClientSurface, path: &str, body: Value, cap: Option<u32>) -> Outbound {
        let redaction = Redaction::new(
            &tw_guard::policy::RedactPolicy {
                mode: tw_guard::policy::Mode::Off,
                ..Default::default()
            },
            &Default::default(),
        );
        let (_, ledger) = redaction.look(b"{}", Shape::Generate(surface.dialect));
        Outbound {
            surface,
            path: path.into(),
            stream: body["stream"] == true,
            body,
            raw_body: None,
            dialect_headers: Vec::new(),
            input_estimate: 0,
            redaction,
            ledger,
            max_output_tokens: cap,
            reasoning: effort::Asked::default(),
            adapt_response_mode: true,
            discovery: ModelDiscovery::default(),
        }
    }

    /// `body` from a `surface` caller, under the reasoning `setting`.
    fn with_setting(surface: ClientSurface, path: &str, body: Value, setting: &str) -> Outbound {
        let setting = effort::ReasoningSetting::parse(setting);
        let reasoning = effort::Asked::of(setting, surface.dialect, &body);
        Outbound {
            reasoning,
            ..outbound(surface, path, body, None)
        }
    }

    fn sent(wire: &Wire) -> Value {
        serde_json::from_slice(&wire.body).unwrap()
    }

    #[tokio::test]
    async fn response_mode_trials_keep_client_framing_and_learn_only_completed_answers() {
        use axum::{Json, Router, routing::post};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attempts = Arc::new(AtomicUsize::new(0));
        let count = attempts.clone();
        let app = Router::new().route("/v1/chat/completions", post(move |Json(body): Json<Value>| {
            count.fetch_add(1, Ordering::Relaxed);
            async move {
                let stream = body["stream"] == true;
                let model = body["model"].as_str().unwrap_or_default();
                if stream != (model == "stream-only") {
                    return (axum::http::StatusCode::BAD_REQUEST, Json(serde_json::json!({
                        "error": {"message": "The requested stream mode is not supported"}
                    }))).into_response();
                }
                if stream {
                    let text = r#"data: {"id":"one","model":"stream-only","choices":[{"index":0,"delta":{"role":"assistant","content":"example"},"finish_reason":null}]}

data: {"id":"one","model":"stream-only","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}

data: [DONE]

"#;
                    return ([(header::CONTENT_TYPE, "text/event-stream")], text).into_response();
                }
                Json(serde_json::json!({"id":"one","model":model,
                    "choices":[{"index":0,"message":{"role":"assistant","content":"example"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}
                })).into_response()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let entry = RouteEntry {
            upstream: Arc::new(crate::proxy::transport::Upstream::new(
                &url,
                vec![],
                crate::proxy::transport::Shape::Standard,
                "test",
            )),
            provider_id: uuid::Uuid::new_v4(),
            route_id: uuid::Uuid::new_v4(),
            provider_name: "test".into(),
            upstream_model: None,
            weight: 1,
            priority: 100,
            label: None,
            rpm_cap: None,
            tpm_cap: None,
            protocol: UpstreamProtocol::OpenAiChat,
            alternates: vec![],
        };
        let db = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let redis = fred::clients::Client::default();
        for (model, client_stream, expected) in [
            ("whole-only", true, 2),
            ("stream-only", false, 4),
            ("whole-only", true, 5),
        ] {
            let request = outbound(
                CHAT,
                "/v1/chat/completions",
                serde_json::json!({
                    "model":model,"stream":client_stream,"messages":[{"role":"user","content":"hello"}]
                }),
                None,
            );
            let (response, wire) = send(&entry, &request, &CallCtx::default(), &db, &redis, model)
                .await
                .unwrap();
            if client_stream {
                let UpstreamReply::Adapted { body, usage, .. } = response else {
                    panic!("expected synthesized SSE")
                };
                let body = String::from_utf8_lossy(&body);
                assert!(body.contains("example"));
                assert!(body.contains("data: [DONE]"));
                assert_eq!(usage.unwrap().output, 2);
            } else {
                let answer = read_whole(response, &wire, model, 0).await.unwrap();
                let body: Value = serde_json::from_slice(&answer.body).unwrap();
                assert_eq!(body["choices"][0]["message"]["content"], "example");
                assert_eq!(answer.usage.output, 2);
            }
            let actual = attempts.load(Ordering::Relaxed);
            assert_eq!(actual, expected);
        }
        server.abort();
    }

    #[test]
    fn the_reasoning_setting_goes_out_on_every_hop_in_its_format() {
        let ask = serde_json::json!({
            "model": "gpt-5", "reasoning_effort": "xhigh",
            "messages": [{"role": "user", "content": "ping"}]
        });
        let outbound = with_setting(CHAT, "/v1/chat/completions", ask.clone(), "max");
        // The caller's request stays as sent: the setting is per hop.
        assert_eq!(outbound.body, ask);
        // As sent, to a Chat upstream.
        let wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap();
        assert_eq!(sent(&wire)["reasoning_effort"], "max");
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "xhigh", "sent": "max", "reason": "setting"}))
        );
        // Converted, to a Responses upstream.
        let wire = outbound
            .address(UpstreamProtocol::OpenAiResponses, "gpt-5", false)
            .unwrap();
        assert_eq!(sent(&wire)["reasoning"]["effort"], "max");

        // Off, for OpenAI's formats: `none`.
        let ask = serde_json::json!({
            "model": "gpt-5", "reasoning": {"effort": "high"}, "input": "ping"
        });
        let outbound = with_setting(RESPONSES, "/v1/responses", ask, "off");
        let wire = outbound
            .address(UpstreamProtocol::OpenAiResponses, "gpt-5", false)
            .unwrap();
        assert_eq!(sent(&wire)["reasoning"]["effort"], "none");

        // A request without reasoning goes out as without the setting.
        let ask = serde_json::json!({"model": "gpt-5", "messages": []});
        let outbound = with_setting(CHAT, "/v1/chat/completions", ask, "max");
        assert!(!outbound.reasoning.any);
        let wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap();
        assert_eq!(wire.effort, None);
        assert!(sent(&wire).get("reasoning_effort").is_none());
    }

    /// `off` on a hop converted for another format: the converted request
    /// says it the way the upstream's format does, and the log says what
    /// it carries.
    #[test]
    fn off_reaches_a_hop_converted_for_another_format() {
        let claude = serde_json::json!({
            "model": "gpt-5", "max_tokens": 2000,
            "thinking": {"type": "adaptive"}, "output_config": {"effort": "high"},
            "messages": [{"role": "user", "content": "ping"}]
        });
        let outbound = with_setting(MESSAGES, "/v1/messages", claude.clone(), "off");
        let wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap();
        assert_eq!(sent(&wire)["reasoning_effort"], "none");
        assert_eq!(wire.written_effort(), Some(WrittenEffort::Off));
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "high", "sent": "none", "reason": "setting"}))
        );
        let wire = outbound
            .address(UpstreamProtocol::OpenAiResponses, "gpt-5", false)
            .unwrap();
        assert_eq!(sent(&wire)["reasoning"]["effort"], "none");
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "high", "sent": "none", "reason": "setting"}))
        );
        // The same format, as before: the switch and the effort taken out.
        let wire = outbound
            .address(UpstreamProtocol::AnthropicMessages, "gpt-5", false)
            .unwrap();
        assert!(sent(&wire).get("thinking").is_none(), "{}", sent(&wire));
        assert!(sent(&wire).get("output_config").is_none());

        // Adaptive with no effort named converts to no effort at all: off
        // still says `none`, with no asked level to say it against.
        let mut adaptive = claude.clone();
        adaptive.as_object_mut().unwrap().remove("output_config");
        let outbound = with_setting(MESSAGES, "/v1/messages", adaptive, "off");
        let wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap();
        assert_eq!(sent(&wire)["reasoning_effort"], "none");
        assert_eq!(wire.effort, None);

        // Gemini 2.5 Flash thinks without a thinking config: a zero budget.
        let outbound = with_setting(MESSAGES, "/v1/messages", claude, "off");
        let wire = outbound
            .address(UpstreamProtocol::GoogleGenerate, "gemini-2.5-flash", false)
            .unwrap();
        assert_eq!(
            sent(&wire)["generationConfig"]["thinkingConfig"],
            serde_json::json!({"thinkingBudget": 0})
        );

        // A Chat caller to Anthropic: no thinking.
        let chat = serde_json::json!({
            "model": "claude-opus-4-6", "reasoning_effort": "high",
            "messages": [{"role": "user", "content": "ping"}]
        });
        let outbound = with_setting(CHAT, "/v1/chat/completions", chat, "off");
        let wire = outbound
            .address(
                UpstreamProtocol::AnthropicMessages,
                "claude-opus-4-6",
                false,
            )
            .unwrap();
        assert!(sent(&wire).get("thinking").is_none(), "{}", sent(&wire));
        assert!(sent(&wire).get("output_config").is_none());
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "high", "sent": null, "reason": "setting"}))
        );

        // No reasoning: nothing turned off, nothing written.
        let plain = serde_json::json!({
            "model": "gpt-5", "max_tokens": 50,
            "messages": [{"role": "user", "content": "ping"}]
        });
        let outbound = with_setting(MESSAGES, "/v1/messages", plain, "off");
        let wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap();
        assert!(sent(&wire).get("reasoning_effort").is_none());
        assert_eq!(wire.effort, None);
    }

    /// A level on a converted hop is written the way the upstream's format
    /// does, and the log says what went out.
    #[test]
    fn a_level_on_a_converted_hop_is_said_as_sent() {
        let claude = serde_json::json!({
            "model": "gpt-5", "max_tokens": 2000,
            "thinking": {"type": "adaptive"}, "output_config": {"effort": "low"},
            "messages": [{"role": "user", "content": "ping"}]
        });
        let outbound = with_setting(MESSAGES, "/v1/messages", claude, "high");
        let wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap();
        assert_eq!(sent(&wire)["reasoning_effort"], "high");
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "low", "sent": "high", "reason": "setting"}))
        );
        let wire = outbound
            .address(UpstreamProtocol::OpenAiResponses, "gpt-5", false)
            .unwrap();
        assert_eq!(sent(&wire)["reasoning"]["effort"], "high");
        let chat = serde_json::json!({
            "model": "claude-opus-4-6", "reasoning_effort": "low",
            "messages": [{"role": "user", "content": "ping"}]
        });
        let outbound = with_setting(CHAT, "/v1/chat/completions", chat, "high");
        let wire = outbound
            .address(
                UpstreamProtocol::AnthropicMessages,
                "claude-opus-4-6",
                false,
            )
            .unwrap();
        assert_eq!(sent(&wire)["output_config"]["effort"], "high");
        assert_eq!(sent(&wire)["thinking"]["type"], "adaptive");
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "low", "sent": "high", "reason": "setting"}))
        );
    }

    /// A converted `none` the upstream refuses goes out again with the
    /// lowest level it named.
    #[test]
    fn a_refused_none_on_a_converted_hop_takes_the_lowest_level() {
        let claude = serde_json::json!({
            "model": "gpt-5", "max_tokens": 2000,
            "thinking": {"type": "adaptive"}, "output_config": {"effort": "high"},
            "messages": [{"role": "user", "content": "ping"}]
        });
        let outbound = with_setting(MESSAGES, "/v1/messages", claude, "off");
        let mut wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap();
        let refused = GatewayError::ProviderHttpError {
            status: 400,
            message: "relay: Unsupported value: 'none' is not supported with this model for reasoning_effort. Supported values are: 'minimal', 'low', 'medium', and 'high'.".into(),
            retry_after: None,
        };
        let sent_effort = wire.written_effort().unwrap();
        let fix = effort::rejection(&refused, "relay", sent_effort).unwrap();
        assert_eq!(fix, EffortFix::Use(Effort::Minimal));
        assert!(wire.fix_effort(fix, sent_effort, Reason::Rejected));
        assert_eq!(sent(&wire)["reasoning_effort"], "minimal");
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "none", "sent": "minimal", "reason": "rejected"}))
        );
    }

    #[test]
    fn a_refused_effort_is_sent_again_as_the_upstream_says() {
        let ask = serde_json::json!({
            "model": "gpt-5", "reasoning_effort": "xhigh",
            "messages": [{"role": "user", "content": "ping"}]
        });
        let outbound = with_setting(CHAT, "/v1/chat/completions", ask, "");
        let mut wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap();
        assert_eq!(wire.effort, None);
        let xhigh = WrittenEffort::Level(Effort::XHigh);
        assert_eq!(wire.written_effort(), Some(xhigh));

        assert!(wire.fix_effort(EffortFix::Use(Effort::High), xhigh, Reason::Rejected));
        assert_eq!(sent(&wire)["reasoning_effort"], "high");
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "xhigh", "sent": "high", "reason": "rejected"}))
        );
        // Left out: the model's default.
        assert!(wire.fix_effort(EffortFix::Drop, xhigh, Reason::Rejected));
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "xhigh", "sent": null, "reason": "rejected"}))
        );
        // Nothing left to change.
        assert!(!wire.fix_effort(EffortFix::Drop, xhigh, Reason::Rejected));
    }

    #[test]
    fn a_level_refused_before_goes_out_as_what_worked() {
        let ask = serde_json::json!({
            "model": "gpt-5", "reasoning_effort": "xhigh",
            "messages": [{"role": "user", "content": "ping"}]
        });
        let outbound = with_setting(CHAT, "/v1/chat/completions", ask, "");
        let xhigh = WrittenEffort::Level(Effort::XHigh);
        let mut memory = effort::Memory::default();
        memory.note(xhigh, EffortFix::Use(Effort::High), effort::now());
        let wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap()
            .remembered(&memory);
        assert_eq!(sent(&wire)["reasoning_effort"], "high");
        assert!(wire.remembered);
        assert_eq!(wire.pre, Some(xhigh));
        assert_eq!(
            wire.effort.map(|c| c.detail()),
            Some(serde_json::json!({"asked": "xhigh", "sent": "high", "reason": "remembered"}))
        );
        // Another level: as sent.
        let mut other = effort::Memory::default();
        other.note(
            WrittenEffort::Level(Effort::Max),
            EffortFix::Drop,
            effort::now(),
        );
        let wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", false)
            .unwrap()
            .remembered(&other);
        assert_eq!(wire.written_effort(), Some(xhigh));
        assert!(!wire.remembered);
        assert_eq!(wire.effort, None);
    }

    /// The body a Chat caller's request goes out with to a Chat upstream,
    /// under a model cap of `cap`.
    fn sent_to_chat(ask: Value, cap: u32, official: bool) -> Value {
        let outbound = outbound(CHAT, "/v1/chat/completions", ask, Some(cap));
        let wire = outbound
            .address(UpstreamProtocol::OpenAiChat, "gpt-5", official)
            .unwrap_or_else(|e| panic!("{e:?}"));
        serde_json::from_slice(&wire.body).unwrap()
    }

    #[test]
    fn a_chat_request_without_a_limit_gets_the_field_its_endpoint_reads() {
        let ask = serde_json::json!({
            "model": "gpt-5",
            "messages": [{"role": "user", "content": "ping"}]
        });
        // OpenAI's own endpoint: its reasoning models refuse `max_tokens`.
        let sent = sent_to_chat(ask.clone(), 4096, true);
        assert_eq!(sent["max_completion_tokens"], 4096, "{sent}");
        assert!(sent.get("max_tokens").is_none(), "{sent}");
        // Anywhere else: compatible servers mostly read only `max_tokens`.
        let sent = sent_to_chat(ask, 4096, false);
        assert_eq!(sent["max_tokens"], 4096, "{sent}");
        assert!(sent.get("max_completion_tokens").is_none(), "{sent}");
    }

    /// A Responses request that continues a conversation kept on OpenAI's
    /// servers, or carries a compaction only OpenAI can read, cannot be
    /// converted — and is forwarded as sent to an upstream that speaks
    /// Responses.
    #[test]
    fn a_request_the_conversion_cannot_read_still_goes_out_in_its_own_format() {
        let ask = serde_json::json!({
            "model": "gpt-5.5",
            "stream": true,
            "previous_response_id": "resp_1",
            "input": [
                {"type": "compaction", "encrypted_content": "gAAAAABo"},
                {"type": "message", "role": "user", "content": "next"}
            ]
        });
        let out = outbound(RESPONSES, "/v1/responses", ask.clone(), None);
        let wire = out
            .address(UpstreamProtocol::OpenAiResponses, "gpt-5.5", true)
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert!(wire.convert.is_none());
        let sent: Value = serde_json::from_slice(&wire.body).unwrap();
        assert_eq!(sent, ask);
        assert!(wire.collect.stream && wire.collect.model == "gpt-5.5");

        match out.address(UpstreamProtocol::OpenAiChat, "gpt-5.5", true) {
            Err(GatewayError::TransformError(_)) => {}
            Err(e) => panic!("{e:?}"),
            Ok(_) => panic!("converted a request that points at OpenAI's servers"),
        }
    }

    /// Codex's compaction forwarded to OpenAI comes back as OpenAI's own
    /// compaction item. Assembled for the audit row as if converted, it
    /// would read as a compaction that wrote no summary and failed.
    #[test]
    fn a_forwarded_compaction_is_assembled_as_the_upstreams_answer() {
        let ask = serde_json::json!({
            "model": "gpt-5.5",
            "stream": true,
            "input": [
                {"type": "message", "role": "user", "content": "fix the test"},
                {"type": "compaction_trigger"}
            ]
        });
        let out = outbound(RESPONSES, "/v1/responses", ask.clone(), None);
        let forwarded = out
            .address(UpstreamProtocol::OpenAiResponses, "gpt-5.5", true)
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert!(!forwarded.collect.is_compaction());
        let sent: Value = serde_json::from_slice(&forwarded.body).unwrap();
        assert_eq!(sent, ask);

        // Converted, the upstream's summary is what Codex gets back.
        let converted = out
            .address(UpstreamProtocol::OpenAiChat, "gpt-5.5", true)
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert!(converted.convert.as_ref().unwrap().is_compaction());
    }

    /// A Chat upstream that writes a tool call into its text: a converted
    /// answer carries it as a structured call, a forwarded one is assembled
    /// as the caller received it — text.
    #[test]
    fn a_tool_call_written_into_text_is_assembled_as_the_caller_received_it() {
        const STREAM: &str = concat!(
            "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,",
            "\"delta\":{\"role\":\"assistant\",\"content\":\"<tool_call>{\\\"name\\\": \\\"ls\\\", ",
            "\\\"arguments\\\": {\\\"path\\\": \\\"/\\\"}}</tool_call>\"}}]}\n\n",
            "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,",
            "\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let tools = serde_json::json!([{
            "type": "function",
            "function": {"name": "ls", "parameters": {"type": "object"}}
        }]);
        let assemble = |session: &Session| -> Value {
            let mut c = session.collector();
            c.process(STREAM.as_bytes());
            serde_json::from_slice(&c.finish().unwrap()).unwrap()
        };

        let ask = serde_json::json!({
            "model": "m", "stream": true, "tools": tools,
            "messages": [{"role": "user", "content": "list /"}]
        });
        let forwarded = outbound(CHAT, "/v1/chat/completions", ask, None)
            .address(UpstreamProtocol::OpenAiChat, "m", false)
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert!(forwarded.convert.is_none());
        let message = &assemble(&forwarded.collect)["choices"][0]["message"];
        assert!(
            message["content"].as_str().unwrap().contains("<tool_call>"),
            "{message}"
        );
        assert!(message.get("tool_calls").is_none(), "{message}");

        let ask = serde_json::json!({
            "model": "m", "stream": true, "max_tokens": 100,
            "tools": [{"name": "ls", "input_schema": {"type": "object"}}],
            "messages": [{"role": "user", "content": "list /"}]
        });
        let converted = outbound(MESSAGES, "/v1/messages", ask, None)
            .address(UpstreamProtocol::OpenAiChat, "m", false)
            .unwrap_or_else(|e| panic!("{e:?}"));
        let content = &assemble(converted.convert.as_ref().unwrap())["content"];
        assert!(
            content
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["type"] == "tool_use" && b["name"] == "ls"),
            "{content}"
        );
    }

    /// Only breakpoints the conversion added may be taken out when an
    /// upstream refuses them; the caller's own are its decision.
    #[test]
    fn only_breakpoints_the_conversion_added_count_as_added() {
        let chat = outbound(
            CHAT,
            "/v1/chat/completions",
            serde_json::json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]}),
            None,
        );
        let mut wire = chat
            .address(
                UpstreamProtocol::AnthropicMessages,
                "claude-sonnet-4-5",
                true,
            )
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert!(wire.auto_cache);
        assert!(wire.drop_added_marks());
        let body = String::from_utf8(wire.body.clone()).unwrap();
        assert!(
            !body.contains("cache_control") && body.contains("hi"),
            "{body}"
        );

        let claude_code = outbound(
            MESSAGES,
            "/v1/messages",
            serde_json::json!({
                "model": "m", "max_tokens": 16,
                "system": [{"type": "text", "text": "rules", "cache_control": {"type": "ephemeral"}}],
                "messages": [{"role": "user", "content": "hi"}]
            }),
            None,
        );
        let mut wire = claude_code
            .address(
                UpstreamProtocol::BedrockNative,
                "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
                true,
            )
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert!(String::from_utf8_lossy(&wire.body).contains("cachePoint"));
        assert!(!wire.auto_cache);
        assert!(!wire.drop_added_marks());
    }

    #[test]
    fn both_chat_limits_are_held_to_the_cap() {
        // An upstream that reads only `max_tokens` would otherwise go
        // uncapped; the smaller one the caller wrote is kept.
        let ask = serde_json::json!({
            "model": "gpt-5",
            "max_tokens": 99_999,
            "max_completion_tokens": 100,
            "messages": [{"role": "user", "content": "ping"}]
        });
        for official in [true, false] {
            let sent = sent_to_chat(ask.clone(), 4096, official);
            assert_eq!(sent["max_tokens"], 4096, "{sent}");
            assert_eq!(sent["max_completion_tokens"], 100, "{sent}");
        }
    }

    #[test]
    fn cross_dialect_conversion_respects_pricing_table_capabilities() {
        let sample = br#"{
            "test-no-sampling": {
                "input_cost_per_token": 1e-6,
                "output_cost_per_token": 2e-6,
                "supports_sampling_params": false
            },
            "test-no-cache": {
                "input_cost_per_token": 1e-6,
                "output_cost_per_token": 2e-6,
                "supports_prompt_caching": false
            }
        }"#;
        crate::proxy::model_discovery::with_test_price_book(sample, || {
            // 价目表声明 `supports_sampling_params: false` 时，跨方言转换应自动剥离采样参数。
            let chat = outbound(
                CHAT,
                "/v1/chat/completions",
                serde_json::json!({
                    "model": "m",
                    "temperature": 0.7,
                    "top_p": 0.9,
                    "messages": [{"role": "user", "content": "hi"}]
                }),
                None,
            );
            let wire = chat
                .address(
                    UpstreamProtocol::AnthropicMessages,
                    "test-no-sampling",
                    true,
                )
                .unwrap_or_else(|e| panic!("{e:?}"));
            let sent: Value = serde_json::from_slice(&wire.body).unwrap();
            assert!(sent.get("temperature").is_none(), "{sent}");
            assert!(sent.get("top_p").is_none(), "{sent}");

            // 价目表声明 `supports_prompt_caching: false` 时，不自动注入缓存断点。
            let no_cache_wire = chat
                .address(UpstreamProtocol::AnthropicMessages, "test-no-cache", true)
                .unwrap_or_else(|e| panic!("{e:?}"));
            let no_cache_body = String::from_utf8(no_cache_wire.body).unwrap();
            assert!(!no_cache_wire.auto_cache);
            assert!(!no_cache_body.contains("cache_control"), "{no_cache_body}");
        });
    }

    #[test]
    fn passthrough_splice_preserves_client_key_order_on_model_rewrite() {
        let raw = br#"{"zeta":1,"model":"claude-sonnet","tools":[{"name":"Read","input_schema":{"type":"object","properties":{"z_path":{"type":"string"},"a_line":{"type":"number"}}}}],"messages":[{"role":"user","content":"hi"}]}"#;
        let parsed: Value = serde_json::from_slice(raw).unwrap();
        let mut out = outbound(MESSAGES, "/v1/messages", parsed, None);
        out.raw_body = Some(Bytes::from_static(raw));
        let wire = out
            .address(
                UpstreamProtocol::AnthropicMessages,
                "claude-sonnet-4-6",
                true,
            )
            .unwrap();
        let text = String::from_utf8(wire.body).unwrap();
        assert_eq!(
            text,
            r#"{"zeta":1,"model":"claude-sonnet-4-6","tools":[{"name":"Read","input_schema":{"type":"object","properties":{"z_path":{"type":"string"},"a_line":{"type":"number"}}}}],"messages":[{"role":"user","content":"hi"}]}"#
        );
    }

    #[test]
    fn converted_responses_injects_stable_prompt_cache_key_and_respects_refusal_cooldown() {
        let out = outbound(
            MESSAGES,
            "/v1/messages",
            serde_json::json!({
                "model": "gpt-5.4",
                "max_tokens": 64,
                "messages": [{"role": "user", "content": "hi"}]
            }),
            None,
        );
        let upstream = super::super::transport::Upstream::new(
            "https://relay.example.com/v1",
            Vec::new(),
            super::super::transport::Shape::Standard,
            "relay",
        );
        let call_ctx = CallCtx {
            client_prompt_cache_key: Some("tws-0123456789abcdef0123456789abcdef".into()),
            ..Default::default()
        };

        let wire = out
            .address(UpstreamProtocol::OpenAiResponses, "gpt-5.4", false)
            .unwrap()
            .for_upstream(&upstream, "gpt-5.4", &call_ctx);
        assert!(wire.auto_cache_key);
        let v: Value = serde_json::from_slice(&wire.body).unwrap();
        assert_eq!(
            v["prompt_cache_key"],
            "tws-0123456789abcdef0123456789abcdef"
        );

        // 模拟上游拒收后记入冷却期：下一轮提前剥离 prompt_cache_key
        upstream.cache_marks.note_cache_key("gpt-5.4");
        let wire2 = out
            .address(UpstreamProtocol::OpenAiResponses, "gpt-5.4", false)
            .unwrap()
            .for_upstream(&upstream, "gpt-5.4", &call_ctx);
        assert!(!wire2.auto_cache_key);
        let v2: Value = serde_json::from_slice(&wire2.body).unwrap();
        assert!(v2.get("prompt_cache_key").is_none(), "{v2}");
    }

    #[test]
    fn with_body_syncs_raw_body_for_sealed_history_stripping() {
        let raw = br#"{"instructions":"keep","tools":[{"name":"T","parameters":{"z":1,"a":2}}],"model":"gpt-5.4","input":[{"role":"user","content":"hi"},{"type":"reasoning","encrypted_content":"gAAAAABold","summary":[]},{"role":"assistant","content":[{"type":"output_text","text":"ok"}]}]}"#;
        let parsed: Value = serde_json::from_slice(raw).unwrap();
        let mut out = outbound(RESPONSES, "/v1/responses", parsed.clone(), None);
        out.raw_body = Some(Bytes::from_static(raw));

        let mut cleaned = parsed;
        cleaned["input"]
            .as_array_mut()
            .unwrap()
            .retain(|item| item.get("type").and_then(Value::as_str) != Some("reasoning"));

        let filtered = out.with_body(cleaned);
        let wire = filtered
            .address(UpstreamProtocol::OpenAiResponses, "gpt-5.4-upstream", true)
            .unwrap();
        let text = String::from_utf8(wire.body).unwrap();
        assert!(!text.contains("gAAAAABold"), "{text}");
        // 未改动的静态前缀（tools 参数 z 在 a 之前）仍保持客户端原序
        assert!(
            text.contains(r#""parameters":{"z":1,"a":2}"#),
            "静态前缀键序应零变动: {text}"
        );
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["model"], "gpt-5.4-upstream");
        assert_eq!(v["input"].as_array().unwrap().len(), 2);
    }
}
