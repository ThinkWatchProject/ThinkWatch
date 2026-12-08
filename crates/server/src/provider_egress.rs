//! Deployment and console-managed proxy clients. Providers store only a name.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, ensure};
use arc_swap::ArcSwap;
use sqlx::{PgConnection, PgPool};
use think_watch_common::{crypto, errors::AppError};
use think_watch_gateway::proxy::transport::{managed_provider_client, provider_client};
use tokio::sync::Mutex;
use tw_config::{DIRECT, SYSTEM};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub(crate) struct ManagedProxy {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub addr: String,
    pub username: Option<String>,
    pub password_encrypted: Option<Vec<u8>>,
}

impl ManagedProxy {
    /// 转换为 Core 的 `tw_config::Proxy` 结构，供 Hosted Web Tools 复用同一套出站代理。
    pub fn to_core_proxy(&self, encryption_key: &str) -> Result<tw_config::Proxy, AppError> {
        let kind: tw_config::ProxyKind = serde_json::from_value(serde_json::json!(self.kind))
            .map_err(|_| AppError::BadRequest("Invalid proxy kind".into()))?;
        let auth = if let Some((username, ciphertext)) =
            self.username.as_ref().zip(self.password_encrypted.as_ref())
        {
            let key = crypto::parse_encryption_key(encryption_key)?;
            let password = String::from_utf8(crypto::decrypt(ciphertext, &key)?)
                .context("Proxy password is not valid UTF-8")?;
            // 托管代理密码在控制台按字面量存储，转义 `${` 避免被 Core 展开为宿主机环境变量。
            let escaped = password.replace("${", "$${");
            Some(tw_config::proxy::ProxyAuth {
                user: username.clone(),
                pass: tw_config::Secret::new(escaped),
            })
        } else {
            None
        };
        Ok(tw_config::Proxy {
            name: self.name.clone(),
            kind,
            addr: self.addr.clone(),
            auth,
        })
    }

    pub fn client(&self, encryption_key: &str) -> Result<reqwest::Client, AppError> {
        let mut proxy = reqwest::Proxy::all(format!("{}://{}", self.kind, self.addr))
            .map_err(|_| AppError::BadRequest("Invalid proxy address".into()))?;
        if let Some((username, ciphertext)) =
            self.username.as_ref().zip(self.password_encrypted.as_ref())
        {
            let key = crypto::parse_encryption_key(encryption_key)?;
            let password = String::from_utf8(crypto::decrypt(ciphertext, &key)?)
                .context("Proxy password is not valid UTF-8")?;
            // The console accepts literal credentials. Only deployments may
            // reference environment variables in proxy passwords.
            proxy = proxy.basic_auth(username, &password);
        }
        managed_provider_client(proxy)
            .map_err(|error| AppError::Internal(anyhow::Error::new(error.without_url())))
    }
}

#[derive(Clone)]
pub(crate) struct ProviderEgress {
    deployment: Arc<BTreeMap<String, reqwest::Client>>,
    deployment_proxies: Arc<Vec<tw_config::Proxy>>,
    managed: Arc<ArcSwap<BTreeMap<String, reqwest::Client>>>,
    managed_proxies: Arc<ArcSwap<Vec<tw_config::Proxy>>>,
    pub reload_lock: Arc<Mutex<()>>,
}

impl ProviderEgress {
    pub fn from_env() -> anyhow::Result<Self> {
        let proxies = match std::env::var("PROVIDER_PROXIES") {
            Ok(value) if !value.trim().is_empty() => {
                serde_json::from_str(&value).map_err(|_| {
                    anyhow::anyhow!(
                        "PROVIDER_PROXIES must be a JSON array of Core proxy definitions"
                    )
                })?
            }
            Ok(_) | Err(std::env::VarError::NotPresent) => Vec::new(),
            Err(error) => return Err(error).context("Could not read PROVIDER_PROXIES"),
        };
        Self::new(proxies)
    }

