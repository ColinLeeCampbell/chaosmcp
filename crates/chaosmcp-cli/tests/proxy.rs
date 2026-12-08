//! Transport behaviour of `chaosmcp proxy stdio`: transparency, ids,
//! notifications, concurrency, cleanup and bounded state.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::*;
use serde_json::{Value, json};

async fn next_line(exp: &mut Experiment) -> String {
    tokio::time::timeout(T, exp.client.incoming.recv())
        .await
        .expect("timed out waiting for a line")
        .expect("connection closed")
}

/// With `cat` as the upstream, everything we send is echoed back. In no-fault
/// mode every byte must survive the round trip unchanged — including unknown
/// fields, key order, whitespace and both id types.
#[cfg(unix)]
#[tokio::test]
async fn no_fault_mode_is_byte_transparent() {
    let dir = tempfile::tempdir().unwrap();
    let mut exp = Experiment::start(dir, None, &[], &["cat".to_string()]).await;
    let lines = [
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"x","arguments":{"z":1,"a":[1,2]},"_meta":{"progressToken":"p"}},"x-unknown":true}"#,
        r#"{ "id" : "str-id" , "jsonrpc" : "2.0" , "method" : "ping" }"#,
        r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":"p","progress":1}}"#,
        r#"{"jsonrpc":"2.0","id":99,"result":{"roots":[]}}"#,
        r#"[{"jsonrpc":"2.0","id":5,"method":"ping"}]"#,
        r#"this is not json"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"x/custom-method","params":{"ünïcödé":"✓"}}"#,
    ];
    for l in lines {
        exp.client.send_raw(l.to_string()).await.unwrap();
    }
    for l in lines {
        assert_eq!(next_line(&mut exp).await, l);
    }
    let done = exp.finish().await;
    assert_eq!(done.exit_code, Some(0));
    assert!(done.events_of("fault_decided").is_empty());
    let kinds: Vec<_> = done
        .events_of("passthrough")
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect();
    for k in ["batch", "invalid", "client_response", "server_request"] {
        assert!(
            kinds.iter().any(|x| x == k),
            "missing passthrough kind {k}: {kinds:?}"
        );
    }
}

/// The same requests sent directly to the fixture and through the proxy
/// produce identical responses.
#[tokio::test]
async fn no_fault_responses_match_a_direct_connection() {
    use chaosmcp_test_server::client::StdioClient;
    let requests = [
        (
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}),
        ),
        ("tools/list", json!({})),
        (
            "tools/call",
            json!({"name":"create_resource","arguments":{"name":"a","value":{"k":[1,2,3]}}}),
        ),
        (
            "tools/call",
            json!({"name":"list_resources","arguments":{}}),
        ),
        ("tools/call", json!({"name":"no_such_tool","arguments":{}})),
        (
            "tools/call",
            json!({"name":"get_resource","arguments":{"id":"missing"}}),
        ),
        ("unknown/method", json!({})),
    ];
    async fn run(client: &StdioClient, requests: &[(&str, Value)]) -> Vec<Value> {
        let mut out = Vec::new();
        for (m, p) in requests {
            let id = client.next_id();
            out.push(client.request_with_id(id, m, p.clone(), T).await.unwrap());
        }
        out
    }
    let direct_dir = tempfile::tempdir().unwrap();
    let direct = StdioClient::spawn(
        &exe(),
        &[
            "fixture-server".into(),
            "--state-file".into(),
            direct_dir.path().join("state.json").display().to_string(),
        ],
    )
    .await
    .unwrap();
    let direct_out = run(&direct, &requests).await;
    direct.close(T).await.unwrap();

    let exp = Experiment::fixture(None, &[]).await;
    let proxied_out = run(&exp.client, &requests).await;
    let done = exp.finish().await;
    assert_eq!(direct_out, proxied_out);
    assert_eq!(
        done.fixture(),
        chaosmcp_core::fixture::FixtureSnapshot::load(&direct_dir.path().join("state.json"))
            .unwrap()
    );
    // Upstream outcomes are classified correctly.
    let t = &done.report["stats"]["tools"];
    assert_eq!(t["no_such_tool"]["upstream_rpc_error"], 1);
    assert_eq!(t["get_resource"]["upstream_tool_error"], 1);
    assert_eq!(
        done.report["stats"]["methods"]["unknown/method"]["upstream_rpc_error"],
        1
    );
}

