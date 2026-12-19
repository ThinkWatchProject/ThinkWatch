//! Map Core provider limits onto the enterprise Redis counter backend.

use fred::clients::Client;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use think_watch_common::limits::sliding::{self, CounterWindow, Hold, WindowCounter};
use think_watch_common::limits::weight::TokenCounts;
use tw_config::{KeyLimit, LimitMeasure};
use tw_dialect::usage::Usage;
use tw_gateway::key_limits::Ask;
use uuid::Uuid;

use crate::{error::GatewayError, proxy::GatewayState};

const LEASE_MS: u64 = 360_000;
const RENEW_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

struct Counter {
    key: String,
    window: CounterWindow,
    measure: LimitMeasure,
    cache_reads: bool,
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
    Counter {
        key,
        window,
        measure: limit.measure(),
        cache_reads: limit.cache_reads,
    }
}

pub(crate) type ActiveCharge = std::sync::Mutex<Option<RequestCharge>>;

pub(crate) struct RequestCharge {
    redis: Client,
    counters: Vec<Counter>,
    hold: Hold,
    heartbeat: Option<tokio::task::JoinHandle<()>>,
    at: i64,
    sent: bool,
}

impl RequestCharge {
    pub(crate) fn at(&self) -> i64 {
        self.at
    }

    pub(crate) fn id(&self) -> Uuid {
        self.hold.id
    }

    pub(crate) fn mark_sent(&mut self) {
        self.sent = true;
    }

    pub(crate) async fn refund(mut self) {
        self.sent = false;
        self.release().await;
    }

    pub(crate) async fn release(mut self) {
        let redis = self.redis.clone();
        let counters = std::mem::take(&mut self.counters);
        let (hold, at, refund) = (self.hold, self.at, !self.sent);
        // Once started, the release must finish even if its caller disconnects.
        let _ =
            tokio::spawn(async move { release(&redis, &counters, hold, at, refund).await }).await;
    }
}

impl Drop for RequestCharge {
    fn drop(&mut self) {
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.abort();
        }
        if self.counters.is_empty() {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let redis = self.redis.clone();
            let counters = std::mem::take(&mut self.counters);
            let (hold, at, refund) = (self.hold, self.at, !self.sent);
            runtime.spawn(async move { release(&redis, &counters, hold, at, refund).await });
        }
    }
}

async fn release(redis: &Client, counters: &[Counter], hold: Hold, at: i64, refund: bool) {
    let counters = counters.iter().map(|c| {
        let refund = i64::from(refund && c.measure == LimitMeasure::Requests);
        (c.key.as_str(), c.window, -refund)
    });
    if let Err(error) = sliding::settle_windows_at(redis, counters, at, Some(hold)).await {
        tracing::warn!(%error, "Provider usage reservation could not be released");
    }
}

fn micros(cost: Decimal) -> i64 {
    cost.checked_mul(Decimal::from(1_000_000))
        .and_then(|value| value.round().to_i64())
        .unwrap_or(i64::MAX)
        .max(0)
}

pub(crate) async fn estimate(state: &GatewayState, model: &str, input: u64, priced: bool) -> Ask {
    let cost_micros = if priced {
        let tokens = TokenCounts {
            input: i64::try_from(input).unwrap_or(i64::MAX),
            ..Default::default()
        };
        micros(state.cost_tracker.calculate_cost(model, &tokens).await)
    } else {
        0
    };
    Ask {
        tokens: input,
        cost_micros,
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
    ask: Ask,
    replaces: Option<Uuid>,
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
            reserved: match limit.measure() {
                LimitMeasure::Requests => 0,
                LimitMeasure::Tokens => i64::try_from(ask.tokens).unwrap_or(i64::MAX),
                LimitMeasure::Cost => ask.cost_micros,
            },
        })
        .collect();
    let hold = Hold {
        id: Uuid::new_v4(),
        lease_ms: LEASE_MS,
    };
    let result = match sliding::admit_windows_at(redis, &windows, at, Some(hold), replaces).await {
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
    let reserved: Vec<_> = windows
        .iter()
        .filter(|window| window.reserved > 0)
        .map(|window| window.key.to_owned())
        .collect();
    let heartbeat = (!reserved.is_empty()).then(|| {
        let redis = redis.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(RENEW_EVERY).await;
                match hold.renew(&redis, &reserved).await {
                    Ok(0) => break,
                    Ok(n) if n == reserved.len() => {}
                    Ok(_) => tracing::warn!(%provider, "A provider usage reservation expired before renewal"),
                    Err(error) => tracing::warn!(%provider, %error, "Provider usage reservation could not be renewed"),
                }
            }
        })
    });
    Ok(Admission::Admitted(Some(RequestCharge {
        redis: redis.clone(),
        counters,
        hold,
        heartbeat,
        at,
        sent: false,
    })))
}

pub(crate) fn should_refund(error: &GatewayError) -> bool {
    matches!(
        error,
        GatewayError::UpstreamRateLimited { .. }
            | GatewayError::LocalRateLimited { .. }
            | GatewayError::TransformError(_)
    )
}

