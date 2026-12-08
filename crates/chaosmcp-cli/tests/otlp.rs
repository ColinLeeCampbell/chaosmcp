//! Acceptance criterion 9: OTLP export can be enabled. A minimal local HTTP
//! endpoint captures what the proxy exports; no collector is needed.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(feature = "otlp")]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use common::*;
use serde_json::json;

type Captured = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

fn capture_server() -> (String, Captured) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let captured: Captured = Arc::default();
    let sink = captured.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let sink = sink.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                loop {
                    let mut request_line = String::new();
                    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                        return;
                    }
                    let path = request_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_owned();
                    let mut len = 0usize;
                    loop {
                        let mut h = String::new();
                        reader.read_line(&mut h).unwrap();
                        let h = h.trim_end();
                        if h.is_empty() {
                            break;
                        }
                        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                            len = v.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; len];
                    reader.read_exact(&mut body).unwrap();
                    sink.lock().unwrap().push((path, body));
                    writer
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-protobuf\r\nContent-Length: 0\r\n\r\n")
                        .unwrap();
                }
            });
        }
    });
    (addr, captured)
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

#[tokio::test]
async fn traces_and_metrics_are_exported_over_otlp_http() {
    let (endpoint, captured) = capture_server();
    let yaml = scenario(
        "    - {name: te, match: {tool: health, occurrence: 1}, inject: {type: tool_error, phase: before_upstream}}",
        "    - {type: faults_injected, equals: 1}",
    );
    let exp = Experiment::fixture(Some(&yaml), &["--otlp-endpoint", &endpoint])
        .await
        .init()
        .await;
    exp.client.call_tool("health", json!({}), T).await.unwrap();
    exp.client.call_tool("health", json!({}), T).await.unwrap();
    let done = exp.finish().await;
    assert_eq!(done.exit_code, Some(0));

    let captured = captured.lock().unwrap();
    let traces: Vec<_> = captured.iter().filter(|(p, _)| p == "/v1/traces").collect();
    let metrics: Vec<_> = captured
        .iter()
        .filter(|(p, _)| p == "/v1/metrics")
        .collect();
    assert!(
        !traces.is_empty(),
        "no traces exported: {:?}",
        captured.iter().map(|c| &c.0).collect::<Vec<_>>()
    );
    assert!(!metrics.is_empty(), "no metrics exported");
    let all_traces: Vec<u8> = traces.iter().flat_map(|(_, b)| b.clone()).collect();
    for needle in [
        "chaosmcp experiment",
        "tools/call health",
        "chaosmcp.experiment.id",
        "mcp.method.name",
        "gen_ai.tool.name",
        "chaosmcp.fault.type",
        "tool_error",
    ] {
        assert!(contains(&all_traces, needle), "trace export lacks {needle}");
    }
    let all_metrics: Vec<u8> = metrics.iter().flat_map(|(_, b)| b.clone()).collect();
    for needle in [
        "chaosmcp.tool.calls",
        "chaosmcp.faults.injected",
        "chaosmcp.experiment.duration",
    ] {
        assert!(
            contains(&all_metrics, needle),
            "metric export lacks {needle}"
        );
    }
    // Experiment ids must never be metric labels.
    let exp_id = done.events[0]["experiment_id"].as_str().unwrap();
    assert!(!contains(&all_metrics, exp_id));
}
