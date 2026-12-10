//! Body admission precedes extraction; checking in the handler is too late.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use tokio::time::{Instant, timeout, timeout_at};

use super::{BODY_HEADROOM, BudgetScope, ByteBudget, Reservation, policy};

const BODY_WAIT: Duration = Duration::from_secs(30);

/// 注入到请求 `Extensions` 中的入站请求体预算句柄。
/// 下游流式 handler 在完成解析与上游发送后可调用 `shrink_to` 立即释放解析期峰值占用。
#[derive(Clone, Debug)]
pub struct RequestBodyLease(Arc<Reservation>);

impl RequestBodyLease {
    /// 将入站请求体租约收缩至最多 `bytes` 字节（如流式阶段无审计捕获时传 `0`）。
    pub fn shrink_to(&self, bytes: usize) {
        self.0.shrink(bytes);
    }
}

async fn wait_for_bytes(budget: &ByteBudget, lease: &mut Reservation, bytes: usize) -> bool {
    if bytes > budget.limit {
        return false;
    }
    let deadline = Instant::now() + BODY_WAIT;
    loop {
        let released = budget.released.notified();
        tokio::pin!(released);
        released.as_mut().enable();
        if lease.grow(bytes) {
            return true;
        }
        if timeout_at(deadline, released).await.is_err() {
            return false;
        }
    }
}

fn busy(budget: &ByteBudget) -> Response {
    let snap = budget.snapshot();
    tracing::warn!(
        used_bytes = snap.used_bytes,
        budget_bytes = snap.limit_bytes,
        inbound_bytes = snap.inbound_bytes,
        ai_stream_bytes = snap.ai_stream_bytes,
        mcp_stream_bytes = snap.mcp_stream_bytes,
        upstream_read_bytes = snap.upstream_read_bytes,
        cache_bytes = snap.cache_bytes,
        web_tools_bytes = snap.web_tools_bytes,
        other_bytes = snap.other_bytes,
        active_leases = snap.active_leases,
        oldest_lease_secs = snap.oldest_lease_secs,
        "Request body admission exhausted"
    );
    rejection(axum::http::StatusCode::TOO_MANY_REQUESTS)
}

/// Preserve Axum's JSON errors while moving large/concurrent decoding off I/O.
pub struct ScheduledJson<T>(pub T);

impl<S, T> axum::extract::FromRequest<S> for ScheduledJson<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let json = request
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.split(';').next())
            .is_some_and(|h| {
                let h = h.trim().to_ascii_lowercase();
                h == "application/json" || (h.starts_with("application/") && h.ends_with("+json"))
            });
        if !json {
            return Err((
                axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Expected request with Content-Type: application/json",
            )
                .into_response());
        }
        let bytes = Bytes::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        super::cpu(bytes.len(), || axum::Json::<T>::from_bytes(&bytes))
            .await
            .map(|axum::Json(value)| Self(value))
            .map_err(IntoResponse::into_response)
    }
}

pub async fn admit(request: Request, next: Next) -> Response {
    admit_with_budget(request, next, super::body_budget(), policy().max_body_bytes).await
}

async fn admit_with_budget(
    request: Request,
    next: Next,
    budget: &Arc<ByteBudget>,
    max: usize,
) -> Response {
    if request.body().is_end_stream() {
        return next.run(request).await;
    }
    let (mut parts, body) = request.into_parts();
    let upper = body.size_hint().upper();
    if upper.is_some_and(|n| n > max as u64) {
        return rejection(axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    }
    // 已知长度的请求体直接等待预算释放，不占用 chunked 并发槽，避免单个大请求队头阻塞后续小请求；
    // 未知长度（chunked）的请求体使用有界并发信号量限制同时读入数。
    let mut lease = budget.reserve_for(BudgetScope::InboundHttp);
    let chunked_permit = if let Some(upper) = upper {
        if !wait_for_bytes(
            budget,
            &mut lease,
            (upper as usize).saturating_mul(BODY_HEADROOM),
        )
        .await
        {
            return busy(budget);
        }
        None
    } else {
        let Ok(Ok(permit)) = timeout(BODY_WAIT, budget.chunked_intake.acquire()).await else {
            return busy(budget);
        };
        Some(permit)
    };
    let mut data = Vec::new();
    let mut chunks = body.into_data_stream();
    loop {
        let Ok(chunk) = timeout(BODY_WAIT, chunks.next()).await else {
            return rejection(axum::http::StatusCode::REQUEST_TIMEOUT);
        };
        let Some(chunk) = chunk else { break };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => {
                use std::error::Error;
                let status = if error
                    .source()
                    .is_some_and(|e| e.is::<http_body_util::LengthLimitError>())
                {
                    axum::http::StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    axum::http::StatusCode::BAD_REQUEST
                };
                return rejection(status);
            }
        };
        let size = data.len().saturating_add(chunk.len());
        if size > max {
            return rejection(axum::http::StatusCode::PAYLOAD_TOO_LARGE);
        }
        let charge = size.saturating_mul(BODY_HEADROOM);
        let admitted = if chunked_permit.is_some() {
            wait_for_bytes(budget, &mut lease, charge).await
        } else {
            lease.grow(charge)
        };
        if !admitted {
            return busy(budget);
        }
        data.extend_from_slice(&chunk);
    }
    drop(chunked_permit);
    lease.shrink(data.len().saturating_mul(BODY_HEADROOM));
    let (data, lease_handle) = lease.wrap_shared(data.into());
    parts.extensions.insert(RequestBodyLease(lease_handle));
    let mut response = next
        .run(Request::from_parts(parts, Body::from(data.clone())))
        .await;
    let body = std::mem::replace(response.body_mut(), Body::empty());
    *response.body_mut() = Body::new(HeldBody {
        inner: body,
        _request: data,
    });
    response
}

