//! Deployment-owned proxy definitions. Providers store only a proxy name.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, ensure};
use think_watch_common::errors::AppError;
use think_watch_gateway::proxy::transport::provider_client;
use tw_config::{DIRECT, SYSTEM};

#[derive(Clone)]
pub(crate) struct ProviderEgress {
    clients: Arc<BTreeMap<String, reqwest::Client>>,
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
            clients: Arc::new(clients),
        })
    }

    pub fn client(&self, name: &str) -> Result<reqwest::Client, AppError> {
        self.clients
            .get(name)
            .cloned()
            .ok_or_else(|| AppError::BadRequest(format!("Unknown provider proxy: {name}")))
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.clients
            .keys()
            .map(String::as_str)
            .filter(|name| !matches!(*name, DIRECT | SYSTEM))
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
        assert_eq!(catalog.names().collect::<Vec<_>>(), ["office"]);
        assert!(catalog.client("office").is_ok());
        assert!(catalog.client("missing").is_err());
        assert!(ProviderEgress::new(vec![proxy("direct")]).is_err());
    }
}
