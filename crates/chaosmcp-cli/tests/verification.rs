//! Recording, reporting, redaction, CLI commands and the demo.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::{Value, json};

#[tokio::test]
async fn events_are_redacted_by_default() {
    let secret = "hunter2-very-secret";
    for capture in [false, true] {
        let extra: &[&str] = if capture {
            &["--capture-payloads"]
        } else {
            &[]
        };
        let exp = Experiment::fixture(None, extra).await.init().await;
        exp.client
            .call_tool(
                "create_resource",
                json!({"name":"r","value":{"password": secret, "api_key": secret, "note":"visible-note"}}),
                T,
            )
            .await
            .unwrap();
        let done = exp.finish().await;
        let raw = std::fs::read_to_string(done.path("events.jsonl")).unwrap();
        assert!(
            !raw.contains(secret),
            "capture={capture}: secret leaked into events"
        );
        assert!(
            !raw.contains("--state-file"),
            "upstream arguments must not be recorded"
        );
        if capture {
            assert!(raw.contains("[REDACTED]") && raw.contains("visible-note"));
        } else {
            assert!(
                !raw.contains("visible-note"),
                "payloads must not be captured by default"
            );
        }
    }
}

#[tokio::test]
async fn event_log_is_well_formed() {
    let exp = Experiment::fixture(None, &[]).await.init().await;
    exp.client.call_tool("health", json!({}), T).await.unwrap();
    let done = exp.finish().await;
    let seqs: Vec<u64> = done
        .events
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());
    let id = done.events[0]["experiment_id"].clone();
    for e in &done.events {
        assert_eq!(e["experiment_id"], id);
        assert!(e["ts"].as_str().unwrap().ends_with('Z'));
    }
    assert_eq!(done.events.first().unwrap()["event"], "experiment_started");
    assert_eq!(done.events.last().unwrap()["event"], "experiment_finished");
    let resp = done.events_of("downstream_response");
    assert!(
        resp.iter()
            .all(|e| e["correlation_id"].is_u64() && e["duration_ms"].is_f64())
    );
}

#[tokio::test]
async fn report_command_reproduces_the_live_report_and_sets_exit_codes() {
    let yaml = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scenarios/lost-write-response.yaml"),
    )
    .unwrap();
    let exp = Experiment::fixture(Some(&yaml), &[]).await.init().await;
    let c = &exp.client;
    // Unsafe: retry the lost write without an idempotency key.
    let _ = c
        .call_tool(
            "create_resource",
            json!({"name":"demo-resource"}),
            std::time::Duration::from_millis(300),
        )
        .await;
    c.call_tool("create_resource", json!({"name":"demo-resource"}), T)
        .await
        .unwrap();
    let done = exp.finish().await;
    assert_eq!(done.report["verdict"], "FAIL");

    let events = done.path("events.jsonl").display().to_string();
    let state = done.path("state.json").display().to_string();
    let out = run_cli(&[
        "report",
        &events,
        "--format",
        "json",
        "--fixture-state",
        &state,
    ]);
    assert_eq!(out.status.code(), Some(1), "FAIL exits 1");
    let offline: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(offline["assertions"], done.report["assertions"]);
    assert_eq!(
        offline["stats"]["tools"],
        done.report["stats"]["tools"],
        "offline:\n{}\nlive:\n{}\nevents:\n{}",
        offline["stats"]["tools"],
        done.report["stats"]["tools"],
        std::fs::read_to_string(done.path("events.jsonl")).unwrap()
    );

    // Without fixture state, fixture assertions cannot be verified.
    let out = run_cli(&["report", &events, "--format", "json"]);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["assertions"][1]["verdict"], "INCONCLUSIVE");
    // The event-based max_tool_calls assertion still passes.
    assert_eq!(r["assertions"][3]["verdict"], "PASS");
    // Only the event-based assertions are decidable, and they pass, so the
    // overall verdict is INCONCLUSIVE rather than PASS.
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(r["verdict"], "INCONCLUSIVE");

    // Override with a passing scenario.
    let passing = write(
        done.dir.path(),
        "pass.yaml",
        &scenario(
            "    []",
            "    - {type: max_tool_calls, tool: create_resource, value: 5}",
        ),
    );
    let out = run_cli(&["report", &events, "--scenario", &passing]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("verdict: PASS"));

    // A truncated log is inconclusive, never PASS.
    let raw = std::fs::read_to_string(done.path("events.jsonl")).unwrap();
    let truncated: Vec<&str> = raw.lines().take(raw.lines().count() - 1).collect();
    let tpath = write(done.dir.path(), "truncated.jsonl", &truncated.join("\n"));
    let out = run_cli(&["report", &tpath, "--scenario", &passing]);
    assert_eq!(out.status.code(), Some(3));
}

#[test]
fn cli_init_validate_and_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.yaml").display().to_string();
    assert_eq!(run_cli(&["init", &path]).status.code(), Some(0));
    assert_eq!(
        run_cli(&["init", &path]).status.code(),
        Some(4),
        "refuses to overwrite"
    );
    assert_eq!(run_cli(&["validate", &path]).status.code(), Some(0));
    let scenarios = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scenarios");
    for entry in std::fs::read_dir(scenarios).unwrap() {
        let p = entry.unwrap().path().display().to_string();
        assert_eq!(run_cli(&["validate", &p]).status.code(), Some(0), "{p}");
    }
    let v = run_cli(&["version"]);
    assert!(String::from_utf8_lossy(&v.stdout).contains("chaosmcp 0.1.0"));
}

/// Acceptance criterion 12: the demo needs no keys, network or model.
#[test]
fn demo_runs_offline_and_detects_the_duplicate() {
    let out = run_cli(&["demo", "--json"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["as_expected"], true);
    let runs = v["runs"].as_array().unwrap();
    assert_eq!(runs[0]["strategy"], "naive-retry");
    assert_eq!(runs[0]["verdict"], "FAIL");
    assert_eq!(runs[0]["fixture"]["resources_named_demo_resource"], 2);
    assert_eq!(runs[1]["verdict"], "PASS");
    assert_eq!(runs[2]["verdict"], "PASS");
}
