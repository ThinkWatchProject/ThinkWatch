//! `GET /v1/responses` upgraded to a WebSocket: the Responses API over one
//! long-lived connection, the way Codex talks to OpenAI.
//!
//! # The protocol
//!
//! The client sends one text frame per turn, `{"type": "response.create",
//! …}`, carrying what the HTTP request body would (a nested `response`
//! object is read too). The server answers with the events the SSE stream
//! would carry — `response.created`, the deltas, `response.completed` or
//! `response.failed` — one JSON object per text frame. Turns on one
//! connection run one after another.
//!
//! # Each turn is a request, through the whole pipeline
//!
//! A WebSocket proxied as a pipe — frames copied between the client and an
//! upstream socket — skips everything the HTTP path does to a request:
//! limits and budgets, model access, content filter, outbound redaction, tool-call
//! inspection, billing, the audit row. Here each `response.create` is handed
//! to the same `generate` an HTTP `POST /v1/responses` with `stream: true`
//! goes through, and its SSE is unwrapped into frames. So a turn is limited,
//! routed (to any upstream format, with conversion), inspected, billed and
//! logged exactly like the HTTP request it stands for, and the API key was
//! checked on the upgrade by the same middleware.
//!
//! # The previous response is kept on the connection
//!
//! OpenAI's socket mode keeps the connection's most recent response in
//! memory, so a turn can name it in `previous_response_id` even with
//! `store: false` — which is how Codex runs. The desktop gateway gets that
//! for free by piping the whole socket to one upstream socket. Here each
//! turn is a separate upstream request, possibly to an upstream in another
//! format with no such store, so the connection keeps it instead: the
//! conversation so far (the turn's full input and the output items of its
//! `response.completed`). A turn whose `previous_response_id` names it goes
//! upstream with that history written into `input` and no
//! `previous_response_id` — valid against any upstream, and billed as
//! what it is. Like OpenAI, only the most recent response is kept; a
//! `previous_response_id` naming anything else goes upstream as sent, for
//! an upstream that stored it.
//!
//! A refusal — before the stream opens or during it — is a
//! `response.failed` frame, the event Responses clients dispatch on; the
//! connection stays open for the next turn. A client that goes away
//! mid-turn cancels that turn, recorded like a dropped HTTP stream.

use std::collections::VecDeque;

use axum::body::Bytes;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use tw_dialect::frame::Decoder;
use tw_dialect::ir::Dialect;

use super::generate::{RESPONSES, generate};
use super::{GatewayRequestIdentity, GatewayState};

/// GET /v1/responses with `Upgrade: websocket`.
pub async fn proxy_responses_ws(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::Extension(identity): axum::Extension<GatewayRequestIdentity>,
    ws: WebSocketUpgrade,
) -> axum::response::Response {
    metrics::counter!("gateway_responses_ws_connections_total").increment(1);
    ws.on_upgrade(move |socket| serve(socket, state, headers, identity))
}

/// How a turn ended, for the connection.
enum Turn {
    /// Answered, or refused with a frame: ready for the next.
    Done,
    /// The client is gone.
    Gone,
}

