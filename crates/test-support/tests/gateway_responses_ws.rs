//! The Responses API over a WebSocket: `GET /v1/responses` upgraded, one
//! `response.create` text frame per turn, the stream's events back as
//! frames.
//!
//! Each turn runs the HTTP pipeline, so the guarantees pinned here are
//! the ones a pipe between two sockets would lose: the key is checked on
//! the upgrade, limits apply per turn, every turn is converted to the
//! route's format, billed and logged, and a refusal is a `response.failed`
//! frame that leaves the connection usable.

use futures::{SinkExt, StreamExt};
use serde_json::Value;
use think_watch_test_support::mock_provider::{responses_answer, sse_upstream_lingering};
use think_watch_test_support::prelude::*;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn seed(app: &TestApp, upstream: &str, model: &str) -> (Uuid, String) {
    let user = fixtures::create_random_user(&app.db).await.unwrap();
    let provider = fixtures::create_provider(&app.db, &unique_name("ws"), "openai", upstream, None)
        .await
        .unwrap();
    fixtures::create_model_and_route(&app.db, provider.id, model)
        .await
        .unwrap();
    app.rebuild_gateway_router().await;
    let key = fixtures::create_api_key(&app.db, user.user.id, "w", &["ai_gateway"], None, None)
        .await
        .unwrap();
    (user.user.id, key.plaintext)
}

fn ws_url(app: &TestApp) -> String {
    format!(
        "ws://{}/v1/responses",
        app.gateway_url.trim_start_matches("http://")
    )
}

