//! Real-time SSE pass-through for MCP `tools/call`. Owns the wire
//! parser (`find_sse_event_terminator`, `extract_sse_data_payload`),
//! the response-envelope picker, the body builder that forwards
//! chunks AS THEY ARRIVE, and the buffered-replay fallback that
//! `handle_tools_call` falls through to when streaming isn't
//! engaged.

use super::McpProxy;
use super::jsonrpc::JsonRpcResponse;
use think_watch_common::lifecycle::state::{CapturedView, Invocation, Invoked, LimitCheckRecord};
use think_watch_common::lifecycle::streaming::StreamOutcome;

/// Outcome of `McpProxy::handle_request`. The transport layer
/// renders these differently:
///
/// * `Buffered` → either `Json(response)` (client wants JSON) or a
///   single SSE event wrapping `response` (client wants SSE);
/// * `Streaming` → an `axum::response::sse::Sse` body that pumps
///   upstream chunks downstream as they arrive, with audit emission
///   running in a detached `on_done` task.
pub enum HandleOutcome {
    Buffered(JsonRpcResponse),
    Streaming(StreamingPayload),
}

/// Wraps an SSE-shaped body the transport layer will hand to
/// `axum::response::sse::Sse::new`.
pub struct StreamingPayload {
    pub body: std::pin::Pin<
        Box<
            dyn futures::stream::Stream<
                    Item = Result<axum::response::sse::Event, std::convert::Infallible>,
                > + Send,
        >,
    >,
    pub new_session_id: Option<String>,
}

