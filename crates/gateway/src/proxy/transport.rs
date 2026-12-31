//! Sending a request upstream.
//!
//! What arrives here is already the bytes the upstream is meant to see —
//! either the caller's own body forwarded as-is, or one `tw-dialect`
//! converted. Everything vendor-specific lives in [`Shape`]: how the URL
//! is spelled and, for Bedrock, what gets signed.
//!
//! Bedrock 签名后不能修改正文；ChatGPT 仅在出站时压缩，不影响明文采集。

use std::sync::Arc;
use std::time::Duration;

pub use crate::bedrock::sigv4::{Credential, Signer};
use crate::call_ctx::CallCtx;
use crate::chatgpt_account::Account;
use crate::error::GatewayError;
use crate::oauth_account::OAuthAccount;

/// 上游建连超时：TCP/TLS 握手超过 10 秒直接失败，避免阻塞路由切换。
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// 上游单次读取空闲超时：只要上游持续吐字每次读到字节都会自动重置，
/// 一旦上游僵死超过 300 秒无任何数据立即断开释放连接。
const UPSTREAM_READ_TIMEOUT: Duration = Duration::from_secs(300);

/// 普通流式/非流式请求的绝对总时长上限（1 小时）：
/// 既不会像旧版 300 秒总超时那样腰斩正在正常输出的长推理流，
/// 又能在多租户环境下防住恶意/异常上游靠慢速心跳无限占住连接（Slowloris）。
/// 持久会话（`ctx.persistent`）仍由 `PERSISTENT_TIMEOUT` 覆写为 24h+300s。
const MAX_STREAM_TIMEOUT: Duration = Duration::from_secs(3600);

/// 所有上游调用共用的 HTTP 客户端。
///
/// 采用分层超时而非 300 秒整包总超时：
/// - `connect_timeout(10s)`：限制建连；
/// - `read_timeout(300s)`：限制每次底层读空闲间隔，防僵死连接占槽位；
/// - `timeout(3600s)`：防慢速心跳无限占连接的兜底总上限；
/// - 非流式请求与首响等待另由路由层的 `gateway.request_timeout_secs` 硬截止控制；
/// - 流式传输期间由 `lifecycle` 层的 `STREAM_IDLE_TIMEOUT` 与 `min_speed` 双重兜底。
///
/// 禁用重定向，防止被篡改的 `base_url` 返回 `302` 将网关流量导向云元数据服务。
pub fn client() -> reqwest::Client {
    client_builder()
        .build()
        .expect("reqwest client builder cannot fail on stable inputs")
}

fn chatgpt_builder() -> reqwest::ClientBuilder {
    client_builder()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .http2_keep_alive_interval(Duration::from_secs(15))
        .http2_keep_alive_timeout(Duration::from_secs(15))
        .http2_keep_alive_while_idle(true)
}

pub fn chatgpt_proxy_client(
    proxy: &str,
    config: &tw_config::Config,
) -> Result<reqwest::Client, GatewayError> {
    let provider = tw_config::Provider {
        proxy: proxy.into(),
        ..Default::default()
    };
    tw_gateway::with_provider_proxy(chatgpt_builder(), config, &provider)
        .map_err(|_| GatewayError::ProviderError("The ChatGPT proxy is unavailable".into()))?
        .build()
        .map_err(transport_error)
}

fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .dns_resolver(think_watch_common::validation::safe_dns_resolver())
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
        .read_timeout(UPSTREAM_READ_TIMEOUT)
        .timeout(MAX_STREAM_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
}

/// Build an enterprise client with Core's named or built-in proxy settings.
pub fn provider_client(
    proxy: &str,
    config: &tw_config::Config,
) -> Result<reqwest::Client, GatewayError> {
    let provider = tw_config::Provider {
        proxy: proxy.into(),
        ..Default::default()
    };
    tw_gateway::with_provider_proxy(client_builder(), config, &provider)
        .map_err(|_| GatewayError::ProviderError("The provider proxy is unavailable".into()))?
        .build()
        .map_err(transport_error)
}

/// Build the same upstream transport using a proxy saved in the console.
pub fn managed_provider_client(proxy: reqwest::Proxy) -> Result<reqwest::Client, reqwest::Error> {
    client_builder().no_proxy().proxy(proxy).build()
}

/// How one upstream spells its URLs.
pub enum Shape {
    /// `base_url` + the path the dialect produced.
    Standard,
    Chatgpt(Arc<Account>),
    /// `{base}/openai/deployments/{deployment}/chat/completions?api-version=…`
    ///
    /// Azure addresses a model by deployment name in the URL; there is no
    /// model field it reads from the body.
    Azure {
        api_version: String,
    },
    /// `https://bedrock-runtime.{region}.amazonaws.com` + the path,
    /// SigV4-signed unless the provider sends a Bedrock API key.
    ///
    /// The provider row keeps the region in `base_url`. The dialect
    /// already wrote `/model/{id}/converse[-stream]` into the path.
    Bedrock {
        signer: Arc<Signer>,
    },
}

/// One upstream, ready to be sent to.
pub struct Upstream {
    pub client: reqwest::Client,
    /// 配置代理且 `on_proxy_fail = direct` 时持有的直连客户端。
    pub direct_client: Option<reqwest::Client>,
    /// Trailing slashes trimmed on construction — a pasted URL often
    /// carries one, and `https://host//v1/…` is a bare 404.
    pub base_url: String,
    /// Header templates from the provider row, `{{…}}` unresolved.
    pub headers: Vec<(String, String)>,
    pub shape: Shape,
    pub quota: Option<crate::provider_quota::Gate>,
    /// 通用自定义 OAuth 上游的分布式凭据句柄（与静态 API Key 互斥）。
    pub oauth: Option<Arc<OAuthAccount>>,
    /// Names the upstream in error messages.
    pub label: String,
    pub forward_client_identity: bool,
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    /// 跨协议转换时是否恢复客户端原始请求中的 `prompt_cache_key`。
    pub use_client_prompt_cache_key: bool,
    /// 提供商级默认思考历史格式（模型级 Profile 可覆盖）。
    pub reasoning_history: tw_config::ReasoningHistory,
    /// 允许跨兼容上游共享加密/签名思考历史的分组标识。
    pub reasoning_history_group: Option<String>,
    /// 代理不可达时的策略（默认失败拒绝，或切换直连）。
    pub on_proxy_fail: tw_config::OnProxyFail,
    pub max_concurrent: Option<u32>,
    pub usage_limits: Arc<[tw_config::KeyLimit]>,
    /// The models this upstream refused the cache breakpoints a
    /// conversion adds for (see `proxy::cache_marks`).
    pub(crate) cache_marks: crate::proxy::cache_marks::Refused,
    pub(crate) history: tw_gateway::history_memory::Cache,
    pub(crate) response_modes: tw_gateway::stream_mode::Cache,
    pub(crate) model_metadata: super::model_discovery::MetadataCache,
    /// The slowest generation a stream from this upstream may keep up
    /// (see `proxy::min_speed`). `None` ⇒ not measured.
    pub min_speed: Option<crate::proxy::min_speed::MinSpeed>,
}

