use think_watch_test_support::prelude::*;

#[ignore = "integration test — run via make test-it"]
#[tokio::test]
async fn admin_can_inspect_and_score_without_sending_inference() {
    const PATH: &str = "/api/admin/providers/model-data";
    let app = TestApp::spawn().await;
    let (admin, _) = admin_session_with_user(&app).await;
    let rows: Vec<serde_json::Value> = admin.get(PATH).await.unwrap().assert_ok().json().unwrap();
    for name in ["codex", "models.dev", "dubias", "litellm"] {
        assert!(
            rows.iter()
                .any(|row| row["id"] == name && row["models"].as_u64().unwrap() > 0)
        );
    }
    let input = json!([{"expected":300,"text":"1, 2, 3"}]);
    let result: serde_json::Value = admin
        .post(&format!("{PATH}/fingerprint"), &input)
        .await
        .unwrap()
        .assert_ok()
        .json()
        .unwrap();
    assert_eq!(result["status"], "invalid");
    assert_eq!(result["counts"], json!([3]));
    let reader = fixtures::create_random_user(&app.db).await.unwrap();
    let console = app.console_client();
    console
        .post(
            "/api/auth/login",
            json!({"email":reader.user.email,"password":reader.plaintext_password}),
        )
        .await
        .unwrap()
        .assert_ok();
    console.get(PATH).await.unwrap().assert_ok();
    console
        .post(&format!("{PATH}/fingerprint"), &input)
        .await
        .unwrap()
        .assert_ok();
    console
        .post(&format!("{PATH}/refresh"), json!({}))
        .await
        .unwrap()
        .assert_status(403);

    let guest = fixtures::create_user(
        &app.db,
        "no-access@example.com",
        "No role",
        "TestPwd_1234567!",
    )
    .await
    .unwrap();
    let console = app.console_client();
    console
        .post(
            "/api/auth/login",
            json!({"email":guest.user.email,"password":guest.plaintext_password}),
        )
        .await
        .unwrap()
        .assert_ok();
    console.get(PATH).await.unwrap().assert_status(403);
    console
        .post(&format!("{PATH}/fingerprint"), &input)
        .await
        .unwrap()
        .assert_status(403);
    console
        .post(&format!("{PATH}/refresh"), json!({}))
        .await
        .unwrap()
        .assert_status(403);
}
