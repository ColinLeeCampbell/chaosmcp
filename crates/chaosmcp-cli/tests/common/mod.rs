//! Shared helpers for end-to-end tests. Every test drives the real
//! `chaosmcp` binary; none needs network access, API keys or an LLM.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use chaosmcp_core::fixture::FixtureSnapshot;
use chaosmcp_test_server::client::StdioClient;
use serde_json::Value;

pub const T: Duration = Duration::from_secs(10);

pub fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_chaosmcp"))
}

pub fn scenario(rules: &str, assertions: &str) -> String {
    format!(
        "apiVersion: chaosmcp.io/v1alpha1\nkind: Scenario\nmetadata: {{name: test}}\nspec:\n  seed: 42\n  rules:\n{rules}\n  assertions:\n{assertions}\n"
    )
}

pub struct Experiment {
    pub dir: tempfile::TempDir,
    pub client: StdioClient,
}

pub struct Finished {
    pub dir: tempfile::TempDir,
    pub exit_code: Option<i32>,
    pub report: Value,
    pub events: Vec<Value>,
}

impl Finished {
    pub fn fixture(&self) -> FixtureSnapshot {
        FixtureSnapshot::load(&self.dir.path().join("state.json")).unwrap()
    }
    pub fn events_of(&self, kind: &str) -> Vec<&Value> {
        self.events.iter().filter(|e| e["event"] == kind).collect()
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

impl Experiment {
    /// Start `chaosmcp proxy stdio` in front of the built-in fixture server.
    pub async fn fixture(scenario_yaml: Option<&str>, extra: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.json");
        let upstream = vec![
            exe().display().to_string(),
            "fixture-server".into(),
            "--state-file".into(),
            state.display().to_string(),
        ];
        Self::start(dir, scenario_yaml, extra, &upstream).await
    }

    pub async fn start(
        dir: tempfile::TempDir,
        scenario_yaml: Option<&str>,
        extra: &[&str],
        upstream: &[String],
    ) -> Self {
        let p = |n: &str| dir.path().join(n).display().to_string();
        let mut args: Vec<String> = vec![
            "proxy".into(),
            "stdio".into(),
            "--events".into(),
            p("events.jsonl"),
            "--report".into(),
            p("report.json"),
            "--fixture-state".into(),
            p("state.json"),
            "--shutdown-grace-ms".into(),
            "2000".into(),
        ];
        if let Some(yaml) = scenario_yaml {
            std::fs::write(dir.path().join("scenario.yaml"), yaml).unwrap();
            args.push("--scenario".into());
            args.push(p("scenario.yaml"));
        }
        args.extend(extra.iter().map(|s| s.to_string()));
        args.push("--".into());
        args.extend(upstream.iter().cloned());
        let client = StdioClient::spawn(&exe(), &args).await.unwrap();
        Self { dir, client }
    }

    pub async fn init(self) -> Self {
        self.client.initialize(T).await.unwrap();
        self
    }

    pub async fn finish(self) -> Finished {
        let status = self.client.close(Duration::from_secs(20)).await.unwrap();
        read_results(self.dir, status.code())
    }
}

pub fn read_results(dir: tempfile::TempDir, exit_code: Option<i32>) -> Finished {
    let report = std::fs::read(dir.path().join("report.json"))
        .map(|b| serde_json::from_slice(&b).unwrap())
        .unwrap_or(Value::Null);
    let events = std::fs::read_to_string(dir.path().join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    Finished {
        dir,
        exit_code,
        report,
        events,
    }
}

pub fn run_cli(args: &[&str]) -> std::process::Output {
    std::process::Command::new(exe())
        .args(args)
        .output()
        .unwrap()
}

pub fn write(dir: &Path, name: &str, contents: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, contents).unwrap();
    p.display().to_string()
}
