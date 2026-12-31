//! Best-effort ChatGPT turn bindings. A Redis outage may cost a routing hint,
//! never a generation. A hint never supersedes sealed-history constraints.
use axum::body::Body;
use axum::response::Response;
use fred::interfaces::KeysInterface;
use fred::types::Expiration;
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use think_watch_common::crypto;
use tw_gateway::turn_state::{Binding, HEADER, Store, TTL_SECS, Turn};

#[derive(Clone)]
struct Redis {
    client: fred::clients::Client,
    key: Arc<[u8; 32]>,
}

const LIMIT: Duration = Duration::from_millis(200);

impl Store for Redis {
    async fn load(&self, key: &str) -> Option<Binding> {
        let name = format!("chatgpt:turn:v1:{key}");
        let bytes: Option<Vec<u8>> = tokio::time::timeout(LIMIT, self.client.get(&name))
            .await
            .ok()?
            .ok()?;
        let plain = crypto::decrypt(&bytes?, &self.key).ok()?;
        let (scope, value): (String, Binding) = serde_json::from_slice(&plain).ok()?;
        (scope == name).then_some(value)
    }
    async fn save(&self, key: String, binding: Binding) {
        let name = format!("chatgpt:turn:v1:{key}");
        let Ok(data) = serde_json::to_vec(&(&name, &binding)) else {
            return;
        };
        let Ok(encrypted) = crypto::encrypt(&data, &self.key) else {
            return;
        };
        let _ = tokio::time::timeout(
            LIMIT,
            self.client.set::<(), _, _>(
                name,
                encrypted,
                Some(Expiration::EX(TTL_SECS.into())),
                None,
                false,
            ),
        )
        .await;
    }
}

#[derive(Clone)]
pub(crate) struct Context {
    turn: Turn,
    store: Redis,
    prior: Option<Binding>,
    pub(super) reply: Reply,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnContext").finish_non_exhaustive()
    }
}

impl Context {
    pub(super) async fn prepare(state: &super::GatewayState, turn: Turn) -> Self {
        let store = Redis {
            client: state.redis.clone(),
            key: state.response_key.clone(),
        };
        let prior = turn.previous(&store).await;
        Self {
            turn,
            store,
            prior,
            reply: Reply::default(),
        }
    }
    pub(super) fn provider(&self) -> Option<uuid::Uuid> {
        self.prior.as_ref()?.provider.parse().ok()
    }
    pub(super) fn resume(
        &self,
        id: uuid::Uuid,
        auth: &[(String, String)],
        headers: &HeaderMap,
    ) -> Option<HeaderValue> {
        self.turn
            .resume(self.prior.as_ref()?, &id.to_string(), auth, headers)
    }
    pub(super) async fn observe(
        &self,
        id: uuid::Uuid,
        auth: &[(String, String)],
        resp: reqwest::Response,
    ) -> reqwest::Response {
        let response = self
            .turn
            .observe(self.store.clone(), &id.to_string(), auth, resp)
            .await;
        self.reply.record(response.headers().get(HEADER).cloned());
        response
    }
}