/// Find the byte index in `s` immediately AFTER a complete SSE
/// event terminator (`\n\n` or `\r\n\r\n`). Returns `None` when no
/// terminator has arrived yet so the caller knows to keep buffering.
pub(crate) fn find_sse_event_terminator(s: &str) -> Option<usize> {
    let lf = s.find("\n\n").map(|i| i + 2);
    let crlf = s.find("\r\n\r\n").map(|i| i + 4);
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Concatenate the `data:` payload(s) of one SSE event block. Per the
/// SSE spec, multiple `data:` lines in one event join with `\n`; non-
/// `data:` lines (`event:`, `id:`, `retry:`, comments) are ignored.
/// Returns `None` when the event carried no data payload — caller
/// skips it rather than yielding an empty downstream event.
pub(crate) fn extract_sse_data_payload(event_block: &str) -> Option<String> {
    let mut out = String::new();
    let mut had_data = false;
    for line in event_block.lines() {
        if let Some(payload) = line.strip_prefix("data:") {
            if had_data {
                out.push('\n');
            }
            out.push_str(payload.trim_start());
            had_data = true;
        }
    }
    had_data.then_some(out)
}

/// Pick the JSON-RPC response envelope from a sequence of upstream
/// events, mirroring `pool::parse_sse_json_rpc`'s id-matching rules so
/// the streaming and buffered paths agree on what counts as "the
/// response" (vs `notifications/progress` events that the upstream
/// emitted during tool execution).
pub(crate) fn pick_response_envelope(
    events: &[serde_json::Value],
    request_id: Option<&serde_json::Value>,
) -> Option<JsonRpcResponse> {
    let pick = |with_id: bool| -> Option<serde_json::Value> {
        events
            .iter()
            .rev()
            .find(|e| {
                let has_result_or_error = e.get("result").is_some() || e.get("error").is_some();
                if !has_result_or_error {
                    return false;
                }
                if with_id {
                    request_id
                        .map(|rid| e.get("id").map(|id| id == rid).unwrap_or(false))
                        .unwrap_or(false)
                } else {
                    true
                }
            })
            .cloned()
    };
    let matched = pick(true).or_else(|| pick(false))?;
    serde_json::from_value(matched).ok()
}

/// Lifecycle context carried from the upstream-stage state into
/// the streaming pump. Captured fields populate the `Invoked<S>`
/// the pump's tail future yields, so [`run_post_invoke`] downstream
/// sees the same identity / trace / limit shape it would have for
/// the buffered branch.
///
/// [`run_post_invoke`]: think_watch_common::lifecycle::stages::run_post_invoke
pub(crate) struct PumpContext {
    pub memory: think_watch_common::resources::SharedStreamBudget,
    pub request_id: Option<serde_json::Value>,
    pub identity: crate::lifecycle::McpIdentity,
    pub trace_id: String,
    pub started_at: std::time::Instant,
    pub client_ip: Option<String>,
    pub limit_check: LimitCheckRecord,
    pub access_candidate: String,
}

impl McpProxy {
    /// Build an [`Invocation::Streaming`] for an in-flight upstream
    /// SSE response. Streams chunks downstream AS THEY ARRIVE while
    /// accumulating every event envelope into a shared buffer that
    /// `tail` drains into a [`CapturedView::Streaming`] when the
    /// stream terminates (natural EOF, transport error, or client
    /// drop).
    ///
    /// The pump owns no breaker / cache / audit logic — that lives
    /// in the [`crate::lifecycle::McpSurface`] hook impls and runs
    /// from the detached `tokio::spawn(run_post_invoke(...))` the
    /// surface handler attaches to the returned `tail`. Single
    /// audit-emit site per request, regardless of how the stream
    /// terminated.
    pub(crate) fn build_mcp_pump(
        &self,
        upstream_resp: reqwest::Response,
        ctx: PumpContext,
    ) -> Invocation<crate::lifecycle::McpSurface> {
        use futures::stream::StreamExt;
        use std::sync::{Arc, Mutex};

        let events_buf: Arc<Mutex<Vec<serde_json::Value>>> =
            Arc::new(Mutex::new(Vec::with_capacity(8)));
        let events_for_tail = events_buf.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<StreamOutcome>();

        // The wire body: chunk-by-chunk pass-through. Buffers bytes
        // only until the next `\n\n` boundary, then yields one
        // downstream event per upstream event. axum's `Sse` wrapper
        // re-frames each yielded `Event::default().data(payload)` as
        // `data: <payload>\n\n` on the wire.
        let bytes_source = upstream_resp
            .bytes_stream()
            .map(|r| r.map_err(|e| e.to_string()));
        let body = build_passthrough_body(
            bytes_source,
            events_buf,
            done_tx,
            ctx.memory.clone(),
            ctx.request_id,
        );

        let payload = StreamingPayload {
            body,
            // Proxy session-id is set by the transport layer from
            // the per-request session it owns; we don't override
            // it here.
            new_session_id: None,
        };

        // The tail future. Resolves when the body terminates —
        // `done_rx.await` returns `Ok(outcome)` on natural EOF or
        // transport error, `Err(_)` (which we map to
        // `ClientCancelled`) when the consumer dropped the body
        // before either path ran.
        let tail = Box::pin(async move {
            let outcome = done_rx.await.unwrap_or(StreamOutcome::ClientCancelled);
            let captured = events_for_tail
                .lock()
                .ok()
                .map(|mut g| std::mem::take(&mut *g))
                .unwrap_or_default();
            Invoked {
                identity: ctx.identity,
                trace_id: ctx.trace_id,
                started_at: ctx.started_at,
                client_ip: ctx.client_ip,
                limit_check: ctx.limit_check,
                access_candidate: ctx.access_candidate,
                view: CapturedView::Streaming { outcome, captured },
            }
        });

        Invocation::Streaming {
            response: payload,
            tail,
        }
    }
}

/// Pump bytes from `source` downstream as discrete SSE events,
/// accumulating each parsed envelope into `events_buf` for the
/// on-done audit pass. On natural end-of-stream sends `Natural` via
/// `done_tx`; on a source-error sends `UpstreamError`; if neither
/// path runs (e.g. the consumer drops the stream mid-flight) the
/// receiver sees `Err` and treats it as `ClientCancelled`.
///
/// Generic over the source so the production path (reqwest's
/// `bytes_stream` mapped to `String` errors) and tests (an
/// `iter`-backed Stream) share one implementation.
pub(crate) fn build_passthrough_body<S>(
    source: S,
    events_buf: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    done_tx: tokio::sync::oneshot::Sender<StreamOutcome>,
    memory: think_watch_common::resources::SharedStreamBudget,
    request_id: Option<serde_json::Value>,
) -> std::pin::Pin<
    Box<
        dyn futures::stream::Stream<
                Item = Result<axum::response::sse::Event, std::convert::Infallible>,
            > + Send,
    >,
>
where
    S: futures::stream::Stream<Item = Result<bytes::Bytes, String>> + Send + 'static,
{
    use axum::response::sse::Event;
    use std::convert::Infallible;
    // Mirror the gateway SSE parser's 8 MiB cap on the inter-event
    // buffer. An upstream that streams without ever emitting the
    // `\n\n` terminator would otherwise grow `text_buf` without
    // bound; multiplied across concurrent streams that's a trivial
    // OOM vector even with a single misbehaving registered MCP server.
    const MAX_SSE_EVENT_BYTES: usize = 8 * 1024 * 1024;
    let body = async_stream::stream! {
        use futures::stream::StreamExt;
        let source = source;
        futures::pin_mut!(source);
        let mut text_buf = String::new();
        let mut done_tx = Some(done_tx);
        while let Some(chunk) = source.next().await {
            match chunk {
                Ok(bytes) => {
                    let admitted = memory.lock().unwrap_or_else(|e| e.into_inner()).append(bytes.len());
                    if !admitted {
                        metrics::counter!("gateway_memory_busy_total").increment(1);
                        metrics::counter!("mcp_memory_busy_total").increment(1);
                        if let Some(tx) = done_tx.take() {
                            let _ = tx.send(StreamOutcome::UpstreamError {
                                error_type: "gateway_memory".into(),
                                message: "Gateway buffering capacity is occupied; retry shortly".into(),
                                status_code: 429,
                            });
                        }
                        let error = crate::proxy::err_response(request_id.clone(), crate::proxy::RESOURCE_BUSY,
                            "Gateway buffering capacity is occupied; retry shortly");
                        yield Ok::<Event, Infallible>(Event::default().data(serde_json::to_string(&error).unwrap()));
                        text_buf.clear();
                        break;
                    }
                    // Reject the chunk BEFORE the allocation when its
                    // post-append size would push us past the cap.
                    // Tearing down the stream is preferable to letting
                    // one bad upstream pin a process.
                    if text_buf.len() + bytes.len() > MAX_SSE_EVENT_BYTES {
                        tracing::error!(
                            buffered = text_buf.len(),
                            incoming = bytes.len(),
                            "MCP SSE event would exceed {MAX_SSE_EVENT_BYTES} bytes — terminating"
                        );
                        metrics::counter!("mcp_sse_buffer_overflow_total").increment(1);
                        if let Some(tx) = done_tx.take() {
                            let _ = tx.send(StreamOutcome::UpstreamError {
                                error_type: "transport".to_owned(),
                                message: format!(
                                    "MCP SSE event exceeded {MAX_SSE_EVENT_BYTES} bytes without delimiter"
                                ),
                                status_code: 502,
                            });
                        }
                        break;
                    }
                    let s = String::from_utf8_lossy(&bytes);
                    text_buf.push_str(&s);
                    while let Some(end) = find_sse_event_terminator(&text_buf) {
                        let event_block: String = text_buf.drain(..end).collect();
                        if let Some(payload) = extract_sse_data_payload(&event_block)
                            && !payload.is_empty()
                        {
                            // Best-effort JSON parse so non-JSON
                            // `data:` payloads (rare) still land in
                            // the timeline verbatim.
                            let parsed = think_watch_common::resources::cpu(payload.len(), || serde_json::from_str::<serde_json::Value>(&payload)).await
                                .unwrap_or_else(|_| {
                                    serde_json::Value::String(payload.clone())
                                });
                            if let Ok(mut g) = events_buf.lock() {
                                g.push(parsed);
                            }
                            yield Ok::<Event, Infallible>(Event::default().data(payload));
                        }
                    }
                }
                Err(message) => {
                    // Transport-level error mid-stream. Surface via
                    // the on-done task (no spec-defined error event
                    // shape to emit downstream). Status 502 because
                    // a mid-stream byte-source failure is a bad-
                    // gateway by definition — the downstream
                    // connection succeeded but the upstream pipe
                    // broke. Audit row's `logged_status_and_detail`
                    // surfaces it as 502 so dashboards can split
                    // genuine upstream outages from caller-side
                    // INVALID_PARAMS noise.
                    if let Some(tx) = done_tx.take() {
                        let _ = tx.send(StreamOutcome::UpstreamError {
                            error_type: "transport".to_owned(),
                            message,
                            status_code: 502,
                        });
                    }
                    break;
                }
            }
        }
        // Defensive flush: some upstreams omit the final `\n\n`.
        let trailing = text_buf.trim_end_matches(['\n', '\r']);
        if !trailing.is_empty()
            && let Some(payload) = extract_sse_data_payload(trailing)
            && !payload.is_empty()
        {
            let parsed = think_watch_common::resources::cpu(payload.len(), || serde_json::from_str::<serde_json::Value>(&payload)).await
                .unwrap_or_else(|_| serde_json::Value::String(payload.clone()));
            if let Ok(mut g) = events_buf.lock() {
                g.push(parsed);
            }
            yield Ok::<Event, Infallible>(Event::default().data(payload));
        }
        if let Some(tx) = done_tx.take() {
            let _ = tx.send(StreamOutcome::Natural);
        }
    };
    Box::pin(body)
}

/// Convert a (possibly already-streamed-by-upstream) JsonRpcResponse
/// into an SSE payload the transport layer can hand straight to
/// `axum::response::sse::Sse::new`.
///
/// `stream_audit_body` is the JSON array of upstream events the pool
/// captured in commit cb50ea3 — present when the upstream replied
/// with `text/event-stream`. We parse it back into discrete envelopes
/// and replay each as one SSE event. When absent, the upstream was
/// plain JSON and we emit one synthesized event with the response.
pub(crate) fn build_replay_payload(
    response: JsonRpcResponse,
    stream_audit_body: Option<&str>,
) -> StreamingPayload {
    use axum::response::sse::Event;
    use std::convert::Infallible;
    let mut events: Vec<String> = Vec::new();
    if let Some(audit_json) = stream_audit_body
        && let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(audit_json)
    {
        for ev in arr {
            // Serialize each event back to a compact JSON line. The
            // SSE wire format wraps it in `data: ...\n\n` for us.
            if let Ok(s) = serde_json::to_string(&ev) {
                events.push(s);
            }
        }
    }
    // Fallback: no audit body OR parse failed — emit the final
    // response as a single event. Client still gets a spec-compliant
    // SSE shape with one envelope.
    if events.is_empty()
        && let Ok(s) = serde_json::to_string(&response)
    {
        events.push(s);
    }
    let stream = async_stream::stream! {
        let _memory = response.memory;
        for event in events {
            yield Ok::<_, Infallible>(Event::default().data(event));
        }
    };
    StreamingPayload {
        body: Box::pin(stream),
        new_session_id: None,
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use futures::StreamExt;

    #[tokio::test]
    async fn replay_retains_buffer_admission_until_the_slow_consumer_drops() {
        let budget = think_watch_common::resources::ByteBudget::new(100);
        let mut lease = budget.reserve();
        assert!(lease.grow(100));
        let mut response = make_response(1, serde_json::json!({"ok":true}));
        response.memory = Some(lease.wrap(bytes::Bytes::from_static(b"upstream")));
        let mut payload = build_replay_payload(response, None);
        assert_eq!(budget.used(), 100);
        let _ = payload.body.next().await.unwrap().unwrap();
        assert_eq!(budget.used(), 100);
        drop(payload);
        assert_eq!(budget.used(), 0);
    }

    fn make_response(id: u64, result: serde_json::Value) -> JsonRpcResponse {
        JsonRpcResponse {
            memory: None,
            jsonrpc: "2.0".to_owned(),
            id: Some(serde_json::json!(id)),
            result: Some(result),
            error: None,
        }
    }

    async fn drain(payload: StreamingPayload) -> Vec<String> {
        // SSE Event doesn't expose its data publicly; we serialize
        // via Debug to confirm content survived round-trip — tests
        // assert the COUNT.
        let mut stream = payload.body;
        let mut count = Vec::new();
        while let Some(ev) = stream.next().await {
            let serialized = format!("{:?}", ev.unwrap());
            count.push(serialized);
        }
        count
    }

    #[tokio::test]
    async fn plain_upstream_response_yields_single_event() {
        let resp = make_response(1, serde_json::json!({"content": "ok"}));
        let payload = build_replay_payload(resp, None);
        let events = drain(payload).await;
        assert_eq!(events.len(), 1, "single buffered response → one SSE event");
    }

    #[tokio::test]
    async fn streamed_upstream_replays_each_event() {
        let audit_json = serde_json::to_string(&serde_json::json!([
            {"jsonrpc":"2.0","method":"notifications/progress","params":{"pct":33}},
            {"jsonrpc":"2.0","method":"notifications/progress","params":{"pct":66}},
            {"jsonrpc":"2.0","id":1,"result":{"content":"done"}}
        ]))
        .unwrap();
        let resp = make_response(1, serde_json::json!({"content": "done"}));
        let payload = build_replay_payload(resp, Some(&audit_json));
        let events = drain(payload).await;
        assert_eq!(
            events.len(),
            3,
            "every upstream SSE event should replay downstream"
        );
    }

    #[tokio::test]
    async fn malformed_audit_body_falls_back_to_response() {
        let resp = make_response(1, serde_json::json!({"x": 1}));
        let payload = build_replay_payload(resp, Some("not json"));
        let events = drain(payload).await;
        assert_eq!(events.len(), 1);
    }

    #[tokio::test]
    async fn empty_audit_array_falls_back_to_response() {
        let resp = make_response(1, serde_json::json!({"y": 2}));
        let payload = build_replay_payload(resp, Some("[]"));
        let events = drain(payload).await;
        assert_eq!(events.len(), 1);
    }
}

#[cfg(test)]
mod sse_parser_tests {
    use super::*;

    #[test]
    fn terminator_lf_lf() {
        assert_eq!(find_sse_event_terminator("data: x\n\n"), Some(9));
        assert_eq!(find_sse_event_terminator("data: x\n\nmore"), Some(9));
    }

    #[test]
    fn terminator_crlf_crlf() {
        assert_eq!(find_sse_event_terminator("data: x\r\n\r\n"), Some(11));
    }

    #[test]
    fn terminator_picks_first_boundary() {
        let s = "a\nb\n\nc\r\n\r\n";
        assert_eq!(find_sse_event_terminator(s), Some(5));
    }

    #[test]
    fn terminator_none_when_incomplete() {
        assert_eq!(find_sse_event_terminator("data: still buffering"), None);
        assert_eq!(find_sse_event_terminator("data: x\n"), None);
    }

    #[test]
    fn extract_single_data_line() {
        assert_eq!(
            extract_sse_data_payload("data: hello"),
            Some("hello".to_owned())
        );
    }

    #[test]
    fn extract_joins_multiple_data_lines() {
        let block = "data: first\ndata: second";
        assert_eq!(
            extract_sse_data_payload(block),
            Some("first\nsecond".to_owned())
        );
    }

    #[test]
    fn extract_strips_optional_space_after_colon() {
        assert_eq!(
            extract_sse_data_payload("data:no-space"),
            Some("no-space".to_owned())
        );
    }

    #[test]
    fn extract_ignores_other_sse_fields() {
        let block = "event: message\nid: 42\nretry: 1000\ndata: payload\n: comment";
        assert_eq!(extract_sse_data_payload(block), Some("payload".to_owned()));
    }

    #[test]
    fn extract_none_when_no_data_lines() {
        assert_eq!(extract_sse_data_payload("event: ping\nid: 1"), None);
    }

    #[test]
    fn pick_envelope_matches_request_id() {
        let req_id = serde_json::json!(7);
        let events = vec![
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"pct":50}}),
            serde_json::json!({"jsonrpc":"2.0","id":7,"result":{"content":"done"}}),
        ];
        let r = pick_response_envelope(&events, Some(&req_id)).expect("envelope");
        assert_eq!(r.id, Some(req_id));
        assert!(r.result.is_some());
    }

    #[test]
    fn pick_envelope_falls_back_to_last_response_shaped() {
        let req_id = serde_json::json!(7);
        let events = vec![
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"pct":50}}),
            serde_json::json!({"jsonrpc":"2.0","id":null,"result":{"content":"done"}}),
        ];
        let r = pick_response_envelope(&events, Some(&req_id)).expect("fallback envelope");
        assert!(r.result.is_some());
    }

    #[test]
    fn pick_envelope_none_when_only_notifications() {
        let req_id = serde_json::json!(1);
        let events = vec![
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"pct":10}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"pct":20}}),
        ];
        assert!(pick_response_envelope(&events, Some(&req_id)).is_none());
    }
}

