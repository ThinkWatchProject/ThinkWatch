//! Provider-wide quota admission, shared by routing and the console.
//! Independent of per-route failure breakers: neither pins nor half-open
//! probes are allowed to spend an exhausted account's quota.

use crate::error::GatewayError;
use fred::clients::Client;
use fred::interfaces::{HashesInterface, LuaInterface};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Redis Hash 键名：保存各提供商最近一次采集到的余额与订阅额度快照。
pub const STATUS_SNAPSHOT_HASH: &str = "provider:status_snapshots";

/// 缓存在 Redis 中的单个提供商余额/订阅额度快照。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CachedStatusSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<tw_api::Balance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<tw_api::ChatgptUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<QuotaBlock>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum QuotaBlock {
    Until(u64),
    UntilRefresh,
}

impl QuotaBlock {
    /// All exhausted windows must be clear. Unknown deadlines require a
    /// positive reading, even if another window resets earlier.
    pub fn from_reading(
        balance: Option<&tw_api::Balance>,
        subscription: Option<&tw_api::ChatgptUsage>,
        now: u64,
    ) -> Option<Self> {
        let deadline = |at: Option<u64>| match at {
            Some(t) if t <= now => None,
            Some(t) => Some(Self::Until(t)),
            None => Some(Self::UntilRefresh),
        };
        let mut block = subscription
            .into_iter()
            .flat_map(|s| &s.windows)
            .filter(|w| w.used_percent >= 100.0 || w.status.as_deref() == Some("rejected"))
            .filter_map(|w| deadline(w.resets_at_ms))
            .max();
        if let Some(b) = balance.filter(|b| b.error.is_none()) {
            if b.quota
                .as_ref()
                .is_some_and(|q| q.limit > 0.0 && q.used >= q.limit)
                || (b.wallet.as_ref().is_some_and(|w| w.amount <= 0.0)
                    && b.quota.is_none()
                    && b.windows.is_empty()
                    && subscription.is_none())
            {
                return Some(Self::UntilRefresh);
            }
            for window in &b.windows {
                if window.limit > 0.0 && window.used >= window.limit {
                    block = block.max(deadline(window.resets_at_ms));
                }
            }
        }
        block
    }

    pub fn retry_after(self, now: u64) -> u64 {
        match self {
            Self::Until(at) => at.saturating_sub(now).div_ceil(1000).max(1),
            // A hint for callers, never a timer that opens the gate.
            Self::UntilRefresh => 60,
        }
    }
}

impl CachedStatusSnapshot {
    pub fn block_at(&self, now: u64) -> Option<QuotaBlock> {
        self.blocked
            .filter(|block| !matches!(block, QuotaBlock::Until(at) if *at <= now))
            .or_else(|| {
                QuotaBlock::from_reading(self.balance.as_ref(), self.subscription.as_ref(), now)
            })
    }
}

/// Only an authoritative reading may release an account before its deadline.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReadingSource {
    Headers,
    Confirmed,
    Inconclusive,
    /// An authoritative usage query denied access, possibly with a reset time.
    Rejected,
    /// A model request was denied. This must never shorten an existing block.
    Refusal,
}

impl ReadingSource {
    pub fn chatgpt(value: &serde_json::Value, available: bool) -> Self {
        let limits = &value["rate_limit"];
        if limits["allowed"] == false || limits["limit_reached"] == true {
            Self::Rejected
        } else if available {
            Self::Confirmed
        } else {
            Self::Inconclusive
        }
    }
}

pub const LABEL: &str = "provider:quota";

pub async fn forget_provider(redis: &Client, id: Uuid) {
    if let Err(error) = redis
        .hdel::<i64, _, _>(STATUS_SNAPSHOT_HASH, id.to_string())
        .await
    {
        tracing::warn!(%id, %error, "删除提供商额度快照失败");
    }
}

pub async fn retry_after(redis: &Client, id: Uuid) -> Result<Option<u64>, fred::error::Error> {
    let raw: Option<String> = redis.hget(STATUS_SNAPSHOT_HASH, id.to_string()).await?;
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
    Ok(raw
        .and_then(|s| serde_json::from_str::<CachedStatusSnapshot>(&s).ok())
        .and_then(|snapshot| snapshot.block_at(now))
        .map(|block| block.retry_after(now)))
}

