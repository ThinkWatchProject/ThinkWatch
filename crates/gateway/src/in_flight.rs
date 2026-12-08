//! 跨副本在途请求注册表与在线中止（Abort）协调器。
//!
//! 每个请求进入上游转发前在本副本登记一个 Core [`tw_gateway::abort::Switch`]，同时将精简元信息写入
//! Redis Hash `gateway:in_flight`。管理员从任意副本发起中止单个请求或整个会话时，通过 Redis Pub/Sub
//! 频道 `gateway:abort` 广播指令，命中的副本立即扳动开关、关闭上游连接并返回 499，不计入上游错误与熔断。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fred::interfaces::{HashesInterface, KeysInterface, PubsubInterface};
use serde::{Deserialize, Serialize};
use tw_gateway::abort::Switch;
use uuid::Uuid;

/// 跨副本中止指令 Pub/Sub 频道。
pub const GATEWAY_ABORT_CHANNEL: &str = "gateway:abort";
/// 集群在途请求元数据 Redis Hash 键。
pub const GATEWAY_IN_FLIGHT_KEY: &str = "gateway:in_flight";
/// Redis Hash 整体兜底过期时间（秒），防止异常退出后长期堆积。
const HASH_TTL_SECS: i64 = 3600;
/// 心跳续期间隔（秒）。
const HEARTBEAT_INTERVAL_SECS: u64 = 30;
/// 超过该时长未续期的条目视为宕机副本残留的僵尸记录（毫秒）。
const STALE_TIMEOUT_MS: i64 = 600_000;

/// 集群可见的一条在途请求元信息。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InFlightRecord {
    pub trace_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_email: Option<String>,
    pub replica_id: String,
    pub started_at_ms: i64,
    pub last_seen_ms: i64,
}

/// 通过 Redis Pub/Sub 广播的中止指令。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AbortCommand {
    Request { trace_id: String },
    Session { session_id: String },
}

struct LocalEntry {
    record: InFlightRecord,
    switch: Switch,
}

/// 单个网关副本的在途请求表，跨配置热重载存活。
pub struct InFlightRegistry {
    replica_id: String,
    entries: Mutex<HashMap<String, LocalEntry>>,
}

