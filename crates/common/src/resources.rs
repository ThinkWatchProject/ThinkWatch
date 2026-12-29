//! Resource admission shared by AI, MCP, authentication and audit dispatch.
//! Limits describe this process (including cgroups), never the host alone.
//! Byte reservations survive cancellation, shared buffers and audit retries.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

#[cfg(any(target_os = "linux", test))]
mod cgroup;
pub mod http;

const MIB: usize = 1024 * 1024;
/// 请求体解析、脱敏与协议转换阶段的峰值内存系数。
/// 仅在短生命周期的解析阶段按此倍率记账；进入长流转发后会通过两阶段降级收缩至实际留存字节。
pub const BODY_HEADROOM: usize = 6;
/// 流式旁路采集（响应缓存/审计拼接）的缓冲系数。
pub const STREAM_CAPTURE_HEADROOM: usize = 2;
/// 允许同时读入未知长度（chunked）请求体的最大并发数，避免单个大请求阻塞全局。
const CHUNKED_INTAKE_CONCURRENCY: usize = 4;
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub struct Policy {
    pub io_workers: usize,
    pub cpu_jobs: usize,
    pub argon_jobs: usize,
    pub body_bytes: usize,
    pub audit_bytes: usize,
    pub max_body_bytes: usize,
}

impl Policy {
    fn for_machine(cpus: usize, memory: u64) -> Self {
        let memory = usize::try_from(memory).unwrap_or(usize::MAX);
        let cpus = cpus.max(1);
        let body_bytes = (memory / 4).clamp(8 * MIB, 8 * 1024 * MIB);
        Self {
            io_workers: cpus.min(8),
            cpu_jobs: cpus.min((memory / (128 * MIB)).max(1)),
            // Argon2's 19 MiB workspace, allocator headroom, and at most 1/8
            // of the process allowance. CPU admission is shared with scanning.
            argon_jobs: cpus.min((memory / 8 / (32 * MIB)).max(1)),
            body_bytes,
            audit_bytes: (memory / 16).clamp(2 * MIB, 128 * MIB),
            max_body_bytes: (body_bytes / BODY_HEADROOM).min(100 * MIB),
        }
    }
}

fn effective_memory(physical: u64, limit: Option<u64>) -> u64 {
    let physical = if physical == 0 { 1 << 30 } else { physical };
    limit
        .filter(|&n| n > 0)
        .map_or(physical, |n| n.min(physical))
}

pub fn policy() -> &'static Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    POLICY.get_or_init(|| {
        // Even if sysinfo cannot initialize, honor the process's cgroup cap.
        let (physical, limit) = sysinfo::System::new().map_or((0, None), |mut system| {
            system.refresh_memory();
            (
                system.total_memory(),
                system.cgroup_limits().map(|l| l.total_memory),
            )
        });
        #[cfg(target_os = "linux")]
        let limit = cgroup::memory_limit().or(limit);
        let memory = effective_memory(physical, limit);
        Policy::for_machine(
            std::thread::available_parallelism().map_or(1, usize::from),
            memory,
        )
    })
}

struct Scheduler {
    slots: Arc<Semaphore>,
    inline: Semaphore,
}

impl Scheduler {
    fn new(policy: &Policy) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(policy.cpu_jobs)),
            inline: Semaphore::new(policy.io_workers.div_ceil(2)),
        }
    }

    async fn run<T>(&self, bytes: usize, f: impl FnOnce() -> T) -> T {
        let _slot = self.slots.clone().acquire_owned().await.unwrap();
        let inline = (bytes < MIB)
            .then(|| self.inline.try_acquire().ok())
            .flatten();
        let multi = tokio::runtime::Handle::current().runtime_flavor()
            == tokio::runtime::RuntimeFlavor::MultiThread;
        if inline.is_some() || !multi {
            f()
        } else {
            tokio::task::block_in_place(f)
        }
    }
}

fn scheduler() -> &'static Scheduler {
    static SCHEDULER: OnceLock<Scheduler> = OnceLock::new();
    SCHEDULER.get_or_init(|| Scheduler::new(policy()))
}

pub async fn cpu<T>(bytes: usize, f: impl FnOnce() -> T) -> T {
    scheduler().run(bytes, f).await
}