async fn connect(app: &TestApp, key: &str) -> Socket {
    let mut req = ws_url(app).into_client_request().unwrap();
    req.headers_mut()
        .insert("authorization", format!("Bearer {key}").parse().unwrap());
    let (socket, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("upgrade accepted");
    socket
}

fn create(model: &str, input: &str) -> Message {
    Message::Text(
        json!({"type": "response.create", "model": model, "input": input})
            .to_string()
            .into(),
    )
}

/// Read events until the turn ends (`response.completed` or
/// `response.failed`), and return them all.
async fn turn(socket: &mut Socket) -> Vec<Value> {
    let mut events = Vec::new();
    loop {
        let next = tokio::time::timeout(std::time::Duration::from_secs(10), socket.next())
            .await
            .expect("an event within 10s")
            .expect("connection open")
            .expect("frame");
        let Message::Text(t) = next else { continue };
        let v: Value = serde_json::from_str(t.as_str()).expect("every frame is JSON");
        let done = matches!(
            v["type"].as_str(),
            Some("response.completed" | "response.failed")
        );
        events.push(v);
        if done {
            return events;
        }
    }
}

fn text_of(events: &[Value]) -> String {
    events
        .iter()
        .filter(|e| e["type"] == "response.output_text.delta")
        .filter_map(|e| e["delta"].as_str())
        .collect()
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn astra_63_keeps_codex_tools_and_reasoning_over_http_and_websocket() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let model = "gpt-6.3-astra";
    let app = TestApp::spawn().await;
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(responses_answer(model, false), "text/event-stream"),
        )
        .expect(2)
        .mount(&upstream)
        .await;
    let (_, key) = seed(&app, &upstream.uri(), model).await;
    sqlx::query(
        "UPDATE model_routes SET upstream_protocol = 'openai_responses' WHERE model_id = $1",
    )
    .bind(model)
    .execute(&app.db)
    .await
    .unwrap();
    app.rebuild_gateway_router().await;

    let request = json!({
        "model":model, "reasoning":{"effort":"max"}, "stream":true, "store":false,
        "input":[
            {"type":"additional_tools","role":"developer","tools":[
                {"type":"namespace","name":"functions","tools":[
                    {"type":"function","name":"lookup","parameters":{"type":"object"}}
                ]}
            ]},
            {"role":"user","content":"Check the result"},
            {"type":"function_call","namespace":"functions","name":"lookup","call_id":"call_1","arguments":"{}"},
            {"type":"function_call_output","call_id":"call_1","output":"ok"}
        ]
    });
    let client = app.gateway_client();
    client.set_bearer(&key);
    let answer = client.post("/v1/responses", &request).await.unwrap();
    let stream = answer.assert_ok().text();
    assert!(stream.contains("response.output_text.delta") && stream.contains("response.completed"));

    let mut socket = connect(&app, &key).await;
    let mut frame = request.clone();
    frame["type"] = json!("response.create");
    socket
        .send(Message::Text(frame.to_string().into()))
        .await
        .unwrap();
    let events = turn(&mut socket).await;
    assert_eq!(text_of(&events), "ok");
    assert_eq!(events.last().unwrap()["response"]["model"], model);
    socket.close(None).await.unwrap();

    for sent in upstream.received_requests().await.unwrap() {
        let body: Value = sent.body_json().unwrap();
        assert_eq!(body["model"], model);
        assert_eq!(body["stream"], true);
        assert_eq!(body["input"], request["input"]);
        assert_eq!(body["reasoning"], request["reasoning"]);
    }
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn turns_on_one_connection_are_answered_billed_and_logged() {
    let app = TestApp::spawn_with_clickhouse().await;
    let upstream = MockProvider::openai_chat_stream_ok("ws-model").await;
    let (user_id, key) = seed(&app, &upstream.uri(), "ws-model").await;

    let mut socket = connect(&app, &key).await;
    for _ in 0..2 {
        socket.send(create("ws-model", "hi")).await.unwrap();
        let events = turn(&mut socket).await;
        assert_eq!(events[0]["type"], "response.created", "{events:?}");
        let last = events.last().unwrap();
        assert_eq!(last["type"], "response.completed", "{events:?}");
        assert_eq!(last["response"]["model"], "ws-model", "{events:?}");
        assert_eq!(text_of(&events), "hi there", "{events:?}");
    }
    socket.close(None).await.unwrap();

    // Each turn was a request to the route's upstream, converted to its
    // format.
    let sent = upstream.received_requests().await;
    assert_eq!(sent.len(), 2);
    let body: Value = sent[0].body_json().unwrap();
    assert_eq!(body["model"], "ws-model");
    assert_eq!(body["stream"], true);
    assert_eq!(body["messages"][0]["content"], "hi");

    // And each has its own billed audit row.
    let ch = app.state.clickhouse.as_ref().expect("CH wired up");
    let mut rows = Vec::new();
    for _ in 0..100 {
        rows = ch
            .query(
                "SELECT ifNull(input_tokens, -1), ifNull(output_tokens, -1), ifNull(status_code, -1) \
                   FROM gateway_logs WHERE user_id = ?",
            )
            .bind(user_id.to_string())
            .fetch_all::<(i64, i64, i64)>()
            .await
            .expect("CH query");
        if rows.len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(rows, vec![(5, 4, 200), (5, 4, 200)], "gateway_logs rows");
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn the_upgrade_needs_a_valid_key() {
    let app = TestApp::spawn().await;
    let upstream = MockProvider::openai_chat_stream_ok("ws-nokey").await;
    seed(&app, &upstream.uri(), "ws-nokey").await;

    let err = tokio_tungstenite::connect_async(ws_url(&app))
        .await
        .expect_err("refused without a key");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(r) => assert_eq!(r.status(), 401),
        other => panic!("expected an HTTP refusal, got {other}"),
    }
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn limits_apply_per_turn_and_a_refusal_keeps_the_connection() {
    let app = TestApp::spawn().await;
    let upstream = MockProvider::openai_chat_stream_ok("ws-limited").await;
    let (user_id, key) = seed(&app, &upstream.uri(), "ws-limited").await;
    fixtures::create_rate_limit_rule(&app.db, "user", user_id, "ai_gateway", "requests", 60, 1)
        .await
        .unwrap();

    let mut socket = connect(&app, &key).await;
    socket.send(create("ws-limited", "one")).await.unwrap();
    let first = turn(&mut socket).await;
    assert_eq!(first.last().unwrap()["type"], "response.completed");

    socket.send(create("ws-limited", "two")).await.unwrap();
    let second = turn(&mut socket).await;
    let failed = second.last().unwrap();
    assert_eq!(failed["type"], "response.failed", "{second:?}");
    assert_eq!(
        failed["response"]["error"]["code"], "rate_limit_exceeded",
        "{second:?}"
    );
    assert_eq!(upstream.received_requests().await.len(), 1);

    // A frame that is not a turn is refused the same way, and the
    // connection is still there after it.
    socket
        .send(Message::Text(
            json!({"type": "session.update"}).to_string().into(),
        ))
        .await
        .unwrap();
    let refused = turn(&mut socket).await;
    assert_eq!(refused.last().unwrap()["type"], "response.failed");
    socket.send(Message::Ping(vec![1].into())).await.unwrap();
}

/// OpenAI's socket mode keeps the connection's last response, so a turn
/// can continue from it with `store: false` (how Codex runs). The
/// connection keeps it here: the next turn goes upstream — to a Chat
/// upstream, which has no such store — with the whole conversation.
#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn a_turn_continues_from_the_connections_last_response() {
    let app = TestApp::spawn().await;
    let upstream = MockProvider::openai_chat_stream_ok("ws-chain").await;
    let (_, key) = seed(&app, &upstream.uri(), "ws-chain").await;

    let mut socket = connect(&app, &key).await;
    socket
        .send(Message::Text(
            json!({"type": "response.create", "model": "ws-chain", "store": false, "input": "one"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let first = turn(&mut socket).await;
    let id = first.last().unwrap()["response"]["id"]
        .as_str()
        .expect("response id")
        .to_string();

    socket
        .send(Message::Text(
            json!({"type": "response.create", "model": "ws-chain", "store": false,
                   "previous_response_id": id, "input": "two"})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let second = turn(&mut socket).await;
    assert_eq!(
        second.last().unwrap()["type"],
        "response.completed",
        "{second:?}"
    );

    let sent = upstream.received_requests().await;
    assert_eq!(sent.len(), 2);
    let body: Value = sent[1].body_json().unwrap();
    let said: Vec<(&str, String)> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            let text = match &m["content"] {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (m["role"].as_str().unwrap(), text)
        })
        .collect();
    assert_eq!(said.len(), 3, "{body}");
    assert_eq!(said[0], ("user", "one".to_string()), "{body}");
    assert_eq!(said[1].0, "assistant", "{body}");
    assert!(said[1].1.contains("hi there"), "{body}");
    assert_eq!(said[2], ("user", "two".to_string()), "{body}");
}

/// An upstream can keep its stream open a while after `response.completed`,
/// as the ChatGPT Codex backend's often does. The turn is over at that
/// event: the next one on the connection does not wait for the upstream's
/// stream to end, and each is billed and logged as finished.
#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn a_turn_ends_at_its_last_event_while_the_upstream_stream_stays_open() {
    let app = TestApp::spawn_with_clickhouse().await;
    let upstream = sse_upstream_lingering(
        "/v1/responses",
        responses_answer("ws-linger", false),
        std::time::Duration::from_secs(30),
    )
    .await;
    let (user_id, key) = seed(&app, &upstream, "ws-linger").await;
    sqlx::query(
        "UPDATE model_routes SET upstream_protocol = 'openai_responses' WHERE model_id = $1",
    )
    .bind("ws-linger")
    .execute(&app.db)
    .await
    .unwrap();
    app.rebuild_gateway_router().await;

    let mut socket = connect(&app, &key).await;
    for _ in 0..2 {
        socket.send(create("ws-linger", "hi")).await.unwrap();
        // `turn` gives each event 10s: a turn that waited for the previous
        // one's stream to end would get nothing for 30.
        let events = turn(&mut socket).await;
        assert_eq!(
            events.last().unwrap()["type"],
            "response.completed",
            "{events:?}"
        );
        assert_eq!(text_of(&events), "ok", "{events:?}");
    }
    socket.close(None).await.unwrap();

    let ch = app.state.clickhouse.as_ref().expect("CH wired up");
    let mut rows = Vec::new();
    for _ in 0..100 {
        rows = ch
            .query(
                "SELECT ifNull(input_tokens, -1), ifNull(output_tokens, -1), ifNull(status_code, -1) \
                   FROM gateway_logs WHERE user_id = ?",
            )
            .bind(user_id.to_string())
            .fetch_all::<(i64, i64, i64)>()
            .await
            .expect("CH query");
        if rows.len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(rows, vec![(23, 5, 200), (23, 5, 200)], "gateway_logs rows");
}

/// A content rule that checks answers works on the socket as on the HTTP
/// stream: the text frames, the whole-text repeats and the conversation
/// the connection keeps all carry the answer as the client received it.
#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn an_answer_rule_filters_each_turn_across_frames() {
    let app = TestApp::spawn().await;
    app.set_setting(
        "security.content",
        json!({"mode": "enforce", "custom": [
            {"name": "Greeting", "pattern": "there", "scope": ["response"],
             "action": "replace", "replacement": "[x]"}
        ]}),
    )
    .await;
    let upstream = MockProvider::openai_chat_stream_ok("ws-filtered").await;
    let (_, key) = seed(&app, &upstream.uri(), "ws-filtered").await;

    let mut socket = connect(&app, &key).await;
    for _ in 0..2 {
        socket.send(create("ws-filtered", "hi")).await.unwrap();
        let events = turn(&mut socket).await;
        assert_eq!(text_of(&events), "hi [x]", "{events:?}");
        for e in &events {
            assert!(!e.to_string().contains("there"), "{e}");
        }
        let done = events
            .iter()
            .find(|e| e["type"] == "response.output_text.done")
            .expect("output_text.done");
        assert_eq!(done["text"], "hi [x]", "{done}");
        let completed = events.last().unwrap();
        assert_eq!(completed["type"], "response.completed", "{events:?}");
        assert!(
            completed["response"]["output"]
                .to_string()
                .contains("hi [x]"),
            "{completed}"
        );
    }
    socket.close(None).await.unwrap();
}

/// A turn on a socket opened with `x-session-id` belongs to that
/// conversation like an HTTP request does: the provider that answered it
/// is remembered for the encrypted history it may have handed back, and
/// the next connection's turns go back to it (see `gateway_sealed_history`).
#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn a_turn_remembers_which_provider_answered_its_conversation() {
    use fred::interfaces::KeysInterface;

    let app = TestApp::spawn().await;
    let upstream = MockProvider::openai_chat_stream_ok("ws-sealed").await;
    let (user_id, key) = seed(&app, &upstream.uri(), "ws-sealed").await;
    let provider_id: Uuid =
        sqlx::query_scalar("SELECT provider_id FROM model_routes WHERE model_id = $1")
            .bind("ws-sealed")
            .fetch_one(&app.db)
            .await
            .unwrap();

    let mut req = ws_url(&app).into_client_request().unwrap();
    req.headers_mut()
        .insert("authorization", format!("Bearer {key}").parse().unwrap());
    req.headers_mut()
        .insert("x-session-id", "ws-conv".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    socket.send(create("ws-sealed", "hi")).await.unwrap();
    let events = turn(&mut socket).await;
    assert_eq!(events.last().unwrap()["type"], "response.completed");
    socket.close(None).await.unwrap();

    let binding = format!("sealed_holder:{user_id}:ws-conv");
    let mut held: Option<String> = None;
    for _ in 0..50 {
        held = app.state.redis.get(&binding).await.unwrap();
        if held.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let held = held.expect("the answering provider is remembered");
    assert!(held.starts_with(&provider_id.to_string()), "{held}");
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn persistent_steering_is_filtered_and_delivered_before_completion() {
    use axum::{
        Router,
        extract::ws::{Message as Frame, WebSocketUpgrade},
        routing::get,
    };
    let app = TestApp::spawn().await;
    app.set_setting("security.content",json!({"mode":"enforce","custom":[
        {"name":"Travel","pattern":"plane","scope":["request"],"action":"replace","replacement":"train"}
    ]})).await;
    let origin = Router::new().route("/v1/responses",get(|upgrade:WebSocketUpgrade| async move {
        upgrade.on_upgrade(|mut ws| async move {
            let Frame::Text(create) = ws.recv().await.unwrap().unwrap() else {panic!("create")};
            let body:Value=serde_json::from_str(&create).unwrap();
            assert_eq!(body["model"],"gpt-6.3-astra");
            assert_eq!(body["type"],"response.create");
            assert_eq!(body["reasoning"]["experimental"]["persistent"]["deadline"],"24h");
            assert!(body.get("stream").is_none());
            let created=json!({"type":"response.created","response":{"id":"resp_active","status":"in_progress","model":"gpt-6.3-astra"}});
            ws.send(Frame::Text(created.to_string().into())).await.unwrap();
            let Frame::Text(frame) = ws.recv().await.unwrap().unwrap() else {panic!("steer")};
            let steer:Value=serde_json::from_str(&frame).unwrap();
            assert_eq!(steer["type"],"response.steer");
            assert_eq!(steer["previous_response_id"],"resp_active");
            let done=json!({"type":"response.completed","response":{"id":"resp_active","status":"completed","output":[],
                "metadata":{"instruction":steer["input"]},"usage":{"input_tokens":4,"output_tokens":2}}});
            ws.send(Frame::Text(done.to_string().into())).await.unwrap();
        })
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, origin).await.unwrap() });
    let model = "gpt-6.3-astra";
    let (_, key) = seed(&app, &base, model).await;
    sqlx::query(
        "UPDATE model_routes SET upstream_protocol = 'openai_responses' WHERE model_id = $1",
    )
    .bind(model)
    .execute(&app.db)
    .await
    .unwrap();
    app.rebuild_gateway_router().await;
    let mut socket = connect(&app, &key).await;
    let create = json!({"type":"response.create","model":model,"store":false,"tools":[{"type":"clock"}],
        "input":"Plan a trip","reasoning":{"experimental":{"persistent":{"deadline":"24h"}}}});
    socket
        .send(Message::Text(create.to_string().into()))
        .await
        .unwrap();
    async fn receive(socket: &mut Socket) -> Value {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(frame.to_text().unwrap()).unwrap()
    }
    let first = receive(&mut socket).await;
    assert_eq!(first["type"], "response.created", "{first}");
    for id in ["resp_wrong", "resp_active"] {
        let steer =
            json!({"type":"response.steer","previous_response_id":id,"input":"Take a plane."});
        socket
            .send(Message::Text(steer.to_string().into()))
            .await
            .unwrap();
        let reply = receive(&mut socket).await;
        if id == "resp_wrong" {
            assert_eq!(reply["type"], "error", "{reply}");
        } else {
            assert_eq!(reply["type"], "response.completed", "{reply}");
            assert_eq!(
                reply["response"]["metadata"]["instruction"],
                "Take a train."
            );
        }
    }
    server.abort();
}
