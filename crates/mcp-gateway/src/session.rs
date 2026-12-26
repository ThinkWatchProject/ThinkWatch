use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use uuid::Uuid;

use think_watch_common::dynamic_config::DynamicConfig;

/// Represents a single client-facing MCP session that may fan out to multiple
/// upstream server sessions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSession {
    /// Unique session identifier (opaque string, not necessarily a UUID).
    pub id: String,
    /// The authenticated user who owns this session.
    pub user_id: Uuid,
    /// When the session was created.
    pub created_at: DateTime<Utc>,
    /// Last time any activity occurred on this session.
    pub last_active: DateTime<Utc>,
    /// Maps upstream server ID → the `Mcp-Session-Id` we received from that
    /// server, so we can resume upstream sessions across requests.
    pub upstream_sessions: HashMap<Uuid, String>,
}

/// Manages the lifecycle of client-facing MCP sessions.
///
/// Uses Redis as the backing store for multi-instance deployments.
/// Falls back to in-memory storage if Redis is not provided.
///
/// The session TTL is read from [`DynamicConfig`] (`mcp.session_ttl_secs`)
/// on every Redis write, so changes via the admin settings UI take effect
/// immediately — no restart needed.
#[derive(Clone)]
pub struct SessionManager {
    /// In-memory fallback (used when Redis is not available, or for local caching)
    local: Arc<RwLock<HashMap<String, McpSession>>>,
    /// Optional Redis client for persistent session storage
    redis: Option<fred::clients::Client>,
    /// Dynamic config — read per-operation to pick up hot-reloaded TTL.
    dynamic_config: Option<Arc<DynamicConfig>>,
}

const SESSION_PREFIX: &str = "mcp_session:";
const DEFAULT_TTL_SECS: i64 = 3600;
const MAX_SESSIONS_PER_USER: usize = 100;

impl SessionManager {
    /// In-memory-only manager (tests, single-instance without Redis).
    pub fn new() -> Self {
        Self {
            local: Arc::new(RwLock::new(HashMap::new())),
            redis: None,
            dynamic_config: None,
        }
    }

    /// Create a SessionManager backed by Redis for multi-instance persistence.
    pub fn with_redis(redis: fred::clients::Client, dynamic_config: Arc<DynamicConfig>) -> Self {
        Self {
            local: Arc::new(RwLock::new(HashMap::new())),
            redis: Some(redis),
            dynamic_config: Some(dynamic_config),
        }
    }

    fn redis_key(id: &str) -> String {
        format!("{SESSION_PREFIX}{id}")
    }

    /// Resolve the current TTL from DynamicConfig, falling back to the
    /// compile-time default when no config is wired in (tests).
    async fn ttl_secs(&self) -> i64 {
        match self.dynamic_config {
            Some(ref dc) => dc.mcp_session_ttl_secs().await,
            None => DEFAULT_TTL_SECS,
        }
    }

    /// Create a new session for the given user, returning the session ID.
    pub async fn create_session(&self, user_id: Uuid) -> String {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let session = McpSession {
            id: id.clone(),
            user_id,
            created_at: now,
            last_active: now,
            upstream_sessions: HashMap::new(),
        };

        if let Some(ref redis) = self.redis
            && let Ok(json) = serde_json::to_string(&session)
        {
            let ttl = self.ttl_secs().await;
            let _: Result<(), _> = fred::interfaces::KeysInterface::set(
                redis,
                Self::redis_key(&id),
                json,
                Some(fred::types::Expiration::EX(ttl)),
                None,
                false,
            )
            .await;
        }

        // Also store locally for fast lookups, with a per-user bound so a
        // caller cannot grow the process-local cache without limit.
        let mut sessions = self.local.write().await;
        let mut owned: Vec<(String, DateTime<Utc>)> = sessions
            .iter()
            .filter(|(_, existing)| existing.user_id == user_id)
            .map(|(existing_id, existing)| (existing_id.clone(), existing.last_active))
            .collect();
        if owned.len() >= MAX_SESSIONS_PER_USER {
            owned.sort_by_key(|(_, last_active)| *last_active);
            let remove_count = owned.len() - MAX_SESSIONS_PER_USER + 1;
            for (old_id, _) in owned.into_iter().take(remove_count) {
                sessions.remove(&old_id);
                if let Some(redis) = &self.redis {
                    let redis = redis.clone();
                    tokio::spawn(async move {
                        let _: Result<i64, _> =
                            fred::interfaces::KeysInterface::del(&redis, Self::redis_key(&old_id))
                                .await;
                    });
                }
            }
        }
        sessions.insert(id.clone(), session);
        id
    }