impl Default for InFlightRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl InFlightRegistry {
    pub fn new() -> Self {
        Self {
            replica_id: Uuid::new_v4().to_string()[..8].to_string(),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn replica_id(&self) -> &str {
        &self.replica_id
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, LocalEntry>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 登记一条进入上游阶段的在途请求，返回 Drop 时自动注销的守卫。
    #[allow(clippy::too_many_arguments)]
    pub fn enter(
        self: &Arc<Self>,
        trace_id: String,
        session_id: Option<String>,
        model: String,
        provider: Option<String>,
        user_id: Option<String>,
        user_email: Option<String>,
        redis: Option<fred::clients::Client>,
    ) -> InFlightGuard {
        let now = chrono::Utc::now().timestamp_millis();
        let record = InFlightRecord {
            trace_id: trace_id.clone(),
            session_id,
            model,
            provider,
            user_id,
            user_email,
            replica_id: self.replica_id.clone(),
            started_at_ms: now,
            last_seen_ms: now,
        };
        let switch = Switch::default();
        self.lock().insert(
            trace_id.clone(),
            LocalEntry {
                record: record.clone(),
                switch: switch.clone(),
            },
        );
        if let Some(redis_client) = redis.clone() {
            spawn_hset(redis_client, record);
        }
        InFlightGuard {
            registry: Arc::clone(self),
            trace_id,
            switch,
            redis,
        }
    }

    /// 更新本副本在途请求命中的上游提供商名并同步到 Redis。
    pub fn set_provider(
        &self,
        trace_id: &str,
        provider: &str,
        redis: Option<&fred::clients::Client>,
    ) {
        let updated = {
            let mut map = self.lock();
            if let Some(entry) = map.get_mut(trace_id) {
                entry.record.provider = Some(provider.to_string());
                entry.record.last_seen_ms = chrono::Utc::now().timestamp_millis();
                Some(entry.record.clone())
            } else {
                None
            }
        };
        if let (Some(record), Some(client)) = (updated, redis) {
            spawn_hset(client.clone(), record);
        }
    }

    /// 在本副本触发单个请求的中止开关，返回是否命中本副本。
    pub fn abort_local_request(&self, trace_id: &str) -> bool {
        let map = self.lock();
        if let Some(entry) = map.get(trace_id) {
            entry.switch.throw();
            return true;
        }
        false
    }

    /// 在本副本触发整个会话下所有在途请求的中止开关，返回命中的 trace_id 列表。
    pub fn abort_local_session(&self, session_id: &str) -> Vec<String> {
        let map = self.lock();
        let mut aborted = Vec::new();
        for (trace_id, entry) in map.iter() {
            if entry.record.session_id.as_deref() == Some(session_id) {
                entry.switch.throw();
                aborted.push(trace_id.clone());
            }
        }
        aborted.sort();
        aborted
    }

    /// 处理从 Redis Pub/Sub 收到的跨副本中止指令。
    pub fn handle_pubsub_message(&self, payload: &str) {
        match serde_json::from_str::<AbortCommand>(payload) {
            Ok(AbortCommand::Request { trace_id }) => {
                if self.abort_local_request(&trace_id) {
                    tracing::info!(trace_id = %trace_id, "收到跨副本中止指令并触发本地请求开关");
                }
            }
            Ok(AbortCommand::Session { session_id }) => {
                let hit = self.abort_local_session(&session_id);
                if !hit.is_empty() {
                    tracing::info!(
                        session_id = %session_id,
                        count = hit.len(),
                        "收到跨副本会话中止指令并触发本地请求开关"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(%error, "忽略格式无效的跨副本中止指令");
            }
        }
    }

    /// 列出集群当前所有有效在途请求（合并 Redis 与本地表，并自动剔除超时僵尸条目）。
    pub async fn list_all(&self, redis: &fred::clients::Client) -> Vec<InFlightRecord> {
        let now = chrono::Utc::now().timestamp_millis();
        let mut by_id: HashMap<String, InFlightRecord> = HashMap::new();
        let mut stale_ids: Vec<String> = Vec::new();

        match redis
            .hgetall::<HashMap<String, String>, _>(GATEWAY_IN_FLIGHT_KEY)
            .await
        {
            Ok(raw) => {
                for (trace_id, json) in raw {
                    match serde_json::from_str::<InFlightRecord>(&json) {
                        Ok(record) if now - record.last_seen_ms <= STALE_TIMEOUT_MS => {
                            by_id.insert(trace_id, record);
                        }
                        _ => stale_ids.push(trace_id),
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "读取 Redis 在途请求列表失败，仅展示本副本记录");
            }
        }

        if !stale_ids.is_empty() {
            let client = redis.clone();
            tokio::spawn(async move {
                let _ = client
                    .hdel::<i64, _, _>(GATEWAY_IN_FLIGHT_KEY, stale_ids)
                    .await;
            });
        }

        // 本副本内存表优先（保证刚进入尚未落 Redis 的请求立即可见）
        for (trace_id, entry) in self.lock().iter() {
            by_id.insert(trace_id.clone(), entry.record.clone());
        }

        let mut list: Vec<InFlightRecord> = by_id.into_values().collect();
        list.sort_by(|a, b| {
            b.started_at_ms
                .cmp(&a.started_at_ms)
                .then_with(|| a.trace_id.cmp(&b.trace_id))
        });
        list
    }

    /// 广播中止指令至集群全部副本，并立即在本副本本地生效。
    pub async fn broadcast_abort(
        &self,
        redis: &fred::clients::Client,
        cmd: &AbortCommand,
    ) -> Result<(), String> {
        match cmd {
            AbortCommand::Request { trace_id } => {
                self.abort_local_request(trace_id);
            }
            AbortCommand::Session { session_id } => {
                self.abort_local_session(session_id);
            }
        }
        let payload = serde_json::to_string(cmd).map_err(|e| e.to_string())?;
        redis
            .publish::<i64, _, _>(GATEWAY_ABORT_CHANNEL, payload)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// 刷新本副本全部在途请求的心跳时间戳，并清理超时僵尸条目。
    async fn refresh_heartbeat(&self, redis: &fred::clients::Client) {
        let now = chrono::Utc::now().timestamp_millis();
        let records: Vec<InFlightRecord> = {
            let mut map = self.lock();
            map.values_mut()
                .map(|entry| {
                    entry.record.last_seen_ms = now;
                    entry.record.clone()
                })
                .collect()
        };
        for record in records {
            if let Ok(json) = serde_json::to_string(&record) {
                let _ = redis
                    .hset::<i64, _, _>(GATEWAY_IN_FLIGHT_KEY, (record.trace_id.as_str(), json))
                    .await;
            }
        }
        if !self.lock().is_empty() {
            let _ = redis
                .expire::<i64, _>(GATEWAY_IN_FLIGHT_KEY, HASH_TTL_SECS, None)
                .await;
        }
    }
}

/// 在途请求守卫：持有中止开关，并在请求结束或连接断开被 Drop 时自动清理本地与 Redis 登记。
pub struct InFlightGuard {
    registry: Arc<InFlightRegistry>,
    trace_id: String,
    switch: Switch,
    redis: Option<fred::clients::Client>,
}

impl InFlightGuard {
    pub fn switch(&self) -> Switch {
        self.switch.clone()
    }

    pub fn set_provider(&self, provider: &str) {
        self.registry
            .set_provider(&self.trace_id, provider, self.redis.as_ref());
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.registry.lock().remove(&self.trace_id);
        if let Some(redis) = self.redis.take() {
            let trace_id = self.trace_id.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if let Err(error) = redis
                        .hdel::<i64, _, _>(GATEWAY_IN_FLIGHT_KEY, trace_id.as_str())
                        .await
                    {
                        tracing::debug!(%error, trace_id = %trace_id, "清理 Redis 在途请求条目失败");
                    }
                });
            }
        }
    }
}

fn spawn_hset(redis: fred::clients::Client, record: InFlightRecord) {
    let Ok(json) = serde_json::to_string(&record) else {
        return;
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            if let Err(error) = redis
                .hset::<i64, _, _>(GATEWAY_IN_FLIGHT_KEY, (record.trace_id.as_str(), json))
                .await
            {
                tracing::debug!(%error, trace_id = %record.trace_id, "写入 Redis 在途请求条目失败");
                return;
            }
            let _ = redis
                .expire::<i64, _>(GATEWAY_IN_FLIGHT_KEY, HASH_TTL_SECS, None)
                .await;
        });
    }
}

/// 启动后台心跳任务，定期为长流式请求续期。
pub fn spawn_heartbeat_loop(registry: Arc<InFlightRegistry>, redis: fred::clients::Client) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            registry.refresh_heartbeat(&redis).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_registers_aborts_and_unregisters_on_drop() {
        let reg = Arc::new(InFlightRegistry::new());
        let g1 = reg.enter(
            "trace-1".into(),
            Some("sess-a".into()),
            "gpt-5".into(),
            None,
            Some("u1".into()),
            Some("u1@example.com".into()),
            None,
        );
        let g2 = reg.enter(
            "trace-2".into(),
            Some("sess-a".into()),
            "gpt-5".into(),
            Some("openai".into()),
            None,
            None,
            None,
        );
        let s1 = g1.switch();
        let s2 = g2.switch();
        g1.set_provider("anthropic");

        assert!(!s1.thrown());
        assert!(!s2.thrown());
        assert!(!reg.abort_local_request("missing"));

        let payload = serde_json::to_string(&AbortCommand::Session {
            session_id: "sess-a".into(),
        })
        .unwrap();
        reg.handle_pubsub_message(&payload);
        assert!(s1.thrown());
        assert!(s2.thrown());

        drop(g1);
        assert!(!reg.abort_local_request("trace-1"));
        assert!(reg.abort_local_request("trace-2"));
        drop(g2);
        assert!(!reg.abort_local_request("trace-2"));
    }
}