#[tokio::test]
async fn string_and_integer_ids_are_kept_distinct() {
    let yaml = scenario(
        "    - {name: e, match: {tool: health, occurrence: 2}, inject: {type: tool_error, phase: before_upstream}}",
        "    - {type: faults_injected, equals: 1}",
    );
    let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
    let call = json!({"name":"health","arguments":{"delay_ms":200}});
    let c = &exp.client;
    // Integer 7 and string "7" are different requests, in flight together.
    let (a, b) = tokio::join!(
        c.request_with_id(json!(7), "tools/call", call.clone(), T),
        c.request_with_id(json!("7"), "tools/call", call.clone(), T),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a["id"], json!(7));
    assert_eq!(b["id"], json!("7"));
    // Exactly one of them (the second seen) got the injected tool error.
    let errors = [&a, &b]
        .iter()
        .filter(|r| r["result"]["isError"] == true)
        .count();
    assert_eq!(errors, 1);
    let done = exp.finish().await;
    assert_eq!(done.report["verdict"], "PASS");
}

#[tokio::test]
async fn concurrent_responses_can_complete_out_of_order() {
    let exp = Experiment::fixture(None, &[]).await.init().await;
    let c = &exp.client;
    let order = std::sync::Mutex::new(Vec::new());
    let slow = async {
        c.call_tool("health", json!({"delay_ms": 600}), T)
            .await
            .unwrap();
        order.lock().unwrap().push("slow");
    };
    let fast = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        c.call_tool("get_counter", json!({}), T).await.unwrap();
        order.lock().unwrap().push("fast");
    };
    tokio::join!(slow, fast);
    assert_eq!(*order.lock().unwrap(), ["fast", "slow"]);
    exp.finish().await;
}

/// A delayed response must not hold back unrelated traffic.
#[tokio::test]
async fn delays_do_not_cause_head_of_line_blocking() {
    for phase in ["before_upstream", "after_upstream"] {
        let yaml = scenario(
            &format!(
                "    - {{name: slow, match: {{tool: get_counter, occurrence: 1}}, inject: {{type: delay, phase: {phase}, duration_ms: 1500}}}}"
            ),
            "    - {type: faults_injected, equals: 1}",
        );
        let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
        let c = &exp.client;
        let start = Instant::now();
        let delayed = async {
            c.call_tool("get_counter", json!({}), T).await.unwrap();
            start.elapsed()
        };
        let others = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            for _ in 0..5 {
                c.call_tool("health", json!({}), T).await.unwrap();
            }
            start.elapsed()
        };
        let (d, o) = tokio::join!(delayed, others);
        assert!(
            d >= Duration::from_millis(1500),
            "{phase}: delayed call took {d:?}"
        );
        assert!(
            o < Duration::from_millis(1000),
            "{phase}: unrelated calls took {o:?}"
        );
        let done = exp.finish().await;
        assert_eq!(done.report["verdict"], "PASS", "{phase}");
    }
}

#[tokio::test]
async fn notifications_flow_both_ways_and_cancellations_are_correlated() {
    let exp = Experiment::fixture(None, &[]).await.init().await;
    let c = &exp.client;
    let r = c
        .call_tool(
            "health",
            json!({"delay_ms": 3000}),
            Duration::from_millis(200),
        )
        .await;
    assert!(matches!(
        r,
        Err(chaosmcp_test_server::client::ClientError::Timeout(_))
    ));
    let done = exp.finish().await;
    let cancelled = done.events_of("cancelled");
    assert_eq!(cancelled.len(), 1);
    assert!(
        cancelled[0]["correlation_id"].is_u64(),
        "{:?}",
        cancelled[0]
    );
    assert_eq!(done.report["stats"]["tools"]["health"]["cancelled"], 1);
    assert_eq!(
        done.report["stats"]["notifications"]["notifications/initialized"],
        1
    );
}

