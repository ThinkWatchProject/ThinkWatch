//! Building an upstream from a stored provider row.
//!
//! Separate from `app::load_providers_into_router` because the router
//! build and the import-time protocol probe both need it, and they must
//! build it identically — a probe that talks to the upstream differently
//! from the live path proves nothing.

use std::sync::Arc;

use think_watch_gateway::chatgpt_account::{self, Account};
use think_watch_gateway::oauth_account::{OAUTH_CREDENTIAL_FIELD, OAuthAccount};
use think_watch_gateway::protocol::UpstreamProtocol;
use think_watch_gateway::proxy::transport::{Credential, Shape, Signer, Upstream};

use think_watch_common::models::Provider;

use crate::handlers::providers::ProviderOptions;

/// Everything needed to build a provider's upstream, decrypted once per
/// router rebuild.
pub(crate) struct ProviderMaterials {
    pub(crate) name: String,
    pub(crate) provider_type: String,
    pub(crate) base_url: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) api_version: Option<String>,
    pub(crate) protocol: Option<UpstreamProtocol>,
    pub(crate) preset: Option<String>,
    pub(crate) chatgpt: Option<Arc<Account>>,
    /// 已持久化的通用自定义 OAuth 上游凭据句柄。
    pub(crate) oauth: Option<Arc<OAuthAccount>>,
    /// 连接测试时传入的未持久化临时 OAuth 配置。
    pub(crate) ephemeral_oauth: Option<tw_config::OAuth>,
    pub(crate) options: ProviderOptions,
    /// What a Bedrock provider signs with: its access keys, the instance
    /// role (IMDSv2), or keys that cannot be used. A provider with a
    /// Bedrock API key (an `Authorization` header) has no keys and is
    /// never signed. Only read by the Bedrock adapter.
    pub(crate) aws: Credential,
    /// The slowest generation the provider's streams may keep up.
    pub(crate) min_speed: Option<think_watch_gateway::proxy::min_speed::MinSpeed>,
}

impl ProviderMaterials {
    /// Decrypt a stored provider row into adapter inputs.
    ///
    /// Failures degrade rather than abort, keeping the gateway up with a
    /// degraded provider instead of refusing to boot: a header that won't
    /// decrypt is dropped (logged by `decrypt_headers_from_config`), and a
    /// Bedrock provider whose secret won't decrypt refuses its requests
    /// until the keys are saved again. It does not fall back to the
    /// instance role: that would sign with a different identity than the
    /// one configured.
    pub(crate) fn from_provider(
        provider: &Provider,
        encryption_key: &str,
        db: Option<&sqlx::PgPool>,
    ) -> Self {
        let headers = crate::handlers::providers::decrypt_headers_from_config(
            &provider.config_json,
            encryption_key,
            &provider.name,
        )
        .into_iter()
        .map(|h| (h.key, h.value))
        .collect();

        // `access_key_id` is not sensitive; `secret_access_key` is
        // wrapped as `{"$enc": ...}` at rest.
        let access_key = provider
            .config_json
            .get("aws_access_key_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let read_secret = |field| {
            provider
                .config_json
                .get(field)
                .map(|value| {
                    crate::handlers::providers::decrypt_secret_from_json(value, encryption_key)
                })
                .transpose()
        };
        let credentials = read_secret("aws_secret_access_key")
            .and_then(|secret| read_secret("aws_session_token").map(|token| (secret, token)));
        let aws = match credentials {
            Ok((secret, token)) => Credential::from_keys_with_token(
                access_key,
                secret.unwrap_or_default(),
                token.filter(|value| !value.is_empty()),
            ),
            Err(e) if !access_key.is_empty() => {
                tracing::error!(
                    provider = %provider.name,
                    "Failed to decrypt a Bedrock credential: {e}"
                );
                Credential::Unusable("The stored Bedrock credential could not be decrypted".into())
            }
            Err(_) => Credential::InstanceRole,
        };

        Self {
            name: provider.name.clone(),
            provider_type: provider.provider_type.clone(),
            base_url: provider.base_url.clone(),
            headers,
            api_version: provider
                .config_json
                .get("api_version")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            protocol: provider
                .config_json
                .get("upstream_protocol")
                .and_then(serde_json::Value::as_str)
                .and_then(UpstreamProtocol::from_provider_config),
            preset: provider
                .config_json
                .get("preset")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            chatgpt: db
                .filter(|_| provider.provider_type == chatgpt_account::PROVIDER_TYPE)
                .map(|db| {
                    Arc::new(Account::new(
                        db.clone(),
                        provider.id,
                        encryption_key.to_string(),
                    ))
                }),
            oauth: db
                .filter(|_| provider.config_json.get(OAUTH_CREDENTIAL_FIELD).is_some())
                .map(|db| {
                    Arc::new(OAuthAccount::new(
                        db.clone(),
                        provider.id,
                        encryption_key.to_string(),
                    ))
                }),
            ephemeral_oauth: None,
            aws,
            options: ProviderOptions::from_config(&provider.config_json),
            min_speed: think_watch_gateway::proxy::min_speed::MinSpeed::from_row(
                provider.min_speed_tokens_per_sec,
                provider.min_speed_window_secs,
            ),
        }
    }

    /// The credentials this provider sends, for outbound redaction to
    /// recognise by value (`guard_policy::saved`).
    pub(crate) fn credentials(
        &self,
    ) -> think_watch_common::guard_policy::saved::ProviderCredentials<'_> {
        think_watch_common::guard_policy::saved::ProviderCredentials {
            name: &self.name,
            base_url: &self.base_url,
            headers: &self.headers,
            aws_secret_access_key: match &self.aws {
                Credential::Keys {
                    secret_access_key, ..
                } => Some(secret_access_key),
                _ => None,
            },
            aws_session_token: match &self.aws {
                Credential::Keys { session_token, .. } => session_token.as_deref(),
                _ => None,
            },
        }
    }
}