pub(crate) async fn settle(
    state: &GatewayState,
    provider: Uuid,
    limits: &[KeyLimit],
    model: &str,
    started_ms: i64,
    usage: &Usage,
    mut reservation: Option<RequestCharge>,
) {
    if limits.is_empty() || (usage.is_empty() && reservation.is_none()) {
        return;
    }
    let cost = if limits
        .iter()
        .any(|limit| limit.measure() == LimitMeasure::Cost)
        && !usage.is_empty()
    {
        let tokens = crate::proxy::generate::priced(usage);
        micros(state.cost_tracker.calculate_cost(model, &tokens).await)
    } else {
        0
    };
    let unreserved;
    let (counters, hold) = match &reservation {
        Some(charge) => (&charge.counters, Some(charge.hold)),
        // Fail-open admission still records actual usage when Redis recovers.
        None => {
            unreserved = limits
                .iter()
                .map(|limit| counter(provider, limit, started_ms))
                .collect();
            (&unreserved, None)
        }
    };
    let now = chrono::Utc::now().timestamp_millis();
    if let Err(error) = settle_at(&state.redis, counters, hold, usage, cost, now).await {
        tracing::warn!(%provider, %error, "Provider usage could not be recorded");
    } else if let Some(charge) = &mut reservation {
        charge.counters.clear();
    }
}

async fn settle_at(
    redis: &Client,
    counters: &[Counter],
    hold: Option<Hold>,
    usage: &Usage,
    cost: i64,
    now: i64,
) -> Result<(), fred::error::Error> {
    let charges = counters.iter().filter_map(|counter| {
        let amount = match counter.measure {
            LimitMeasure::Requests => return None,
            LimitMeasure::Tokens => {
                let cached = if counter.cache_reads {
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
        Some((counter.key.as_str(), counter.window, amount))
    });
    sliding::settle_windows_at(redis, charges, now, hold).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use fred::interfaces::ClientLike;
    use serde_json::json;

    async fn replicas() -> (Client, Client) {
        let config = fred::types::config::Config::from_url(
            &std::env::var("THINKWATCH_TEST_REDIS_URL").unwrap(),
        )
        .unwrap();
        let first = Client::new(config.clone(), None, None, None);
        let second = Client::new(config, None, None, None);
        first.init().await.unwrap();
        second.init().await.unwrap();
        (first, second)
    }

    #[tokio::test]
    #[ignore = "requires a test Redis server"]
    async fn replicas_share_token_and_cost_holds_until_actual_usage_is_settled() {
        let (first, second) = replicas().await;
        let now = chrono::Utc::now().timestamp_millis();
        let later = now + 61 * 60 * 1000;
        let ask = Ask {
            tokens: 20,
            cost_micros: 20,
        };
        for (rule, label) in [
            (json!({"per":"hour","tokens":20}), "provider:tokens/1hour"),
            (json!({"per":"hour","cost":0.000020}), "provider:cost/1hour"),
        ] {
            let id = Uuid::new_v4();
            let limits: Vec<KeyLimit> = serde_json::from_value(json!([rule])).unwrap();
            let (a, b) = tokio::join!(
                admit(&first, id, &limits, ask, None, true, now),
                admit(&second, id, &limits, ask, None, true, now),
            );
            let (mut charge, capped) = match (a.unwrap(), b.unwrap()) {
                (Admission::Admitted(Some(charge)), Admission::Capped { label, .. })
                | (Admission::Capped { label, .. }, Admission::Admitted(Some(charge))) => {
                    (charge, label)
                }
                _ => panic!("only one replica should be admitted"),
            };
            assert_eq!(capped, label);
            charge.mark_sent();
            assert!(matches!(
                admit(&second, id, &limits, ask, None, true, later)
                    .await
                    .unwrap(),
                Admission::Capped { .. }
            ));

            let retry = admit(&second, id, &limits, ask, Some(charge.id()), true, later)
                .await
                .unwrap();
            let Admission::Admitted(Some(retry)) = retry else {
                panic!("retry should exclude the failed hold")
            };
            retry.release().await;
            assert_eq!(
                charge
                    .hold
                    .renew(&first, &[charge.counters[0].key.clone()])
                    .await
                    .unwrap(),
                1
            );

            settle_at(
                &first,
                &charge.counters,
                Some(charge.hold),
                &Usage {
                    input: 19,
                    ..Usage::default()
                },
                19,
                later,
            )
            .await
            .unwrap();
            charge.counters.clear();
            let Admission::Admitted(Some(mut next)) = admit(
                &second,
                id,
                &limits,
                Ask {
                    tokens: 1,
                    cost_micros: 1,
                },
                None,
                true,
                later,
            )
            .await
            .unwrap() else {
                panic!("settling actual usage should release the original estimate")
            };
            next.mark_sent();
            assert!(matches!(
                admit(&first, id, &limits, ask, None, true, later)
                    .await
                    .unwrap(),
                Admission::Capped { .. }
            ));
            drop(next);
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    if let Admission::Admitted(Some(charge)) =
                        admit(&first, id, &limits, ask, None, true, later)
                            .await
                            .unwrap()
                    {
                        charge.release().await;
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "requires a test Redis server"]
    async fn rolling_and_calendar_limits_are_shared_and_can_refund_a_refusal() {
        let (first, second) = replicas().await;
        let id = Uuid::new_v4();
        let now = chrono::Utc::now().timestamp_millis();
        let limits: Vec<KeyLimit> = serde_json::from_value(json!([
            {"per":"minute","requests":1},
            {"per":"day","requests":1},
            {"per":"hour","tokens":20},
        ]))
        .unwrap();
        let (a, b) = tokio::join!(
            admit(&first, id, &limits, Ask::default(), None, true, now),
            admit(&second, id, &limits, Ask::default(), None, true, now)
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
            admit(&first, id, &limits, Ask::default(), None, true, now).await.unwrap(),
            Admission::Capped { label, calendar: false, .. } if label == "provider:tokens/1hour"
        ));
    }
}
