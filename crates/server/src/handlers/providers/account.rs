//! Enterprise admin sessions for Core provider account authorization.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
};
use fred::{
    interfaces::KeysInterface,
    types::{Expiration, SetOptions},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use think_watch_common::errors::AppError;
use think_watch_gateway::chatgpt_account::{Credential, PROVIDER_TYPE};
use tw_gateway::{
    chatgpt::{self, device},
    zai,
};
use uuid::Uuid;

use crate::{app::AppState, middleware::auth_guard::AuthUser};

const TTL: i64 = 15 * 60;

#[derive(Deserialize)]
pub struct Start {
    provider_id: Option<Uuid>,
    #[serde(default)]
    kind: Kind,
    proxy: Option<think_watch_gateway::proxy::transport::ProviderProxy>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    #[default]
    Chatgpt,
    Zai,
    Bigmodel,
}

impl Kind {
    fn zai_family(self) -> Option<zai::Family> {
        match self {
            Self::Chatgpt => None,
            Self::Zai => Some(zai::Family::Zai),
            Self::Bigmodel => Some(zai::Family::Bigmodel),
        }
    }

    pub(super) fn for_zai_endpoint(url: &str) -> Option<Self> {
        let endpoints = zai::Endpoints::default();
        [Self::Zai, Self::Bigmodel].into_iter().find(|kind| {
            kind.zai_family()
                .is_some_and(|family| endpoints.upstream(family) == url.trim_end_matches('/'))
        })
    }

    pub(super) fn matches_provider(self, provider_type: &str, url: &str) -> bool {
        match self {
            Self::Chatgpt => provider_type == PROVIDER_TYPE && url == chatgpt::BASE_URL,
            _ => provider_type == "anthropic" && Self::for_zai_endpoint(url) == Some(self),
        }
    }

    pub(super) fn signed_in(self) -> Option<tw_config::SignedIn> {
        self.zai_family().map(zai::Family::signed_in)
    }
}

#[derive(Serialize, Deserialize)]
struct Session {
    provider_id: Option<Uuid>,
    kind: Kind,
    outcome: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Pending,
    Approved { credential: Value },
    Failed { message: String },
}

#[derive(Serialize)]
pub struct Status {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

fn key(user: Uuid, id: Uuid) -> String {
    format!("provider:account-login:{user}:{id}")
}

fn permission(provider_id: Option<Uuid>) -> &'static str {
    if provider_id.is_some() {
        "providers:update"
    } else {
        "providers:create"
    }
}

fn expired() -> AppError {
    AppError::NotFound("The provider authorization session has expired".into())
}

async fn read(state: &AppState, key: &str) -> Result<Session, AppError> {
    let json: Option<String> = state.redis.get(key).await?;
    serde_json::from_str(&json.ok_or_else(expired)?).map_err(|e| anyhow::Error::from(e).into())
}

pub async fn start(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(request): Json<Start>,
) -> Result<Json<tw_api::ChatgptLogin>, AppError> {
    auth.require_global_permission(&state.db, permission(request.provider_id))
        .await?;
    if let Some(id) = request.provider_id {
        let provider = crate::services::provider_repository::find_live(&state.db, id)
            .await?
            .ok_or_else(|| AppError::NotFound("Provider not found".into()))?;
        if !request
            .kind
            .matches_provider(&provider.provider_type, &provider.base_url)
        {
            return Err(AppError::BadRequest(
                "This account does not match the provider".into(),
            ));
        }
    }

    let http = super::outbound_client(request.proxy, (**state.http_client.load()).clone())?;
    let endpoints = zai::Endpoints::default();
    let id = Uuid::new_v4();
    let mut login = tw_api::ChatgptLogin {
        id: id.to_string(),
        authorize_url: None,
        user_code: None,
        verification_url: None,
        expires_in_secs: TTL as u64,
    };
    let authorization = if let Some(family) = request.kind.zai_family() {
        let flow = zai::request(&http, &endpoints, family).await.map_err(|_| {
            AppError::ServiceUnavailable("Could not start the provider authorization".into())
        })?;
        login.expires_in_secs = flow.expires_in().as_secs().max(1);
        login.authorize_url = Some(flow.authorize_url().to_string());
        Authorization::Zai {
            flow,
            endpoints,
            family,
        }
    } else {
        let code = device::request(&http, chatgpt::ISSUER).await.map_err(|(status, _)| {
            if status == reqwest::StatusCode::CONFLICT {
                AppError::Conflict("ChatGPT device authorization is unavailable. Check the account's device-code sign-in setting.".into())
            } else {
                AppError::ServiceUnavailable("Could not start the ChatGPT authorization".into())
            }
        })?;
        login.user_code = Some(code.user_code().to_owned());
        login.verification_url = Some(chatgpt::device_page_url(chatgpt::ISSUER));
        Authorization::Chatgpt(code)
    };
    let redis_key = key(auth.claims.sub, id);
    let pending = Session {
        provider_id: request.provider_id,
        kind: request.kind,
        outcome: Outcome::Pending,
    };
    let json = serde_json::to_string(&pending).map_err(anyhow::Error::from)?;
    let _: Option<String> = state
        .redis
        .set(
            redis_key.as_str(),
            json,
            Some(Expiration::EX(TTL)),
            None,
            false,
        )
        .await?;
    tokio::spawn(finish(state, redis_key, pending, http, authorization));
    Ok(Json(login))
}

enum Authorization {
    Chatgpt(device::DeviceCode),
    Zai {
        flow: zai::Flow,
        endpoints: zai::Endpoints,
        family: zai::Family,
    },
}

enum AuthorizationError {
    Expired,
    Failed,
}

async fn finish(
    state: AppState,
    redis_key: String,
    mut session: Session,
    http: reqwest::Client,
    authorization: Authorization,
) {
    let authorized = async {
        let encryption_key = &state.config.encryption_key;
        match authorization {
            Authorization::Chatgpt(code) => device::wait(
                &http,
                chatgpt::ISSUER,
                chatgpt::TOKEN_ENDPOINT,
                code,
                Duration::from_secs(TTL as u64),
            )
            .await
            .map_err(|error| match error {
                device::WaitError::Expired => AuthorizationError::Expired,
                device::WaitError::Failed(_) => AuthorizationError::Failed,
            })
            .and_then(|tokens| {
                Credential::from_tokens(&tokens)
                    .encrypt(encryption_key)
                    .map_err(|_| AuthorizationError::Failed)
            }),
            Authorization::Zai {
                flow,
                endpoints,
                family,
            } => zai::wait(&http, &endpoints, family, flow)
                .await
                .map_err(|error| match error {
                    zai::WaitError::Expired => AuthorizationError::Expired,
                    zai::WaitError::Failed(_) => AuthorizationError::Failed,
                })
                .and_then(|(key, _)| {
                    super::encrypt_secret_to_json(&key, encryption_key)
                        .map_err(|_| AuthorizationError::Failed)
                }),
        }
    };
    let cancelled = async {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if matches!(state.redis.exists::<u32, _>(&redis_key).await, Ok(0)) {
                return;
            }
        }
    };
    let result = tokio::select! {
        result = authorized => result,
        () = cancelled => return,
    };
    session.outcome = match result {
        Ok(credential) => Outcome::Approved { credential },
        Err(AuthorizationError::Expired) => Outcome::Failed {
            message: "The provider authorization session has expired".into(),
        },
        Err(AuthorizationError::Failed) => Outcome::Failed {
            message: "Provider authorization failed. Start a new authorization to try again."
                .into(),
        },
    };
    if let Ok(json) = serde_json::to_string(&session) {
        // An already-cancelled or expired session cannot be recreated.
        let _: Result<Option<String>, _> = state
            .redis
            .set(
                redis_key,
                json,
                Some(Expiration::EX(TTL)),
                Some(SetOptions::XX),
                false,
            )
            .await;
    }
}

