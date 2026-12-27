//! 只把短窗口暂停交给 Core；长期配额、并发槽和用量仍由企业版的 Redis 准入控制。

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::{FuturesUnordered, StreamExt};
use tw_gateway::throttle::{Gate, Probe, Throttles};
use uuid::Uuid;

use super::retry::Budget;
use crate::error::GatewayError;

pub fn new_throttles() -> Arc<Throttles> {
    let limits = tw_gateway::upstream_limits::UpstreamLimits::new(Default::default());
    Arc::new(Throttles::new(Default::default(), Arc::new(limits)))
}

/// 探路名额随本次尝试存活。未发出就取消、发出后断开都要及时唤醒下一位。
pub(crate) struct Attempt {
    throttles: Arc<Throttles>,
    key: String,
    probe: Option<Probe>,
    sent: Option<Instant>,
}

impl Attempt {
    /// 在 Redis 准入之后再次确认冷却，不能因后面有人排队就把已放行的队头赶回队尾。
    pub(crate) fn ready(&self) -> bool {
        match &self.probe {
            Some(probe) => probe.valid(),
            None => self.throttles.view(&self.key).is_none(),
        }
    }

    /// 收到普通 HTTP 答复就结束探路；连接失败和配额用尽不重置连续限流次数。
    pub(crate) fn finish<T>(&mut self, result: &Result<T, GatewayError>) -> Option<Duration> {
        match result {
            Err(GatewayError::UpstreamRateLimited { retry_after }) => {
                return Some(self.limited(*retry_after));
            }
            Ok(_)
            | Err(
                GatewayError::ProviderHttpError { .. } | GatewayError::UpstreamAuthError { .. },
            ) => self.answered(),
            Err(_) => self.released(),
        }
        None
    }

    pub(crate) fn sent(&mut self) {
        self.sent = Some(Instant::now());
        if let Some(probe) = &mut self.probe {
            probe.sent();
        }
    }

    pub(crate) fn limited(&mut self, hint: Option<Duration>) -> Duration {
        let sent = self.sent.take().unwrap_or_else(Instant::now);
        let pause = self.throttles.limited(&self.key, sent, hint);
        self.probe = None;
        tracing::warn!(provider_id = %self.key, pause_ms = pause.as_millis() as u64, "短窗口限流，暂停提供商");
        pause
    }

    pub(crate) fn answered(&mut self) {
        if let Some(sent) = self.sent {
            self.throttles.answered(&self.key, sent);
        }
        self.probe = None;
    }

    pub(crate) fn released(&mut self) {
        if let Some(sent) = self.sent.take() {
            self.throttles.released(&self.key, sent);
        }
        self.probe = None;
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if let Some(probe) = self.probe.take() {
            probe.withdraw();
        }
    }
}

/// 先按路由策略逐家试，全部受限才同时排队。只有被选中的提供商占用探路名额。
pub(super) struct Queue<'a> {
    throttles: &'a Arc<Throttles>,
    pub(super) pending: Vec<Uuid>,
}

impl<'a> Queue<'a> {
    pub(super) fn new(throttles: &'a Arc<Throttles>) -> Self {
        Self {
            throttles,
            pending: Vec::new(),
        }
    }

    pub(super) fn try_now(&mut self, id: Uuid) -> Option<Attempt> {
        let key = id.to_string();
        if let Gate::Go(probe) = self.throttles.gate(&key, &[], None) {
            return Some(Attempt {
                throttles: self.throttles.clone(),
                key,
                probe,
                sent: None,
            });
        }
        self.pending.push(id);
        None
    }

