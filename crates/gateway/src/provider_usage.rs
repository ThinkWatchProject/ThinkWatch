//! Map Core provider limits onto the enterprise Redis counter backend.

use fred::clients::Client;
use think_watch_common::limits::sliding::{self, CounterWindow, WindowCounter};
use tw_config::{KeyLimit, LimitMeasure};
use uuid::Uuid;

use crate::{error::GatewayError, proxy::GatewayState};

struct Counter {
    key: String,
    window: CounterWindow,
}

fn counter(id: Uuid, limit: &KeyLimit, at: i64) -> Counter {
    let (period, window) = match limit.window_ms() {
        Some(ms) => (
            ms,
            CounterWindow::Rolling(sliding::bucket_secs((ms / 1000) as i32)),
        ),
        None => {
            let (start, end_ms) = tw_gateway::key_limits::utc_period(limit.per, at);
            (start, CounterWindow::Calendar { end_ms })
        }
    };
    let key = format!(
        "provider:{{{id}}}:usage:{}:{}:{period}:{}",
        limit.measure().word(),
        limit.per.word(),
        limit.cache_reads,
    );
    Counter { key, window }
}

pub(crate) struct RequestCharge {
    redis: Client,
    requests: Vec<Counter>,
    at: i64,
    sent: bool,
}

impl RequestCharge {
    pub(crate) fn at(&self) -> i64 {
        self.at
    }

    pub(crate) fn mark_sent(&mut self) {
        self.sent = true;
    }

    pub(crate) async fn refund(mut self) {
        self.sent = true;
        refund(&self.redis, &self.requests, self.at).await;
    }
}

impl Drop for RequestCharge {
    fn drop(&mut self) {
        if self.sent || self.requests.is_empty() {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let redis = self.redis.clone();
            let requests = std::mem::take(&mut self.requests);
            let at = self.at;
            runtime.spawn(async move { refund(&redis, &requests, at).await });
        }
    }
}

async fn refund(redis: &Client, requests: &[Counter], at: i64) {
    let counters = requests.iter().map(|c| (c.key.as_str(), c.window, -1));
    if let Err(error) = sliding::record_windows_at(redis, counters, at).await {
        tracing::warn!(%error, "Provider request reservation could not be released");
    }
}

pub(crate) enum Admission {
    Admitted(Option<RequestCharge>),
    Capped {
        label: String,
        wait: u64,
        calendar: bool,
    },
}

pub(crate) async fn admit(
    redis: &Client,
    provider: Uuid,
    limits: &[KeyLimit],
    fail_closed: bool,
    at: i64,
) -> Result<Admission, GatewayError> {
    if limits.is_empty() {
        return Ok(Admission::Admitted(None));
    }
    let counters: Vec<_> = limits
        .iter()
        .map(|limit| counter(provider, limit, at))
        .collect();
    let windows: Vec<_> = limits
        .iter()
        .zip(&counters)
        .map(|(limit, counter)| WindowCounter {
            key: &counter.key,
            window: counter.window,
            max_count: limit.max(),
            charge: i64::from(limit.measure() == LimitMeasure::Requests),
        })
        .collect();
    let result = match sliding::admit_windows_at(redis, &windows, at).await {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(%provider, %error, "Provider usage check failed");
            return if fail_closed {
                Err(GatewayError::limiter_unavailable("provider:usage"))
            } else {
                Ok(Admission::Admitted(None))
            };
        }
    };
    if let Some(limit) = result.exceeded_index.and_then(|index| limits.get(index)) {
        return Ok(Admission::Capped {
            label: format!(
                "provider:{}/{}{}",
                limit.measure().word(),
                limit.every_or_one(),
                limit.per.word()
            ),
            wait: result.retry_after_secs,
            calendar: limit.window_ms().is_none(),
        });
    }
    let requests = limits
        .iter()
        .zip(counters)
        .filter_map(|(limit, counter)| {
            (limit.measure() == LimitMeasure::Requests).then_some(counter)
        })
        .collect();
    Ok(Admission::Admitted(Some(RequestCharge {
        redis: redis.clone(),
        requests,
        at,
        sent: false,
    })))
}

