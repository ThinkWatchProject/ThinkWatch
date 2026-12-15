//! Upstream wire protocol — which API dialect the gateway speaks to a
//! given route's upstream.
//!
//! Lives here rather than in core: the strings are what
//! `model_routes.upstream_protocol` stores, and the candidate order is
//! keyed on this gateway's `provider_type` values.
//!
//! This used to be implied by `providers.provider_type`: one provider
//! record meant one adapter for every model behind it. That breaks on
//! aggregators that serve several model families over one host and one
//! credential but expose a *different* API per family — e.g. an
//! endpoint that answers `anthropic.*` only on `/v1/messages` while
//! everything else lives on `/v1/chat/completions`. Modelling the
//! protocol per route lets one provider record cover all of them.
//!
//! `model_routes.upstream_protocol` stores the resolved value; NULL
//! means "not determined yet" and the runtime falls back to
//! [`UpstreamProtocol::default_for_provider_type`].

use std::fmt;

/// Wire dialect used when talking to an upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpstreamProtocol {
    /// `POST {base}/v1/chat/completions` — OpenAI Chat Completions.
    OpenAiChat,
    /// `POST {base}/v1/responses` — OpenAI Responses API (2025+).
    OpenAiResponses,
    /// `POST {base}/v1/messages` — Anthropic Messages.
    AnthropicMessages,
    /// `POST {base}/v1beta/models/{model}:generateContent` — Gemini.
    GoogleGenerate,
    /// AWS Bedrock Runtime with SigV4 — no base URL, region-derived host.
    BedrockNative,
}

impl UpstreamProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai_chat",
            Self::OpenAiResponses => "openai_responses",
            Self::AnthropicMessages => "anthropic_messages",
            Self::GoogleGenerate => "google_generate",
            Self::BedrockNative => "bedrock_native",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "openai_chat" => Some(Self::OpenAiChat),
            "openai_responses" => Some(Self::OpenAiResponses),
            "anthropic_messages" => Some(Self::AnthropicMessages),
            "google_generate" => Some(Self::GoogleGenerate),
            "bedrock_native" => Some(Self::BedrockNative),
            _ => None,
        }
    }

    /// A protocol selected in the shared Core provider form.
    pub fn from_provider_config(protocol: &str) -> Option<Self> {
        match protocol {
            "openai-chat" => Some(Self::OpenAiChat),
            "openai-responses" => Some(Self::OpenAiResponses),
            "anthropic" => Some(Self::AnthropicMessages),
            "gemini" => Some(Self::GoogleGenerate),
            "bedrock" => Some(Self::BedrockNative),
            _ => None,
        }
    }

    /// What a provider of this type speaks unless a route says
    /// otherwise. Preserves the pre-per-route-protocol behaviour, so an
    /// un-probed route behaves exactly as it did before.
    pub fn default_for_provider_type(provider_type: &str) -> Self {
        match provider_type {
            "anthropic" => Self::AnthropicMessages,
            "google" => Self::GoogleGenerate,
            "bedrock" => Self::BedrockNative,
            "azure_v1" | "chatgpt" => Self::OpenAiResponses,
            // openai, azure_openai, custom, and anything unknown.
            _ => Self::OpenAiChat,
        }
    }

    /// Ordered candidates to try for `upstream_model` behind a provider
    /// of `provider_type`, best guess first.
    ///
    /// Used by the import-time probe and by the runtime relearn path.
    /// The ordering is a heuristic on the model id — never a decision
    /// on its own, always confirmed by an actual upstream response.
    ///
    /// Providers whose transport is fixed (Bedrock SigV4, Gemini) get a
    /// single candidate: there is no second dialect to fall back to on
    /// the same host, so probing them would just burn a request.
    pub fn candidates_for(provider_type: &str, upstream_model: &str) -> Vec<Self> {
        if provider_type == "chatgpt" {
            return vec![Self::OpenAiResponses];
        }
        if provider_type == "azure_v1" {
            return vec![Self::OpenAiResponses, Self::OpenAiChat];
        }
        let default = Self::default_for_provider_type(provider_type);
        if matches!(default, Self::BedrockNative | Self::GoogleGenerate) {
            return vec![default];
        }

        let model = upstream_model.to_ascii_lowercase();
        // 按模型家族猜测原生协议（兼容聚合商的厂商前缀，如 `anthropic.claude-…`、`openai.gpt-…`、`openai/gpt-…`）
        let native = if model.contains("claude") || model.starts_with("anthropic") {
            Self::AnthropicMessages
        } else if model.contains("gemini") || model.starts_with("google") {
            Self::GoogleGenerate
        } else if prefers_openai_responses(&model) {
            Self::OpenAiResponses
        } else {
            Self::OpenAiChat
        };

        // 原生猜测优先，随后依次覆盖 OpenAI 两种方言与提供商默认方言
        let mut out = vec![native];
        for fallback in [Self::OpenAiResponses, Self::OpenAiChat, default] {
            if !out.contains(&fallback) {
                out.push(fallback);
            }
        }
        out
    }
}

