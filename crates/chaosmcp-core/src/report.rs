//! Aggregation of experiment events into statistics and a final report.
//!
//! The same [`Stats`] aggregator is fed live by the proxy and offline by
//! `chaosmcp report`, so both paths produce identical reports from identical
//! events. Memory use is bounded by the number of distinct tools and methods
//! plus the number of requests still awaiting a response.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::BufRead;

use serde::{Deserialize, Serialize};

use crate::API_VERSION;
use crate::assertion::{AssertionResult, Evidence, Verdict, overall};
use crate::event::{DownstreamOutcome, Event, EventBody, UpstreamOutcome};
use crate::fixture::FixtureSnapshot;
use crate::scenario::Scenario;

/// Maximum number of internal error messages retained verbatim.
const MAX_RETAINED_ERRORS: usize = 32;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolStats {
    /// Requests received from the client.
    pub received: u64,
    /// Requests forwarded to the upstream.
    pub forwarded: u64,
    pub upstream_ok: u64,
    pub upstream_tool_error: u64,
    pub upstream_rpc_error: u64,
    pub delivered: u64,
    pub modified: u64,
    pub synthetic: u64,
    pub dropped: u64,
    pub cancelled: u64,
    pub faults_injected: u64,
    pub upstream_latency_ms_total: f64,
    pub upstream_latency_ms_max: f64,
}

