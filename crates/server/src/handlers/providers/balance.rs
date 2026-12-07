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
    let client = super::outbound_client(options.proxy, (**state.http_client.load()).clone())?;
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