// The HTTP client timeout covers the *entire* stream. Retain the usual
// connect and inter-frame idle limits, with room for final usage after 24h.
pub(super) const PERSISTENT_TIMEOUT: Duration = Duration::from_secs(24 * 3600 + 300);

impl Upstream {
    pub fn new(base_url: &str, headers: Vec<(String, String)>, shape: Shape, label: &str) -> Self {
        Self {
            client: if matches!(&shape, Shape::Chatgpt(_)) {
                chatgpt_builder().build().expect("static client settings")
            } else {
                client()
            },
            direct_client: None,
            base_url: base_url.trim_end_matches('/').to_string(),
            headers,
            shape,
            quota: None,
            oauth: None,
            label: label.to_string(),
            forward_client_identity: false,
            extra_body: Default::default(),
            use_client_prompt_cache_key: false,
            reasoning_history: tw_config::ReasoningHistory::Auto,
            reasoning_history_group: None,
            on_proxy_fail: tw_config::OnProxyFail::Fail,
            max_concurrent: None,
            usage_limits: Arc::from([]),
            cache_marks: Default::default(),
            history: Default::default(),
            response_modes: Default::default(),
            model_metadata: Default::default(),
            min_speed: None,
        }
    }

    /// The same upstream, with streams cut below `min_speed`.
    pub fn with_min_speed(mut self, min_speed: Option<crate::proxy::min_speed::MinSpeed>) -> Self {
        self.min_speed = min_speed;
        self
    }

    /// Is this the vendor's own endpoint rather than a relay?
    ///
    /// The conversion layer needs to know: official endpoints are
    /// stricter about parameters (Anthropic's no longer accepts sampling
    /// knobs beyond `temperature`, OpenAI's reasoning models only take
    /// `max_completion_tokens`), while relays are usually lenient.
    pub(crate) fn is_chatgpt(&self) -> bool {
        matches!(self.shape, Shape::Chatgpt(_))
    }

    pub fn is_official(&self) -> bool {
        match &self.shape {
            Shape::Chatgpt(_) | Shape::Bedrock { .. } | Shape::Azure { .. } => true,
            Shape::Standard => tw_dialect::official::is_official_host(&self.base_url),
        }
    }

    /// Non-generation operations use the provider's credential and proxy
    /// policy, but never merge generation parameters into a multipart body.
    pub(super) async fn resource(
        &self,
        method: reqwest::Method,
        path: &str,
        upload: Option<(&str, bytes::Bytes)>,
        ctx: &CallCtx,
    ) -> Result<reqwest::Response, GatewayError> {
        self.resource_request(method, path, upload, ctx, None).await
    }

    pub(super) async fn resource_request(
        &self,
        method: reqwest::Method,
        path: &str,
        upload: Option<(&str, bytes::Bytes)>,
        ctx: &CallCtx,
        websocket_key: Option<&str>,
    ) -> Result<reqwest::Response, GatewayError> {
        if !matches!(self.shape, Shape::Standard) {
            return Err(super::response_resources::missing());
        }
        let url = self.url(&[], path, None);
        let send = |client: &reqwest::Client, auth: &[(String, String)]| {
            let mut req = client.request(method.clone(), &url);
            for (name, value) in &self.headers {
                if (!auth.is_empty() && name.eq_ignore_ascii_case("authorization"))
                    || name.eq_ignore_ascii_case("content-type")
                {
                    continue;
                }
                req = req.header(
                    name,
                    crate::call_ctx::substitute_template(value, &ctx.attrs),
                );
            }
            for (name, value) in auth {
                req = req.header(name, value);
            }
            if let Some(trace) = &ctx.trace_id {
                req = req.header("x-trace-id", trace);
            }
            if let Some(key) = websocket_key {
                // 持久 Responses WebSocket 升级握手：按 egress 白名单透传会话头、Codex 协议头与
                // OpenAI-Beta 协议头，保持粘性路由与提示缓存命中，同时剔除逐跳头与客户端指纹头
                let configured = |name: &str| {
                    self.headers
                        .iter()
                        .chain(auth.iter())
                        .any(|(k, _)| k.eq_ignore_ascii_case(name))
                };
                let hop = tw_gateway::egress::Hop {
                    protocol: Some(tw_config::Protocol::OpenaiResponses),
                    translated: false,
                    client_identity: self.forward_client_identity,
                    harness_to_deepseek: false,
                    harness_elsewhere: false,
                    thinkwatch_upstream: false,
                };
                let mut sent_session = false;
                for (name, value) in &ctx.client_headers {
                    let lower = name.as_str().to_ascii_lowercase();
                    if matches!(
                        lower.as_str(),
                        "connection" | "upgrade" | "host" | "content-type" | "accept"
                    ) || lower.starts_with("sec-websocket-")
                    {
                        continue;
                    }
                    let allowed = tw_gateway::egress::takes_from_client(&hop, name.as_str())
                        || lower == "openai-beta";
                    if allowed && !configured(name.as_str()) {
                        if matches!(lower.as_str(), "session-id" | "session_id") {
                            sent_session = true;
                        }
                        req = req.header(name, value);
                    }
                }
                if !sent_session
                    && !configured("session-id")
                    && let Some(sid) = ctx.client_prompt_cache_key.as_deref()
                {
                    req = req.header("session-id", sid);
                }
                req = req
                    .version(reqwest::Version::HTTP_11)
                    .header("connection", "Upgrade")
                    .header("upgrade", "websocket")
                    .header("sec-websocket-version", "13")
                    .header("sec-websocket-key", key)
                    .timeout(Duration::from_secs(10));
            }
            if let Some((content_type, body)) = &upload {
                req = req.header("content-type", *content_type).body(body.clone());
            }
            req.send()
        };
        let mut auth = match &self.oauth {
            Some(oauth) => oauth.headers(&self.client, None).await?,
            None => vec![],
        };
        for attempt in 0..2 {
            if let Some(gate) = &self.quota {
                gate.check().await?;
            }
            let sent = std::time::Instant::now();
            let response = match send(&self.client, &auth).await {
                Err(e)
                    if e.is_connect()
                        && self.on_proxy_fail == tw_config::OnProxyFail::Direct
                        && self.direct_client.is_some() =>
                {
                    if let Some(gate) = &self.quota {
                        gate.check().await?;
                    }
                    send(self.direct_client.as_ref().unwrap(), &auth).await
                }
                other => other,
            }
            .map_err(transport_error)?;
            if attempt == 0
                && response.status() == reqwest::StatusCode::UNAUTHORIZED
                && let Some(oauth) = &self.oauth
            {
                let fresh = oauth.headers_after_401(&self.client, &auth, sent).await?;
                if fresh != auth {
                    auth = fresh;
                    continue;
                }
            }
            if websocket_key.is_some() {
                return Ok(response);
            }
            return inspect_status(response, &self.label, self.quota.as_ref())
                .await
                .map_err(|e| e.error);
        }
        unreachable!()
    }