/// Acquire before spawning; cancellation of the caller must not release a
/// running password operation's CPU or memory admission.
pub async fn password_slot() -> (OwnedSemaphorePermit, OwnedSemaphorePermit) {
    static PASSWORDS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let memory = PASSWORDS.get_or_init(|| Arc::new(Semaphore::new(policy().argon_jobs)));
    let memory = memory.clone().acquire_owned().await.unwrap();
    let cpu = scheduler().slots.clone().acquire_owned().await.unwrap();
    (memory, cpu)
}

/// 内存预算的占用来源标签，用于按维度观测和定位泄漏。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetScope {
    InboundHttp = 0,
    AiStream = 1,
    McpStream = 2,
    UpstreamRead = 3,
    Cache = 4,
    WebTools = 5,
    Other = 6,
}

impl BudgetScope {
    const COUNT: usize = 7;

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InboundHttp => "inbound_http",
            Self::AiStream => "ai_stream",
            Self::McpStream => "mcp_stream",
            Self::UpstreamRead => "upstream_read",
            Self::Cache => "cache",
            Self::WebTools => "web_tools",
            Self::Other => "other",
        }
    }
}

/// 预算占用快照，用于告警日志和诊断定位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetSnapshot {
    pub used_bytes: usize,
    pub limit_bytes: usize,
    pub inbound_bytes: usize,
    pub ai_stream_bytes: usize,
    pub mcp_stream_bytes: usize,
    pub upstream_read_bytes: usize,
    pub cache_bytes: usize,
    pub web_tools_bytes: usize,
    pub other_bytes: usize,
    pub active_leases: usize,
    pub oldest_lease_secs: u64,
}

#[derive(Debug, Default)]
struct BudgetState {
    used: usize,
    by_scope: [usize; BudgetScope::COUNT],
    next_id: u64,
    /// 活跃且占用大于 0 的租约：id -> (来源, 首次占用时间, 当前占用字节)
    active: BTreeMap<u64, (BudgetScope, Instant, usize)>,
}

#[derive(Debug)]
pub struct ByteBudget {
    limit: usize,
    state: Mutex<BudgetState>,
    chunked_intake: Semaphore,
    released: Notify,
}

impl ByteBudget {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            state: Mutex::new(BudgetState::default()),
            chunked_intake: Semaphore::new(CHUNKED_INTAKE_CONCURRENCY),
            released: Notify::new(),
        })
    }

    pub fn reserve(self: &Arc<Self>) -> Reservation {
        self.reserve_for(BudgetScope::Other)
    }

    pub fn reserve_for(self: &Arc<Self>, scope: BudgetScope) -> Reservation {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = st.next_id;
        st.next_id = st.next_id.wrapping_add(1);
        Reservation {
            budget: self.clone(),
            id,
            scope,
        }
    }

    pub fn used(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).used
    }

    pub fn snapshot(&self) -> BudgetSnapshot {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let oldest_lease_secs = st
            .active
            .values()
            .map(|(_, created, _)| now.saturating_duration_since(*created).as_secs())
            .max()
            .unwrap_or(0);
        BudgetSnapshot {
            used_bytes: st.used,
            limit_bytes: self.limit,
            inbound_bytes: st.by_scope[BudgetScope::InboundHttp as usize],
            ai_stream_bytes: st.by_scope[BudgetScope::AiStream as usize],
            mcp_stream_bytes: st.by_scope[BudgetScope::McpStream as usize],
            upstream_read_bytes: st.by_scope[BudgetScope::UpstreamRead as usize],
            cache_bytes: st.by_scope[BudgetScope::Cache as usize],
            web_tools_bytes: st.by_scope[BudgetScope::WebTools as usize],
            other_bytes: st.by_scope[BudgetScope::Other as usize],
            active_leases: st.active.len(),
            oldest_lease_secs,
        }
    }
}

#[derive(Debug)]
pub struct Reservation {
    budget: Arc<ByteBudget>,
    id: u64,
    scope: BudgetScope,
}

impl Reservation {
    pub fn grow(&mut self, bytes: usize) -> bool {
        self.grow_shared(bytes)
    }