    /// Retrieve a session only when it belongs to `user_id` and has not expired.
    pub async fn get_session_for_user(&self, id: &str, user_id: Uuid) -> Option<McpSession> {
        // Check local cache first
        {
            let sessions = self.local.read().await;
            if let Some(s) = sessions.get(id) {
                let ttl = self.ttl_secs().await;
                if s.user_id != user_id
                    || Utc::now() - s.last_active >= chrono::Duration::seconds(ttl.max(1))
                {
                    drop(sessions);
                    self.local.write().await.remove(id);
                    return None;
                }
                return Some(s.clone());
            }
        }

        // Fall back to Redis
        if let Some(ref redis) = self.redis {
            let json: Option<String> =
                fred::interfaces::KeysInterface::get(redis, Self::redis_key(id))
                    .await
                    .ok()
                    .flatten();
            if let Some(json) = json
                && let Ok(session) = serde_json::from_str::<McpSession>(&json)
            {
                let ttl = self.ttl_secs().await;
                if session.user_id != user_id
                    || Utc::now() - session.last_active >= chrono::Duration::seconds(ttl.max(1))
                {
                    return None;
                }
                let mut local = self.local.write().await;
                local.insert(id.to_string(), session.clone());
                return Some(session);
            }
        }

        None
    }

    /// Touch the `last_active` timestamp on a session owned by `user_id`.
    pub async fn update_activity(&self, id: &str, user_id: Uuid) -> bool {
        // Mutate locally + clone the post-update snapshot, then drop
        // the write guard BEFORE the Redis round-trip. Holding the
        // lock across `ttl_secs().await` + `set().await` serialised
        // every session touch on a single Redis call.
        let (snapshot, redis_handle) = {
            let mut sessions = self.local.write().await;
            let Some(session) = sessions.get_mut(id) else {
                return false;
            };
            if session.user_id != user_id {
                return false;
            }
            session.last_active = Utc::now();
            (
                serde_json::to_string(session).ok(),
                self.redis.as_ref().cloned(),
            )
        };

        if let (Some(redis), Some(json)) = (redis_handle, snapshot) {
            let ttl = self.ttl_secs().await;
            let _: Result<(), _> = fred::interfaces::KeysInterface::set(
                &redis,
                Self::redis_key(id),
                json,
                Some(fred::types::Expiration::EX(ttl)),
                None,
                false,
            )
            .await;
        }
        true
    }

    /// Record an upstream session ID obtained from an MCP server.
    ///
    /// Rejects pathological values up front. A compromised or
    /// misconfigured MCP server could otherwise hand us a multi-MB
    /// session ID or one containing control characters; persisting
    /// either bloats Redis and corrupts the next outbound HTTP header
    /// we glue it into. 256 bytes is well above anything sane (RFC-7234
    /// shaped IDs are typically UUIDs or short opaque blobs) and the
    /// printable-ASCII filter matches the `Mcp-Session-Id` header
    /// grammar.
    pub async fn set_upstream_session(
        &self,
        session_id: &str,
        user_id: Uuid,
        server_id: Uuid,
        upstream_session_id: String,
    ) {
        const MAX_UPSTREAM_SESSION_LEN: usize = 256;
        if upstream_session_id.is_empty()
            || upstream_session_id.len() > MAX_UPSTREAM_SESSION_LEN
            || !upstream_session_id
                .bytes()
                .all(|b| b.is_ascii_graphic() || b == b' ')
        {
            tracing::warn!(
                server_id = %server_id,
                length = upstream_session_id.len(),
                "rejecting malformed upstream Mcp-Session-Id (length or non-printable)"
            );
            metrics::counter!("mcp_upstream_session_rejected_total").increment(1);
            return;
        }
        // Same pattern as update_activity — mutate under the write
        // lock, snapshot, drop the guard before any await on Redis.
        let (snapshot, redis_handle) = {
            let mut sessions = self.local.write().await;
            let Some(session) = sessions.get_mut(session_id) else {
                return;
            };
            if session.user_id != user_id {
                return;
            }
            session
                .upstream_sessions
                .insert(server_id, upstream_session_id);
            (
                serde_json::to_string(session).ok(),
                self.redis.as_ref().cloned(),
            )
        };

        if let (Some(redis), Some(json)) = (redis_handle, snapshot) {
            let ttl = self.ttl_secs().await;
            let _: Result<(), _> = fred::interfaces::KeysInterface::set(
                &redis,
                Self::redis_key(session_id),
                json,
                Some(fred::types::Expiration::EX(ttl)),
                None,
                false,
            )
            .await;
        }
    }

