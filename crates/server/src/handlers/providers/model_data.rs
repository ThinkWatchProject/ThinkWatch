//! Public model references. No provider material or live inference is needed.
use super::{AppError, AppState, AuthUser, Json, State};
use think_watch_gateway::proxy;
use tw_api::{FingerprintReport, FingerprintSample, ModelDataSource};

pub async fn catalog(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<ModelDataSource>>, AppError> {
    user.require_global_permission(&state.db, "providers:read")
        .await?;
    Ok(Json(proxy::model_data().await))
}

pub async fn refresh(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<ModelDataSource>>, AppError> {
    user.require_global_permission(&state.db, "providers:update")
        .await?;
    user.require_global_permission(&state.db, "providers:read")
        .await?;
    proxy::refresh_model_data().await;
    Ok(Json(proxy::model_data().await))
}

pub async fn fingerprint(
    user: AuthUser,
    State(state): State<AppState>,
    Json(samples): Json<Vec<FingerprintSample>>,
) -> Result<Json<FingerprintReport>, AppError> {
    user.require_global_permission(&state.db, "providers:read")
        .await?;
    Ok(Json(tw_gateway::fingerprint::analyze(samples).await))
}