    /// Send `body` to `path`, and turn a non-2xx answer into an error.
    pub async fn send(
        &self,
        body: Vec<u8>,
        path: &str,
        query: Option<&str>,
        dialect: tw_dialect::ir::Dialect,
        extra: &[(String, String)],
        ctx: &CallCtx,
    ) -> Result<reqwest::Response, GatewayError> {
        self.send_with_refusal(body, path, query, dialect, extra, ctx)
            .await
            .map_err(|refusal| refusal.error)
    }

    pub(super) fn generation_body(
        &self,
        body: Vec<u8>,
        dialect: tw_dialect::ir::Dialect,
        ctx: &CallCtx,
    ) -> bytes::Bytes {
        let body = bytes::Bytes::from(body);
        let body = if self.forward_client_identity {
            body
        } else {
            tw_gateway::egress::strip_body_identity(dialect, &body).unwrap_or(body)
        };
        let cache_key = self
            .use_client_prompt_cache_key
            .then_some(ctx.client_prompt_cache_key.as_deref())
            .flatten();
        tw_gateway::forward::apply_extra_body_fields(&body, cache_key, &self.extra_body)
    }

    pub(crate) async fn send_with_refusal(
        &self,
        body: Vec<u8>,
        path: &str,
        query: Option<&str>,
        dialect: tw_dialect::ir::Dialect,
        extra: &[(String, String)],
        ctx: &CallCtx,
    ) -> Result<reqwest::Response, Refusal> {
        // Also covers protocol repairs, stream resends and console model probes.
        if let Shape::Chatgpt(account) = &self.shape {
            return self.send_chatgpt(account, body, path, dialect, ctx).await;
        }
        let body = self.generation_body(body, dialect, ctx);
        let payload: Vec<u8> = body.into();

        // 若绑定了自定义 OAuth 凭据，动态注入 Bearer 令牌并在 401 时串行刷新重试一次
        if let Some(oauth) = &self.oauth {
            let oauth_headers = oauth.headers(&self.client, None).await?;
            let sent_at = std::time::Instant::now();
            let mut merged_extra = extra.to_vec();
            merged_extra.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            merged_extra.extend(oauth_headers.clone());
            let mut resp = self
                .send_with_proxy_policy(
                    payload.clone(),
                    path,
                    query,
                    dialect,
                    &merged_extra,
                    ctx,
                    true,
                )
                .await?;
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
                let fresh = oauth
                    .headers_after_401(&self.client, &oauth_headers, sent_at)
                    .await?;
                if fresh != oauth_headers {
                    drop(resp);
                    let mut retry_extra = extra.to_vec();
                    retry_extra.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                    retry_extra.extend(fresh);
                    resp = self
                        .send_with_proxy_policy(
                            payload,
                            path,
                            query,
                            dialect,
                            &retry_extra,
                            ctx,
                            true,
                        )
                        .await?;
                }
            }
            return inspect_status(resp, &self.label, self.quota.as_ref()).await;
        }