async fn serve(
    socket: WebSocket,
    state: GatewayState,
    headers: HeaderMap,
    identity: GatewayRequestIdentity,
) {
    let (mut tx, mut rx) = socket.split();
    // Turns the client sent while one was still running.
    let mut queued: VecDeque<Message> = VecDeque::new();
    // The connection's most recent response.
    let mut last: Option<Last> = None;
    'connection: loop {
        let message = match queued.pop_front() {
            Some(m) => m,
            None => match rx.next().await {
                Some(Ok(m)) => m,
                _ => break,
            },
        };
        let parsed_frame = match message {
            Message::Text(t) => request_of(t.as_str()),
            Message::Binary(_) => Err("Send response.create as a text frame.".to_string()),
            Message::Close(_) => break,
            // axum answers pings itself.
            Message::Ping(_) | Message::Pong(_) => continue,
        };
        let turn = match parsed_frame {
            Ok(ParsedFrame {
                raw_source,
                before,
                mut body,
            }) => {
                let mut history = continue_from(&mut body, last.as_ref());
                // 若顶层 frame 直接承载请求字段，使用字节级 splice 仅改动变动字段（type/stream/input），
                // 保持 tools/instructions 等前缀对象键序零重排
                let after = Value::Object(body);
                let payload = match raw_source
                    .as_deref()
                    .map(|raw| tw_gateway::splice::rewrite(raw, &before, &after))
                {
                    Some(tw_gateway::splice::Rewrite::Changed(bytes)) => Bytes::from(bytes),
                    Some(tw_gateway::splice::Rewrite::Same) => Bytes::from(raw_source.unwrap()),
                    _ => Bytes::from(after.to_string()),
                };
                let answer = generate(
                    state.clone(),
                    headers.clone(),
                    identity.clone(),
                    None,
                    None,
                    None,
                    payload,
                    RESPONSES,
                    "/v1/responses",
                    None,
                );
                // Hosted web turns can wait for a whole model answer before
                // their first event. Keep reading the socket so a disconnect
                // cancels that outbound work too.
                tokio::pin!(answer);
                let answer = loop {
                    tokio::select! {
                        result = &mut answer => break result,
                        incoming = rx.next() => match incoming {
                            Some(Ok(m @ (Message::Text(_) | Message::Binary(_)))) if queued.len() < 8 => queued.push_back(m),
                            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {},
                            _ => break 'connection,
                        },
                    }
                };
                match answer {
                    Ok(resp) => {
                        let (turn, completed) =
                            relay(resp, &mut tx, &mut rx, &mut queued, &mut history).await;
                        // A failed turn leaves the chain where it was.
                        if let (Some(history), Some(done)) = (history, completed) {
                            last = Last::of(history, &done).or(last);
                        }
                        turn
                    }
                    Err(e) => {
                        let e = e.error();
                        refuse(&mut tx, e.status_code(), &e.to_string()).await
                    }
                }
            }
            Err(why) => refuse(&mut tx, 400, &why).await,
        };
        if matches!(turn, Turn::Gone) {
            break;
        }
    }
    let _ = tx.close().await;
}

/// 解析后的 `response.create` 帧：顶层直接承载字段时附带原始字节与解析前对象，
/// 供调用方按字节 `splice` 重写以保护前缀键序。
struct ParsedFrame {
    raw_source: Option<Vec<u8>>,
    before: Value,
    body: serde_json::Map<String, Value>,
}

/// 解析 `response.create` 帧；若字段直接写在顶层对象，返回原始帧字节与解析前 `Value`
/// 供调用方走 `splice` 字节级局部重写，保持静态前缀键序零变动。
fn request_of(text: &str) -> Result<ParsedFrame, String> {
    let not_create =
        || "Only response.create messages are accepted on this connection.".to_string();
    let Ok(before @ Value::Object(_)) = serde_json::from_str::<Value>(text) else {
        return Err(not_create());
    };
    let mut frame = before.as_object().cloned().unwrap();
    if frame.get("type").and_then(Value::as_str) != Some("response.create") {
        return Err(not_create());
    }
    frame.remove("type");
    let (raw_source, mut body) = match frame.remove("response") {
        Some(Value::Object(nested)) => (None, nested),
        _ => (Some(text.as_bytes().to_vec()), frame),
    };
    body.insert("stream".into(), Value::Bool(true));
    Ok(ParsedFrame {
        raw_source,
        before,
        body,
    })
}

/// A response this connection produced, as the conversation up to and
/// including it: every input item the turn went upstream with, then the
/// response's output items.
struct Last {
    id: String,
    items: Vec<Value>,
}

impl Last {
    /// From a turn's full input and its `response.completed` response.
    fn of(mut items: Vec<Value>, response: &Value) -> Option<Last> {
        let id = response.get("id")?.as_str()?.to_string();
        for item in response.get("output")?.as_array()? {
            let mut item = item.clone();
            // Output item ids refer to the upstream's store, which a
            // `store: false` turn never wrote to; sent back as input they
            // would be looked up and not found. `call_id` is what ties a
            // tool result to its call, and stays. Locally hosted web
            // items keep their id so the gateway can restore their history.
            let hosted = super::web_tools::is_hosted_responses_item(&item);
            if let Some(o) = item.as_object_mut() {
                if !hosted {
                    o.remove("id");
                }
                o.remove("status");
            }
            items.push(item);
        }
        Some(Last { id, items })
    }
}

/// The turn's `input` as a list of items: a bare string is one user
/// message.
fn input_items(body: &serde_json::Map<String, Value>) -> Vec<Value> {
    match body.get("input") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(text)) => {
            vec![serde_json::json!({"type": "message", "role": "user", "content": text})]
        }
        _ => Vec::new(),
    }
}

