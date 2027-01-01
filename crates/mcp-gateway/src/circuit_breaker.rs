//! Per-MCP-server circuit breaker.
//!
//! Dead-simple: one MCP server = one breaker. There is no failover
//! pool because each MCP server is unique (a different tool surface), so
//! when its CB trips we just fail fast on subsequent calls until the
//! recovery window elapses.
//!
//! The state machine is thinkwatch-core's `tw-breaker` — the one the AI
//! gateway's route health and the desktop gateway also run. Each
//! transition happens under one lock, so two concurrent failures cannot
//! both trip the breaker.
//!
//! Every state transition is mirrored into the global `cb_registry` in
//! `think-watch-common`, which the dashboard handler in the server crate
//! reads to render real upstream-health on the UI.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tw_breaker::{Breakers, Policy, State, Trip};
use uuid::Uuid;

use think_watch_common::cb_registry::record_cb_with_kind;

/// Tunables for a single circuit breaker.
#[derive(Debug, Clone, Copy)]
pub struct CircuitConfig {
    /// Consecutive failures before tripping Closed → Open.
    pub failure_threshold: u32,
    /// Seconds to stay Open before transitioning to HalfOpen for probing.
    pub recovery_secs: u64,
    /// Successful probes required in HalfOpen before going back to Closed.
    pub half_open_max: u32,
}

impl Default for CircuitConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            recovery_secs: 60,
            half_open_max: 3,
        }
    }
}

impl CircuitConfig {
    fn policy(&self) -> Policy {
        Policy {
            trip: Trip::Consecutive(self.failure_threshold),
            cooldown: Duration::from_secs(self.recovery_secs),
            probes: self.half_open_max,
        }
    }
}

#[derive(Debug)]
pub struct CircuitOpen;

impl std::fmt::Display for CircuitOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "circuit open")
    }
}

impl std::error::Error for CircuitOpen {}

/// Keyed by `server_id` so a rename, or a second server that happens to
/// share a name, does not inherit the other's state. The display name is
/// passed in on every call rather than stored, so a rename shows up in
/// the dashboard on the next state change.
#[derive(Clone)]
pub struct McpCircuitBreakers {
    breakers: Arc<Breakers<Uuid>>,
    /// Servers already announced to the dashboard as closed.
    known: Arc<Mutex<HashSet<Uuid>>>,
}

impl Default for McpCircuitBreakers {
    fn default() -> Self {
        Self::new()
    }
}

impl McpCircuitBreakers {
    pub fn new() -> Self {
        Self::with_config(CircuitConfig::default())
    }