    fn new(proxies: Vec<tw_config::Proxy>) -> anyhow::Result<Self> {
        let config = tw_config::Config {
            proxies,
            ..Default::default()
        };
        let mut clients = BTreeMap::new();
        for name in [DIRECT, SYSTEM]
            .into_iter()
            .chain(config.proxies.iter().map(|proxy| proxy.name.as_str()))
        {
            ensure!(
                !name.is_empty() && name.trim() == name && name != "default",
                "Provider proxy names must be nonempty and cannot be reserved"
            );
            ensure!(
                !clients.contains_key(name),
                "Duplicate provider proxy name: {name}"
            );
            let client = provider_client(name, &config)
                .with_context(|| format!("Could not set up provider proxy {name}"))?;
            clients.insert(name.to_owned(), client);
        }
        Ok(Self {
            deployment: Arc::new(clients),
            deployment_proxies: Arc::new(config.proxies),
            managed: Arc::new(ArcSwap::default()),
            managed_proxies: Arc::new(ArcSwap::from_pointee(Vec::new())),
            reload_lock: Arc::new(Mutex::new(())),
        })
    }

    /// 导出全部已注册的部署代理与托管代理（供 Hosted Web Tools 复用）。
    pub fn core_proxies(&self) -> Vec<tw_config::Proxy> {
        let mut out = (*self.deployment_proxies).clone();
        out.extend(self.managed_proxies.load().iter().cloned());
        out
    }

    pub fn client(&self, name: &str) -> Result<reqwest::Client, AppError> {
        self.deployment
            .get(name)
            .cloned()
            .or_else(|| self.managed.load().get(name).cloned())
            .ok_or_else(|| AppError::BadRequest(format!("Unknown provider proxy: {name}")))
    }

    pub fn is_deployment_name(&self, name: &str) -> bool {
        self.deployment.contains_key(name)
    }

    pub fn deployment_names(&self) -> impl Iterator<Item = &str> {
        self.deployment
            .keys()
            .map(String::as_str)
            .filter(|name| !matches!(*name, DIRECT | SYSTEM))
    }

    pub async fn reload(&self, db: &PgPool, encryption_key: &str) -> anyhow::Result<()> {
        let rows = sqlx::query_as::<_, ManagedProxy>("SELECT * FROM provider_proxies")
            .fetch_all(db)
            .await?;
        let mut clients = BTreeMap::new();
        let mut core_list = Vec::new();
        for row in rows {
            if self.is_deployment_name(&row.name) {
                continue;
            }
            match (
                row.client(encryption_key),
                row.to_core_proxy(encryption_key),
            ) {
                (Ok(client), Ok(core_proxy)) => {
                    clients.insert(row.name, client);
                    core_list.push(core_proxy);
                }
                (Err(error), _) | (_, Err(error)) => {
                    tracing::error!(proxy = %row.name, %error, "Could not load provider proxy");
                }
            }
        }
        self.managed.store(Arc::new(clients));
        self.managed_proxies.store(Arc::new(core_list));
        Ok(())
    }

    /// Keep a console-managed proxy alive until the provider transaction
    /// commits. Deletion takes a conflicting lock before checking references.
    pub async fn lock_selection(
        &self,
        conn: &mut PgConnection,
        name: Option<&str>,
    ) -> Result<(), AppError> {
        let Some(name) = name else { return Ok(()) };
        if self.is_deployment_name(name) {
            return Ok(());
        }
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM provider_proxies WHERE name = $1 FOR KEY SHARE",
        )
        .bind(name)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| AppError::BadRequest(format!("Unknown provider proxy: {name}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tw_config::{Proxy, ProxyKind};

    #[tokio::test]
    async fn the_named_proxy_is_used_for_outbound_requests() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let egress = ProviderEgress::new(vec![Proxy {
            name: "test-proxy".into(),
            kind: ProxyKind::Http,
            addr: listener.local_addr().unwrap().to_string(),
            auth: None,
        }])
        .unwrap();
        let proxy = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET http://provider.invalid/models HTTP/"));
            loop {
                line.clear();
                if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            socket
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        });
        let response = egress
            .client("test-proxy")
            .unwrap()
            .get("http://provider.invalid/models")
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "ok");
        proxy.await.unwrap();
    }

    #[test]
    fn the_catalog_exposes_names_and_rejects_unconfigured_proxies() {
        let proxy = |name: &str| Proxy {
            name: name.into(),
            kind: ProxyKind::Http,
            addr: "127.0.0.1:8080".into(),
            auth: None,
        };
        let catalog = ProviderEgress::new(vec![proxy("office")]).unwrap();
        assert_eq!(catalog.deployment_names().collect::<Vec<_>>(), ["office"]);
        assert!(catalog.client("office").is_ok());
        assert!(catalog.client("missing").is_err());
        assert!(ProviderEgress::new(vec![proxy("direct")]).is_err());
    }
}