#[cfg(test)]
mod passthrough_tests {
    use super::*;
    use bytes::Bytes;
    use futures::stream::{self, StreamExt};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn small_events_share_admission_and_a_detached_tail_keeps_it_after_cancel() {
        use think_watch_common::resources::{BODY_HEADROOM, ByteBudget, StreamBudget};
        let chunk = Bytes::from_static(b"data: {\"result\":1}\n\n");
        let budget = ByteBudget::new(chunk.len() * BODY_HEADROOM);
        let memory = Arc::new(Mutex::new(StreamBudget::new(&budget, 1024)));
        let tail_memory = memory.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut body = build_passthrough_body(
            stream::iter([Ok(chunk.clone()), Ok(chunk.clone())]),
            events.clone(),
            tx,
            memory,
            Some(serde_json::json!(42)),
        );
        let _ = body.next().await.unwrap().unwrap();
        let busy = body.next().await.unwrap().unwrap();
        let busy = format!("{busy:?}");
        assert!(busy.contains("-32005"), "{busy}");
        assert!(
            busy.contains("42"),
            "the busy response must identify the request: {busy}"
        );
        assert!(
            matches!(rx.await.unwrap(), StreamOutcome::UpstreamError { error_type, status_code: 429, .. } if error_type == "gateway_memory")
        );
        assert_eq!(events.lock().unwrap().len(), 1);
        drop(body);
        assert_eq!(budget.used(), chunk.len() * BODY_HEADROOM);
        drop(events);
        drop(tail_memory);
        assert_eq!(budget.used(), 0);
    }