fn rejection(status: axum::http::StatusCode) -> Response {
    let busy = status == axum::http::StatusCode::TOO_MANY_REQUESTS;
    let message = if busy {
        "The gateway is buffering other requests. Retry shortly."
    } else if status == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
        "The request body exceeds the gateway buffering limit."
    } else if status == axum::http::StatusCode::REQUEST_TIMEOUT {
        "The request body stopped arriving. Send the request again."
    } else {
        "The request body could not be read."
    };
    let mut response = (status, axum::Json(serde_json::json!({
        "error": {"type": if busy { "rate_limit_error" } else { "invalid_request_error" }, "message": message}
    }))).into_response();
    if busy {
        response
            .headers_mut()
            .insert(axum::http::header::RETRY_AFTER, "1".parse().unwrap());
        metrics::counter!("gateway_memory_busy_total").increment(1);
    }
    response
}

/// A JSON extractor discards the input Bytes while its decoded object still
/// exists. Retain admission through the response, including streaming and drop.
struct HeldBody {
    inner: Body,
    _request: Bytes,
}

impl HttpBody for HeldBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use tower::ServiceExt;

    fn router(budget: Arc<ByteBudget>, max: usize) -> Router {
        Router::new()
            .route("/", post(|body: Bytes| async move { body }))
            .layer(axum::middleware::from_fn(
                move |request: Request, next: Next| {
                    let budget = budget.clone();
                    async move { admit_with_budget(request, next, &budget, max).await }
                },
            ))
    }

    #[tokio::test]
    async fn a_waiting_large_upload_does_not_head_of_line_block_small_uploads() {
        let budget = ByteBudget::new(25 * BODY_HEADROOM);
        let app = router(budget, 25);
        let held = app
            .clone()
            .oneshot(Request::post("/").body(Body::from(vec![0; 20])).unwrap())
            .await
            .unwrap();
        let upload = |size| {
            app.clone()
                .oneshot(Request::post("/").body(Body::from(vec![0; size])).unwrap())
        };
        let large = upload(24);
        let small = upload(4);
        tokio::pin!(large, small);
        // 大请求因剩余空间（5）不足进入等待，但不阻塞小请求（4 <= 5）立即通过
        assert!(futures::poll!(&mut large).is_pending());
        let small_resp = small.await.unwrap();
        assert_eq!(small_resp.status(), 200);
        drop(small_resp);
        drop(held);
        let large_resp = large.await.unwrap();
        assert_eq!(large_resp.status(), 200);
        drop(large_resp);
    }

    #[tokio::test]
    async fn chunked_pressure_returns_retryable_429_and_frees_partial_buffers() {
        let budget = ByteBudget::new(25 * super::super::BODY_HEADROOM);
        let app = router(budget.clone(), 64);
        let chunks = futures::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from(vec![b'a'; 20])),
            Ok(Bytes::from(vec![b'b'; 10])),
        ]);
        let request = Request::post("/").body(Body::from_stream(chunks)).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 429);
        assert_eq!(response.headers()["retry-after"], "1");
        assert_eq!(budget.used(), 0);

        let request = Request::post("/").body(Body::from(vec![b'x'; 16])).unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            budget.used(),
            16 * super::super::BODY_HEADROOM,
            "input admission outlives the extractor"
        );
        let body = axum::body::to_bytes(response.into_body(), 100)
            .await
            .unwrap();
        assert_eq!(body.len(), 16);
        drop(body);
        assert_eq!(budget.used(), 0);
    }

    #[tokio::test]
    async fn an_oversize_body_is_413_and_cancellation_releases_partial_admission() {
        let budget = ByteBudget::new(25 * super::super::BODY_HEADROOM);
        let app = router(budget.clone(), 20);
        let response = app
            .clone()
            .oneshot(Request::post("/").body(Body::from(vec![0; 21])).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), 413);
        assert_eq!(budget.used(), 0);

        let sent = Arc::new(tokio::sync::Notify::new());
        let started = sent.clone();
        let chunks = async_stream::stream! {
            yield Ok::<_, std::io::Error>(Bytes::from_static(b"12345678"));
            started.notify_one();
            std::future::pending::<()>().await;
        };
        let task =
            tokio::spawn(app.oneshot(Request::post("/").body(Body::from_stream(chunks)).unwrap()));
        sent.notified().await;
        assert_eq!(budget.used(), 8 * super::super::BODY_HEADROOM);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(budget.used(), 0);
    }

    #[tokio::test]
    async fn request_body_lease_shrinks_peak_admission_during_streaming_response() {
        let budget = ByteBudget::new(25 * BODY_HEADROOM);
        let b = budget.clone();
        let app = Router::new()
            .route(
                "/",
                post(
                    |axum::Extension(lease): axum::Extension<RequestBodyLease>, body: Bytes| async move {
                        // 解析完成后收缩为 0（模拟无请求体审计时的长流转发阶段）
                        lease.shrink_to(0);
                        body
                    },
                ),
            )
            .layer(axum::middleware::from_fn(
                move |request: Request, next: Next| {
                    let b = b.clone();
                    async move { admit_with_budget(request, next, &b, 25).await }
                },
            ));
        let response = app
            .oneshot(Request::post("/").body(Body::from(vec![b'z'; 16])).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        // 即使响应体尚未消费（HeldBody 仍存活），两阶段收缩后预算已归 0
        assert_eq!(budget.used(), 0);
        assert_eq!(budget.snapshot().active_leases, 0);
        drop(response);
        assert_eq!(budget.used(), 0);
    }
}
