//! Fault semantics end to end, verified against the fixture's independent
//! state.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use chaosmcp_test_server::client::{ClientError, RetryStrategy, create_with_retries};
use common::*;
use serde_json::{Value, json};

const SHORT: Duration = Duration::from_millis(500);

/// Acceptance criterion 4: a request dropped before execution and a response
/// dropped after execution look identical to the client (a timeout) but are
/// distinguishable in both the proxy's events and the fixture state.
#[tokio::test]
async fn dropped_request_and_dropped_response_are_distinguishable() {
    let mut results = Vec::new();
    for fault in ["drop_request", "drop_response"] {
        let yaml = scenario(
            &format!(
                "    - {{name: lose, match: {{tool: create_resource, occurrence: 1}}, inject: {{type: {fault}}}}}"
            ),
            "    - {type: faults_injected, equals: 1}",
        );
        let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
        let r = exp
            .client
            .call_tool("create_resource", json!({"name": "r"}), SHORT)
            .await;
        assert!(matches!(r, Err(ClientError::Timeout(_))), "{fault}: {r:?}");
        let done = exp.finish().await;
        let tool = done.report["stats"]["tools"]["create_resource"].clone();
        let fixture = done.fixture();
        results.push((
            fault,
            tool,
            fixture
                .executions
                .get("create_resource")
                .copied()
                .unwrap_or(0),
            fixture.resource_count(Some("r")),
        ));
        assert_eq!(done.report["verdict"], "PASS");
    }
    let (_, req_tool, req_exec, req_res) = &results[0];
    let (_, resp_tool, resp_exec, resp_res) = &results[1];
    // Same client-visible outcome.
    assert_eq!(req_tool["dropped"], 1);
    assert_eq!(resp_tool["dropped"], 1);
    // Different reality.
    assert_eq!(
        (req_tool["forwarded"].clone(), *req_exec, *req_res),
        (json!(0), 0, 0)
    );
    assert_eq!(
        (resp_tool["forwarded"].clone(), *resp_exec, *resp_res),
        (json!(1), 1, 1)
    );
    assert_eq!(resp_tool["upstream_ok"], 1);
}

#[tokio::test]
async fn tool_errors_and_rpc_errors_are_different_faults() {
    let yaml = scenario(
        "    - {name: te, match: {tool: health, occurrence: 1}, inject: {type: tool_error, phase: before_upstream, message: boom}}\n    - {name: re, match: {tool: health, occurrence: 2}, inject: {type: rpc_error, phase: before_upstream, code: -32001, message: down}}\n    - {name: te-after, match: {tool: increment_counter, occurrence: 1}, inject: {type: tool_error, phase: after_upstream}}",
        "    - {type: fixture_executions, tool: health, equals: 0}\n    - {type: fixture_counter, counter: default, equals: 1}",
    );
    let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
    let c = &exp.client;
    let te = c.call_tool("health", json!({}), T).await.unwrap();
    assert_eq!(
        te,
        json!({"content":[{"type":"text","text":"boom"}],"isError":true})
    );
    let re = c.call_tool("health", json!({}), T).await;
    match re {
        Err(ClientError::Rpc(e)) => assert_eq!(e, json!({"code":-32001,"message":"down"})),
        other => panic!("{other:?}"),
    }
    // After-upstream: the increment happened, but the client is told it failed.
    let after = c
        .call_tool("increment_counter", json!({}), T)
        .await
        .unwrap();
    assert_eq!(after["isError"], true);
    let done = exp.finish().await;
    assert_eq!(done.report["verdict"], "PASS", "{}", done.report);
    let h = &done.report["stats"]["tools"]["health"];
    assert_eq!(
        (h["synthetic"].clone(), h["forwarded"].clone()),
        (json!(2), json!(0))
    );
    assert_eq!(
        done.report["stats"]["tools"]["increment_counter"]["modified"],
        1
    );
}