/// Build the upstream for a provider.
///
/// One per provider, not one per dialect: a provider record can serve
/// several wire formats (an aggregator answering `anthropic.*` on
/// `/v1/messages` and everything else on `/v1/chat/completions`), but
/// the host and the credentials are the same for all of them. Which
/// format a request goes out in is decided per route.
pub(crate) fn build_upstream(
    m: &ProviderMaterials,
    state: &crate::app::AppState,
    id: uuid::Uuid,
) -> Result<Arc<Upstream>, think_watch_common::errors::AppError> {
    let shape = match m.provider_type.as_str() {
        chatgpt_account::PROVIDER_TYPE => Shape::Chatgpt(
            m.chatgpt
                .as_ref()
                .expect("saved ChatGPT provider needs its credential store")
                .clone(),
        ),
        "azure_openai" => Shape::Azure {
            api_version: m
                .api_version
                .clone()
                .unwrap_or_else(|| AZURE_DEFAULT_API_VERSION.to_string()),
        },
        "bedrock" => bedrock_shape(m),
        _ => Shape::Standard,
    };
    let mut upstream =
        Upstream::new(&m.base_url, m.headers.clone(), shape, &m.name).with_min_speed(m.min_speed);
    let egress = &state.provider_egress;
    upstream.quota = Some(think_watch_gateway::provider_quota::Gate {
        redis: state.redis.clone(),
        id,
    });
    let outbound = |proxy: &str| {
        if m.provider_type == chatgpt_account::PROVIDER_TYPE {
            let config = tw_config::Config {
                proxies: egress.core_proxies(),
                ..Default::default()
            };
            return think_watch_gateway::proxy::transport::chatgpt_proxy_client(proxy, &config)
                .map_err(|_| {
                    think_watch_common::errors::AppError::BadRequest("Invalid ChatGPT proxy".into())
                });
        }
        egress.client(proxy)
    };
    if let Some(proxy) = m.options.proxy.as_deref() {
        upstream.client = outbound(proxy)?;
    }
    if m.options.on_proxy_fail == tw_config::OnProxyFail::Direct
        && m.options.proxy.as_deref() != Some(tw_config::DIRECT)
    {
        upstream.direct_client = Some(outbound(tw_config::DIRECT)?);
    }
    upstream.oauth = m.oauth.clone();
    upstream.forward_client_identity = m.options.forward_client_identity;
    upstream.use_client_prompt_cache_key = m.options.use_client_prompt_cache_key;
    upstream.reasoning_history = m.options.reasoning_history;
    upstream.reasoning_history_group = m.options.reasoning_history_group.clone();
    upstream.on_proxy_fail = m.options.on_proxy_fail;
    upstream.extra_body = m.options.extra_body.clone();
    upstream.max_concurrent = m.options.max_concurrent;
    upstream.usage_limits = m.options.limits.clone().into();
    Ok(Arc::new(upstream))
}

pub(crate) fn bedrock_upstream(m: &ProviderMaterials) -> Upstream {
    Upstream::new(&m.base_url, m.headers.clone(), bedrock_shape(m), &m.name)
}

fn bedrock_shape(m: &ProviderMaterials) -> Shape {
    Shape::Bedrock {
        signer: Arc::new(Signer::new(m.base_url.clone(), m.aws.clone())),
    }
}

/// The API version an Azure deployment is addressed with when the
/// provider row names none.
const AZURE_DEFAULT_API_VERSION: &str = "2024-12-01-preview";

#[cfg(test)]
mod tests {
    use serde_json::json;
    use think_watch_common::json_secret::JsonSecret;

    use super::*;

    fn bedrock_row(config: serde_json::Value) -> Provider {
        Provider {
            id: uuid::Uuid::nil(),
            name: "br".into(),
            display_name: "br".into(),
            provider_type: "bedrock".into(),
            base_url: "us-east-1".into(),
            is_active: true,
            config_json: config,
            created_at: chrono::Utc::now(),
            deleted_at: None,
            min_speed_tokens_per_sec: None,
            min_speed_window_secs: 20,
        }
    }

    #[test]
    fn a_secret_that_will_not_decrypt_refuses_instead_of_switching_identity() {
        let key = hex::encode([0u8; 32]);
        let row = |secret: serde_json::Value| {
            bedrock_row(json!({"aws_access_key_id": "AKIA", "aws_secret_access_key": secret}))
        };

        // Encrypted under another key: the instance role must not stand in
        let foreign = JsonSecret::encrypt("s3cret", &hex::encode([1u8; 32]))
            .unwrap()
            .to_json();
        let m = ProviderMaterials::from_provider(&row(foreign), &key, None);
        assert!(matches!(m.aws, Credential::Unusable(_)), "{:?}", m.aws);

        let ours = JsonSecret::encrypt("s3cret", &key).unwrap().to_json();
        let m = ProviderMaterials::from_provider(&row(ours), &key, None);
        assert_eq!(
            m.aws,
            Credential::Keys {
                access_key_id: "AKIA".into(),
                secret_access_key: "s3cret".into(),
                session_token: None,
            }
        );

        // No keys at all: the instance role, as before
        let m = ProviderMaterials::from_provider(&bedrock_row(json!({})), &key, None);
        assert_eq!(m.aws, Credential::InstanceRole);
    }
}
