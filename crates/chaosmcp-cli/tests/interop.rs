//! Acceptance criterion 1: a standard stdio MCP client — the official Rust
//! SDK (`rmcp`) — works through ChaosMCP, with and without faults.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::json;

fn proxied(dir: &std::path::Path, scenario_yaml: Option<&str>) -> tokio::process::Command {
    let state = dir.join("state.json").display().to_string();
    let mut args = vec![
        "proxy".to_string(),
        "stdio".into(),
        "--report".into(),
        dir.join("report.json").display().to_string(),
        "--fixture-state".into(),
        state.clone(),
    ];
    if let Some(y) = scenario_yaml {
        args.push("--scenario".into());
        args.push(write(dir, "scenario.yaml", y));
    }
    args.extend([
        "--".into(),
        exe().display().to_string(),
        "fixture-server".into(),
        "--state-file".into(),
        state,
    ]);
    tokio::process::Command::new(exe()).configure(|c| {
        c.args(&args);
    })
}

fn args(v: serde_json::Value) -> rmcp::model::JsonObject {
    v.as_object().unwrap().clone()
}

#[tokio::test]
async fn official_rust_sdk_client_works_through_the_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let transport = TokioChildProcess::new(proxied(dir.path(), None)).unwrap();
    let client = ().serve(transport).await.expect("initialize through proxy");
    let info = client.peer_info().expect("server info");
    assert_eq!(
        info.server_info.as_ref().unwrap().name,
        "chaosmcp-test-server"
    );
    // rmcp requests its newest version; the fixture (which has no
    // 2026-07-28 support) answers with the newest revision it implements.
    assert_eq!(info.protocol_version.as_str(), "2025-11-25");

    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    for expected in [
        "create_resource",
        "get_resource",
        "increment_counter",
        "health",
    ] {
        assert!(names.iter().any(|n| n == expected), "{names:?}");
    }
    let created = client
        .call_tool(
            CallToolRequestParams::new("create_resource")
                .with_arguments(args(json!({"name": "sdk"}))),
        )
        .await
        .unwrap();
    assert_ne!(created.is_error, Some(true));
    assert_eq!(created.structured_content.unwrap()["name"], "sdk");
    client.cancel().await.unwrap();

    // Give the proxy a moment to finish writing its report after EOF.
    let report = dir.path().join("report.json");
    for _ in 0..100 {
        if report.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let r: serde_json::Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert_eq!(r["stats"]["tools"]["create_resource"]["delivered"], 1);
}

#[tokio::test]
async fn official_rust_sdk_client_observes_injected_faults() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = scenario(
        "    - {name: te, match: {tool: health, occurrence: 1}, inject: {type: tool_error, phase: before_upstream, message: injected}}\n    - {name: re, match: {tool: health, occurrence: 2}, inject: {type: rpc_error, phase: before_upstream, code: -32002, message: unavailable}}",
        "    - {type: faults_injected, equals: 2}",
    );
    let transport = TokioChildProcess::new(proxied(dir.path(), Some(&yaml))).unwrap();
    let client = ().serve(transport).await.unwrap();
    let first = client
        .call_tool(CallToolRequestParams::new("health"))
        .await
        .unwrap();
    assert_eq!(first.is_error, Some(true), "tool errors arrive as results");
    let second = client.call_tool(CallToolRequestParams::new("health")).await;
    match second {
        Err(rmcp::ServiceError::McpError(e)) => {
            assert_eq!(e.code.0, -32002);
            assert_eq!(e.message, "unavailable");
        }
        other => panic!("expected a JSON-RPC error, got {other:?}"),
    }
    let third = client
        .call_tool(CallToolRequestParams::new("health"))
        .await
        .unwrap();
    assert_ne!(third.is_error, Some(true));
    client.cancel().await.unwrap();
}
