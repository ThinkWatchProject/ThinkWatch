//! Enterprise admin sessions for Core provider account authorization.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, types::Json as DbJson};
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
    proxy: Option<String>,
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

async fn read(db: &PgPool, owner: Uuid, id: Uuid) -> Result<Session, AppError> {
    let session: Option<DbJson<Session>> = sqlx::query_scalar(
        "SELECT session FROM provider_account_login_sessions
         WHERE id = $1 AND owner_id = $2 AND expires_at > now()",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(db)
    .await?;
    session.map(|DbJson(session)| session).ok_or_else(expired)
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

    let http = super::outbound_client(&state, request.proxy.as_deref())?;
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
    let pending = Session {
        provider_id: request.provider_id,
        kind: request.kind,
        outcome: Outcome::Pending,
    };
    let ttl = i64::try_from(login.expires_in_secs).unwrap_or(TTL);
    sqlx::query(
        "INSERT INTO provider_account_login_sessions (id, owner_id, session, expires_at)
         VALUES ($1, $2, $3, now() + make_interval(secs => $4::bigint::double precision))",
    )
    .bind(id)
    .bind(auth.claims.sub)
    .bind(DbJson(&pending))
    .bind(ttl)
    .execute(&state.db)
    .await?;
    tokio::spawn(finish(state, id, pending, http, authorization));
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
    id: Uuid,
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
            let active = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM provider_account_login_sessions
                 WHERE id = $1 AND expires_at > now())",
            )
            .bind(id)
            .fetch_one(&state.db)
            .await;
            if matches!(active, Ok(false)) {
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
    // Updating only live rows keeps cancelled or expired sessions gone.
    if let Err(error) = sqlx::query(
        "UPDATE provider_account_login_sessions
         SET session = $2, expires_at = now() + make_interval(secs => $3::bigint::double precision)
         WHERE id = $1 AND expires_at > now()",
    )
    .bind(id)
    .bind(DbJson(session))
    .bind(TTL)
    .execute(&state.db)
    .await
    {
        tracing::warn!(%id, %error, "Could not save provider authorization result");
    }
}

pub async fn status(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Status>, AppError> {
    let session = read(&state.db, auth.claims.sub, id).await?;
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
    let session = read(&state.db, auth.claims.sub, id).await?;
    auth.require_global_permission(&state.db, permission(session.provider_id))
        .await?;
    sqlx::query("DELETE FROM provider_account_login_sessions WHERE id = $1 AND owner_id = $2")
        .bind(id)
        .bind(auth.claims.sub)
        .execute(&state.db)
        .await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Claim the approval inside the provider write transaction. Rollback
/// restores it, and competing saves can only claim it once.
pub(super) async fn claim(
    tx: &mut PgConnection,
    owner: Uuid,
    id: Uuid,
    provider_id: Option<Uuid>,
    kind: Kind,
) -> Result<Value, AppError> {
    let session: Option<DbJson<Session>> = sqlx::query_scalar(
        "DELETE FROM provider_account_login_sessions
         WHERE id = $1 AND owner_id = $2 AND expires_at > clock_timestamp()
         RETURNING session",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(tx)
    .await?;
    session
        .ok_or_else(expired)?
        .0
        .approved_for(provider_id, kind)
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
    fn an_approval_is_bound_to_the_provider_and_service() {
        let provider_id = Some(Uuid::new_v4());
        let approved = || Session {
            provider_id,
            kind: Kind::Bigmodel,
            outcome: Outcome::Approved {
                credential: json!({"$enc": "test"}),
            },
        };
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