    async fn run_body(
        chunks: Vec<Result<Bytes, String>>,
    ) -> (usize, Vec<serde_json::Value>, Option<&'static str>) {
        let events_buf: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<StreamOutcome>();
        let source = stream::iter(chunks);
        let body = build_passthrough_body(
            source,
            events_buf.clone(),
            done_tx,
            think_watch_common::resources::stream_budget(),
            None,
        );
        let mut count = 0usize;
        let mut body = body;
        while let Some(_ev) = body.next().await {
            count += 1;
        }
        let outcome = done_rx.await.ok().map(|o| match o {
            StreamOutcome::Natural => "natural",
            StreamOutcome::UpstreamError { .. } => "upstream_error",
            StreamOutcome::ClientCancelled => "cancelled",
            StreamOutcome::Aborted => "aborted",
        });
        let captured = events_buf.lock().unwrap().clone();
        (count, captured, outcome)
    }

    #[tokio::test]
    async fn one_event_per_chunk() {
        let chunks = vec![
            Ok(Bytes::from(
                "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"pct\":33}}\n\n",
            )),
            Ok(Bytes::from(
                "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"pct\":66}}\n\n",
            )),
            Ok(Bytes::from(
                "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":\"done\"}}\n\n",
            )),
        ];
        let (count, events, outcome) = run_body(chunks).await;
        assert_eq!(count, 3, "three upstream events → three downstream events");
        assert_eq!(events.len(), 3);
        assert_eq!(outcome, Some("natural"));
    }