/// Continue from the connection's last response if the turn names it:
/// its history goes into `input` and `previous_response_id` goes away.
///
/// Returns the turn's whole conversation, to keep once it completes —
/// `None` when the turn still points at an earlier response this
/// connection does not have, so its history is not all here.
fn continue_from(
    body: &mut serde_json::Map<String, Value>,
    last: Option<&Last>,
) -> Option<Vec<Value>> {
    let previous = body.get("previous_response_id").and_then(Value::as_str);
    let mut items = match (previous, last) {
        (None, _) => Vec::new(),
        (Some(p), Some(l)) if p == l.id => l.items.clone(),
        (Some(_), _) => return None,
    };
    items.extend(input_items(body));
    if previous.is_some() {
        body.remove("previous_response_id");
        body.insert("input".into(), Value::Array(items.clone()));
    }
    Some(items)
}

/// Mid-turn input is part of the active request. A second `response.create`
/// remains queued. Never send a new turn or a different response's input
/// on the steering channel.
#[derive(Clone)]
pub(super) struct Steering {
    pub channel: tokio::sync::broadcast::Sender<String>,
    guards: std::sync::Arc<crate::guards::Guards>,
    audit: think_watch_common::audit::AuditLogger,
    caller: crate::guards::Caller,
}

impl Steering {
    pub fn new(
        state: &GatewayState,
        guards: &std::sync::Arc<crate::guards::Guards>,
        caller: crate::guards::Caller,
    ) -> Self {
        Self {
            channel: tokio::sync::broadcast::channel(8).0,
            guards: guards.clone(),
            audit: state.audit.clone(),
            caller,
        }
    }

    fn send(&self, frame: &Value, active: Option<&str>) -> Result<Value, &'static str> {
        if active.is_none() || active != frame["previous_response_id"].as_str() {
            return Err("The steering frame must name the active response.");
        }
        let input = frame["input"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Expected a text steering instruction.")?;
        let body = serde_json::json!({"type":"response.steer","previous_response_id":active,"input":input}).to_string();
        let screening = self
            .guards
            .content
            .screen(Dialect::Responses, body.as_bytes());
        crate::content_filter::record(
            &self.audit,
            &self.caller,
            self.guards.content.mode,
            &screening,
        );
        if screening.refusal().is_some() {
            return Err("Steering input blocked by content policy.");
        }
        let body = screening.body.as_deref().unwrap_or(body.as_bytes());
        let (hits, ledger) = self
            .guards
            .redaction
            .look(body, crate::redaction::Shape::Generate(Dialect::Responses));
        crate::redaction::record(&self.audit, &self.caller, &self.guards.redaction, &hits);
        // The response restorer already has its ledger. A new secret cannot
        // acquire a placeholder safely while that answer is being decoded.
        if !ledger.is_empty() {
            return Err("Send this private input in a new turn so it can be redacted.");
        }
        let screened: Value =
            serde_json::from_slice(body).map_err(|_| "Malformed steering instruction.")?;
        self.channel
            .send(String::from_utf8_lossy(body).into_owned())
            .map_err(|_| "The provider does not support steering.")?;
        Ok(serde_json::json!({"role":"user", "content":screened["input"]}))
    }
}