        let resp = self
            .send_with_proxy_policy(payload, path, query, dialect, extra, ctx, false)
            .await?;
        inspect_status(resp, &self.label, self.quota.as_ref()).await
    }

    /// 按 `on_proxy_fail` 策略发送 HTTP 请求：仅当代理建连阶段失败且配置了 `direct` 时切换直连重发一次。
    #[allow(clippy::too_many_arguments)]
    async fn send_with_proxy_policy(
        &self,
        body: Vec<u8>,
        path: &str,
        query: Option<&str>,
        dialect: tw_dialect::ir::Dialect,
        extra: &[(String, String)],
        ctx: &CallCtx,
        skip_static_auth: bool,
    ) -> Result<reqwest::Response, Refusal> {
        let primary = self
            .request_with_client(
                &self.client,
                body.clone(),
                path,
                query,
                dialect,
                extra,
                ctx,
                skip_static_auth,
            )
            .await?
            .send()
            .await;
        match primary {
            Ok(resp) => Ok(resp),
            Err(error)
                if self.on_proxy_fail == tw_config::OnProxyFail::Direct
                    && error.is_connect()
                    && self.direct_client.is_some() =>
            {
                let direct = self.direct_client.as_ref().expect("direct client checked");
                tracing::warn!(
                    provider = %self.label,
                    "出站代理建连失败，按 on_proxy_fail=direct 策略改用直连发送"
                );
                metrics::counter!("gateway_proxy_fail_direct_total").increment(1);
                self.request_with_client(
                    direct,
                    body,
                    path,
                    query,
                    dialect,
                    extra,
                    ctx,
                    skip_static_auth,
                )
                .await?
                .send()
                .await
                .map_err(|err| transport_error(err).into())
            }
            Err(error) => Err(transport_error(error).into()),
        }
    }

    async fn send_chatgpt(
        &self,
        account: &Account,
        body: Vec<u8>,
        path: &str,
        dialect: tw_dialect::ir::Dialect,
        ctx: &CallCtx,
    ) -> Result<reqwest::Response, Refusal> {
        use tw_gateway::chatgpt;

        if dialect != tw_dialect::ir::Dialect::Responses || path != "/v1/responses" {
            return Err(GatewayError::TransformError(
                "ChatGPT provider requires the Responses protocol".into(),
            )
            .into());
        }
        let effective_cache_key = self
            .extra_body
            .get("prompt_cache_key")
            .and_then(serde_json::Value::as_str)
            .or(ctx.client_prompt_cache_key.as_deref());
        // ChatGPT Codex 后端默认补齐稳定的 prompt_cache_key（优先 extra_body，其次统一推导的
        // 客户端/匿名会话缓存键），确保 Claude Code 等跨协议客户端也能稳定命中后端缓存
        let body = tw_gateway::forward::apply_extra_body_fields(
            &bytes::Bytes::from(body),
            effective_cache_key,
            &self.extra_body,
        );
        let (body, _) = chatgpt::shape_passthrough(&body);
        // 代理回退和凭据刷新共用同一份出站字节。
        let compressed =
            think_watch_common::resources::cpu(body.len(), || chatgpt::compress(&body)).await;
        let url = tw_dialect::url::upstream_url(chatgpt::BASE_URL, "/responses", None);
        let hop = tw_gateway::egress::Hop {
            protocol: Some(tw_config::Protocol::Chatgpt),
            translated: true,
            client_identity: false,
            harness_to_deepseek: false,
            harness_elsewhere: false,
            thinkwatch_upstream: false,
        };
        let send_on = |client: &reqwest::Client, headers: Vec<(String, String)>| {
            let identity =
                chatgpt::identity_headers(&ctx.client_headers, &headers, effective_cache_key);
            let mut request = client.post(&url).header("content-type", "application/json");
            if ctx.persistent {
                request = request.timeout(PERSISTENT_TIMEOUT);
            }
            for (name, value) in &ctx.client_headers {
                if name.as_str() != tw_gateway::turn_state::HEADER
                    && tw_gateway::egress::takes_from_client(&hop, name.as_str())
                {
                    request = request.header(name, value);
                }
            }
            if let Some(t) = &ctx.turn
                && let Some(value) = t.resume(account.provider_id(), &headers, &ctx.client_headers)
            {
                request = request.header(tw_gateway::turn_state::HEADER, value);
            }
            for (name, value) in headers.into_iter().chain(identity) {
                request = request.header(name, value);
            }
            chatgpt_body(request, &body, compressed.as_ref()).send()
        };
        let send = |headers: Vec<(String, String)>| async {
            if let Some(gate) = &self.quota {
                gate.check().await?;
            }
            match send_on(&self.client, headers.clone()).await {
                Ok(resp) => Ok(resp),
                Err(error)
                    if self.on_proxy_fail == tw_config::OnProxyFail::Direct
                        && error.is_connect()
                        && self.direct_client.is_some() =>
                {
                    let direct = self.direct_client.as_ref().expect("direct client checked");
                    tracing::warn!(
                        provider = %self.label,
                        "ChatGPT 出站代理建连失败，按 on_proxy_fail=direct 策略改用直连发送"
                    );
                    metrics::counter!("gateway_proxy_fail_direct_total").increment(1);
                    if let Some(gate) = &self.quota {
                        gate.check().await?;
                    }
                    send_on(direct, headers).await.map_err(transport_error)
                }
                Err(error) => Err(transport_error(error)),
            }
        };
        let mut headers = account.headers(&self.client, None).await?;
        let sent_at = std::time::Instant::now();
        let mut response = send(headers.clone()).await?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            let fresh = account
                .headers_after_401(&self.client, &headers, sent_at)
                .await?;
            if fresh != headers {
                drop(response);
                headers = fresh;
                response = send(headers.clone()).await?;
            }
        }
        response = tw_gateway::inflate::inflated(response);
        if let Some(t) = &ctx.turn {
            response = t.observe(account.provider_id(), &headers, response).await;
        } else {
            response
                .headers_mut()
                .remove(tw_gateway::turn_state::HEADER);
        }
        // Quota headers are also useful on throttled responses.
        let exhausted = account
            .observe_quota(response.headers(), self.quota.as_ref())
            .await;
        let gate = if exhausted { None } else { self.quota.as_ref() };
        inspect_status(response, &self.label, gate).await
    }

    /// Core's negotiation keys use a resolved account identity. Pass only a
    /// digest of configured headers and their request-specific substitutions.
    pub(crate) fn negotiation_provider(
        &self,
        id: uuid::Uuid,
        ctx: &CallCtx,
    ) -> tw_config::Provider {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for (name, template) in &self.headers {
            let value = crate::call_ctx::substitute_template(template, &ctx.attrs);
            for field in [name.as_str(), value.as_str()] {
                hash.update(field.len().to_le_bytes());
                hash.update(field);
            }
        }
        let mut provider: tw_config::Provider = serde_json::from_value(serde_json::json!({
            "name": format!("{id}:{}", hex::encode(hash.finalize())),
            "base_url": self.base_url,
        }))
        .expect("Core provider identity has the required fields");
        provider.reasoning_history = self.reasoning_history;
        provider.reasoning_history_group = self.reasoning_history_group.clone();
        provider
    }

    /// The request [`send`](Self::send) sends, built but not sent.
    ///
    /// Signing happens last, over the exact bytes being sent.
    #[allow(clippy::too_many_arguments)]
    async fn request_with_client(
        &self,
        http: &reqwest::Client,
        body: Vec<u8>,
        path: &str,
        query: Option<&str>,
        dialect: tw_dialect::ir::Dialect,
        extra: &[(String, String)],
        ctx: &CallCtx,
        skip_static_auth: bool,
    ) -> Result<reqwest::RequestBuilder, GatewayError> {
        if let Some(gate) = &self.quota {
            gate.check().await?;
        }
        let url = self.url(&body, path, query);

        let mut req = http.post(&url).header("content-type", "application/json");
        if ctx.persistent {
            req = req.timeout(PERSISTENT_TIMEOUT);
        }
        for (k, v) in &self.headers {
            if skip_static_auth && k.eq_ignore_ascii_case("authorization") {
                continue;
            }
            req = req.header(k, crate::call_ctx::substitute_template(v, &ctx.attrs));
        }
        for (k, v) in extra {
            req = req.header(k, v);
        }
        let configured = |name: &str| {
            self.headers
                .iter()
                .chain(extra)
                .any(|(key, _)| key.eq_ignore_ascii_case(name))
        };
        let protocol = (dialect == tw_dialect::ir::Dialect::Responses && self.signer().is_none())
            .then_some(tw_config::Protocol::OpenaiResponses);
        if self.forward_client_identity || protocol.is_some() {
            use tw_gateway::egress;
            let hop = egress::Hop {
                protocol,
                translated: true,
                client_identity: self.forward_client_identity,
                harness_to_deepseek: false,
                harness_elsewhere: false,
                thinkwatch_upstream: false,
            };
            if self.forward_client_identity {
                for (name, value) in egress::gateway_headers(&hop, &ctx.client_headers) {
                    if name == "user-agent" && !configured(&name) {
                        req = req.header(name, value);
                    }
                }
            }
            for (name, value) in &ctx.client_headers {
                if egress::takes_from_client(&hop, name.as_str()) && !configured(name.as_str()) {
                    req = req.header(name, value);
                }
            }
        }
        // Anthropic refuses a request without a version header. One the
        // provider row or the caller set wins.
        if dialect == tw_dialect::ir::Dialect::Anthropic
            && !self
                .headers
                .iter()
                .chain(extra)
                .any(|(k, _)| k.eq_ignore_ascii_case("anthropic-version"))
        {
            req = req.header("anthropic-version", tw_dialect::official::ANTHROPIC_VERSION);
        }
        if let Some(trace) = &ctx.trace_id {
            req = req.header("x-trace-id", trace.as_str());
        }
        if let Some(signer) = self.signer() {
            let signed = signer
                .sign(http, &reqwest::Method::POST, &url, Some(&body))
                .await
                .map_err(|e| GatewayError::ProviderError(e.to_string()))?;
            for (k, v) in signed {
                req = req.header(k, v);
            }
        }

        Ok(req.body(body))
    }

    /// Who signs this upstream's requests, if anyone does.
    ///
    /// Bedrock takes two kinds of credential. A Bedrock API key is a
    /// bearer token the provider row sends in its own `Authorization`
    /// header: it is the whole credential, there is nothing to sign, and
    /// signing anyway would add a second `authorization` header, which
    /// AWS rejects. Without one, every request is SigV4-signed — those
    /// to the region's control plane too, such as its model listings.
    pub fn signer(&self) -> Option<&Signer> {
        match &self.shape {
            Shape::Bedrock { signer }
                if !tw_bedrock::carries_api_key(self.headers.iter().map(|(k, _)| k.as_str())) =>
            {
                Some(signer)
            }
            _ => None,
        }
    }

    fn url(&self, body: &[u8], path: &str, query: Option<&str>) -> String {
        match &self.shape {
            // Azure only reshapes chat completions; anything else it is
            // asked for goes where the dialect put it.
            Shape::Azure { api_version } if path.ends_with("/chat/completions") => {
                let deployment = model_in(body);
                format!(
                    "{}/openai/deployments/{deployment}/chat/completions?api-version={api_version}",
                    self.base_url
                )
            }
            // The model id goes into the path escaped: an ARN's `/` would
            // otherwise add a path segment.
            Shape::Bedrock { signer } => tw_bedrock::endpoint::runtime_url(
                &tw_bedrock::endpoint::runtime_base(&signer.region),
                path,
            ),
            _ => tw_dialect::url::upstream_url(&self.base_url, path, query),
        }
    }
}