    #[tokio::test]
    async fn event_split_across_two_chunks() {
        let chunks = vec![
            Ok(Bytes::from("data: {\"jsonrpc\":\"2.0\",\"id\":")),
            Ok(Bytes::from("1,\"result\":{\"x\":1}}\n\n")),
        ];
        let (count, events, outcome) = run_body(chunks).await;
        assert_eq!(count, 1, "fragmented event must coalesce into one yield");
        assert_eq!(events.len(), 1);
        assert_eq!(outcome, Some("natural"));
    }

    #[tokio::test]
    async fn multiple_events_in_one_chunk() {
        let chunks = vec![Ok(Bytes::from("data: {\"a\":1}\n\ndata: {\"b\":2}\n\n"))];
        let (count, events, _outcome) = run_body(chunks).await;
        assert_eq!(count, 2, "back-to-back events in one chunk → two yields");
        assert_eq!(events.len(), 2);
    }

    #[tokio::test]
    async fn trailing_event_without_final_terminator() {
        let chunks = vec![Ok(Bytes::from(
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"x\":1}}",
        ))];
        let (count, events, outcome) = run_body(chunks).await;
        assert_eq!(count, 1, "trailing event flushed at EOF");
        assert_eq!(events.len(), 1);
        assert_eq!(outcome, Some("natural"));
    }