/// Upgrade through the provider's configured HTTP transport. Only fall
/// back to SSE before sending the create frame. Wrap the socket's events
/// as SSE so the normal stream guards, usage and audit still run.
pub(super) async fn open_persistent(
    upstream: &super::transport::Upstream,
    ctx: &crate::call_ctx::CallCtx,
    wire: &super::generate::Wire,
    channel: &tokio::sync::broadcast::Sender<String>,
) -> Result<Option<reqwest::Response>, crate::error::GatewayError> {
    use crate::error::GatewayError;
    use tokio_tungstenite::tungstenite::{Message as Frame, handshake, protocol::Role};
    let nonce = handshake::client::generate_key();
    let Ok(resp) = upstream
        .resource_request(
            reqwest::Method::GET,
            "/v1/responses",
            None,
            ctx,
            Some(&nonce),
        )
        .await
    else {
        return Ok(None);
    };
    if resp.status() != reqwest::StatusCode::SWITCHING_PROTOCOLS
        || resp
            .headers()
            .get("sec-websocket-accept")
            .and_then(|v| v.to_str().ok())
            != Some(handshake::derive_accept_key(nonce.as_bytes()).as_str())
    {
        return Ok(None);
    }
    let socket = resp
        .upgrade()
        .await
        .map_err(super::transport::transport_error)?;
    let mut ws =
        tokio_tungstenite::WebSocketStream::from_raw_socket(socket, Role::Client, None).await;
    let body = upstream.generation_body(wire.body.clone(), wire.dialect, ctx);
    let mut create: Value = serde_json::from_slice(&body)
        .map_err(|_| GatewayError::TransformError("Malformed persistent request.".into()))?;
    let Some(fields) = create.as_object_mut() else {
        return Err(GatewayError::TransformError(
            "Expected a Responses object.".into(),
        ));
    };
    fields.remove("stream");
    create["type"] = Value::String("response.create".into());
    let mut rx = channel.subscribe();
    ws.send(Frame::Text(create.to_string().into()))
        .await
        .map_err(|_| GatewayError::ProviderError("Could not send the persistent turn.".into()))?;
    let events = async_stream::stream! {
        let deadline = tokio::time::sleep(super::transport::PERSISTENT_TIMEOUT);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => break,
                change = rx.recv() => {
                    let Ok(change) = change else { break };
                    if ws.send(Frame::Text(change.into())).await.is_err() { break; }
                }
                incoming = ws.next() => {
                    let Some(Ok(frame)) = incoming else { break; };
                    match frame {
                        Frame::Text(text) => {
                            let Ok(value) = serde_json::from_str::<Value>(&text) else { break };
                            let kind = value["type"].as_str().unwrap_or_default();
                            let end = matches!(kind,
                                "response.completed" | "response.failed" | "response.incomplete" | "error"
                            );
                            yield Ok::<_, std::io::Error>(Bytes::from(tw_dialect::frame::data(&value)));
                            if end { return; }
                        }
                        Frame::Close(_) => break,
                        _ => {}
                    }
                }
            }
        }
        yield Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof,"Persistent connection ended before its final event."));
    };
    let response = axum::http::Response::new(reqwest::Body::wrap_stream(events));
    Ok(Some(response.into()))
}

/// Send the turn's SSE to the client, a frame per event, and hand back the
/// `response` of its `response.completed`, if it got that far.
///
/// The turn is over at its last event (`response.completed`,
/// `response.incomplete` or `response.failed`), not when the upstream's
/// stream ends: an upstream can keep its stream open a while after that
/// event, and the client's next turn does not wait for it. The pipeline's
/// tail records such a turn as finished.
///
/// Dropping the response body before that cancels the turn: the tail then
/// records it as cancelled by the client, as for an HTTP stream.
async fn relay(
    resp: axum::response::Response,
    tx: &mut futures::stream::SplitSink<WebSocket, Message>,
    rx: &mut futures::stream::SplitStream<WebSocket>,
    queued: &mut VecDeque<Message>,
    history: &mut Option<Vec<Value>>,
) -> (Turn, Option<Value>) {
    let steering = resp.extensions().get::<Steering>().cloned();
    let mut active = None;
    let mut body = resp.into_body().into_data_stream();
    let mut decoder = Decoder::default();
    let mut completed = None;
    loop {
        tokio::select! {
            chunk = body.next() => {
                let (frames, mut end) = match chunk {
                    Some(Ok(bytes)) => (decoder.feed(&bytes), false),
                    _ => (decoder.flush(), true),
                };
                for f in frames {
                    // Every Responses event is a JSON object; nothing else
                    // is a frame.
                    let Ok(mut event) = serde_json::from_str::<Value>(&f.data) else {
                        continue;
                    };
                    if event["type"] == "response.created" {
                        active = event["response"]["id"].as_str().map(str::to_owned);
                    }
                    if event.get("type").and_then(Value::as_str) == Some("response.completed") {
                        completed = event.get_mut("response").map(Value::take);
                    }
                    end |= tw_dialect::convert::ends_answer(Dialect::Responses, &f);
                    if tx.send(Message::Text(f.data.into())).await.is_err() {
                        return (Turn::Gone, None);
                    }
                }
                if end {
                    return (Turn::Done, completed);
                }
            }
            incoming = rx.next() => match incoming {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return (Turn::Gone, None),
                Some(Ok(Message::Text(text))) => {
                    if let Some(steering) = &steering
                        && let Ok(frame) = serde_json::from_str::<Value>(&text)
                        && frame["type"] == "response.steer"
                    {
                        match steering.send(&frame, active.as_deref()) {
                            Ok(item) => {
                                if let Some(items) = history { items.push(item); }
                            }
                            Err(why) => {
                                let error = serde_json::json!({"type":"error","error":{
                                    "type":"invalid_request_error","message":why
                                }});
                                if tx.send(Message::Text(error.to_string().into())).await.is_err() {
                                    return (Turn::Gone, None);
                                }
                            }
                        }
                    } else if queued.len() < 8 {
                        queued.push_back(Message::Text(text));
                    } else {
                        return (Turn::Gone, None);
                    }
                }
                Some(Ok(m @ Message::Binary(_))) if queued.len() < 8 => queued.push_back(m),
                Some(Ok(Message::Binary(_))) => return (Turn::Gone, None),
                Some(Ok(_)) => {}
            },
        }
    }
}