fn chatgpt_body(
    request: reqwest::RequestBuilder,
    plain: &bytes::Bytes,
    compressed: Option<&bytes::Bytes>,
) -> reqwest::RequestBuilder {
    match compressed {
        Some(bytes) => request
            .header(reqwest::header::CONTENT_ENCODING, "zstd")
            .body(bytes.clone()),
        None => request.body(plain.clone()),
    }
}

/// A request that never got an answer: the upstream timed out, or the
/// connection could not be made or broke. Either way it says nothing
/// about the request, and another route may well answer it.
///
/// A request that could not even be built — a provider whose base URL is
/// no URL — is the route's configuration, not a failure of the moment:
/// sending it again would fail the same way (see `retry::transient`).
pub(crate) fn transport_error(e: reqwest::Error) -> GatewayError {
    if e.is_builder() {
        GatewayError::ProviderError(format!("The upstream request could not be built: {e}"))
    } else if e.is_timeout() {
        GatewayError::ProviderTimeout(e.to_string())
    } else {
        GatewayError::NetworkError(e.to_string())
    }
}

/// 将非成功状态或流内错误转换成网关错误。HTTP 429 的配额分类由 `inspect_status` 提前处理。
/// 短窗口限流保留等待提示；认证失败的原文仅供内部排查，不返回给客户端。
pub(crate) fn status_error(
    status: u16,
    retry_after: Option<Duration>,
    message: String,
) -> GatewayError {
    match status {
        429 => GatewayError::UpstreamRateLimited { retry_after },
        401 | 403 => GatewayError::UpstreamAuthError { status, message },
        _ => GatewayError::ProviderHttpError {
            status,
            message,
            retry_after,
        },
    }
}

/// When an answer says to try again: OpenAI's `retry-after-ms`, or
/// `Retry-After` in seconds (see [`crate::error::parse_retry_after_seconds`]).
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    header("retry-after-ms")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .or_else(|| {
            header(reqwest::header::RETRY_AFTER.as_str())
                .and_then(crate::error::parse_retry_after_seconds)
                .map(|s| Duration::from_secs(u64::from(s)))
        })
}

/// Turn a non-2xx upstream answer into the error the caller sees (see
/// [`status_error`]).
///
/// The upstream's body goes to the caller **truncated**: error bodies
/// have carried stack traces, AWS account ids and full debug strings,
/// and forwarding them verbatim turns the gateway into a leak. An auth
/// error keeps its truncated body too, but not in the text the caller
/// sees. The full body goes to the log.
pub(crate) struct Refusal {
    pub error: GatewayError,
    pub repair: Option<Box<RepairEvidence>>,
}

pub(crate) struct RepairEvidence {
    pub status: u16,
    pub headers: reqwest::header::HeaderMap,
    pub body: bytes::Bytes,
}

impl From<GatewayError> for Refusal {
    fn from(error: GatewayError) -> Self {
        Self {
            error,
            repair: None,
        }
    }
}

#[cfg(test)]
async fn check_status(
    resp: reqwest::Response,
    label: &str,
) -> Result<reqwest::Response, GatewayError> {
    inspect_status(resp, label, None)
        .await
        .map_err(|refusal| refusal.error)
}

/// 超长正文、读取中断或超时都保留已读前缀，不能因为尾部缺失丢掉配额证据。
async fn peek_limit_body(mut response: reqwest::Response) -> bytes::Bytes {
    use think_watch_common::resources;
    use tw_gateway::failure::BODY_PEEK;
    let mut lease = resources::body_budget().reserve_for(resources::BudgetScope::UpstreamRead);
    let mut body = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while body.len() < BODY_PEEK
            && let Ok(Some(chunk)) = response.chunk().await
        {
            let len = chunk.len().min(BODY_PEEK - body.len());
            if !lease.grow((body.len() + len).saturating_mul(resources::BODY_HEADROOM)) {
                metrics::counter!("gateway_memory_busy_total").increment(1);
                break;
            }
            body.extend_from_slice(&chunk[..len]);
        }
    })
    .await;
    lease.wrap(body.into())
}

async fn inspect_status(
    resp: reqwest::Response,
    label: &str,
    gate: Option<&crate::provider_quota::Gate>,
) -> Result<reqwest::Response, Refusal> {
    let status = resp.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let headers = resp.headers().clone();
        let body = peek_limit_body(resp).await;
        let now = tw_gateway::history_memory::now_ms();
        let retry_after = tw_gateway::throttle::pause_hint(&headers, &body, now);
        let reason = tw_gateway::failure::classify(429, &headers, &body, now);
        tracing::warn!(provider = label, status = 429, ?retry_after, ?reason,
            body = %String::from_utf8_lossy(&body), "上游返回 429");
        if let Some(block) = crate::provider_quota::QuotaBlock::from_verdict(reason, now) {
            return Err(block.rejection(gate).await.into());
        }
        return Err(GatewayError::UpstreamRateLimited { retry_after }.into());
    }
    if !status.is_success() {
        let retry_after = retry_after(resp.headers());
        let headers = (gate.is_some() || matches!(status.as_u16(), 400 | 422 | 501))
            .then(|| resp.headers().clone());
        let raw = think_watch_common::resources::read_response(resp, 64 * 1024).await;
        if let (Some(gate), Some(headers), Ok(body)) = (gate, &headers, &raw) {
            gate.observe_rejection(status.as_u16(), headers, body).await;
        }
        let headers = headers.filter(|_| matches!(status.as_u16(), 400 | 422 | 501));
        let body = match &raw {
            Ok(bytes) => String::from_utf8_lossy(bytes),
            Err(error) => std::borrow::Cow::Owned(error.to_string()),
        };
        tracing::warn!(provider = label, status = %status, body = %body, "upstream returned non-2xx");
        const CLIENT_MAX: usize = 512;
        let shown = if body.len() > CLIENT_MAX {
            // Char-boundary safe: provider errors are often not ASCII
            let mut end = CLIENT_MAX;
            while end > 0 && !body.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}…[truncated]", &body[..end])
        } else {
            body.into_owned()
        };
        return Err(Refusal {
            error: status_error(status.as_u16(), retry_after, format!("{label}: {shown}")),
            repair: headers.zip(raw.ok()).map(|(headers, body)| {
                Box::new(RepairEvidence {
                    status: status.as_u16(),
                    headers,
                    body,
                })
            }),
        });
    }
    Ok(resp)
}

