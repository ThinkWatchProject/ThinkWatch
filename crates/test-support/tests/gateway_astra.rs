//! Native Responses media, file ownership and background execution.
use serde_json::Value;
use think_watch_test_support::mock_provider::responses_answer;
use think_watch_test_support::prelude::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MODEL: &str = "gpt-6.3-astra";

async fn setup(app: &TestApp, upstream: &MockServer) -> (String, String) {
    let user = fixtures::create_random_user(&app.db).await.unwrap();
    let provider = fixtures::create_provider(
        &app.db,
        &unique_name("astra"),
        "openai",
        &upstream.uri(),
        None,
    )
    .await
    .unwrap();
    fixtures::create_model_and_route(&app.db, provider.id, MODEL)
        .await
        .unwrap();
    sqlx::query("UPDATE model_routes SET upstream_protocol='openai_responses' WHERE model_id=$1")
        .bind(MODEL)
        .execute(&app.db)
        .await
        .unwrap();
    app.rebuild_gateway_router().await;
    let key =
        |name| fixtures::create_api_key(&app.db, user.user.id, name, &["ai_gateway"], None, None);
    (
        key("first").await.unwrap().plaintext,
        key("other").await.unwrap().plaintext,
    )
}
fn persistent() -> Value {
    json!({"model":MODEL,"input":"Keep checking","tools":[{"type":"clock"}],
        "reasoning":{"experimental":{"persistent":{"deadline":"24h"}}}})
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn native_audio_client_video_and_persistent_turns() {
    let app = TestApp::spawn().await;
    let upstream = MockServer::start().await;
    let (key, _) = setup(&app, &upstream).await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            responses_answer(MODEL, false).replace("resp_1", "resp_astra_stream"),
            "text/event-stream",
        ))
        .expect(3)
        .mount(&upstream)
        .await;
    let client = app.gateway_client();
    client.set_bearer(&key);
    let media = json!({"model":MODEL,"stream":true,
        "tools":[{"type":"video_read","execution":"client"}],
        "input":[{"role":"user","content":[
            {"type":"input_audio","audio_url":"data:audio/mpeg;base64,YWJj"},
            {"type":"input_video_reference","execution":"client","video_id":"local_1"}]},
            {"type":"video_metadata_call_output","call_id":"v1","duration":5},
            {"type":"video_read_call_output","call_id":"v2","frames":[]}]});
    assert!(
        client
            .post("/v1/responses", &media)
            .await
            .unwrap()
            .assert_ok()
            .text()
            .contains("response.completed")
    );
    let result: Value = client
        .post("/v1/responses", persistent())
        .await
        .unwrap()
        .assert_ok()
        .json()
        .unwrap();
    assert_eq!(result["status"], "completed");
    let mut req = persistent();
    req["stream"] = json!(true);
    req["background"] = json!(true);
    assert!(
        client
            .post("/v1/responses", &req)
            .await
            .unwrap()
            .assert_ok()
            .text()
            .contains("response.completed")
    );
    let result: Value = client
        .get("/v1/responses/resp_astra_stream")
        .await
        .unwrap()
        .assert_ok()
        .json()
        .unwrap();
    assert_eq!(result["status"], "completed");
    req["reasoning"]["effort"] = json!("max");
    client
        .post("/v1/responses", &req)
        .await
        .unwrap()
        .assert_status(400);
    let sent = upstream.received_requests().await.unwrap();
    let first: Value = sent[0].body_json().unwrap();
    assert_eq!(first["input"], media["input"]);
    assert_eq!(first["tools"], media["tools"]);
    for request in &sent[1..] {
        let body: Value = request.body_json().unwrap();
        assert_eq!(body["reasoning"], persistent()["reasoning"]);
        assert_eq!(body["tools"], persistent()["tools"]);
        assert_eq!(body["stream"], true);
    }
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn upload_pins_the_provider_and_only_the_owning_key_can_use_or_delete_media() {
    let app = TestApp::spawn().await;
    let upstream = MockServer::start().await;
    let (key, other) = setup(&app, &upstream).await;
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"object":"file","id":"file-media","purpose":"user_data"})),
        )
        .expect(1)
        .mount(&upstream)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/v1/files/file-media"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id":"file-media","deleted":true})),
        )
        .expect(1)
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"id":"resp_2","status":"completed","model":MODEL,"output":[]}),
            ),
        )
        .expect(2)
        .mount(&upstream)
        .await;
    let body = "--tw\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nuser_data\r\n--tw\r\nContent-Disposition: form-data; name=\"file\"; filename=\"video.mp4\"\r\nContent-Type: video/mp4\r\n\r\nmedia\r\n--tw--\r\n";
    let upload = |body: String| {
        reqwest::Client::new()
            .post(format!("{}/v1/files", app.gateway_url))
            .bearer_auth(&key)
            .header("content-type", "multipart/form-data; boundary=tw")
            .body(body)
            .send()
    };
    assert_eq!(
        upload(body.replace("user_data", "assistants"))
            .await
            .unwrap()
            .status(),
        400
    );
    let result = upload(body.to_owned()).await.unwrap();
    assert_eq!(result.status(), 200);
    let file: Value = result.json().await.unwrap();
    assert_eq!(file["id"], "file-media");
    let second = MockServer::start().await;
    let provider = fixtures::create_provider(
        &app.db,
        &unique_name("second"),
        "openai",
        &second.uri(),
        None,
    )
    .await
    .unwrap();
    fixtures::create_model_route(&app.db, provider.id, MODEL, 100)
        .await
        .unwrap();
    sqlx::query("UPDATE model_routes SET upstream_protocol='openai_responses',priority=1 WHERE provider_id=$1")
        .bind(provider.id).execute(&app.db).await.unwrap();
    app.rebuild_gateway_router().await;
    let client = app.gateway_client();
    let req = json!({"model":MODEL,"tools":[{"type":"video_read","execution":"server"}],
        "input":[{"role":"user","content":[{"type":"input_video_reference","execution":"server","file_id":"file-media"}]}]});
    client.set_bearer(&other);
    client
        .post("/v1/responses", &req)
        .await
        .unwrap()
        .assert_status(404);
    client
        .delete("/v1/files/file-media")
        .await
        .unwrap()
        .assert_status(404);
    client.set_bearer(&key);
    client
        .post("/v1/responses", &req)
        .await
        .unwrap()
        .assert_ok();
    let next = json!({"model":MODEL,"previous_response_id":"resp_2","input":"Compare with the first clip."});
    client.set_bearer(&other);
    client
        .post("/v1/responses", &next)
        .await
        .unwrap()
        .assert_status(404);
    client.set_bearer(&key);
    client
        .post("/v1/responses", &next)
        .await
        .unwrap()
        .assert_ok();
    client
        .delete("/v1/files/file-media")
        .await
        .unwrap()
        .assert_ok();
    client
        .post("/v1/responses", &req)
        .await
        .unwrap()
        .assert_status(404);
    assert!(second.received_requests().await.unwrap().is_empty());
    let received = upstream.received_requests().await.unwrap();
    assert_eq!(received[0].body, body.as_bytes());
    let sent: Value = received[1].body_json().unwrap();
    assert_eq!(sent["input"], req["input"]);
    assert_eq!(sent["tools"], req["tools"]);
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn background_retrieval_and_cancellation_are_scoped_and_only_settle_once() {
    let app = TestApp::spawn_with_clickhouse().await;
    app.set_setting("security.content",json!({"mode":"enforce","custom":[
        {"name":"answer filter","pattern":"concealed","scope":["response"],"action":"replace","replacement":"[x]"}
    ]})).await;
    let upstream = MockServer::start().await;
    let (key, other) = setup(&app, &upstream).await;
    let owner: Uuid = sqlx::query_scalar("SELECT user_id FROM api_keys WHERE name = 'first'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    fixtures::create_rate_limit_rule(&app.db, "user", owner, "ai_gateway", "requests", 60, 2)
        .await
        .unwrap();
    for (id, phase) in [("resp_done", "completed"), ("resp_stop", "cancelled")] {
        let mut req = persistent();
        req["background"] = json!(true);
        req["input"] = json!(id);
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .and(wiremock::matchers::body_partial_json(
                json!({"input":id,"background":true}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id":id,"model":MODEL,"status":"queued","output":[]})),
            )
            .expect(1)
            .mount(&upstream)
            .await;
        let url = format!("/v1/responses/{id}");
        let cancel = format!("{url}/cancel");
        let mut result = json!({"id":id,"model":MODEL,"status":phase,
            "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"concealed"}]}],
            "usage":{"input_tokens":7,"output_tokens":4}});
        Mock::given(method("GET"))
            .and(path(&url))
            .respond_with(ResponseTemplate::new(200).set_body_json(&result))
            .expect(1)
            .mount(&upstream)
            .await;
        if phase == "cancelled" {
            Mock::given(method("POST"))
                .and(path(&cancel))
                .respond_with(ResponseTemplate::new(200).set_body_json(&result))
                .expect(1)
                .mount(&upstream)
                .await;
        }
        result["output"][0]["content"][0]["text"] = json!("[x]");
        let client = app.gateway_client();
        client.set_bearer(&key);
        let ack: Value = client
            .post("/v1/responses", &req)
            .await
            .unwrap()
            .assert_ok()
            .json()
            .unwrap();
        assert_eq!(ack["status"], "queued");
        client.set_bearer(&other);
        client.get(&url).await.unwrap().assert_status(404);
        client.post_empty(&cancel).await.unwrap().assert_status(404);
        client.set_bearer(&key);
        if phase == "cancelled" {
            let stopped: Value = client
                .post_empty(&cancel)
                .await
                .unwrap()
                .assert_ok()
                .json()
                .unwrap();
            assert_eq!(stopped["status"], "cancelled");
        }
        for _ in 0..60 {
            let polled: Value = client.get(&url).await.unwrap().assert_ok().json().unwrap();
            if polled["status"] == phase {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        for _ in 0..2 {
            let polled: Value = client.get(&url).await.unwrap().assert_ok().json().unwrap();
            assert_eq!(polled, result);
        }
    }
    let ch = app.state.clickhouse.as_ref().unwrap();
    let mut rows = Vec::new();
    for _ in 0..80 {
        rows = ch.query("SELECT ifNull(input_tokens,-1), ifNull(output_tokens,-1) FROM gateway_logs WHERE user_id = ?")
            .bind(owner.to_string()).fetch_all::<(i64,i64)>().await.unwrap();
        if rows.len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        rows,
        vec![(7, 4), (7, 4)],
        "One usage row per terminal response"
    );
    let client = app.gateway_client();
    client.set_bearer(key);
    client
        .post("/v1/responses", persistent())
        .await
        .unwrap()
        .assert_status(429);
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn astra_native_inputs_are_never_downgraded_to_chat() {
    let app = TestApp::spawn().await;
    let upstream = MockServer::start().await;
    let (key, _) = setup(&app, &upstream).await;
    sqlx::query("UPDATE model_routes SET upstream_protocol='openai_chat' WHERE model_id=$1")
        .bind(MODEL)
        .execute(&app.db)
        .await
        .unwrap();
    app.rebuild_gateway_router().await;
    let client = app.gateway_client();
    client.set_bearer(key);
    for request in [
        persistent(),
        json!({"model":MODEL,"input":[{"role":"user","content":[{"type":"input_audio","audio_url":"data:audio/wav;base64,YQ=="}]}]}),
        json!({"model":MODEL,"tools":[{"type":"video_read","execution":"client"}],"input":"Read the next frame."}),
    ] {
        client
            .post("/v1/responses", &request)
            .await
            .unwrap()
            .assert_status(400);
    }
    assert!(upstream.received_requests().await.unwrap().is_empty());
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn id_only_responses_route_serves_codex_instructions_and_model_details() {
    let app = TestApp::spawn().await;
    let upstream = MockServer::start().await;
    let (key, _) = setup(&app, &upstream).await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"object":"list","data":[{"id":MODEL}]})),
        )
        .expect(1..)
        .mount(&upstream)
        .await;
    let client = app.gateway_client();
    client.set_bearer(&key);
    let catalog: Value = client
        .get("/codex/models?client_version=0.180.0")
        .await
        .unwrap()
        .assert_ok()
        .json()
        .unwrap();
    let item = catalog["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["slug"] == MODEL)
        .unwrap();
    assert_eq!(item["use_responses_lite"], true);
    assert_eq!(item["tool_mode"], "code_mode_only");
    assert!(
        item["model_messages"]["instructions_template"]
            .as_str()
            .unwrap()
            .len()
            > 10000
    );
    let model: Value = client
        .get(&format!("/v1/models/{MODEL}"))
        .await
        .unwrap()
        .assert_ok()
        .json()
        .unwrap();
    assert_eq!(model["id"], MODEL);
    assert!(model.get("model_messages").is_none());
    let gemini: Value = client
        .get(&format!("/v1beta/models/{MODEL}"))
        .await
        .unwrap()
        .assert_ok()
        .json()
        .unwrap();
    assert_eq!(gemini["name"], format!("models/{MODEL}"));
    client
        .get("/v1/models/unlisted")
        .await
        .unwrap()
        .assert_status(404);
}