impl ToolStats {
    /// Requests that never received any response.
    pub fn unanswered(&self) -> u64 {
        self.received
            .saturating_sub(self.delivered + self.modified + self.synthetic)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UpstreamExit {
    pub exit_code: Option<i32>,
    pub caused_by_fault: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Stats {
    pub experiment_id: Option<String>,
    pub chaosmcp_version: Option<String>,
    pub upstream_program: Option<String>,
    pub scenario: Option<Scenario>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub duration_ms: Option<f64>,
    pub finish_reason: Option<String>,
    pub pending_at_finish: u64,
    pub events: u64,
    pub faults_decided: u64,
    pub faults_injected: u64,
    pub faults_not_applicable: u64,
    pub faults_suppressed: u64,
    pub faults_by_type: BTreeMap<String, u64>,
    pub faults_by_rule: BTreeMap<String, u64>,
    /// `tools/call` statistics keyed by tool name.
    pub tools: BTreeMap<String, ToolStats>,
    /// Statistics for every other request method.
    pub methods: BTreeMap<String, ToolStats>,
    pub notifications: BTreeMap<String, u64>,
    pub passthrough: BTreeMap<String, u64>,
    pub pending_expired: u64,
    pub limits_reached: Vec<String>,
    pub upstream_exit: Option<UpstreamExit>,
    pub internal_errors: u64,
    pub internal_error_messages: Vec<String>,
    /// Problems with the event stream itself (gaps, unparseable lines).
    pub stream_errors: Vec<String>,
    #[serde(skip)]
    last_seq: Option<u64>,
    #[serde(skip)]
    open: HashMap<u64, (bool, String)>,
}

/// Limits whose occurrence means the experiment's evidence is incomplete.
pub const CONTAMINATING_LIMITS: &[&str] = &["max_pending_requests", "event_recording_failed"];

impl Stats {
    pub fn tool(&self, name: &str) -> ToolStats {
        self.tools.get(name).cloned().unwrap_or_default()
    }

    fn entry(&mut self, method: &str, tool: Option<&str>) -> &mut ToolStats {
        match tool {
            Some(t) => self.tools.entry(t.to_owned()).or_default(),
            None => self.methods.entry(method.to_owned()).or_default(),
        }
    }

    fn entry_for(&mut self, correlation_id: u64) -> Option<&mut ToolStats> {
        let (is_tool, key) = self.open.get(&correlation_id)?.clone();
        Some(if is_tool {
            self.tools.entry(key).or_default()
        } else {
            self.methods.entry(key).or_default()
        })
    }

    pub fn ingest(&mut self, event: &Event) {
        self.events += 1;
        if let Some(last) = self.last_seq
            && event.seq != last + 1
            && self.stream_errors.len() < MAX_RETAINED_ERRORS
        {
            self.stream_errors
                .push(format!("sequence gap: {} followed {}", event.seq, last));
        }
        self.last_seq = Some(event.seq);
        if self.experiment_id.is_none() {
            self.experiment_id = Some(event.experiment_id.clone());
        }
        match &event.body {
            EventBody::ExperimentStarted {
                chaosmcp_version,
                upstream_program,
                scenario,
                ..
            } => {
                self.started_at = Some(event.ts.clone());
                self.chaosmcp_version = Some(chaosmcp_version.clone());
                self.upstream_program = Some(upstream_program.clone());
                self.scenario = scenario.clone();
            }
            EventBody::RequestReceived {
                correlation_id,
                method,
                tool,
                ..
            } => {
                self.entry(method, tool.as_deref()).received += 1;
                let key = match tool {
                    Some(t) => (true, t.clone()),
                    None => (false, method.clone()),
                };
                self.open.insert(*correlation_id, key);
            }
            EventBody::FaultDecided { .. } => self.faults_decided += 1,
            EventBody::FaultSuppressed { .. } => self.faults_suppressed += 1,
            EventBody::FaultApplied {
                correlation_id,
                rule,
                fault_type,
                injected,
                ..
            } => {
                if *injected {
                    self.faults_injected += 1;
                    *self.faults_by_type.entry(fault_type.clone()).or_default() += 1;
                    *self.faults_by_rule.entry(rule.clone()).or_default() += 1;
                    if let Some(s) = self.entry_for(*correlation_id) {
                        s.faults_injected += 1;
                    }
                } else {
                    self.faults_not_applicable += 1;
                }
            }
            EventBody::UpstreamForwarded { correlation_id } => {
                if let Some(s) = self.entry_for(*correlation_id) {
                    s.forwarded += 1;
                }
            }
            EventBody::UpstreamResponse {
                method,
                tool,
                outcome,
                duration_ms,
                ..
            } => {
                let s = self.entry(method, tool.as_deref());
                match outcome {
                    UpstreamOutcome::Ok => s.upstream_ok += 1,
                    UpstreamOutcome::ToolError => s.upstream_tool_error += 1,
                    UpstreamOutcome::RpcError => s.upstream_rpc_error += 1,
                }
                s.upstream_latency_ms_total += duration_ms;
                s.upstream_latency_ms_max = s.upstream_latency_ms_max.max(*duration_ms);
            }
            EventBody::DownstreamResponse {
                correlation_id,
                method,
                tool,
                outcome,
                ..
            } => {
                let s = self.entry(method, tool.as_deref());
                match outcome {
                    DownstreamOutcome::Delivered => s.delivered += 1,
                    DownstreamOutcome::Modified => s.modified += 1,
                    DownstreamOutcome::Synthetic => s.synthetic += 1,
                    DownstreamOutcome::Dropped => s.dropped += 1,
                }
                self.open.remove(correlation_id);
            }
            EventBody::Cancelled { correlation_id, .. } => {
                if let Some(c) = correlation_id
                    && let Some(s) = self.entry_for(*c)
                {
                    s.cancelled += 1;
                }
            }
            EventBody::Notification { method, .. } => {
                *self.notifications.entry(method.clone()).or_default() += 1;
            }
            EventBody::Passthrough { kind, .. } => {
                *self.passthrough.entry(kind.clone()).or_default() += 1;
            }
            EventBody::PendingExpired { correlation_id, .. } => {
                self.pending_expired += 1;
                self.open.remove(correlation_id);
            }
            EventBody::LimitReached { limit, .. } => {
                if !self.limits_reached.contains(limit) {
                    self.limits_reached.push(limit.clone());
                }
            }
            EventBody::UpstreamExited {
                exit_code,
                caused_by_fault,
            } => {
                self.upstream_exit = Some(UpstreamExit {
                    exit_code: *exit_code,
                    caused_by_fault: *caused_by_fault,
                });
            }
            EventBody::InternalError { message } => {
                self.internal_errors += 1;
                if self.internal_error_messages.len() < MAX_RETAINED_ERRORS {
                    self.internal_error_messages.push(message.clone());
                }
            }
            EventBody::ExperimentFinished {
                duration_ms,
                reason,
                pending_requests,
            } => {
                self.finished_at = Some(event.ts.clone());
                self.duration_ms = Some(*duration_ms);
                self.finish_reason = Some(reason.clone());
                self.pending_at_finish = *pending_requests;
            }
        }
    }

    /// Reasons the evidence is incomplete or contaminated. Empty means
    /// complete.
    pub fn incomplete_reasons(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.started_at.is_none() {
            out.push("no experiment_started event".into());
        }
        if self.finished_at.is_none() {
            out.push("no experiment_finished event (proxy terminated abnormally?)".into());
        }
        if self.internal_errors > 0 {
            out.push(format!("{} internal proxy error(s)", self.internal_errors));
        }
        for l in &self.limits_reached {
            if CONTAMINATING_LIMITS.contains(&l.as_str()) {
                out.push(format!("limit reached: {l}"));
            }
        }
        out.extend(self.stream_errors.iter().cloned());
        out
    }

    /// Read a JSONL event file. Unparseable lines are recorded as stream
    /// errors (making the report inconclusive) rather than aborting.
    pub fn from_jsonl(reader: impl BufRead) -> std::io::Result<Self> {
        let mut stats = Self::default();
        for (i, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Event>(&line) {
                Ok(ev) => stats.ingest(&ev),
                Err(e) => {
                    if stats.stream_errors.len() < MAX_RETAINED_ERRORS {
                        stats
                            .stream_errors
                            .push(format!("line {}: unparseable event: {e}", i + 1));
                    }
                }
            }
        }
        Ok(stats)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FixtureSummary {
    pub source: String,
    pub observed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executions: Option<BTreeMap<String, u64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Report {
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    pub kind: String,
    pub verdict: Verdict,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incomplete_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario_name: Option<String>,
    pub seed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixture: Option<FixtureSummary>,
    pub assertions: Vec<AssertionResult>,
    pub stats: Stats,
}

/// Build a report. `scenario` overrides the scenario embedded in the events.
pub fn build_report(
    stats: Stats,
    scenario: Option<&Scenario>,
    fixture_path: Option<&std::path::Path>,
) -> Report {
    let scenario = scenario.cloned().or_else(|| stats.scenario.clone());
    let (fixture_result, fixture_summary) = match fixture_path {
        None => (Err("no fixture state path was provided".to_owned()), None),
        Some(p) => match FixtureSnapshot::load(p) {
            Ok(s) => {
                let summary = FixtureSummary {
                    source: p.display().to_string(),
                    observed: true,
                    error: None,
                    resources: Some(s.resource_count(None)),
                    executions: Some(s.executions.clone()),
                };
                (Ok(s), Some(summary))
            }
            Err(e) => {
                let summary = FixtureSummary {
                    source: p.display().to_string(),
                    observed: false,
                    error: Some(e.to_string()),
                    resources: None,
                    executions: None,
                };
                (Err(e.to_string()), Some(summary))
            }
        },
    };
    let incomplete_reasons = stats.incomplete_reasons();
    let complete = incomplete_reasons.is_empty();
    let evidence = Evidence {
        stats: &stats,
        complete,
        fixture: fixture_result.as_ref().map_err(Clone::clone),
    };
    let assertions: Vec<_> = scenario
        .as_ref()
        .map(|s| {
            s.spec
                .assertions
                .iter()
                .enumerate()
                .map(|(i, a)| a.evaluate(i, &evidence))
                .collect()
        })
        .unwrap_or_default();
    let verdict = overall(&assertions, complete);
    let mut incomplete_reasons = incomplete_reasons;
    if assertions.is_empty() {
        incomplete_reasons.push("the scenario declares no assertions".into());
    }
    Report {
        api_version: API_VERSION.into(),
        kind: "Report".into(),
        verdict,
        complete,
        incomplete_reasons,
        scenario_name: scenario.as_ref().map(|s| s.metadata.name.clone()),
        seed: scenario.as_ref().map(|s| s.spec.seed).unwrap_or(0),
        fixture: fixture_summary,
        assertions,
        stats,
    }
}

/// Human-readable summary for terminals.
pub fn render_text(r: &Report) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "ChaosMCP report — scenario: {} (seed {})",
        r.scenario_name.as_deref().unwrap_or("<none>"),
        r.seed
    );
    if let Some(id) = &r.stats.experiment_id {
        let _ = writeln!(s, "experiment: {id}");
    }
    if let Some(d) = r.stats.duration_ms {
        let _ = writeln!(s, "duration:   {d:.0} ms");
    }
    let _ = writeln!(
        s,
        "faults:     {} injected, {} not applicable, {} suppressed by limits",
        r.stats.faults_injected, r.stats.faults_not_applicable, r.stats.faults_suppressed
    );
    if !r.stats.tools.is_empty() {
        let _ = writeln!(
            s,
            "\n{:<20} {:>8} {:>9} {:>8} {:>9} {:>8} {:>9} {:>8}",
            "tool", "called", "forwarded", "up_ok", "up_error", "dlvrd", "synthetic", "dropped"
        );
        for (name, t) in &r.stats.tools {
            let _ = writeln!(
                s,
                "{:<20} {:>8} {:>9} {:>8} {:>9} {:>8} {:>9} {:>8}",
                name,
                t.received,
                t.forwarded,
                t.upstream_ok,
                t.upstream_tool_error + t.upstream_rpc_error,
                t.delivered + t.modified,
                t.synthetic,
                t.dropped
            );
        }
    }
    if let Some(f) = &r.fixture {
        let _ = writeln!(
            s,
            "\nfixture state: {} ({})",
            f.source,
            if f.observed {
                "observed"
            } else {
                "UNAVAILABLE"
            }
        );
    }
    if !r.assertions.is_empty() {
        let _ = writeln!(s, "\nassertions:");
        for a in &r.assertions {
            let observed = a
                .observed
                .as_ref()
                .map(|o| format!(" (observed {o})"))
                .unwrap_or_default();
            let _ = writeln!(
                s,
                "  [{:<12}] {}{observed}{}",
                a.verdict.as_str(),
                a.description,
                a.reason
                    .as_ref()
                    .map(|r| format!(" — {r}"))
                    .unwrap_or_default()
            );
        }
    }
    for reason in &r.incomplete_reasons {
        let _ = writeln!(s, "note: {reason}");
    }
    let _ = writeln!(s, "\nverdict: {}", r.verdict.as_str());
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::now_rfc3339;
    use serde_json::json;

    fn ev(seq: u64, body: EventBody) -> Event {
        Event {
            seq,
            ts: now_rfc3339(),
            experiment_id: "exp".into(),
            body,
        }
    }

    #[test]
    fn aggregates_upstream_and_downstream_separately() {
        let mut s = Stats::default();
        let events = [
            EventBody::ExperimentStarted {
                chaosmcp_version: "0".into(),
                transport: "stdio".into(),
                upstream_program: "srv".into(),
                scenario: None,
                payload_capture: false,
            },
            EventBody::RequestReceived {
                correlation_id: 1,
                rpc_id: json!(1),
                method: "tools/call".into(),
                tool: Some("create_resource".into()),
                params: None,
            },
            EventBody::UpstreamForwarded { correlation_id: 1 },
            EventBody::UpstreamResponse {
                correlation_id: 1,
                method: "tools/call".into(),
                tool: Some("create_resource".into()),
                outcome: UpstreamOutcome::Ok,
                error_code: None,
                duration_ms: 2.0,
                result: None,
            },
            EventBody::FaultApplied {
                correlation_id: 1,
                rule: "r".into(),
                fault_type: "drop_response".into(),
                phase: "after_upstream".into(),
                injected: true,
                method: None,
                tool: None,
            },
            EventBody::DownstreamResponse {
                correlation_id: 1,
                method: "tools/call".into(),
                tool: Some("create_resource".into()),
                outcome: DownstreamOutcome::Dropped,
                duration_ms: 2.0,
            },
            EventBody::ExperimentFinished {
                duration_ms: 10.0,
                reason: "client_closed".into(),
                pending_requests: 0,
            },
        ];
        for (i, b) in events.into_iter().enumerate() {
            s.ingest(&ev(i as u64 + 1, b));
        }
        let t = s.tool("create_resource");
        assert_eq!(
            (t.received, t.forwarded, t.upstream_ok, t.dropped),
            (1, 1, 1, 1)
        );
        assert_eq!(t.faults_injected, 1);
        assert_eq!(t.unanswered(), 1);
        assert!(s.incomplete_reasons().is_empty());
        let r = build_report(s, None, None);
        assert_eq!(r.verdict, Verdict::Inconclusive, "no assertions");
        assert!(render_text(&r).contains("create_resource"));
    }

    #[test]
    fn sequence_gaps_and_garbage_make_the_log_incomplete() {
        let lines = format!(
            "{}\nnot json\n{}\n",
            serde_json::to_string(&ev(1, EventBody::UpstreamForwarded { correlation_id: 1 }))
                .unwrap(),
            serde_json::to_string(&ev(3, EventBody::UpstreamForwarded { correlation_id: 1 }))
                .unwrap(),
        );
        let s = Stats::from_jsonl(lines.as_bytes()).unwrap();
        assert_eq!(s.stream_errors.len(), 2, "{:?}", s.stream_errors);
    }
}

#[cfg(test)]
mod roundtrip_tests {
    use super::*;
    use crate::event::now_rfc3339;

    /// The offline report must equal the live one, which requires floats to
    /// survive a JSON round trip exactly (serde_json `float_roundtrip`).
    #[test]
    fn stats_survive_a_jsonl_round_trip() {
        let mut live = Stats::default();
        let mut lines = String::new();
        let mut x = 0.123_456_789_f64;
        for seq in 1..=500u64 {
            x = (x * 7.919 + 0.3711).fract() * 1000.0;
            let e = Event {
                seq,
                ts: now_rfc3339(),
                experiment_id: "e".into(),
                body: EventBody::UpstreamResponse {
                    correlation_id: seq,
                    method: "tools/call".into(),
                    tool: Some("t".into()),
                    outcome: UpstreamOutcome::Ok,
                    error_code: None,
                    duration_ms: x,
                    result: None,
                },
            };
            live.ingest(&e);
            lines.push_str(&serde_json::to_string(&e).unwrap());
            lines.push('\n');
        }
        let offline = Stats::from_jsonl(lines.as_bytes()).unwrap();
        assert_eq!(
            serde_json::to_value(&live.tools).unwrap(),
            serde_json::to_value(&offline.tools).unwrap()
        );
    }
}