pub async fn status(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Status>, AppError> {
    let session = read(&state, &key(auth.claims.sub, id)).await?;
    auth.require_global_permission(&state.db, permission(session.provider_id))
        .await?;
    Ok(Json(session.public_status()))
}

impl Session {
    fn public_status(&self) -> Status {
        let (status, message) = match &self.outcome {
            Outcome::Pending => ("pending", None),
            Outcome::Approved { .. } => ("approved", None),
            Outcome::Failed { message } => ("failed", Some(message.clone())),
        };
        Status { status, message }
    }
}

pub async fn cancel(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<axum::http::StatusCode, AppError> {
    let redis_key = key(auth.claims.sub, id);
    let session = read(&state, &redis_key).await?;
    auth.require_global_permission(&state.db, permission(session.provider_id))
        .await?;
    let _: u32 = state.redis.del(redis_key).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub(super) struct Approved {
    redis_key: String,
    pub credential: Value,
}

impl Approved {
    pub async fn read(
        state: &AppState,
        user: Uuid,
        id: Uuid,
        provider_id: Option<Uuid>,
        kind: Kind,
    ) -> Result<Self, AppError> {
        let redis_key = key(user, id);
        let session = read(state, &redis_key).await?;
        let credential = session.approved_for(provider_id, kind)?;
        Ok(Self {
            redis_key,
            credential,
        })
    }

    /// An approved session never changes. Cancel and competing saves can
    /// remove it, so consume it atomically before committing the SQL write.
    pub async fn consume(self, redis: &fred::clients::Client) -> Result<(), AppError> {
        let consumed: u32 = redis.del(self.redis_key).await?;
        if consumed != 1 {
            return Err(expired());
        }
        Ok(())
    }
}

impl Session {
    fn approved_for(self, provider_id: Option<Uuid>, kind: Kind) -> Result<Value, AppError> {
        if self.provider_id == provider_id
            && self.kind == kind
            && let Outcome::Approved { credential } = self.outcome
        {
            return Ok(credential);
        }
        Err(AppError::Conflict(
            "Finish the authorization for this provider first".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_approval_is_bound_to_the_user_provider_and_service() {
        let user = Uuid::new_v4();
        let id = Uuid::new_v4();
        let provider_id = Some(Uuid::new_v4());
        let approved = || Session {
            provider_id,
            kind: Kind::Bigmodel,
            outcome: Outcome::Approved {
                credential: json!({"$enc": "test"}),
            },
        };
        assert_ne!(key(user, id), key(Uuid::new_v4(), id));
        assert!(approved().approved_for(None, Kind::Bigmodel).is_err());
        assert!(approved().approved_for(provider_id, Kind::Zai).is_err());
        assert_eq!(
            approved()
                .approved_for(provider_id, Kind::Bigmodel)
                .unwrap(),
            json!({"$enc": "test"})
        );
        assert_eq!(
            serde_json::to_value(approved().public_status()).unwrap(),
            json!({"status":"approved"})
        );
    }

    #[tokio::test]
    #[ignore = "requires a test Redis server"]
    async fn a_session_can_be_consumed_once_and_cancellation_wins() {
        use fred::interfaces::ClientLike;
        let config = fred::types::config::Config::from_url(
            &std::env::var("THINKWATCH_TEST_REDIS_URL").unwrap(),
        )
        .unwrap();
        let redis = fred::clients::Client::new(config, None, None, None);
        redis.init().await.unwrap();
        let redis_key = key(Uuid::new_v4(), Uuid::new_v4());
        let approval = || Approved {
            redis_key: redis_key.clone(),
            credential: json!({"$enc": "example"}),
        };
        let _: () = redis
            .set(
                &redis_key,
                "approved",
                Some(Expiration::EX(30)),
                None,
                false,
            )
            .await
            .unwrap();
        let (first, second) = tokio::join!(approval().consume(&redis), approval().consume(&redis));
        assert_ne!(first.is_ok(), second.is_ok());

        let _: () = redis
            .set(
                &redis_key,
                "approved",
                Some(Expiration::EX(30)),
                None,
                false,
            )
            .await
            .unwrap();
        let _: u32 = redis.del(&redis_key).await.unwrap();
        assert!(approval().consume(&redis).await.is_err());
    }

    #[test]
    fn an_account_is_bound_to_its_core_service_endpoint() {
        let endpoints = zai::Endpoints::default();
        assert!(
            Kind::Bigmodel.matches_provider("anthropic", endpoints.upstream(zai::Family::Bigmodel))
        );
        assert!(
            !Kind::Bigmodel.matches_provider("anthropic", endpoints.upstream(zai::Family::Zai))
        );
        assert!(
            !Kind::Bigmodel.matches_provider("openai", endpoints.upstream(zai::Family::Bigmodel))
        );
        assert!(!Kind::Chatgpt.matches_provider(PROVIDER_TYPE, "https://example.org"));
    }
}