    /// 先订阅再检查，避免探路恰好结束时错过唤醒。取消或超时会自动退出所有队列。
    pub(super) async fn wait(&self, budget: &Budget) -> Result<(Uuid, Attempt), GatewayError> {
        let mut waiter = self.throttles.waiter();
        let names: Vec<_> = self.pending.iter().map(Uuid::to_string).collect();
        for name in &names {
            waiter.join(name, tw_api::ThrottleKind::RateLimited);
        }
        loop {
            let mut changes = FuturesUnordered::new();
            let mut earliest = None;
            let mut unknown = false;
            for (&id, key) in self.pending.iter().zip(&names) {
                let mut watch = self.throttles.watch(key);
                match self.throttles.gate(key, &[], Some(waiter.id)) {
                    Gate::Go(probe) => {
                        return Ok((
                            id,
                            Attempt {
                                throttles: self.throttles.clone(),
                                key: key.clone(),
                                probe,
                                sent: None,
                            },
                        ));
                    }
                    Gate::Wait {
                        until_ms: Some(at), ..
                    } => {
                        earliest = Some(earliest.map_or(at, |old: u64| old.min(at)));
                    }
                    Gate::Wait { until_ms: None, .. } => unknown = true,
                    Gate::UsedUp { .. } => unreachable!("未在 Core 配置用量上限"),
                }
                changes.push(async move { watch.changed().await });
            }
            let now = tw_gateway::history_memory::now_ms();
            let retry_after = earliest.map(|at| Duration::from_millis(at.saturating_sub(now)));
            let refusal = || GatewayError::UpstreamRateLimited { retry_after };
            let left = budget.remaining().ok_or_else(refusal)?;
            if !unknown && retry_after.is_some_and(|delay| delay >= left) {
                return Err(refusal());
            }
            if let Some(selection) = &budget.selection {
                selection.queued.notify_one();
            }
            if tokio::time::timeout(left, changes.next()).await.is_err()
                || budget.remaining().is_none()
            {
                return Err(refusal());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::poll;

    fn pause(throttles: &Arc<Throttles>, id: Uuid, wait: Duration) {
        let mut attempt = Queue::new(throttles).try_now(id).unwrap();
        attempt.sent();
        assert_eq!(attempt.limited(Some(wait)), wait);
    }

    #[tokio::test]
    async fn only_the_head_probes_and_a_cancelled_probe_makes_room() {
        let throttles = new_throttles();
        let id = Uuid::new_v4();
        let budget = Budget::new(Instant::now(), Duration::from_secs(3));
        pause(&throttles, id, Duration::from_millis(35));
        let mut queue = Queue::new(&throttles);
        assert!(queue.try_now(id).is_none());
        let mut head = Box::pin(queue.wait(&budget));
        let mut second = Box::pin(queue.wait(&budget));
        let mut third = Box::pin(queue.wait(&budget));
        assert!(poll!(&mut head).is_pending());
        assert!(poll!(&mut second).is_pending());
        assert!(poll!(&mut third).is_pending());
        let (_, mut probe) = head.await.unwrap();
        assert!(probe.probe.is_some());
        probe.sent();
        assert!(poll!(&mut second).is_pending());
        assert!(poll!(&mut third).is_pending());
        drop(probe);
        let (_, mut next) = second.await.unwrap();
        assert!(next.probe.is_some());
        next.sent();
        assert!(poll!(&mut third).is_pending());
        next.answered();
        assert!(third.await.unwrap().1.probe.is_none());
    }

    #[tokio::test]
    async fn first_ready_wins_and_other_queues_are_vacated() {
        let throttles = new_throttles();
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        pause(&throttles, a, Duration::from_secs(20));
        pause(&throttles, b, Duration::from_millis(35));
        let mut queue = Queue::new(&throttles);
        assert!(queue.try_now(a).is_none());
        assert!(queue.try_now(b).is_none());
        assert!(queue.try_now(c).is_some());
        let budget = Budget::new(Instant::now(), Duration::from_secs(2));
        let (id, mut attempt) = queue.wait(&budget).await.unwrap();
        assert_eq!(id, b);
        attempt.sent();
        assert_eq!(attempt.limited(None), tw_gateway::throttle::backoff(2));
        assert!(queue.wait(&budget).await.is_err());
        assert!(queue.try_now(c).is_some());
    }

    #[tokio::test]
    async fn no_wait_beyond_either_deadline_or_on_a_disabled_budget() {
        let throttles = new_throttles();
        let id = Uuid::new_v4();
        let mut first = Queue::new(&throttles).try_now(id).unwrap();
        first.sent();
        assert_eq!(first.limited(None), tw_gateway::throttle::backoff(1));
        let mut queue = Queue::new(&throttles);
        assert!(queue.try_now(id).is_none());
        let now = Instant::now();
        for budget in [
            Budget::new(now, Duration::ZERO),
            Budget::new(now, Duration::from_secs(1)),
            Budget::new(now, Duration::from_secs(60)).within(now + Duration::from_secs(1)),
        ] {
            let result = futures::FutureExt::now_or_never(queue.wait(&budget));
            assert!(matches!(
                result,
                Some(Err(GatewayError::UpstreamRateLimited {
                    retry_after: Some(_)
                }))
            ));
        }
    }
}
