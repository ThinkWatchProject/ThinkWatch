//! Redis backing for a provider's concurrency limit on multiple replicas.

use fred::{
    clients::Client,
    interfaces::{LuaInterface, SortedSetsInterface},
};
use uuid::Uuid;

const LEASE_MS: u64 = 360_000;

const TAKE: &str = r#"
local time = redis.call('TIME')
local now = tonumber(time[1]) * 1000 + math.floor(tonumber(time[2]) / 1000)
redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now)
if redis.call('ZCARD', KEYS[1]) >= tonumber(ARGV[1]) then
    return 0
end
redis.call('ZADD', KEYS[1], now + tonumber(ARGV[3]), ARGV[2])
redis.call('PEXPIRE', KEYS[1], ARGV[3])
return 1
"#;

const RENEW: &str = r#"
local time = redis.call('TIME')
local now = tonumber(time[1]) * 1000 + math.floor(tonumber(time[2]) / 1000)
local score = redis.call('ZSCORE', KEYS[1], ARGV[1])
if not score or tonumber(score) <= now then
    return 0
end
redis.call('ZADD', KEYS[1], 'XX', now + tonumber(ARGV[2]), ARGV[1])
redis.call('PEXPIRE', KEYS[1], ARGV[2])
return 1
"#;

/// A permit travels with the whole answer or stream and is released on
/// disconnect. The lease recovers permits left by a stopped replica.
pub(crate) struct Slot {
    redis: Client,
    key: String,
    member: String,
    heartbeat: tokio::task::JoinHandle<()>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.heartbeat.abort();
        let (redis, key, member) = (self.redis.clone(), self.key.clone(), self.member.clone());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _: Result<u32, _> = redis.zrem(key, member).await;
            });
        }
    }
}

pub(crate) async fn try_take(
    redis: &Client,
    provider_id: Uuid,
    max: u32,
) -> Result<Option<Slot>, fred::error::Error> {
    let key = format!("provider:{{{provider_id}}}:slots");
    let member = Uuid::new_v4().to_string();
    let acquired: bool = redis
        .eval(
            TAKE,
            vec![key.clone()],
            vec![max.to_string(), member.clone(), LEASE_MS.to_string()],
        )
        .await?;
    if !acquired {
        return Ok(None);
    }
    let heartbeat = {
        let (redis, key, member) = (redis.clone(), key.clone(), member.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                let result: Result<bool, _> = redis
                    .eval(
                        RENEW,
                        vec![key.clone()],
                        vec![member.clone(), LEASE_MS.to_string()],
                    )
                    .await;
                if matches!(result, Ok(false)) {
                    tracing::warn!(%provider_id, "Provider concurrency lease expired before renewal");
                    break;
                }
            }
        })
    };
    Ok(Some(Slot {
        redis: redis.clone(),
        key,
        member,
        heartbeat,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fred::interfaces::ClientLike;

    #[tokio::test]
    #[ignore = "requires a test Redis server"]
    async fn replicas_share_slots_and_recover_when_a_request_ends() {
        let config = fred::types::config::Config::from_url(
            &std::env::var("THINKWATCH_TEST_REDIS_URL").unwrap(),
        )
        .unwrap();
        let first = Client::new(config.clone(), None, None, None);
        let second = Client::new(config, None, None, None);
        first.init().await.unwrap();
        second.init().await.unwrap();
        let provider = Uuid::new_v4();
        let (a, b) = tokio::join!(
            try_take(&first, provider, 1),
            try_take(&second, provider, 1)
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_ne!(a.is_some(), b.is_some());
        assert!(try_take(&second, provider, 1).await.unwrap().is_none());
        drop((a, b));
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if try_take(&second, provider, 1).await.unwrap().is_some() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}