    /// 供共享租约句柄调用：在不超过全局上限的前提下扩容至 `bytes`。
    pub fn grow_shared(&self, bytes: usize) -> bool {
        let scope_used = {
            let mut st = self.budget.state.lock().unwrap_or_else(|e| e.into_inner());
            let charged = st.active.get(&self.id).map_or(0, |(_, _, n)| *n);
            let extra = bytes.saturating_sub(charged);
            if extra == 0 {
                return true;
            }
            if extra > self.budget.limit.saturating_sub(st.used) {
                return false;
            }
            st.used += extra;
            st.by_scope[self.scope as usize] += extra;
            let now = Instant::now();
            st.active
                .entry(self.id)
                .and_modify(|(_, _, n)| *n += extra)
                .or_insert((self.scope, now, extra));
            st.by_scope[self.scope as usize]
        };
        metrics::gauge!("gateway_memory_used_bytes", "scope" => self.scope.as_str())
            .set(scope_used as f64);
        true
    }

    pub fn wrap(self, data: Bytes) -> Bytes {
        self.wrap_shared(data).0
    }

    /// 将字节缓冲与共享租约绑定，同时返回租约句柄以支持两阶段收缩。
    pub fn wrap_shared(self, data: Bytes) -> (Bytes, Arc<Self>) {
        let reservation = Arc::new(self);
        let bytes = Bytes::from_owner(Buffered {
            data,
            reservation: reservation.clone(),
        });
        (bytes, reservation)
    }

    /// 将当前租约占用收缩至不超过 `bytes`（若当前已小于等于 `bytes` 则无操作）。
    pub fn shrink(&self, bytes: usize) {
        let updated = {
            let mut st = self.budget.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some((_, _, charged)) = st.active.get_mut(&self.id) else {
                return;
            };
            let released = (*charged).saturating_sub(bytes);
            if released == 0 {
                return;
            }
            *charged -= released;
            if *charged == 0 {
                st.active.remove(&self.id);
            }
            st.used -= released;
            st.by_scope[self.scope as usize] -= released;
            st.by_scope[self.scope as usize]
        };
        metrics::gauge!("gateway_memory_used_bytes", "scope" => self.scope.as_str())
            .set(updated as f64);
        self.budget.released.notify_waiters();
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.shrink(0);
    }
}

struct Buffered {
    data: Bytes,
    reservation: Arc<Reservation>,
}

impl AsRef<[u8]> for Buffered {
    fn as_ref(&self) -> &[u8] {
        let _ = &self.reservation;
        &self.data
    }
}

pub fn body_budget() -> &'static Arc<ByteBudget> {
    static BUDGET: OnceLock<Arc<ByteBudget>> = OnceLock::new();
    BUDGET.get_or_init(|| ByteBudget::new(policy().body_bytes))
}

pub fn audit_budget() -> &'static Arc<ByteBudget> {
    static BUDGET: OnceLock<Arc<ByteBudget>> = OnceLock::new();
    BUDGET.get_or_init(|| ByteBudget::new(policy().audit_bytes))
}

/// 流式响应的旁路采集缓冲预算（仅覆盖内存中实际拼接的 collector/审计数据）。
pub struct StreamBudget {
    reservation: Reservation,
    received: usize,
    max: usize,
}

impl StreamBudget {
    pub fn new(budget: &Arc<ByteBudget>, max: usize) -> Self {
        Self::new_for(budget, max, BudgetScope::AiStream)
    }

    pub fn new_for(budget: &Arc<ByteBudget>, max: usize, scope: BudgetScope) -> Self {
        Self {
            reservation: budget.reserve_for(scope),
            received: 0,
            max,
        }
    }

    pub fn append(&mut self, bytes: usize) -> bool {
        let received = self.received.saturating_add(bytes);
        if received > self.max
            || !self
                .reservation
                .grow(received.saturating_mul(STREAM_CAPTURE_HEADROOM))
        {
            return false;
        }
        self.received = received;
        true
    }

    /// 流式上游重试时清零前一次失败尝试占用的缓冲预算。
    pub fn reset(&mut self) {
        self.received = 0;
        self.reservation.shrink(0);
    }
}

pub type SharedStreamBudget = Arc<Mutex<StreamBudget>>;

pub fn stream_budget() -> SharedStreamBudget {
    Arc::new(Mutex::new(StreamBudget::new_for(
        body_budget(),
        policy().max_body_bytes,
        BudgetScope::AiStream,
    )))
}