/// 判断模型是否应优先探测 OpenAI Responses 协议（`gpt-<major >= 5>`、`codex`、`o<digits>` 推理系列）
fn prefers_openai_responses(model: &str) -> bool {
    let base = model.rsplit('/').next().unwrap_or(model);
    let base = base.strip_prefix("openai.").unwrap_or(base);
    if base.contains("codex") {
        return true;
    }
    // 任意 `gpt-<major>` 且主版本号 >= 5（覆盖 gpt-5/6/7/10...，排除 gpt-4*、gpt-3.5*、gpt-oss-*）
    if let Some(rest) = base.strip_prefix("gpt-")
        && let Some(major) = leading_u32(rest)
    {
        return major >= 5;
    }
    // 任意 `o<digits>` 推理系列（覆盖 o1/o3/o4/o5/o10...，数字后需结束或紧跟 `-`/`.`）
    if let Some(rest) = base.strip_prefix('o') {
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 {
            let tail = &rest[digits_len..];
            return tail.is_empty() || tail.starts_with('-') || tail.starts_with('.');
        }
    }
    false
}

/// 解析字符串开头连续 ASCII 数字组成的无符号整数
fn leading_u32(s: &str) -> Option<u32> {
    let len = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if len == 0 {
        return None;
    }
    s[..len].parse().ok()
}

impl UpstreamProtocol {
    /// The conversion layer's name for this wire format.
    pub fn dialect(self) -> tw_dialect::ir::Dialect {
        use tw_dialect::ir::Dialect;
        match self {
            Self::OpenAiChat => Dialect::Chat,
            Self::OpenAiResponses => Dialect::Responses,
            Self::AnthropicMessages => Dialect::Anthropic,
            Self::GoogleGenerate => Dialect::Gemini,
            Self::BedrockNative => Dialect::Bedrock,
        }
    }
}

impl fmt::Display for UpstreamProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_its_string_form() {
        for p in [
            UpstreamProtocol::OpenAiChat,
            UpstreamProtocol::OpenAiResponses,
            UpstreamProtocol::AnthropicMessages,
            UpstreamProtocol::GoogleGenerate,
            UpstreamProtocol::BedrockNative,
        ] {
            assert_eq!(UpstreamProtocol::parse(p.as_str()), Some(p));
        }
        assert_eq!(UpstreamProtocol::parse("nonsense"), None);
    }

    #[test]
    fn unprobed_route_keeps_the_provider_type_behaviour() {
        assert_eq!(
            UpstreamProtocol::default_for_provider_type("custom"),
            UpstreamProtocol::OpenAiChat
        );
        assert_eq!(
            UpstreamProtocol::default_for_provider_type("anthropic"),
            UpstreamProtocol::AnthropicMessages
        );
    }

    #[test]
    fn candidates_lead_with_the_model_family_then_cover_the_rest() {
        // The case this whole mechanism exists for: a `custom`
        // (OpenAI-compatible) aggregator serving Anthropic models that
        // only answer on /v1/messages.
        let c = UpstreamProtocol::candidates_for("custom", "anthropic.claude-opus-4");
        assert_eq!(c[0], UpstreamProtocol::AnthropicMessages);
        assert!(c.contains(&UpstreamProtocol::OpenAiChat));
        assert!(c.contains(&UpstreamProtocol::OpenAiResponses));

        let c = UpstreamProtocol::candidates_for("custom", "openai.gpt-oss-20b");
        assert_eq!(c[0], UpstreamProtocol::OpenAiChat);
        assert!(c.contains(&UpstreamProtocol::OpenAiResponses));

        // 现代 GPT-5+/6+/7+/10+、Codex 与 o 系列优先探测 Responses，不支持时再尝试 Chat
        for model in [
            "gpt-5.6-sol",
            "gpt-6.2-sol",
            "gpt-6.3-astra",
            "openai/gpt-6.3-astra",
            "gpt-7",
            "gpt-10-turbo",
            "openai.gpt-5-codex",
            "openai/gpt-6.1-terra",
            "codex-mini-latest",
            "o3",
            "o3-mini",
            "o4-mini",
            "o5-pro",
        ] {
            let c = UpstreamProtocol::candidates_for("custom", model);
            assert_eq!(
                c[0],
                UpstreamProtocol::OpenAiResponses,
                "expected OpenAiResponses first for {model}"
            );
            assert_eq!(c[1], UpstreamProtocol::OpenAiChat);
        }

        // 旧版 GPT-4 与非数字后缀模型仍优先探测 Chat
        for model in ["gpt-4o", "gpt-4.1", "gpt-3.5-turbo", "deepseek-chat"] {
            let c = UpstreamProtocol::candidates_for("custom", model);
            assert_eq!(
                c[0],
                UpstreamProtocol::OpenAiChat,
                "expected OpenAiChat first for {model}"
            );
        }
    }

    #[test]
    fn fixed_transport_providers_get_a_single_candidate() {
        // Nothing to fall back to on the same host — probing would
        // only burn a request.
        assert_eq!(
            UpstreamProtocol::candidates_for("bedrock", "anthropic.claude-opus-4"),
            vec![UpstreamProtocol::BedrockNative]
        );
        assert_eq!(
            UpstreamProtocol::candidates_for("google", "gemini-2.0-flash"),
            vec![UpstreamProtocol::GoogleGenerate]
        );
    }

    #[test]
    fn candidate_lists_never_repeat_a_protocol() {
        for (ty, model) in [
            ("custom", "claude-3-5-sonnet"),
            ("custom", "gpt-4o"),
            ("openai", "gpt-4o"),
            ("anthropic", "claude-3-5-sonnet"),
            ("azure_openai", "my-deployment"),
        ] {
            let c = UpstreamProtocol::candidates_for(ty, model);
            let mut seen = c.clone();
            seen.sort_by_key(|p| p.as_str());
            seen.dedup();
            assert_eq!(seen.len(), c.len(), "duplicate candidate for {ty}/{model}");
        }
    }
}