    /// Get the upstream session ID for a given server within a client session.
    pub async fn get_upstream_session(
        &self,
        session_id: &str,
        user_id: Uuid,
        server_id: Uuid,
    ) -> Option<String> {
        let session = self.get_session_for_user(session_id, user_id).await?;
        session.upstream_sessions.get(&server_id).cloned()
    }

    /// Remove a session (e.g. on `DELETE /mcp`).
    pub async fn remove_session(&self, id: &str, user_id: Uuid) -> Option<McpSession> {
        let session = self.get_session_for_user(id, user_id).await?;
        // Remove from Redis
        if let Some(ref redis) = self.redis {
            let _: Result<i64, _> =
                fred::interfaces::KeysInterface::del(redis, Self::redis_key(id)).await;
        }

        let mut sessions = self.local.write().await;
        sessions.remove(id).or(Some(session))
    }

    /// Evict sessions that have been inactive for longer than `max_age`.
    pub async fn cleanup_expired(&self, max_age: Duration) {
        let cutoff =
            Utc::now() - chrono::Duration::from_std(max_age).unwrap_or(chrono::Duration::hours(1));
        let expired: Vec<String> = {
            let mut sessions = self.local.write().await;
            let ids = sessions
                .iter()
                .filter(|(_, s)| s.last_active <= cutoff)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            for id in &ids {
                sessions.remove(id);
            }
            ids
        };
        if let Some(redis) = &self.redis {
            for id in expired {
                let _: Result<i64, _> =
                    fred::interfaces::KeysInterface::del(redis, Self::redis_key(&id)).await;
            }
        }
    }

    /// Spawn a background task that periodically cleans up expired sessions.
    /// The cleanup interval is fixed, but the TTL used by Redis writes is
    /// always read from DynamicConfig at call time.
    pub fn start_cleanup_task(self, interval: Duration) {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            loop {
                tick.tick().await;
                let ttl = self.ttl_secs().await;
                self.cleanup_expired(Duration::from_secs(ttl.max(1) as u64))
                    .await;
                tracing::debug!("session cleanup sweep completed");
            }
        });
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn create_and_get_session() {
        let mgr = SessionManager::new();
        let user_id = Uuid::new_v4();
        let session_id = mgr.create_session(user_id).await;

        let session = mgr.get_session_for_user(&session_id, user_id).await;
        assert!(session.is_some());
        let session = session.unwrap();
        assert_eq!(session.user_id, user_id);
        assert_eq!(session.id, session_id);
    }

    #[tokio::test]
    async fn get_nonexistent_session_returns_none() {
        let mgr = SessionManager::new();
        let user_id = Uuid::new_v4();
        assert!(
            mgr.get_session_for_user("does-not-exist", user_id)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn cleanup_expired_removes_old_sessions() {
        let mgr = SessionManager::new();
        let user_id = Uuid::new_v4();
        let session_id = mgr.create_session(user_id).await;

        // Session exists
        assert!(
            mgr.get_session_for_user(&session_id, user_id)
                .await
                .is_some()
        );

        // Cleanup with a zero-duration max_age should remove everything
        mgr.cleanup_expired(Duration::from_secs(0)).await;

        assert!(
            mgr.get_session_for_user(&session_id, user_id)
                .await
                .is_none(),
            "expired session should be removed"
        );
    }

    #[tokio::test]
    async fn cleanup_keeps_fresh_sessions() {
        let mgr = SessionManager::new();
        let user_id = Uuid::new_v4();
        let session_id = mgr.create_session(user_id).await;

        // Cleanup with a generous max_age should keep the session
        mgr.cleanup_expired(Duration::from_secs(3600)).await;

        assert!(
            mgr.get_session_for_user(&session_id, user_id)
                .await
                .is_some(),
            "fresh session should be kept"
        );
    }
}