/// The model a converted chat body names — Azure needs it in the URL.
fn model_in(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(base: &str, shape: Shape) -> Upstream {
        Upstream::new(base, vec![], shape, "test")
    }

    #[tokio::test]
    async fn azure_v1_uses_the_shared_openai_path_and_key_header() {
        let upstream = Upstream::new(
            "https://resource.openai.azure.com/openai/v1/",
            vec![("api-key".to_string(), "azure-test-key".to_string())],
            Shape::Standard,
            "azure",
        );
        let request = upstream
            .request_with_client(
                &upstream.client,
                br#"{"model":"example-deployment","input":"hello"}"#.to_vec(),
                "/v1/responses",
                None,
                tw_dialect::ir::Dialect::Responses,
                &[],
                &CallCtx::default(),
                false,
            )
            .await
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(request.url().path(), "/openai/v1/responses");
        assert_eq!(request.headers()["api-key"], "azure-test-key");
    }

    #[test]
    fn a_standard_upstream_takes_the_path_the_dialect_produced() {
        let u = up("https://api.openai.com/", Shape::Standard);
        assert_eq!(
            u.url(b"{}", "/v1/chat/completions", None),
            "https://api.openai.com/v1/chat/completions"
        );
    }

    #[test]
    fn a_query_is_carried_through() {
        let u = up("https://g.example", Shape::Standard);
        assert_eq!(
            u.url(
                b"{}",
                "/v1beta/models/m:streamGenerateContent",
                Some("alt=sse")
            ),
            "https://g.example/v1beta/models/m:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn only_the_vendors_own_host_counts_as_official() {
        assert!(up("https://api.anthropic.com/", Shape::Standard).is_official());
        assert!(up("https://api.deepseek.com/anthropic", Shape::Standard).is_official());
        // A relay cannot dress up as the vendor through its path or user info.
        assert!(!up("https://relay.example/api.openai.com", Shape::Standard).is_official());
        assert!(!up("https://api.openai.com@relay.example", Shape::Standard).is_official());
        let azure = Shape::Azure {
            api_version: "2024-02-01".into(),
        };
        assert!(up("https://x.openai.azure.com", azure).is_official());
    }

    #[test]
    fn azure_addresses_the_model_by_deployment_in_the_url() {
        let u = up(
            "https://x.openai.azure.com/",
            Shape::Azure {
                api_version: "2024-02-01".into(),
            },
        );
        assert_eq!(
            u.url(br#"{"model":"my-deploy"}"#, "/v1/chat/completions", None),
            "https://x.openai.azure.com/openai/deployments/my-deploy/chat/completions?api-version=2024-02-01"
        );
    }

    #[test]
    fn bedrock_builds_its_host_from_the_region() {
        // The provider row keeps the region in base_url; the host is built from it.
        let u = up(
            "us-east-1",
            Shape::Bedrock {
                signer: Arc::new(Signer::new("us-east-1", Credential::InstanceRole)),
            },
        );
        assert_eq!(
            u.url(b"{}", "/model/anthropic.claude-v2/converse", None),
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-v2/converse"
        );
    }

    #[test]
    fn a_bedrock_arn_keeps_its_slash_inside_the_model_segment() {
        let u = up(
            "us-east-2",
            Shape::Bedrock {
                signer: Arc::new(Signer::new("us-east-2", Credential::InstanceRole)),
            },
        );
        assert_eq!(
            u.url(
                b"{}",
                "/model/arn:aws:bedrock:us-east-2:123456789012:application-inference-profile/a1b2/converse",
                None
            ),
            "https://bedrock-runtime.us-east-2.amazonaws.com/model/\
             arn:aws:bedrock:us-east-2:123456789012:application-inference-profile%2Fa1b2/converse"
        );
    }

    fn answer(status: u16, body: &str) -> reqwest::Response {
        http_1x::Response::builder()
            .status(status)
            .body(body.to_string())
            .unwrap()
            .into()
    }

    #[test]
    fn chatgpt_encodes_only_the_outgoing_body_and_falls_back_to_plaintext() {
        let original =
            bytes::Bytes::from_static(br#"{"model":"gpt","input":"hello","max_output_tokens":12}"#);
        let (plain, _) = tw_gateway::chatgpt::shape_passthrough(&original);
        let compressed = tw_gateway::chatgpt::compress(&plain).unwrap();
        let request = || client().post("https://example.invalid/responses");
        let encoded = chatgpt_body(request(), &plain, Some(&compressed))
            .build()
            .unwrap();
        assert_eq!(encoded.headers()["content-encoding"], "zstd");
        let sent = encoded.body().unwrap().as_bytes().unwrap();
        let decoded = tw_gateway::inflate::Coding::Zstd
            .decode(sent, plain.len())
            .ok()
            .unwrap();
        assert_eq!(decoded, plain);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&original).unwrap()["max_output_tokens"],
            12
        );
        let fallback = chatgpt_body(request(), &plain, None).build().unwrap();
        assert!(!fallback.headers().contains_key("content-encoding"));
        assert_eq!(fallback.body().unwrap().as_bytes().unwrap(), &plain[..]);
    }

    #[tokio::test]
    async fn short_429_uses_core_hint_precedence_even_without_a_quota_gate() {
        let body = r#"{"error":{"details":[{"retryDelay":"1.5s"}]}}"#;
        for (ms, seconds, delay) in [("27", "5", 27), ("0", "5", 5000), ("bad", "0", 1500)] {
            let response = http_1x::Response::builder()
                .status(429)
                .header("retry-after-ms", ms)
                .header("retry-after", seconds)
                .body(body.to_owned())
                .unwrap()
                .into();
            let e = check_status(response, "test").await.unwrap_err();
            assert!(
                matches!(e, GatewayError::UpstreamRateLimited {retry_after: Some(d)} if d == Duration::from_millis(delay))
            );
            assert_eq!(e.retry_after_secs(), Some(delay.div_ceil(1000) as u32));
            assert!(!super::super::routing::is_upstream_failure(&e));
        }
    }

    #[tokio::test]
    async fn short_429_queues_a_retry_and_success_reopens_the_provider() {
        use super::super::{cooldown::Queue, new_throttles, retry::Budget};
        let throttles = new_throttles();
        let id = uuid::Uuid::new_v4();
        let budget = Budget::new(std::time::Instant::now(), Duration::from_secs(3));
        let mut queue = Queue::new(&throttles);
        let mut first = queue.try_now(id).unwrap();
        first.sent();
        let response = http_1x::Response::builder()
            .status(429)
            .header("retry-after-ms", "50")
            .body(String::new())
            .unwrap()
            .into();
        let refusal = check_status(response, "test").await;
        assert_eq!(first.finish(&refusal), Some(Duration::from_millis(50)));
        assert!(queue.try_now(id).is_none());
        let (_, mut retry) = queue.wait(&budget).await.unwrap();
        assert!(retry.ready());
        retry.sent();
        assert!(Queue::new(&throttles).try_now(id).is_none());
        let ok = check_status(answer(200, "ok"), "test").await;
        assert!(retry.finish(&ok).is_none());
        let mut next = Queue::new(&throttles).try_now(id).unwrap();
        next.sent();
        assert_eq!(next.limited(None), tw_gateway::throttle::backoff(1));
    }

    #[tokio::test]
    async fn exhausted_quota_or_balance_never_enters_the_short_queue() {
        use super::super::{cooldown::Queue, new_throttles};
        let throttles = new_throttles();
        let id = uuid::Uuid::new_v4();
        let mut queue = Queue::new(&throttles);
        for code in ["usage_limit_reached", "insufficient_quota"] {
            let mut attempt = queue.try_now(id).unwrap();
            attempt.sent();
            let response = http_1x::Response::builder()
                .status(429)
                .header("retry-after-ms", "1")
                .body(format!(r#"{{"error":{{"code":"{code}"}}}}"#))
                .unwrap()
                .into();
            let result = check_status(response, "test").await;
            assert_eq!(attempt.finish(&result), None);
            assert!(queue.try_now(id).is_some());
            let e = result.unwrap_err();
            assert_eq!(e.should_retry(), Some(false));
            assert!(
                matches!(e, GatewayError::LocalRateLimited {label, ..} if label == crate::provider_quota::LABEL)
            );
        }
        let response = http_1x::Response::builder()
            .status(429)
            .header("x-codex-primary-used-percent", "100")
            .header("x-codex-primary-window-minutes", "300")
            .body(String::new())
            .unwrap()
            .into();
        assert_eq!(
            check_status(response, "test")
                .await
                .unwrap_err()
                .should_retry(),
            Some(false)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_large_or_stalled_429_keeps_the_prefix_only() {
        let max = tw_gateway::failure::BODY_PEEK;
        let large = "usage_limit_reached".to_owned() + &"x".repeat(max);
        assert_eq!(peek_limit_body(answer(429, &large)).await.len(), max);
        let stalled = async_stream::stream! {
            yield Ok::<_,std::io::Error>(bytes::Bytes::from_static(b"insufficient_quota"));
            std::future::pending::<()>().await;
        };
        let response = http_1x::Response::builder()
            .status(429)
            .body(reqwest::Body::wrap_stream(stalled))
            .unwrap()
            .into();
        let start = tokio::time::Instant::now();
        assert_eq!(
            check_status(response, "test")
                .await
                .unwrap_err()
                .should_retry(),
            Some(false)
        );
        assert_eq!(start.elapsed(), Duration::from_secs(2));
    }

    /// A base URL that is no URL fails every time: not worth sending
    /// again, unlike a connection that could not be made.
    #[tokio::test]
    async fn a_request_that_cannot_be_built_is_not_a_failure_of_the_moment() {
        let built = client().post("http://exa mple.invalid/v1").send().await;
        let e = transport_error(built.unwrap_err());
        assert!(matches!(e, GatewayError::ProviderError(_)), "{e:?}");
        assert!(!crate::proxy::retry::is_transient(&e));

        let refused = provider_client(tw_config::DIRECT, &tw_config::Config::default())
            .unwrap()
            .post("http://127.0.0.1:1/v1")
            .send()
            .await;
        let e = transport_error(refused.unwrap_err());
        assert!(matches!(e, GatewayError::NetworkError(_)), "{e:?}");
        assert!(!crate::proxy::retry::is_transient(&e));
    }

    #[tokio::test]
    async fn request_extensions_use_core_merge_and_identity_forwarding() {
        use axum::{Json, Router, routing::post};
        use serde_json::{Value, json};
        let app = Router::new().route("/v1/messages", post(
            |headers: axum::http::HeaderMap, Json(body): Json<Value>| async move {
                Json(json!({
                    "body": body,
                    "user_agent": headers.get("user-agent").and_then(|value| value.to_str().ok()),
                    "app": headers.get("x-app").and_then(|value| value.to_str().ok()),
                    "cookie": headers.contains_key("cookie")
                }))
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut upstream = up(&format!("http://{address}"), Shape::Standard);
        upstream.client =
            provider_client(tw_config::DIRECT, &tw_config::Config::default()).unwrap();
        upstream.extra_body = json!({ "metadata": { "custom": "value" } })
            .as_object()
            .unwrap()
            .clone();
        let mut context = CallCtx::default();
        context
            .client_headers
            .insert("user-agent", "test-client".parse().unwrap());
        context
            .client_headers
            .insert("x-app", "cli".parse().unwrap());
        context
            .client_headers
            .insert("cookie", "client-cookie=private".parse().unwrap());
        for forward in [false, true] {
            upstream.forward_client_identity = forward;
            let response: Value = upstream
                .send(
                    br#"{"metadata":{"user_id":"device","session":"work"}}"#.to_vec(),
                    "/v1/messages",
                    None,
                    tw_dialect::ir::Dialect::Anthropic,
                    &[],
                    &context,
                )
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(response["body"]["metadata"]["custom"], "value");
            assert_eq!(response["body"]["metadata"]["session"], "work");
            assert_eq!(response["body"]["metadata"]["user_id"].is_string(), forward);
            assert_eq!(response["user_agent"] == "test-client", forward);
            assert_eq!(response["app"] == "cli", forward);
            assert_eq!(response["cookie"], false);
        }
        server.abort();
    }

    #[tokio::test]
    async fn an_overloaded_answer_keeps_how_long_to_wait() {
        let with = |headers: &[(&str, &str)]| {
            let mut b = http_1x::Response::builder().status(503);
            for (k, v) in headers {
                b = b.header(*k, *v);
            }
            reqwest::Response::from(b.body("busy".to_string()).unwrap())
        };
        let wait = |e: GatewayError| match e {
            GatewayError::ProviderHttpError { retry_after, .. } => retry_after,
            e => panic!("{e:?}"),
        };
        let e = check_status(
            with(&[("retry-after-ms", "250"), ("retry-after", "3")]),
            "p",
        )
        .await
        .unwrap_err();
        assert_eq!(wait(e), Some(Duration::from_millis(250)));
        let e = check_status(with(&[("retry-after", "3")]), "p")
            .await
            .unwrap_err();
        assert_eq!(wait(e), Some(Duration::from_secs(3)));
        let e = check_status(with(&[("retry-after", "soon")]), "p")
            .await
            .unwrap_err();
        assert_eq!(wait(e), None);
    }

    #[tokio::test]
    async fn a_refused_credential_keeps_the_upstreams_reason_out_of_the_callers_sight() {
        let body =
            r#"{"message":"You don't have access to the model with the specified model ID."}"#;
        let err = check_status(answer(403, body), "bedrock")
            .await
            .unwrap_err();

        let GatewayError::UpstreamAuthError { status, message } = &err else {
            panic!("{err:?}");
        };
        assert_eq!(*status, 403);
        assert!(
            message.contains("You don't have access to the model"),
            "{message}"
        );
        // The caller is told the gateway's own words: the reason names
        // the AWS account
        assert_eq!(err.to_string(), "Authentication failed with upstream");
        assert_eq!(err.status_code(), 401);
    }

    const AK: &str = "AKIAIOSFODNN7EXAMPLE";
    const SK: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

    fn bedrock(headers: &[(&str, &str)], keys: Option<(&str, &str)>) -> Upstream {
        Upstream::new(
            "us-east-1",
            headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            Shape::Bedrock {
                signer: Arc::new(Signer::new(
                    "us-east-1",
                    keys.map_or(Credential::InstanceRole, |(ak, sk)| {
                        Credential::from_keys(ak.into(), sk.into())
                    }),
                )),
            },
            "test",
        )
    }

    /// The `authorization` headers the request goes out with, and
    /// whether SigV4 touched it.
    async fn auth_headers(u: &Upstream) -> (Vec<String>, bool) {
        let req = u
            .request_with_client(
                &u.client,
                b"{}".to_vec(),
                "/model/m/converse",
                None,
                tw_dialect::ir::Dialect::Bedrock,
                &[],
                &CallCtx::default(),
                false,
            )
            .await
            .unwrap()
            .build()
            .unwrap();
        let auth = req
            .headers()
            .get_all("authorization")
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        (auth, req.headers().contains_key("x-amz-date"))
    }

    #[tokio::test]
    async fn a_bedrock_api_key_goes_out_as_it_is_and_nothing_is_signed() {
        // No access keys: signing would have gone to IMDS for credentials
        let u = bedrock(&[("Authorization", "Bearer ABSK-test")], None);
        let (auth, signed) = auth_headers(&u).await;
        assert_eq!(auth, ["Bearer ABSK-test"]);
        assert!(!signed);
    }

    #[tokio::test]
    async fn an_api_key_wins_over_access_keys() {
        // Signing on top would add a second `authorization`, which AWS
        // rejects. The header name matches in any case.
        let u = bedrock(&[("authorization", "Bearer ABSK-test")], Some((AK, SK)));
        let (auth, signed) = auth_headers(&u).await;
        assert_eq!(auth, ["Bearer ABSK-test"]);
        assert!(!signed);
    }

    #[tokio::test]
    async fn bedrock_without_an_api_key_is_signed() {
        let u = bedrock(&[("x-custom", "1")], Some((AK, SK)));
        let (auth, signed) = auth_headers(&u).await;
        assert_eq!(auth.len(), 1, "{auth:?}");
        assert!(auth[0].starts_with("AWS4-HMAC-SHA256 "), "{auth:?}");
        assert!(signed);
    }

    #[test]
    fn negotiation_provider_carries_reasoning_history_settings() {
        let mut u = up("https://api.example.com", Shape::Standard);
        u.reasoning_history = tw_config::ReasoningHistory::ContentBlocks;
        u.reasoning_history_group = Some("cluster-alpha".into());
        let p = u.negotiation_provider(uuid::Uuid::nil(), &CallCtx::default());
        assert_eq!(
            p.reasoning_history,
            tw_config::ReasoningHistory::ContentBlocks
        );
        assert_eq!(p.reasoning_history_group.as_deref(), Some("cluster-alpha"));
    }

    #[tokio::test]
    async fn responses_upstream_forwards_session_and_codex_protocol_headers_without_fingerprint() {
        let u = up("https://api.example.com", Shape::Standard);
        let mut ctx = CallCtx::default();
        for (k, v) in [
            ("session-id", "sess-resp-1"),
            ("x-codex-turn-state", "turn-1"),
            ("x-codex-beta-features", "remote_compaction_v2"),
            ("x-openai-internal-codex-responses-lite", "true"),
            ("originator", "Codex Desktop"),
            ("user-agent", "Codex Desktop/0.179.0"),
            ("x-codex-installation-id", "inst-1"),
            ("x-codex-turn-metadata", "{}"),
        ] {
            ctx.client_headers.insert(k, v.parse().unwrap());
        }
        let req = u
            .request_with_client(
                &u.client,
                b"{}".to_vec(),
                "/v1/responses",
                None,
                tw_dialect::ir::Dialect::Responses,
                &[],
                &ctx,
                false,
            )
            .await
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(req.headers()["session-id"], "sess-resp-1");
        assert_eq!(req.headers()["x-codex-turn-state"], "turn-1");
        assert_eq!(
            req.headers()["x-codex-beta-features"],
            "remote_compaction_v2"
        );
        assert_eq!(
            req.headers()["x-openai-internal-codex-responses-lite"],
            "true"
        );
        for forbidden in [
            "originator",
            "user-agent",
            "x-codex-installation-id",
            "x-codex-turn-metadata",
        ] {
            assert!(
                !req.headers().contains_key(forbidden),
                "默认不应透传客户端指纹头: {forbidden}"
            );
        }
    }

    #[tokio::test]
    async fn read_timeout_allows_active_stream_and_cuts_stalled_stream() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        assert!(UPSTREAM_CONNECT_TIMEOUT < UPSTREAM_READ_TIMEOUT);
        assert!(UPSTREAM_READ_TIMEOUT < MAX_STREAM_TIMEOUT);
        assert!(MAX_STREAM_TIMEOUT < PERSISTENT_TIMEOUT);

        // 用短 read_timeout(200ms) + 长总超时(5s) 验证：
        // 1) 持续每 60ms 吐字、总时长 360ms（超过 read_timeout）不会断流；
        // 2) 中途静默超过 200ms 会被 read_timeout 立即掐断且报错 is_timeout()。
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            // 第一次连接：活跃流（6 次 × 60ms = 360ms > 200ms read_timeout）
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .await
            .unwrap();
            for _ in 0..6 {
                tokio::time::sleep(Duration::from_millis(60)).await;
                sock.write_all(b"6\r\ndata:a\r\n").await.unwrap();
                sock.flush().await.unwrap();
            }
            sock.write_all(b"0\r\n\r\n").await.unwrap();
            sock.flush().await.unwrap();
            drop(sock);

            // 第二次连接：发完首帧后僵死 600ms，触发 read_timeout(200ms)
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = sock.read(&mut buf).await;
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n6\r\ndata:b\r\n",
            )
            .await
            .unwrap();
            sock.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(600)).await;
        });

        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .read_timeout(Duration::from_millis(200))
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        // 1) 活跃流应完整读完
        let mut resp = http
            .get(format!("http://{addr}/active"))
            .send()
            .await
            .unwrap();
        let mut chunks = 0usize;
        while let Some(chunk) = resp.chunk().await.unwrap() {
            if !chunk.is_empty() {
                chunks += 1;
            }
        }
        assert!(chunks >= 1, "活跃流应正常读完而不是被 read_timeout 中断");

        // 2) 僵死流应在 read_timeout 后报错超时
        let mut stalled = http
            .get(format!("http://{addr}/stalled"))
            .send()
            .await
            .unwrap();
        let first = stalled.chunk().await.unwrap();
        assert!(first.is_some());
        let err = stalled
            .chunk()
            .await
            .expect_err("僵死流必须触发 read_timeout");
        assert!(err.is_timeout(), "期望超时错误，实际为: {err}");

        server.await.unwrap();
    }
}
