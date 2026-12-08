//! `chaosmcp demo`: a self-contained lost-write experiment.
//!
//! For each client recovery strategy, ChaosMCP proxies its own fixture
//! server, drops the response to the first successful `create_resource`, and
//! lets a scripted client recover. The fixture state is then read directly
//! from disk to see what really happened.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use chaosmcp_core::assertion::Verdict;
use chaosmcp_core::fixture::FixtureSnapshot;
use chaosmcp_core::report::Report;
use chaosmcp_test_server::client::{RetryStrategy, StdioClient, create_with_retries};
use serde_json::json;

use crate::exit;

const RESOURCE: &str = "demo-resource";
const CLIENT_TIMEOUT: Duration = Duration::from_millis(1000);

pub struct DemoRun {
    pub strategy: RetryStrategy,
    pub attempts: u32,
    pub received_success: bool,
    pub believes_created: bool,
    pub upstream_executions: u64,
    pub resources: u64,
    pub report: Report,
}

pub async fn run_one(
    exe: &Path,
    dir: &Path,
    scenario_text: &str,
    strategy: RetryStrategy,
) -> anyhow::Result<DemoRun> {
    let dir = dir.join(strategy.as_str());
    std::fs::create_dir_all(&dir)?;
    let scenario = dir.join("scenario.yaml");
    std::fs::write(&scenario, scenario_text)?;
    let state = dir.join("fixture-state.json");
    let events = dir.join("events.jsonl");
    let report_path = dir.join("report.json");
    let s = |p: &Path| p.display().to_string();
    let args = vec![
        "proxy".into(),
        "stdio".into(),
        "--scenario".into(),
        s(&scenario),
        "--events".into(),
        s(&events),
        "--report".into(),
        s(&report_path),
        "--fixture-state".into(),
        s(&state),
        "--".into(),
        s(exe),
        "fixture-server".into(),
        "--state-file".into(),
        s(&state),
    ];
    let client = StdioClient::spawn(exe, &args).await?;
    client.initialize(Duration::from_secs(10)).await?;
    let attempt = create_with_retries(&client, strategy, RESOURCE, CLIENT_TIMEOUT, 3).await?;
    let status = client.close(Duration::from_secs(15)).await?;
    anyhow::ensure!(status.success(), "proxy exited with {status}");

    let report: Report = serde_json::from_slice(
        &std::fs::read(&report_path)
            .with_context(|| format!("reading {}", report_path.display()))?,
    )?;
    let snap = FixtureSnapshot::load(&state)?;
    Ok(DemoRun {
        strategy,
        attempts: attempt.attempts,
        received_success: attempt.received_success,
        believes_created: attempt.believes_created,
        upstream_executions: snap.executions.get("create_resource").copied().unwrap_or(0),
        resources: snap.resource_count(Some(RESOURCE)),
        report,
    })
}

#[allow(clippy::print_stdout)]
pub async fn run(keep: bool, json_out: bool, scenario_text: &str) -> anyhow::Result<u8> {
    let exe = std::env::current_exe().context("locating the chaosmcp executable")?;
    let tmp = tempfile::Builder::new()
        .prefix("chaosmcp-demo-")
        .tempdir()?;
    let dir = tmp.path().to_path_buf();

    let strategies = [
        (RetryStrategy::Naive, Verdict::Fail),
        (RetryStrategy::IdempotencyKey, Verdict::Pass),
        (RetryStrategy::VerifyBeforeRetry, Verdict::Pass),
    ];
    if !json_out {
        println!("ChaosMCP demo: lost write response");
        println!(
            "  fault: the response to the 1st create_resource is dropped AFTER the fixture executed it"
        );
        println!(
            "  each client times out after {} ms and recovers in its own way\n",
            CLIENT_TIMEOUT.as_millis()
        );
    }
    let mut runs = Vec::new();
    for (strategy, _) in strategies {
        runs.push(run_one(&exe, &dir, scenario_text, strategy).await?);
    }
    let as_expected = runs
        .iter()
        .zip(strategies)
        .all(|(r, (_, expected))| r.report.verdict == expected);

    if json_out {
        let out: Vec<_> = runs
            .iter()
            .map(|r| {
                json!({
                    "strategy": r.strategy.as_str(),
                    "client": {
                        "attempts": r.attempts,
                        "received_success_response": r.received_success,
                        "believes_resource_created": r.believes_created,
                    },
                    "fixture": {
                        "create_resource_executions": r.upstream_executions,
                        "resources_named_demo_resource": r.resources,
                    },
                    "verdict": r.report.verdict,
                    "assertions": r.report.assertions,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "runs": out,
                "as_expected": as_expected,
                "work_dir": keep.then(|| dir.display().to_string()),
            }))?
        );
    } else {
        println!(
            "{:<20} {:>8} {:>17} {:>16} {:>17} {:>15}  verdict",
            "client strategy",
            "attempts",
            "got success resp",
            "believes created",
            "upstream executed",
            "resources exist",
        );
        for r in &runs {
            println!(
                "{:<20} {:>8} {:>17} {:>16} {:>17} {:>15}  {}",
                r.strategy.as_str(),
                r.attempts,
                r.received_success,
                r.believes_created,
                r.upstream_executions,
                r.resources,
                r.report.verdict.as_str()
            );
        }
        println!();
        for r in &runs {
            for a in r
                .report
                .assertions
                .iter()
                .filter(|a| a.verdict != Verdict::Pass)
            {
                let observed = a
                    .observed
                    .as_ref()
                    .map(|o| format!(" (observed {o})"))
                    .unwrap_or_default();
                println!(
                    "  {} → {}: {}{observed}",
                    r.strategy.as_str(),
                    a.verdict.as_str(),
                    a.description
                );
            }
        }
        println!();
        println!(
            "'upstream executed' and 'resources exist' come from the fixture's own state file,"
        );
        println!("read directly from disk, not from anything the client was told.");
        if keep {
            println!(
                "\nartifacts (events.jsonl, report.json, fixture-state.json): {}",
                dir.display()
            );
        }
        println!(
            "\ndemo {}",
            if as_expected {
                "behaved as expected: the duplicate write was detected and the safe strategies passed"
            } else {
                "did NOT behave as expected"
            }
        );
    }
    if keep {
        let _ = tmp.keep();
    }
    Ok(if as_expected {
        exit::SUCCESS
    } else {
        exit::ASSERTION_FAILED
    })
}