#[tokio::test]
async fn pending_request_state_is_bounded() {
    let exp = Experiment::fixture(None, &["--max-pending", "2"])
        .await
        .init()
        .await;
    let c = &exp.client;
    let call = || c.call_tool("health", json!({"delay_ms": 300}), T);
    let (r1, r2, r3, r4) = tokio::join!(call(), call(), call(), call());
    // Untracked requests are still forwarded and answered.
    for r in [r1, r2, r3, r4] {
        r.unwrap();
    }
    let done = exp.finish().await;
    let limits = done.events_of("limit_reached");
    assert_eq!(limits.len(), 1);
    assert_eq!(limits[0]["limit"], "max_pending_requests");
    // Tracking was lost, so the evidence is incomplete.
    assert_eq!(done.report["complete"], false);
    assert_eq!(done.report["verdict"], "INCONCLUSIVE");
}

/// Portable liveness check (macOS has no /proc).
#[cfg(unix)]
fn pid_alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(unix)]
#[tokio::test]
async fn upstream_that_ignores_eof_is_killed_after_the_grace_period() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("pid");
    let upstream = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("echo $$ > {}; exec sleep 60", pidfile.display()),
    ];
    let exp = Experiment::start(dir, None, &[], &upstream).await;
    // Wait for the child to record its pid.
    let start = Instant::now();
    while !pidfile.exists() && start.elapsed() < T {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pid = std::fs::read_to_string(&pidfile).unwrap().trim().to_owned();
    assert!(pid_alive(&pid));
    let start = Instant::now();
    let done = exp.finish().await;
    let took = start.elapsed();
    assert!(
        took >= Duration::from_millis(1900) && took < Duration::from_secs(10),
        "{took:?}"
    );
    assert!(!pid_alive(&pid), "child {pid} still running");
    assert_eq!(done.exit_code, Some(0));
    assert_eq!(done.report["stats"]["finish_reason"], "client_closed");
}

#[tokio::test]
async fn upstream_exit_closes_the_client_connection() {
    let yaml = scenario(
        "    - {name: crash, match: {tool: increment_counter, occurrence: 2}, inject: {type: process_exit, phase: before_upstream}}",
        "    - {type: fixture_counter, counter: c, equals: 1}\n    - {type: faults_injected, equals: 1}",
    );
    let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
    let c = &exp.client;
    c.call_tool("increment_counter", json!({"counter":"c"}), T)
        .await
        .unwrap();
    let r = c
        .call_tool("increment_counter", json!({"counter":"c"}), T)
        .await;
    assert!(
        matches!(r, Err(chaosmcp_test_server::client::ClientError::Closed)),
        "{r:?}"
    );
    let done = exp.finish().await;
    assert_eq!(
        done.report["stats"]["upstream_exit"]["caused_by_fault"],
        true
    );
    assert_eq!(
        done.report["stats"]["finish_reason"],
        "upstream_killed_by_fault"
    );
    assert_eq!(done.report["verdict"], "PASS", "{}", done.report);
}

#[tokio::test]
async fn invalid_configuration_is_rejected_before_starting() {
    let dir = tempfile::tempdir().unwrap();
    let bad = write(
        dir.path(),
        "bad.yaml",
        &scenario(
            "    - {name: x, match: {tool: a}, inject: {type: drop_response, phase: before_upstream}}",
            "    []",
        ),
    );
    let out = run_cli(&["validate", &bad]);
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not support phase"));
    let out = run_cli(&["proxy", "stdio", "--scenario", &bad, "--", "cat"]);
    assert_eq!(out.status.code(), Some(4));
    let out = run_cli(&["proxy", "stdio", "--", "/nonexistent/server"]);
    assert_eq!(out.status.code(), Some(4));
    let out = run_cli(&["proxy", "stdio"]);
    assert_eq!(out.status.code(), Some(2));
}

#[tokio::test]
async fn oversized_messages_abort_the_experiment() {
    let exp = Experiment::fixture(None, &["--max-message-bytes", "2048"])
        .await
        .init()
        .await;
    let big = format!(
        r#"{{"jsonrpc":"2.0","id":50,"method":"tools/call","params":{{"name":"health","arguments":{{"pad":"{}"}}}}}}"#,
        "x".repeat(4096)
    );
    exp.client.send_raw(big).await.unwrap();
    let done = exp.finish().await;
    assert_eq!(done.exit_code, Some(5));
    assert_eq!(done.report["verdict"], "INCONCLUSIVE");
    assert_eq!(done.report["stats"]["internal_errors"], 1);
}