pub(crate) fn should_refund(error: &GatewayError) -> bool {
    matches!(
        error,
        GatewayError::UpstreamRateLimited { .. } | GatewayError::TransformError(_)
    )
}

pub(crate) async fn record(
    state: &GatewayState,
    provider: Uuid,
    limits: &[KeyLimit],
    model: &str,
    started_ms: i64,
    usage: &tw_dialect::usage::Usage,
) {
    use rust_decimal::{Decimal, prelude::ToPrimitive};
    let cost = if limits
        .iter()
        .any(|limit| limit.measure() == LimitMeasure::Cost)
        && !usage.is_empty()
    {
        let tokens = crate::proxy::generate::priced(usage);
        state
            .cost_tracker
            .calculate_cost(model, &tokens)
            .await
            .checked_mul(Decimal::from(1_000_000))
            .and_then(|value| value.round().to_i64())
            .unwrap_or(i64::MAX)
    } else {
        0
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let counters: Vec<_> = limits
        .iter()
        .filter_map(|limit| {
            let amount = match limit.measure() {
                LimitMeasure::Requests => return None,
                LimitMeasure::Tokens => {
                    let cached = if limit.cache_reads {
                        usage.cache_read
                    } else {
                        0
                    };
                    let tokens = usage
                        .input
                        .saturating_add(usage.cache_write)
                        .saturating_add(usage.output)
                        .saturating_add(cached);
                    i64::try_from(tokens).unwrap_or(i64::MAX)
                }
                LimitMeasure::Cost => cost,
            };
            let at = if limit.window_ms().is_some() {
                now_ms
            } else {
                started_ms
            };
            Some((counter(provider, limit, at), amount))
        })
        .collect();
    let charges = counters
        .iter()
        .map(|(c, amount)| (c.key.as_str(), c.window, *amount));
    if let Err(error) = sliding::record_windows_at(&state.redis, charges, now_ms).await {
        tracing::warn!(%provider, %error, "Provider usage could not be recorded");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fred::interfaces::ClientLike;
    use serde_json::json;

    #[tokio::test]
    #[ignore = "requires a test Redis server"]
    async fn rolling_and_calendar_limits_are_shared_and_can_refund_a_refusal() {
        let config = fred::types::config::Config::from_url(
            &std::env::var("THINKWATCH_TEST_REDIS_URL").unwrap(),
        )
        .unwrap();
        let first = Client::new(config.clone(), None, None, None);
        let second = Client::new(config, None, None, None);
        first.init().await.unwrap();
        second.init().await.unwrap();
        let id = Uuid::new_v4();
        let now = chrono::Utc::now().timestamp_millis();
        let limits: Vec<KeyLimit> = serde_json::from_value(json!([
            {"per":"minute","requests":1},
            {"per":"day","requests":1},
            {"per":"hour","tokens":20},
        ]))
        .unwrap();
        let (a, b) = tokio::join!(
            admit(&first, id, &limits, true, now),
            admit(&second, id, &limits, true, now)
        );
        let charge = match (a.unwrap(), b.unwrap()) {
            (Admission::Admitted(Some(charge)), Admission::Capped { calendar: true, .. })
            | (Admission::Capped { calendar: true, .. }, Admission::Admitted(Some(charge))) => {
                charge
            }
            _ => panic!("only one replica should be admitted"),
        };
        charge.refund().await;
        let tokens = counter(id, &limits[2], now);
        sliding::record_windows_at(&second, [(tokens.key.as_str(), tokens.window, 20)], now)
            .await
            .unwrap();
        assert!(matches!(
            admit(&first, id, &limits, true, now).await.unwrap(),
            Admission::Capped { label, calendar: false, .. } if label == "provider:tokens/1hour"
        ));
    }
}
