use think_watch_test_support::prelude::*;

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn console_manages_provider_proxies_and_hot_reloads_gateway_traffic() {
    const CONFIGS: &str = "/api/admin/providers/proxy-configs";
    let app = TestApp::spawn().await;
    let (console, admin) = admin_session_with_user(&app).await;
    let first = MockProvider::openai_chat_ok("proxy-test").await;
    let second = MockProvider::openai_chat_ok("proxy-test").await;
    let addr = first.server.address().to_string();
    let new_addr = second.server.address().to_string();
    let proxy_config = json!({
        "name": "office",
        "kind": "http",
        "addr": addr,
        "auth": { "username": "office", "password": "${TW_PROXY_TEST_LITERAL}" }
    });

    let reader = fixtures::create_random_user(&app.db).await.unwrap();
    let read_console = app.console_client();
    read_console
        .post(
            "/api/auth/login",
            json!({ "email": reader.user.email, "password": reader.plaintext_password }),
        )
        .await
        .unwrap()
        .assert_ok();
    read_console
        .post(CONFIGS, &proxy_config)
        .await
        .unwrap()
        .assert_status(403);

    let id: Uuid = console
        .post(CONFIGS, &proxy_config)
        .await
        .unwrap()
        .assert_status(201)
        .json()
        .unwrap();
    let path = format!("{CONFIGS}/{id}");
    let ciphertext: Vec<u8> =
        sqlx::query_scalar("SELECT password_encrypted FROM provider_proxies WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(ciphertext.starts_with(&[0xfe, b'T', b'W', 1]));
    let listed: Json = read_console.get(CONFIGS).await.unwrap().json().unwrap();
    assert_eq!(listed[0]["username"], "office");
    assert!(listed[0].get("password").is_none());
    assert!(listed[0].get("password_encrypted").is_none());
    let names: Vec<String> = console
        .get("/api/admin/providers/proxies")
        .await
        .unwrap()
        .json()
        .unwrap();
    assert!(names.iter().any(|name| name == "office"));

    let provider = fixtures::create_provider(
        &app.db,
        "proxy-test",
        "openai",
        "http://unreachable.invalid",
        None,
    )
    .await
    .unwrap();
    fixtures::create_model_and_route(&app.db, provider.id, "proxy-test")
        .await
        .unwrap();
    let provider_path = format!("/api/admin/providers/{}", provider.id);
    console
        .patch(&provider_path, json!({ "options": { "proxy": "office" } }))
        .await
        .unwrap()
        .assert_ok();
    let key = fixtures::create_api_key(
        &app.db,
        admin.user.id,
        "proxy-test",
        &["ai_gateway"],
        None,
        None,
    )
    .await
    .unwrap();
    let gateway = app.gateway_client();
    gateway.set_bearer(&key.plaintext);
    let completion = json!({
        "model": "proxy-test", "messages": [{ "role": "user", "content": "hello" }]
    });
    gateway
        .post("/v1/chat/completions", &completion)
        .await
        .unwrap()
        .assert_ok();
    let first_requests = first.received_requests().await;
    assert_eq!(
        first_requests[0].headers["proxy-authorization"],
        "Basic b2ZmaWNlOiR7VFdfUFJPWFlfVEVTVF9MSVRFUkFMfQ=="
    );
    console.delete(&path).await.unwrap().assert_status(409);

    // Moving the proxy endpoint requires explicitly replacing or removing
    // its credential. Once saved, new requests use the new proxy immediately.
    console
        .put(
            &path,
            json!({ "kind": "http", "addr": new_addr, "auth": { "username": "office" } }),
        )
        .await
        .unwrap()
        .assert_status(400);
    console
        .put(
            &path,
            json!({ "kind": "http", "addr": new_addr, "auth": null }),
        )
        .await
        .unwrap()
        .assert_ok();
    gateway
        .post(
            "/v1/chat/completions",
            json!({ "model": "proxy-test", "messages": [{ "role": "user", "content": "after editing the proxy" }] }),
        )
        .await
        .unwrap()
        .assert_ok();
    assert!(!second.received_requests().await.is_empty());

    console
        .patch(&provider_path, json!({ "options": { "proxy": "direct" } }))
        .await
        .unwrap()
        .assert_ok();
    console.delete(&path).await.unwrap().assert_ok();
    console
        .patch(&provider_path, json!({ "options": { "proxy": "office" } }))
        .await
        .unwrap()
        .assert_status(400);
}