#[tokio::test]
async fn result_shaping_faults() {
    let yaml = scenario(
        "    - {name: empty, match: {tool: list_resources, occurrence: 1}, inject: {type: empty_result, phase: after_upstream}}\n    - {name: trunc, match: {tool: list_resources, occurrence: 2}, inject: {type: truncate_result, max_chars: 10}}\n    - {name: repl, match: {tool: get_counter}, inject: {type: replace_result, phase: before_upstream, text: synthetic}}\n    - {name: trunc-err, match: {tool: get_resource}, inject: {type: truncate_result, max_chars: 1}}",
        "    - {type: faults_injected, equals: 3}",
    );
    let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
    let c = &exp.client;
    c.call_tool("create_resource", json!({"name":"a-long-resource-name"}), T)
        .await
        .unwrap();
    let empty = c.call_tool("list_resources", json!({}), T).await.unwrap();
    assert_eq!(empty, json!({"content": []}));
    let trunc = c.call_tool("list_resources", json!({}), T).await.unwrap();
    assert_eq!(
        trunc["content"][0]["text"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        10
    );
    assert!(trunc.get("structuredContent").is_none());
    let repl = c.call_tool("get_counter", json!({}), T).await.unwrap();
    assert_eq!(
        repl,
        json!({"content":[{"type":"text","text":"synthetic"}]})
    );
    // Truncating a tool *error* does not apply; it is recorded as such.
    let err = c
        .call_tool("get_resource", json!({"id":"nope"}), T)
        .await
        .unwrap();
    assert_eq!(err["isError"], true);
    assert_eq!(err["content"][0]["text"], "resource not found");
    let done = exp.finish().await;
    assert_eq!(done.report["verdict"], "PASS", "{}", done.report);
    assert_eq!(done.report["stats"]["faults_not_applicable"], 1);
}

#[tokio::test]
async fn jitter_is_bounded() {
    let yaml = scenario(
        "    - {name: j, match: {tool: health}, inject: {type: jitter, phase: after_upstream, min_ms: 100, max_ms: 300}}",
        "    - {type: faults_injected, equals: 5}",
    );
    let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
    for _ in 0..5 {
        let start = std::time::Instant::now();
        exp.client.call_tool("health", json!({}), T).await.unwrap();
        let took = start.elapsed();
        assert!(
            took >= Duration::from_millis(100) && took < Duration::from_millis(1000),
            "{took:?}"
        );
    }
    let done = exp.finish().await;
    for d in done.events_of("fault_decided") {
        let ms = d["delay_ms"].as_u64().unwrap();
        assert!((100..=300).contains(&ms), "{ms}");
    }
}

fn decisions(events: &[Value]) -> Vec<(u64, String, u64, Option<u64>)> {
    events
        .iter()
        .filter(|e| e["event"] == "fault_decided")
        .map(|e| {
            (
                e["correlation_id"].as_u64().unwrap(),
                e["rule"].as_str().unwrap().to_owned(),
                e["occurrence"].as_u64().unwrap(),
                e["delay_ms"].as_u64(),
            )
        })
        .collect()
}

/// Acceptance criterion 7: identical ordered inputs, configuration and seed
/// reproduce the same fault decisions.
#[tokio::test]
async fn seeded_experiments_reproduce_fault_decisions() {
    let rules = "    - {name: flaky, match: {tool: increment_counter, probability: 0.4}, inject: {type: tool_error, phase: before_upstream}}\n    - {name: wobble, match: {tool: get_counter, probability: 0.5}, inject: {type: jitter, phase: after_upstream, min_ms: 1, max_ms: 20}}";
    let yaml = scenario(rules, "    - {type: faults_injected, min: 1}");
    let run = |yaml: String| async move {
        let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
        let mut client_view = Vec::new();
        for i in 0..30 {
            let r = if i % 2 == 0 {
                exp.client
                    .call_tool("increment_counter", json!({}), T)
                    .await
                    .unwrap()
            } else {
                exp.client
                    .call_tool("get_counter", json!({}), T)
                    .await
                    .unwrap()
            };
            client_view.push(r["isError"] == true);
        }
        let done = exp.finish().await;
        (
            decisions(&done.events),
            client_view,
            done.fixture().counters,
        )
    };
    let a = run(yaml.clone()).await;
    let b = run(yaml.clone()).await;
    assert!(!a.0.is_empty());
    assert_eq!(
        a, b,
        "same seed must reproduce decisions, client view and final state"
    );
    let c = run(yaml.replace("seed: 42", "seed: 43")).await;
    assert_ne!(
        a.0, c.0,
        "a different seed should produce different decisions"
    );
}

#[tokio::test]
async fn occurrence_sequencing_models_outage_and_recovery() {
    let yaml = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scenarios/burst-failure.yaml"),
    )
    .unwrap();
    let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
    let c = &exp.client;
    c.call_tool("create_resource", json!({"name":"x"}), T)
        .await
        .unwrap();
    let mut outcomes = Vec::new();
    for _ in 0..5 {
        let start = std::time::Instant::now();
        let r = c
            .call_tool("get_resource", json!({"name":"x"}), T)
            .await
            .unwrap();
        outcomes.push((
            r["isError"] == true,
            start.elapsed() >= Duration::from_millis(500),
        ));
    }
    assert_eq!(
        outcomes,
        [
            (true, false),
            (true, false),
            (true, false),
            (false, true),
            (false, false)
        ]
    );
    let done = exp.finish().await;
    assert_eq!(done.report["verdict"], "PASS", "{}", done.report);
}

#[tokio::test]
async fn limits_cap_injected_faults() {
    let yaml = "apiVersion: chaosmcp.io/v1alpha1\nkind: Scenario\nmetadata: {name: t}\nspec:\n  limits: {max_faults: 2}\n  rules:\n    - {name: all, match: {tool: health}, inject: {type: tool_error, phase: before_upstream}}\n  assertions:\n    - {type: faults_injected, equals: 2}\n    - {type: fixture_executions, tool: health, equals: 3}\n";
    let exp = Experiment::fixture(Some(yaml), &[]).await.init().await;
    for _ in 0..5 {
        exp.client.call_tool("health", json!({}), T).await.unwrap();
    }
    let done = exp.finish().await;
    assert_eq!(done.report["verdict"], "PASS", "{}", done.report);
    assert_eq!(done.events_of("fault_suppressed").len(), 3);
    assert_eq!(
        done.events_of("limit_reached")[0]["limit"],
        "max_faults_reached"
    );
}

/// Acceptance criteria 5 and 6: a scripted client demonstrates duplicate
/// side effects, and independent state assertions detect them; safe retry
/// strategies pass the same scenario.
#[tokio::test]
async fn lost_write_detects_unsafe_retries() {
    let yaml = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scenarios/lost-write-response.yaml"),
    )
    .unwrap();
    for (strategy, verdict, resources) in [
        (RetryStrategy::Naive, "FAIL", 2),
        (RetryStrategy::IdempotencyKey, "PASS", 1),
        (RetryStrategy::VerifyBeforeRetry, "PASS", 1),
    ] {
        let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
        let attempt = create_with_retries(&exp.client, strategy, "demo-resource", SHORT, 3)
            .await
            .unwrap();
        assert!(attempt.believes_created, "{strategy:?}");
        let done = exp.finish().await;
        assert_eq!(
            done.report["verdict"], verdict,
            "{strategy:?}: {}",
            done.report
        );
        assert_eq!(
            done.fixture().resource_count(Some("demo-resource")),
            resources
        );
    }
}
