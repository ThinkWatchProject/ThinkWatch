//! The public discovery round trip lives in mcp_protocol.rs. For key filtering
//! use a fixed catalog with a second namespace that must never leak through.

use serde_json::Value;
use think_watch_test_support::prelude::*;

async fn register_catalog(app: &TestApp, namespace: &str, tools: &[&str]) {
    let server_id = fixtures::create_mcp_server_with(
        &app.db,
        &unique_name("catalog"),
        namespace,
        &format!("https://example.invalid/{namespace}"),
        fixtures::McpServerOpts::default(),
    )
    .await
    .unwrap();
    for tool in tools {
        sqlx::query(
            "INSERT INTO mcp_tools (server_id, tool_name, input_schema, is_active)
             VALUES ($1, $2, '{}'::jsonb, true)",
        )
        .bind(server_id)
        .bind(tool)
        .execute(&app.db)
        .await
        .unwrap();
    }
    let row = sqlx::query_as("SELECT * FROM mcp_servers WHERE id = $1")
        .bind(server_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let server = think_watch_server::mcp_runtime::build_registered_server(
        &app.db,
        &row,
        &app.state.config.encryption_key,
    )
    .await
    .unwrap();
    app.state.mcp_registry.register(server).await;
}

#[ignore = "integration test — run via `make test-it`"]
#[tokio::test]
async fn tools_list_is_filtered_by_api_key_allowed_mcp_tools() {
    let app = TestApp::spawn().await;
    let admin = fixtures::create_admin_user(&app.db).await.unwrap();
    register_catalog(&app, "aws_docs", &["aws___list_regions", "search"]).await;
    register_catalog(&app, "other", &["aws___list_regions"]).await;

    // The unrestricted key proves both namespaces are visible. The embedded
    // double underscore in the upstream name must survive exact matching.
    let target = "aws_docs__aws___list_regions";
    for (pattern, expected) in [
        (
            None,
            vec![target, "aws_docs__search", "other__aws___list_regions"],
        ),
        (Some(target), vec![target]),
        (Some("aws_docs__*"), vec![target, "aws_docs__search"]),
    ] {
        let key = fixtures::create_api_key(
            &app.db,
            admin.user.id,
            &unique_name("mcp-key"),
            &["mcp_gateway"],
            None,
            None,
        )
        .await
        .unwrap();
        if let Some(pattern) = pattern {
            sqlx::query("UPDATE api_keys SET allowed_mcp_tools = ARRAY[$1] WHERE id = $2")
                .bind(pattern)
                .bind(key.row.id)
                .execute(&app.db)
                .await
                .unwrap();
        }
        let gw = app.gateway_client();
        gw.set_bearer(&key.plaintext);
        let response = gw
            .post(
                "/mcp",
                json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
            )
            .await
            .unwrap();
        response.assert_ok();
        let body: Value = response.json().unwrap();
        let mut names: Vec<_> = body["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("expected tools for {pattern:?}, got {body}"))
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, expected, "allow-list {pattern:?}");
    }
}
