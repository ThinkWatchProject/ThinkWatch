use axum::{
    Json,
    extract::{Path, State},
};
use think_watch_common::errors::AppError;
use tw_gateway::balances::{self, Detection, Plan, Step};
use uuid::Uuid;

use crate::{app::AppState, middleware::auth_guard::AuthUser};

/// Read the saved provider's balance using Core's source detection and parser.
pub async fn read_balance(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Option<tw_api::Balance>>, AppError> {
    auth.require_global_permission(&state.db, "providers:read")
        .await?;
    let provider = super::repo::find_live(&state.db, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".into()))?;
    if matches!(provider.provider_type.as_str(), super::CHATGPT | "bedrock")
        || provider.config_json.get("signed_in").is_some()
    {
        return Ok(Json(None));
    }
    let options = super::ProviderOptions::from_config(&provider.config_json);
    let Some(plan) = balances::plan(options.balance, &provider.base_url) else {
        return Ok(Json(None));
    };
    super::validate_base_url(
        &provider.provider_type,
        &provider.base_url,
        &state.url_validator,
    )?;
    let headers = super::decrypt_headers_from_config(
        &provider.config_json,
        &state.config.encryption_key,
        &provider.name,
    );
    let provider_config = tw_config::Provider {
        headers: tw_config::Headers::new(
            headers
                .into_iter()
                .map(|header| tw_config::Header {
                    name: header.key,
                    value: tw_config::Secret::new(header.value),
                })
                .collect(),
        ),
        ..Default::default()
    };
    let Some(authorization) = balances::authorization(&provider_config) else {
        return Ok(Json(None));
    };
    let step = match plan {
        Plan::Known(source) => Step::Read(source),
        Plan::Detect => Step::Detect,
    };
    let client = super::outbound_client(&state, options.proxy.as_deref())?;
    let result = balances::run(&client, step, &provider.base_url, &authorization).await;
    if let Some(Detection::Undecided(error)) = result.detection {
        return Err(AppError::ServiceUnavailable(error.text));
    }
    Ok(Json(result.read.map(|(source, reading)| {
        balances::tracker::fresh(
            source,
            reading,
            chrono::Utc::now().timestamp_millis().max(0) as u64,
        )
    })))
}

/// Fetch only the subscription's quota fields. Credentials, email and
/// upstream account metadata stay on the server.
pub async fn read_subscription_quota(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Option<tw_api::ChatgptUsage>>, AppError> {
    use tw_gateway::{chatgpt, glm};
    auth.require_global_permission(&state.db, "providers:read")
        .await?;
    let provider = super::repo::find_live(&state.db, id)
        .await?
        .filter(|provider| provider.is_active)
        .ok_or_else(|| AppError::NotFound("Active provider not found".into()))?;
    let options = super::ProviderOptions::from_config(&provider.config_json);
    let client = super::outbound_client(&state, options.proxy.as_deref())?;
    let unavailable =
        || AppError::ServiceUnavailable("The subscription quota could not be read".into());
    if provider.provider_type == super::CHATGPT {
        use think_watch_gateway::chatgpt_account::Account;
        let account = Account::new(state.db.clone(), id, state.config.encryption_key.clone());
        let url = chatgpt::wham_url(chatgpt::BASE_URL, "usage");
        let headers = account
            .headers(&client, None)
            .await
            .map_err(|_| unavailable())?;
        let sent_at = std::time::Instant::now();
        let mut response =
            chatgpt::account_api::send(&client, reqwest::Method::GET, &url, &headers, None)
                .await
                .map_err(|_| unavailable())?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            let fresh = account
                .headers_after_401(&client, &headers, sent_at)
                .await
                .map_err(|_| unavailable())?;
            if fresh != headers {
                drop(response);
                response =
                    chatgpt::account_api::send(&client, reqwest::Method::GET, &url, &fresh, None)
                        .await
                        .map_err(|_| unavailable())?;
            }
        }
        let value = chatgpt::account_api::decode(response)
            .await
            .map_err(|_| unavailable())?;
        let (usage, _) = chatgpt::account_api::usage(
            &value,
            chrono::Utc::now().timestamp_millis().max(0) as u64,
        );
        return Ok(Json(Some(usage)));
    }
    let Some(url) = glm::Sites::default().quota_url(&provider.base_url) else {
        return Ok(Json(None));
    };
    let Some(key) = super::decrypt_headers_from_config(
        &provider.config_json,
        &state.config.encryption_key,
        &provider.name,
    )
    .into_iter()
    .find(|header| header.key.eq_ignore_ascii_case("x-api-key") && !header.value.is_empty()) else {
        return Ok(Json(None));
    };
    match glm::read(&client, &url, &key.value).await {
        glm::Answer::Quota(quota) => Ok(Json(Some(tw_api::ChatgptUsage {
            windows: quota
                .windows
                .iter()
                .map(tw_api::QuotaWindow::from)
                .collect(),
            reset_credits: None,
        }))),
        glm::Answer::NoPlan => Ok(Json(None)),
        glm::Answer::Rejected | glm::Answer::Failed => Err(unavailable()),
    }
}