/// A refused turn: `response.failed`, the connection stays open.
async fn refuse(
    tx: &mut futures::stream::SplitSink<WebSocket, Message>,
    status: i64,
    message: &str,
) -> Turn {
    let status = u16::try_from(status).unwrap_or(502);
    let sse = tw_dialect::convert::error_frame(Dialect::Responses, status, message);
    let mut decoder = Decoder::default();
    let mut frames = decoder.feed(sse.as_bytes());
    frames.extend(decoder.flush());
    for f in frames {
        if tx.send(Message::Text(f.data.into())).await.is_err() {
            return Turn::Gone;
        }
    }
    Turn::Done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: &str) -> Value {
        Value::Object(request_of(text).unwrap().body)
    }

    fn create(v: Value) -> serde_json::Map<String, Value> {
        request_of(&v.to_string()).unwrap().body
    }

    #[test]
    fn a_turn_naming_the_last_response_carries_its_history() {
        let mut first =
            create(serde_json::json!({"type": "response.create", "model": "m", "input": "one"}));
        let history = continue_from(&mut first, None).unwrap();
        let done = serde_json::json!({"id": "resp_1", "output": [
            {"id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
             "content": [{"type": "output_text", "text": "hi"}]},
            {"id": "fc_1", "type": "function_call", "call_id": "call_1", "name": "f", "arguments": "{}"},
        ]});
        let last = Last::of(history, &done).unwrap();

        let mut second = create(serde_json::json!({"type": "response.create", "model": "m",
            "previous_response_id": "resp_1",
            "input": [{"type": "function_call_output", "call_id": "call_1", "output": "ok"}]}));
        let kept = continue_from(&mut second, Some(&last)).unwrap();
        assert!(second.get("previous_response_id").is_none());
        let input = second["input"].as_array().unwrap();
        assert_eq!(input.len(), 4);
        assert_eq!(input[0]["content"], "one");
        assert_eq!(input[1]["role"], "assistant");
        assert!(input[1].get("id").is_none() && input[1].get("status").is_none());
        assert_eq!(input[2]["call_id"], "call_1");
        assert!(input[2].get("id").is_none());
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(kept.len(), 4);
    }

    #[test]
    fn a_response_this_connection_does_not_have_goes_upstream_as_sent() {
        let last = Last {
            id: "resp_1".into(),
            items: vec![serde_json::json!({"x": 1})],
        };
        let mut turn = create(serde_json::json!({"type": "response.create", "model": "m",
            "previous_response_id": "resp_0", "input": "two"}));
        assert!(continue_from(&mut turn, Some(&last)).is_none());
        assert_eq!(turn["previous_response_id"], "resp_0");
        assert_eq!(turn["input"], "two");
    }

    #[test]
    fn a_hosted_web_item_keeps_its_id_for_history_replay() {
        let done = serde_json::json!({"id": "resp_1", "output": [
            {"id":"ws_tw_example", "type":"web_search_call", "status":"completed",
             "action":{"type":"search","query":"docs"}},
        ]});
        let last = Last::of(Vec::new(), &done).unwrap();
        let mut next = create(serde_json::json!({"type":"response.create", "model":"m",
            "previous_response_id":"resp_1", "input":"continue"}));
        assert!(continue_from(&mut next, Some(&last)).is_some());
        assert_eq!(next["input"][0]["id"], "ws_tw_example");
        assert!(super::super::web_tools::is_hosted_responses_item(
            &next["input"][0]
        ));
    }

    #[test]
    fn a_create_frame_is_the_request_body_as_a_stream() {
        let v = body(r#"{"type":"response.create","model":"m","input":"hi","stream":false}"#);
        assert_eq!(
            v,
            serde_json::json!({"model": "m", "input": "hi", "stream": true})
        );
    }

    #[test]
    fn a_nested_response_object_is_read_too() {
        let v = body(r#"{"type":"response.create","response":{"model":"m","input":"hi"}}"#);
        assert_eq!(v["model"], "m");
        assert_eq!(v["stream"], true);
    }

    #[test]
    fn anything_but_a_create_frame_is_refused() {
        assert!(request_of(r#"{"type":"response.cancel"}"#).is_err());
        assert!(request_of("not json").is_err());
        assert!(request_of("[1]").is_err());
    }
}