pub struct Gate {
    pub redis: Client,
    pub id: Uuid,
}

impl Gate {
    pub(crate) async fn check(&self) -> Result<(), GatewayError> {
        if let Ok(Some(wait)) = retry_after(&self.redis, self.id).await {
            return Err(GatewayError::budget_exhausted(LABEL, wait));
        }
        Ok(())
    }

    pub(crate) async fn observe_rejection(
        &self,
        status: u16,
        headers: &reqwest::header::HeaderMap,
        body: &[u8],
    ) {
        if let Some(block) = QuotaBlock::from_refusal(status, headers, body) {
            block.record(&self.redis, self.id).await;
        }
    }
}

impl QuotaBlock {
    pub(crate) fn from_refusal(
        status: u16,
        headers: &reqwest::header::HeaderMap,
        body: &[u8],
    ) -> Option<Self> {
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        Self::from_verdict(
            tw_gateway::failure::classify(status, headers, body, now),
            now,
        )
    }

    pub(crate) fn from_verdict(verdict: tw_gateway::failure::Verdict, now: u64) -> Option<Self> {
        use tw_gateway::failure::{Cause, Verdict};
        let reset = match verdict {
            Verdict::Failed(Cause::QuotaUsedUp { resets_at_ms }) => resets_at_ms,
            Verdict::Failed(Cause::NoBalance) => None,
            _ => return None,
        };
        Some(
            reset
                .filter(|at| *at > now)
                .map_or(Self::UntilRefresh, Self::Until),
        )
    }

    /// 额度耗尽和余额不足都由共享配额门拦截，不能进入短窗口重试。
    pub(crate) async fn rejection(self, gate: Option<&Gate>) -> GatewayError {
        if let Some(gate) = gate {
            self.record(&gate.redis, gate.id).await;
        }
        GatewayError::budget_exhausted(
            LABEL,
            self.retry_after(tw_gateway::history_memory::now_ms()),
        )
    }

    pub(crate) async fn record(self, redis: &Client, id: Uuid) {
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let snapshot = CachedStatusSnapshot {
            fetched_at_ms: Some(now),
            blocked: Some(self),
            ..Default::default()
        };
        store(redis, id, &snapshot, now, ReadingSource::Refusal).await;
    }
}

// A slow /usage read must not overwrite a newer traffic observation.
// Only re-encode non-empty header readings: Redis cjson turns [] into {}.
// The revision lets every console replica detect changes with one cheap HGET.
const SAVE_STATUS: &str = r#"
local raw = redis.call('HGET', KEYS[1], ARGV[1])
local value = ARGV[2]
if raw then
    local ok, old = pcall(cjson.decode, raw)
    if ok and type(old) == 'table' then
        if (tonumber(old.fetched_at_ms) or 0) > tonumber(ARGV[3]) then return 0 end
        local now = tonumber(ARGV[3])
        if ARGV[4] ~= 'confirmed' and ARGV[4] ~= 'rejected' and old.blocked then
            -- A late response or failed quota read must not clear a block.
            -- A second depleted window can extend the deadline.
            local next_block = cjson.decode(value).blocked
            if old.blocked == 'UntilRefresh' or
               (type(old.blocked) == 'table' and old.blocked.Until > now and
                (not next_block or (type(next_block) == 'table' and next_block.Until <= old.blocked.Until))) then
                return 0
            end
        end
        if ARGV[4] == 'headers' and type(old.subscription) == 'table' then
            local new = cjson.decode(value)
            new.subscription.reset_credits = old.subscription.reset_credits
            value = cjson.encode(new)
        end
    end
end
redis.call('HSET', KEYS[1], ARGV[1], value, '_revision', ARGV[5])
-- The old cache had a 24h TTL. Never silently reopen a weekly or
-- undated block when traffic stops. Provider deletion removes its field.
redis.call('PERSIST', KEYS[1])
return 1
"#;