pub fn mcp_stream_budget() -> SharedStreamBudget {
    Arc::new(Mutex::new(StreamBudget::new_for(
        body_budget(),
        policy().max_body_bytes,
        BudgetScope::McpStream,
    )))
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("The response exceeds the gateway buffering limit")]
    TooLarge,
    #[error("The gateway buffering budget is occupied; retry shortly")]
    Busy,
    #[error(transparent)]
    Transport(#[from] reqwest::Error),
}

/// Charge before appending, including chunked and decompressed responses. Keep
/// room for JSON, conversion and allocator capacity; never wait holding a partial
/// body, since concurrent readers could otherwise deadlock each other.
pub async fn read_response(response: reqwest::Response, max: usize) -> Result<Bytes, ReadError> {
    let max = max.min(policy().max_body_bytes);
    read_response_with_budget(response, max, body_budget()).await
}

/// The caller keeps the returned Bytes while it uses the decoded value.
pub async fn read_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
    max: usize,
) -> anyhow::Result<(T, Bytes)> {
    let bytes = read_response(response, max).await?;
    let value = cpu(bytes.len(), || serde_json::from_slice(&bytes)).await?;
    Ok((value, bytes))
}

async fn read_response_with_budget(
    mut response: reqwest::Response,
    max: usize,
    budget: &Arc<ByteBudget>,
) -> Result<Bytes, ReadError> {
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err(ReadError::TooLarge);
    }
    let mut reservation = budget.reserve_for(BudgetScope::UpstreamRead);
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let size = data
            .len()
            .checked_add(chunk.len())
            .ok_or(ReadError::TooLarge)?;
        if size > max {
            return Err(ReadError::TooLarge);
        }
        if !reservation.grow(size.saturating_mul(BODY_HEADROOM)) {
            metrics::counter!("gateway_memory_busy_total").increment(1);
            return Err(ReadError::Busy);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(reservation.wrap(data.into()))
}

/// A transformed/captured body still owns the original read reservation.
pub fn retain(data: Bytes, source: Bytes) -> Bytes {
    struct Retained {
        data: Bytes,
        _source: Bytes,
    }
    impl AsRef<[u8]> for Retained {
        fn as_ref(&self) -> &[u8] {
            &self.data
        }
    }
    Bytes::from_owner(Retained {
        data,
        _source: source,
    })
}