    pub fn with_config(config: CircuitConfig) -> Self {
        Self {
            breakers: Arc::new(Breakers::new(config.policy())),
            known: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// The first time a server is seen, the dashboard learns it as closed.
    fn announce(&self, server_id: Uuid, display_name: &str) {
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        if known.insert(server_id) {
            record_cb_with_kind(display_name, State::Closed, "mcp");
        }
    }

    fn report(&self, display_name: &str, change: Option<State>) {
        let Some(s) = change else { return };
        record_cb_with_kind(display_name, s, "mcp");
        match s {
            State::Open => tracing::warn!(server = %display_name, "MCP circuit breaker OPEN"),
            State::HalfOpen => tracing::info!(
                server = %display_name,
                "MCP circuit breaker HALF-OPEN (probing recovery)"
            ),
            State::Closed => {
                tracing::info!(server = %display_name, "MCP circuit breaker CLOSED (recovered)")
            }
        }
    }

    /// May a call go through? Once the recovery window has elapsed, the
    /// breaker turns half-open here and the call is a probe.
    pub fn check(&self, server_id: Uuid, display_name: &str) -> Result<(), CircuitOpen> {
        self.announce(server_id, display_name);
        let (admitted, change) = self.breakers.admit(&server_id);
        self.report(display_name, change);
        if admitted { Ok(()) } else { Err(CircuitOpen) }
    }

    pub fn record_success(&self, server_id: Uuid, display_name: &str) {
        self.announce(server_id, display_name);
        let change = self.breakers.record(&server_id, true);
        self.report(display_name, change);
    }

    pub fn record_failure(&self, server_id: Uuid, display_name: &str) {
        self.announce(server_id, display_name);
        let change = self.breakers.record(&server_id, false);
        self.report(display_name, change);
    }

    /// Show a newly added server on the dashboard before its first call.
    pub fn register(&self, server_id: Uuid, display_name: &str) {
        self.announce(server_id, display_name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};
    use think_watch_common::cb_registry::snapshot_cb_states;

    fn cfg() -> CircuitConfig {
        CircuitConfig {
            failure_threshold: 3,
            recovery_secs: 1,
            half_open_max: 2,
        }
    }

    // Reach the cooldown boundary without sleeping or depending on scheduler timing.
    fn ready_to_probe(name: &str) -> (McpCircuitBreakers, Uuid) {
        let now = Arc::new(AtomicI64::new(0));
        let clock = now.clone();
        let cb = McpCircuitBreakers {
            breakers: Arc::new(Breakers::with_clock(
                cfg().policy(),
                Arc::new(move || clock.load(Ordering::SeqCst)),
            )),
            known: Default::default(),
        };
        let id = Uuid::new_v4();
        for _ in 0..2 {
            cb.record_failure(id, name);
            assert!(cb.check(id, name).is_ok());
        }
        cb.record_failure(id, name);
        now.store(999, Ordering::SeqCst);
        assert!(cb.check(id, name).is_err());
        assert_eq!(snapshot_cb_states()[name], State::Open);
        now.store(1000, Ordering::SeqCst);
        (cb, id)
    }

    #[tokio::test]
    async fn closed_servers_pass_through() {
        let cb = McpCircuitBreakers::with_config(cfg());
        let id = Uuid::new_v4();
        assert!(cb.check(id, "srv-a").is_ok());
        cb.record_success(id, "srv-a");
        assert!(cb.check(id, "srv-a").is_ok());
    }

    #[test]
    fn half_open_recovers_after_successes() {
        let (cb, id) = ready_to_probe("srv-b");
        for _ in 0..2 {
            assert!(cb.check(id, "srv-b").is_ok());
            assert_eq!(snapshot_cb_states()["srv-b"], State::HalfOpen);
            cb.record_success(id, "srv-b");
        }
        assert_eq!(snapshot_cb_states()["srv-b"], State::Closed);
        assert!(cb.check(id, "srv-b").is_ok());
    }

    #[test]
    fn half_open_failure_reopens() {
        let (cb, id) = ready_to_probe("srv-c");
        assert!(cb.check(id, "srv-c").is_ok());
        cb.record_failure(id, "srv-c");
        assert!(cb.check(id, "srv-c").is_err());
        assert_eq!(snapshot_cb_states()["srv-c"], State::Open);
    }

    /// Concurrent failures must not bump the breaker past Open multiple
    /// times — everything happens under one mutex.
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn concurrent_failures_serialize() {
        let cb = McpCircuitBreakers::with_config(cfg());
        let id = Uuid::new_v4();
        let cb1 = cb.clone();
        let cb2 = cb.clone();
        let cb3 = cb.clone();
        let (a, b, c) = tokio::join!(
            tokio::spawn(async move { cb1.record_failure(id, "srv-d") }),
            tokio::spawn(async move { cb2.record_failure(id, "srv-d") }),
            tokio::spawn(async move { cb3.record_failure(id, "srv-d") }),
        );
        a.unwrap();
        b.unwrap();
        c.unwrap();
        // Threshold = 3 → all three failures together must trip Open exactly once.
        assert!(cb.check(id, "srv-d").is_err());
    }

    // The threshold counts successful probes, not concurrent admissions.
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn concurrent_probes_can_all_enter_half_open() {
        let (cb, id) = ready_to_probe("srv-e");
        let cb1 = cb.clone();
        let cb2 = cb.clone();
        let cb3 = cb.clone();
        let r = tokio::join!(
            tokio::spawn(async move { cb1.check(id, "srv-e").is_ok() }),
            tokio::spawn(async move { cb2.check(id, "srv-e").is_ok() }),
            tokio::spawn(async move { cb3.check(id, "srv-e").is_ok() }),
        );
        assert_eq!(snapshot_cb_states()["srv-e"], State::HalfOpen);
        assert!(r.0.unwrap() && r.1.unwrap() && r.2.unwrap());
    }

    /// The bug this fix targets: two servers sharing a name must not
    /// share breaker state. Servers A and B both display "github" but
    /// have different UUIDs — flapping A must not open B's breaker.
    #[tokio::test]
    async fn same_name_distinct_ids_are_isolated() {
        let cb = McpCircuitBreakers::with_config(cfg());
        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();
        for _ in 0..3 {
            cb.record_failure(id_a, "github");
        }
        assert!(cb.check(id_a, "github").is_err());
        // B has the same display name but a different ID — must remain Closed.
        assert!(cb.check(id_b, "github").is_ok());
    }

    /// Rename: same UUID, new display name. The breaker is keyed by
    /// UUID so it reuses the existing entry, but the dashboard /
    /// cb_registry events emitted by subsequent state changes must
    /// pick up the NEW name — earlier implementations froze the name
    /// at first-touch and never updated it.
    #[tokio::test]
    async fn rename_takes_effect_on_next_state_change() {
        let cb = McpCircuitBreakers::with_config(cfg());
        let id = Uuid::new_v4();
        // Use uuid-derived names so we don't crosstalk with the
        // process-global cb_registry that other tests share.
        let old_name = format!("rename-old-{}", id.simple());
        let new_name = format!("rename-new-{}", id.simple());

        // First touch registers under the OLD name.
        cb.register(id, &old_name);
        assert!(snapshot_cb_states().contains_key(&old_name));

        // Admin renames the server. Subsequent state changes pass the
        // new name; the registry must learn it. If the breaker had
        // cached the name at construction time, every event would
        // continue to emit under the old key and `new_name` would
        // never appear.
        for _ in 0..3 {
            cb.record_failure(id, &new_name);
        }
        let snap = snapshot_cb_states();
        assert!(
            snap.contains_key(&new_name),
            "rename did not propagate to cb_registry; keys = {:?}",
            snap.keys().collect::<Vec<_>>()
        );
    }
}