    #[tokio::test]
    async fn upstream_error_surfaces_via_oneshot() {
        let chunks = vec![
            Ok(Bytes::from(
                "data: {\"jsonrpc\":\"2.0\",\"method\":\"x\"}\n\n",
            )),
            Err("network reset".to_owned()),
        ];
        let (count, _events, outcome) = run_body(chunks).await;
        assert_eq!(count, 1);
        assert_eq!(outcome, Some("upstream_error"));
    }

    #[tokio::test]
    async fn client_drop_yields_cancelled() {
        let events_buf: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<StreamOutcome>();
        let source = stream::iter(vec![Ok::<Bytes, String>(Bytes::from(
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"x\"}\n\n",
        ))])
        .chain(stream::pending());
        let body = build_passthrough_body(
            source,
            events_buf.clone(),
            done_tx,
            think_watch_common::resources::stream_budget(),
            None,
        );
        let mut body = body;
        let _ = body.next().await;
        drop(body);
        let outcome = done_rx.await.ok();
        assert!(outcome.is_none(), "dropped sender → recv error");
    }

    #[tokio::test]
    async fn non_json_payload_recorded_verbatim() {
        let chunks = vec![Ok(Bytes::from("data: not-json-text\n\n"))];
        let (count, events, _) = run_body(chunks).await;
        assert_eq!(count, 1);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], serde_json::Value::String(_)));
    }
}