/// Reserve before fetching a Redis cache entry. STRLEN followed by bounded
/// GETRANGE also stays bounded if another writer replaces the key in between.
pub async fn cached_body(redis: &fred::clients::Client, key: &str) -> Option<Bytes> {
    use fred::interfaces::KeysInterface;
    let length: usize = redis.strlen(key).await.ok()?;
    if length == 0 || length > policy().max_body_bytes {
        return None;
    }
    let mut lease = body_budget().reserve_for(BudgetScope::Cache);
    if !lease.grow(length.saturating_mul(BODY_HEADROOM)) {
        return None;
    }
    let data: Vec<u8> = redis.getrange(key, 0, length).await.ok()?;
    if data.len() > length {
        return None;
    }
    Some(lease.wrap(data.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_fallback_respects_smaller_container_limits() {
        assert_eq!(effective_memory(0, None), 1 << 30);
        assert_eq!(effective_memory(0, Some(256 << 20)), 256 << 20);
        assert_eq!(effective_memory(2 << 30, Some(4 << 30)), 2 << 30);
        assert_eq!(effective_memory(2 << 30, Some(0)), 2 << 30);
    }

    #[test]
    fn memory_limits_allocation_without_capping_a_well_provisioned_eighty_core_server() {
        let large = Policy::for_machine(80, 128 << 30);
        assert_eq!(
            (large.io_workers, large.cpu_jobs, large.argon_jobs),
            (8, 80, 80)
        );
        let small = Policy::for_machine(80, 256 << 20);
        assert_eq!((small.cpu_jobs, small.argon_jobs), (2, 1));
        assert!(small.body_bytes + small.audit_bytes <= 256 * MIB / 2);
    }

    #[test]
    fn reservations_follow_shared_slices_and_failed_growth_is_atomic() {
        let budget = ByteBudget::new(10);
        let mut lease = budget.reserve();
        assert!(lease.grow(8));
        assert!(!lease.grow(11));
        let data = lease.wrap(Bytes::from_static(b"hello"));
        let slice = data.slice(1..3);
        drop(data);
        assert_eq!(budget.used(), 8);
        drop(slice);
        assert_eq!(budget.used(), 0);
    }

    #[tokio::test]
    async fn chunked_responses_obey_size_and_shared_memory_limits() {
        async fn response() -> (reqwest::Response, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let router = axum::Router::new().route(
                "/",
                axum::routing::get(|| async {
                    axum::body::Body::from_stream(futures::stream::iter([
                        Ok::<_, std::io::Error>(Bytes::from_static(b"12345678")),
                        Ok(Bytes::from_static(b"abcdefgh")),
                    ]))
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            (reqwest::get(url).await.unwrap(), server)
        }
        for (limit, max, expected) in [
            (10 * BODY_HEADROOM, 32, "busy"),
            (32 * BODY_HEADROOM, 12, "large"),
            (32 * BODY_HEADROOM, 32, "ok"),
        ] {
            let budget = ByteBudget::new(limit);
            let (response, server) = response().await;
            assert!(response.content_length().is_none());
            match read_response_with_budget(response, max, &budget).await {
                Err(ReadError::Busy) => assert_eq!(expected, "busy"),
                Err(ReadError::TooLarge) => assert_eq!(expected, "large"),
                Ok(bytes) => {
                    assert_eq!(expected, "ok");
                    assert_eq!(&bytes[..], b"12345678abcdefgh");
                    assert_eq!(budget.used(), 16 * BODY_HEADROOM);
                    let copy = bytes.clone();
                    drop(bytes);
                    assert_eq!(budget.used(), 16 * BODY_HEADROOM);
                    drop(copy);
                }
                Err(error) => panic!("{error}"),
            }
            assert_eq!(budget.used(), 0);
            server.abort();
        }
    }

    #[test]
    fn stream_timeline_reservations_cover_retained_history_and_reject_growth() {
        let budget = ByteBudget::new(25 * STREAM_CAPTURE_HEADROOM);
        let mut stream = StreamBudget::new(&budget, 64);
        assert!(stream.append(20));
        assert!(!stream.append(10));
        assert_eq!(budget.used(), 20 * STREAM_CAPTURE_HEADROOM);
        stream.reset();
        assert_eq!(budget.used(), 0);
        assert!(stream.append(15));
        assert_eq!(budget.used(), 15 * STREAM_CAPTURE_HEADROOM);
        drop(stream);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn eighty_cpu_jobs_expand_beyond_io_workers_then_threads_retire() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;
        let alive = Arc::new(AtomicUsize::new(0));
        let (started, stopped) = (alive.clone(), alive.clone());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_keep_alive(Duration::from_millis(50))
            .on_thread_start(move || {
                started.fetch_add(1, Ordering::SeqCst);
            })
            .on_thread_stop(move || {
                stopped.fetch_sub(1, Ordering::SeqCst);
            })
            .enable_all()
            .build()
            .unwrap();
        let scheduler = Arc::new(Scheduler::new(&Policy {
            io_workers: 2,
            ..Policy::for_machine(80, 128 << 30)
        }));
        runtime.block_on(async {
            let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
            let (began, mut beginnings) = tokio::sync::mpsc::unbounded_channel();
            let mut jobs = Vec::new();
            for _ in 0..80 {
                let (scheduler, release, began) =
                    (scheduler.clone(), release.clone(), began.clone());
                jobs.push(tokio::spawn(async move {
                    scheduler
                        .run(4096, || {
                            began.send(()).unwrap();
                            let guard = release.0.lock().unwrap();
                            let _guard = release
                                .1
                                .wait_timeout_while(guard, Duration::from_secs(10), |done| !*done)
                                .unwrap();
                        })
                        .await;
                }));
            }
            for _ in 0..80 {
                tokio::time::timeout(Duration::from_secs(5), beginnings.recv())
                    .await
                    .expect("all 80 calls must start")
                    .unwrap();
            }
            assert_eq!(scheduler.slots.available_permits(), 0);
            tokio::time::sleep(Duration::from_millis(1)).await;
            *release.0.lock().unwrap() = true;
            release.1.notify_all();
            for job in jobs {
                job.await.unwrap();
            }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive.load(Ordering::SeqCst) != 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(alive.load(Ordering::SeqCst), 2);
    }
}