pub async fn save_status_snapshot(
    redis: &Client,
    provider_id: Uuid,
    balance: Option<tw_api::Balance>,
    subscription: Option<tw_api::ChatgptUsage>,
    observed_at_ms: u64,
    source: ReadingSource,
) {
    let mut snapshot = CachedStatusSnapshot {
        balance,
        subscription,
        fetched_at_ms: Some(observed_at_ms),
        blocked: None,
    };
    snapshot.blocked = snapshot.block_at(observed_at_ms);
    if source == ReadingSource::Rejected && snapshot.blocked.is_none() {
        snapshot.blocked = Some(QuotaBlock::UntilRefresh);
    }
    store(redis, provider_id, &snapshot, observed_at_ms, source).await;
}

async fn store(
    redis: &Client,
    provider_id: Uuid,
    snapshot: &CachedStatusSnapshot,
    observed_at_ms: u64,
    source: ReadingSource,
) {
    let Ok(encoded) = serde_json::to_string(snapshot) else {
        return;
    };
    let result: Result<i64, _> = redis
        .eval(
            SAVE_STATUS,
            vec![STATUS_SNAPSHOT_HASH],
            vec![
                provider_id.to_string(),
                encoded,
                observed_at_ms.to_string(),
                match source {
                    ReadingSource::Headers => "headers",
                    ReadingSource::Confirmed => "confirmed",
                    ReadingSource::Rejected => "rejected",
                    ReadingSource::Inconclusive | ReadingSource::Refusal => "other",
                }
                .to_owned(),
                Uuid::new_v4().to_string(),
            ],
        )
        .await;
    if let Err(error) = result {
        tracing::warn!(%provider_id, %error, "写入提供商状态缓存快照失败");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn last_exhausted_window_controls_release_including_existing_snapshots() {
        let mut snapshot: CachedStatusSnapshot = serde_json::from_value(json!({
            "subscription": {"windows": [
                {"window": "5h", "used_percent": 100, "resets_at_ms": 2000},
                {"window": "weekly", "used_percent": 100, "resets_at_ms": 5000}
            ], "reset_credits": 2}
        }))
        .unwrap();
        assert_eq!(snapshot.block_at(1000), Some(QuotaBlock::Until(5000)));
        assert_eq!(snapshot.block_at(2000), Some(QuotaBlock::Until(5000)));
        assert_eq!(snapshot.block_at(5000), None);
        snapshot.subscription.as_mut().unwrap().windows[0].resets_at_ms = None;
        assert_eq!(snapshot.block_at(5000), Some(QuotaBlock::UntilRefresh));
    }

    #[test]
    fn zero_usage_is_full_capacity_and_unknown_is_not_exhaustion() {
        assert_eq!(CachedStatusSnapshot::default().block_at(0), None);
        let usage = serde_json::from_value(json!({
            "windows": [{"window":"weekly","used_percent":0}]
        }))
        .unwrap();
        assert_eq!(QuotaBlock::from_reading(None, Some(&usage), 0), None);
        assert_eq!(
            ReadingSource::chatgpt(&json!({}), false),
            ReadingSource::Inconclusive
        );
        assert_eq!(
            ReadingSource::chatgpt(&json!({"rate_limit":{"limit_reached":true}}), false),
            ReadingSource::Rejected
        );
        assert_eq!(
            ReadingSource::chatgpt(&json!({"rate_limit":{"allowed":false}}), false),
            ReadingSource::Rejected
        );
    }

    #[test]
    fn zero_wallet_and_finite_limits_block_but_unlimited_keys_do_not() {
        let mut balance: tw_api::Balance = serde_json::from_value(json!({
            "source":"deepseek", "read_at_ms":1000, "windows":[],
            "wallet":{"amount":0,"currency":"USD"}
        }))
        .unwrap();
        assert_eq!(
            QuotaBlock::from_reading(Some(&balance), None, 1000),
            Some(QuotaBlock::UntilRefresh)
        );
        balance.wallet = None;
        balance.quota = Some(tw_api::BalanceQuota {
            limit: 0.0,
            used: 10.0,
            unit: "tokens".into(),
        });
        assert_eq!(QuotaBlock::from_reading(Some(&balance), None, 1000), None);
        balance.quota.as_mut().unwrap().limit = 10.0;
        assert_eq!(
            QuotaBlock::from_reading(Some(&balance), None, 1000),
            Some(QuotaBlock::UntilRefresh)
        );
    }
}
