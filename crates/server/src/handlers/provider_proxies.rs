use std::collections::{BTreeSet, HashMap};

use axum::{
    Json,
    extract::{Path, State},
    http::{StatusCode, uri::Authority},
};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use think_watch_common::{crypto, errors::AppError};
use tw_config::ProxyKind;
use uuid::Uuid;

use crate::{app::AppState, middleware::auth_guard::AuthUser, provider_egress::ManagedProxy};

#[derive(Serialize)]
pub struct ProxyView {
    id: Option<Uuid>,
    name: String,
    kind: Option<String>,
    addr: Option<String>,
    username: Option<String>,
    providers: i64,
}

#[derive(Deserialize)]
pub struct CreateProxy {
    name: String,
    #[serde(flatten)]
    config: ProxyConfig,
}

#[derive(Deserialize)]
pub struct ProxyConfig {
    kind: ProxyKind,
    addr: String,
    auth: Option<ProxyAuth>,
}

#[derive(Deserialize)]
struct ProxyAuth {
    username: String,
    password: Option<String>,
}

pub async fn list_names(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<String>>, AppError> {
    auth.require_global_permission(&state.db, "providers:read")
        .await?;
    let mut names: BTreeSet<_> =
        sqlx::query_scalar::<_, String>("SELECT name FROM provider_proxies")
            .fetch_all(&state.db)
            .await?
            .into_iter()
            .collect();
    names.extend(state.provider_egress.deployment_names().map(str::to_owned));
    Ok(Json(names.into_iter().collect()))
}

pub async fn list(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<ProxyView>>, AppError> {
    auth.require_global_permission(&state.db, "providers:read")
        .await?;
    let counts: HashMap<String, i64> = sqlx::query_as(
        "SELECT config_json #>> '{options,proxy}' AS proxy, count(*)
         FROM providers
         WHERE deleted_at IS NULL AND config_json #>> '{options,proxy}' IS NOT NULL
         GROUP BY proxy",
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .collect();
    let mut proxies: Vec<_> = state
        .provider_egress
        .deployment_names()
        .map(|name| ProxyView {
            id: None,
            name: name.to_owned(),
            kind: None,
            addr: None,
            username: None,
            providers: counts.get(name).copied().unwrap_or_default(),
        })
        .collect();
    // Only public fields are needed for listing and populating the edit form.
    let managed = sqlx::query_as::<_, (Uuid, String, String, String, Option<String>)>(
        "SELECT id, name, kind, addr, username FROM provider_proxies",
    )
    .fetch_all(&state.db)
    .await?;
    for (id, name, kind, addr, username) in managed {
        if !state.provider_egress.is_deployment_name(&name) {
            proxies.push(ProxyView {
                providers: counts.get(&name).copied().unwrap_or_default(),
                id: Some(id),
                name,
                kind: Some(kind),
                addr: Some(addr),
                username,
            });
        }
    }
    proxies.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(Json(proxies))
}

impl ProxyConfig {
    fn prepare(
        self,
        id: Uuid,
        name: String,
        existing: Option<&ManagedProxy>,
        encryption_key: &str,
    ) -> Result<ManagedProxy, AppError> {
        let addr = self.addr.trim().to_owned();
        let valid_addr = addr.len() <= 320
            && !addr.contains(['@', '/', '\\', '?', '#'])
            && addr
                .parse::<Authority>()
                .is_ok_and(|authority| authority.port_u16().is_some_and(|port| port != 0))
            && url::Url::parse(&format!("http://{addr}")).is_ok();
        if !valid_addr {
            return Err(AppError::BadRequest(
                "Enter a proxy address as host:port, without a scheme or credentials".into(),
            ));
        }
        let kind = self.kind.slug().to_owned();
        let mut proxy = ManagedProxy {
            id,
            name,
            kind,
            addr,
            username: None,
            password_encrypted: None,
        };
        if let Some(auth) = self.auth {
            let max_len = match self.kind {
                ProxyKind::Socks5 | ProxyKind::Socks5h => 255,
                ProxyKind::Http | ProxyKind::Https => 1024,
            };
            if auth.username.is_empty()
                || auth.username.len() > max_len
                || auth.username.chars().any(char::is_control)
            {
                return Err(AppError::BadRequest("Invalid proxy username".into()));
            }
            let ciphertext = match auth.password {
                Some(password) => {
                    if password.is_empty() || password.len() > max_len {
                        return Err(AppError::BadRequest("Invalid proxy password length".into()));
                    }
                    let key = crypto::parse_encryption_key(encryption_key)?;
                    crypto::encrypt(password.as_bytes(), &key)?
                }
                None => existing
                    .filter(|previous| {
                        previous.addr == proxy.addr
                            && previous.kind == proxy.kind
                            && previous.username.as_deref() == Some(&auth.username)
                    })
                    .and_then(|previous| previous.password_encrypted.clone())
                    .ok_or_else(|| {
                        AppError::BadRequest("Enter the proxy password for these settings".into())
                    })?,
            };
            proxy.username = Some(auth.username);
            proxy.password_encrypted = Some(ciphertext);
        }
        proxy.client(encryption_key)?;
        Ok(proxy)
    }
}

async fn lock_proxy(
    state: &AppState,
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<ManagedProxy, AppError> {
    let proxy = sqlx::query_as::<_, ManagedProxy>(
        "SELECT * FROM provider_proxies WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::NotFound("Proxy not found".into()))?;
    if state.provider_egress.is_deployment_name(&proxy.name) {
        return Err(AppError::Conflict(
            "This proxy is managed by the deployment".into(),
        ));
    }
    Ok(proxy)
}

async fn apply_change(state: &AppState, auth: &AuthUser, event: &str, id: Uuid, name: &str) {
    state.audit.log(
        auth.audit(event)
            .resource("provider_proxy")
            .resource_id(id.to_string())
            .detail(serde_json::json!({ "name": name })),
    );
    crate::app::rebuild_gateway_router(state).await;
}

pub async fn create(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateProxy>,
) -> Result<(StatusCode, Json<Uuid>), AppError> {
    auth.require_global_permission(&state.db, "settings:write")
        .await?;
    let name = req.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err(AppError::BadRequest("Invalid proxy name".into()));
    }
    if name == "default" || state.provider_egress.is_deployment_name(&name) {
        return Err(AppError::Conflict(
            "This proxy name is reserved or already in use".into(),
        ));
    }
    let proxy = req
        .config
        .prepare(Uuid::new_v4(), name, None, &state.config.encryption_key)?;
    sqlx::query(
        "INSERT INTO provider_proxies (id, name, kind, addr, username, password_encrypted)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(proxy.id)
    .bind(&proxy.name)
    .bind(&proxy.kind)
    .bind(&proxy.addr)
    .bind(&proxy.username)
    .bind(&proxy.password_encrypted)
    .execute(&state.db)
    .await?;
    apply_change(
        &state,
        &auth,
        "provider_proxy.created",
        proxy.id,
        &proxy.name,
    )
    .await;
    Ok((StatusCode::CREATED, Json(proxy.id)))
}

pub async fn update(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<ProxyConfig>,
) -> Result<Json<Uuid>, AppError> {
    auth.require_global_permission(&state.db, "settings:write")
        .await?;
    let mut tx = state.db.begin().await?;
    let existing = lock_proxy(&state, &mut tx, id).await?;
    let proxy = req.prepare(
        id,
        existing.name.clone(),
        Some(&existing),
        &state.config.encryption_key,
    )?;
    sqlx::query(
        "UPDATE provider_proxies SET kind = $2, addr = $3, username = $4, password_encrypted = $5
         WHERE id = $1",
    )
    .bind(id)
    .bind(&proxy.kind)
    .bind(&proxy.addr)
    .bind(&proxy.username)
    .bind(&proxy.password_encrypted)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    apply_change(&state, &auth, "provider_proxy.updated", id, &proxy.name).await;
    Ok(Json(id))
}

pub async fn remove(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Uuid>, AppError> {
    auth.require_global_permission(&state.db, "settings:write")
        .await?;
    let mut tx = state.db.begin().await?;
    let proxy = lock_proxy(&state, &mut tx, id).await?;
    let in_use = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM providers
         WHERE deleted_at IS NULL AND config_json #>> '{options,proxy}' = $1)",
    )
    .bind(&proxy.name)
    .fetch_one(&mut *tx)
    .await?;
    if in_use {
        return Err(AppError::Conflict(
            "Remove this proxy from its providers first".into(),
        ));
    }
    let used_by_web_tools = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM system_settings
         WHERE key = $1 AND value #>> '{execution,proxy}' = $2)",
    )
    .bind(think_watch_gateway::proxy::HostedWebSettings::KEY)
    .bind(&proxy.name)
    .fetch_one(&mut *tx)
    .await?;
    if used_by_web_tools {
        return Err(AppError::Conflict(
            "Remove this proxy from Hosted Web Tools settings first".into(),
        ));
    }
    sqlx::query("DELETE FROM provider_proxies WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    apply_change(&state, &auth, "provider_proxy.deleted", id, &proxy.name).await;
    Ok(Json(id))
}