// Upstream attempts are lazy. Poll only until the first body item (which may
// be a queue heartbeat). Keep the remaining stream under the client's ownership.
#[derive(Clone, Default)]
pub(super) struct Reply(Arc<Mutex<Option<HeaderValue>>>);
impl Reply {
    pub(super) fn record(&self, value: Option<HeaderValue>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = value;
        }
    }
    pub(super) fn apply(&self, headers: &mut HeaderMap) {
        if let Some(value) = self.0.lock().ok().and_then(|mut slot| slot.take()) {
            headers.insert(HEADER, value);
        }
    }
    pub(super) async fn attach(self, response: Response) -> Response {
        let (mut parts, body) = response.into_parts();
        let mut stream = body.into_data_stream();
        let first = stream.next().await;
        if matches!(first, Some(Ok(ref bytes)) if !bytes.starts_with(b":")) {
            self.apply(&mut parts.headers);
        }
        Response::from_parts(
            parts,
            Body::from_stream(futures::stream::iter(first).chain(stream)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Bytes, to_bytes};
    use serde_json::json;
    use tw_dialect::ir::Dialect;

    #[tokio::test]
    async fn lazy_reply_preserves_bytes_and_does_not_commit_state_on_heartbeat() {
        for early in [true, false] {
            let reply = Reply::default();
            let slot = reply.clone();
            let first = if early {
                ": keep-alive\n\n"
            } else {
                "data: first\n\n"
            };
            let body = Body::from_stream(async_stream::stream! {
                slot.record(Some("old".parse().unwrap()));
                slot.record(None);
                slot.record(Some("current".parse().unwrap()));
                yield Ok::<_,std::io::Error>(Bytes::from_static(first.as_bytes()));
                yield Ok(Bytes::from_static(b"data: next\n\n"));
            });
            let response = reply.attach(Response::new(body)).await;
            assert_eq!(
                response.headers().get(HEADER).map(|v| v.to_str().unwrap()),
                (!early).then_some("current")
            );
            assert_eq!(
                to_bytes(response.into_body(), 100).await.unwrap(),
                format!("{first}data: next\n\n")
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires a test Redis server"]
    async fn replicas_share_only_encrypted_scoped_turns() {
        use fred::interfaces::ClientLike;
        let config = fred::types::config::Config::from_url(
            &std::env::var("THINKWATCH_TEST_REDIS_URL").unwrap(),
        )
        .unwrap();
        let make = || Redis {
            client: fred::clients::Client::new(config.clone(), None, None, None),
            key: Arc::new([31; 32]),
        };
        let first = make();
        let other = make();
        first.client.init().await.unwrap();
        other.client.init().await.unwrap();
        let scope = uuid::Uuid::new_v4().to_string();
        let auth = vec![("chatgpt-account-id".to_string(), "account-A".to_string())];
        let h = HeaderMap::new();
        let turn = Turn::new(Dialect::Anthropic, &scope, "s", &h, &json!({"model":"gpt"})).unwrap();
        let response=axum::http::Response::builder().header(HEADER,"opaque-secret")
            .body(reqwest::Body::from("data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"call_id\":\"one\"}]}}\n\n")).unwrap();
        let resp = turn
            .observe(first.clone(), "provider", &auth, response.into())
            .await;
        assert!(!resp.headers().contains_key(HEADER));
        resp.bytes().await.unwrap();
        let body = json!({"model":"gpt","messages":[{"role":"assistant","content":[{"type":"tool_use","id":"one"}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"one"}]}]});
        let next = Turn::new(Dialect::Anthropic, &scope, "s", &h, &body).unwrap();
        let saved = next.previous(&other).await.unwrap();
        assert_eq!(
            next.resume(&saved, "provider", &auth, &h).unwrap(),
            "opaque-secret"
        );
        assert!(next.resume(&saved, "different", &auth, &h).is_none());
        assert!(
            next.previous(&Redis {
                key: Arc::new([0; 32]),
                ..other.clone()
            })
            .await
            .is_none()
        );
        assert!(
            Turn::new(Dialect::Anthropic, "different", "s", &h, &body)
                .unwrap()
                .previous(&other)
                .await
                .is_none()
        );
        let mut native = HeaderMap::new();
        native.insert(HEADER, "native-state".parse().unwrap());
        let req = Turn::new(Dialect::Responses, &scope, "s", &native, &body).unwrap();
        let r = axum::http::Response::builder()
            .header(HEADER, "native-state")
            .body(reqwest::Body::from(""))
            .unwrap();
        let resp = req.observe(first, "provider", &auth, r.into()).await;
        assert_eq!(resp.headers()[HEADER], "native-state");
        let b = req.previous(&other).await.unwrap();
        assert_eq!(
            req.resume(&b, "provider", &auth, &native).unwrap(),
            "native-state"
        );
    }
}
