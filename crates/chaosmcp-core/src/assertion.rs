//! Deterministic assertions over recorded events and independently observed
//! fixture state.
//!
//! Each assertion yields PASS, FAIL or INCONCLUSIVE. INCONCLUSIVE is returned
//! whenever the evidence needed is unavailable — for example a fixture
//! assertion with no fixture state, or an upper-bound check on an experiment
//! that did not finish cleanly and has not yet exceeded the bound. ChaosMCP
//! never guesses.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::fixture::FixtureSnapshot;
use crate::report::Stats;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Verdict {
    Pass,
    Inconclusive,
    Fail,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Inconclusive => "INCONCLUSIVE",
            Verdict::Fail => "FAIL",
        }
    }
}

/// Where the evidence for an assertion comes from.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    /// Messages observed by the proxy.
    ProxyEvents,
    /// State read directly from the fixture, bypassing the proxy.
    FixtureState,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AssertionSpec {
    /// Requests for `tool` received from the client must not exceed `value`.
    MaxToolCalls { tool: String, value: u64 },
    /// Requests for `tool` received from the client.
    ToolCalls {
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equals: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u64>,
    },
    /// Requests for `tool` the proxy forwarded to the upstream.
    UpstreamForwards {
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equals: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u64>,
    },
    /// Experiment wall-clock duration must not exceed `value` milliseconds.
    MaxDurationMs { value: u64 },
    /// Faults actually injected.
    FaultsInjected {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equals: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u64>,
    },
    /// Times the fixture actually executed `tool`.
    FixtureExecutions {
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equals: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u64>,
    },
    /// Number of fixture resources (with the given name, if set).
    FixtureResourceCount {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resource: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equals: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u64>,
    },
    /// Final value of a fixture counter (a missing counter is 0).
    FixtureCounter {
        counter: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equals: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<i64>,
    },
    /// A named resource exists (or not) and optionally has a given value.
    FixtureResource {
        resource: String,
        #[serde(default = "default_true")]
        exists: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
    },
    /// No two fixture resources share a name.
    NoDuplicateResources {},
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AssertionResult {
    pub index: usize,
    #[serde(rename = "type")]
    pub kind: String,
    pub description: String,
    pub source: EvidenceSource,
    pub verdict: Verdict,
    pub expected: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Evidence available to assertions.
pub struct Evidence<'a> {
    pub stats: &'a Stats,
    /// Whether the event log shows a cleanly finished, uncontaminated
    /// experiment. Upper bounds can still FAIL on incomplete evidence; nothing
    /// else can PASS.
    pub complete: bool,
    pub fixture: Result<&'a FixtureSnapshot, String>,
}

impl AssertionSpec {
    pub fn type_name(&self) -> &'static str {
        match self {
            AssertionSpec::MaxToolCalls { .. } => "max_tool_calls",
            AssertionSpec::ToolCalls { .. } => "tool_calls",
            AssertionSpec::UpstreamForwards { .. } => "upstream_forwards",
            AssertionSpec::MaxDurationMs { .. } => "max_duration_ms",
            AssertionSpec::FaultsInjected { .. } => "faults_injected",
            AssertionSpec::FixtureExecutions { .. } => "fixture_executions",
            AssertionSpec::FixtureResourceCount { .. } => "fixture_resource_count",
            AssertionSpec::FixtureCounter { .. } => "fixture_counter",
            AssertionSpec::FixtureResource { .. } => "fixture_resource",
            AssertionSpec::NoDuplicateResources {} => "no_duplicate_resources",
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        fn need<T>(equals: &Option<T>, min: &Option<T>, max: &Option<T>) -> Result<(), String>
        where
            T: PartialOrd + Copy,
        {
            if equals.is_none() && min.is_none() && max.is_none() {
                return Err("set at least one of equals, min or max".into());
            }
            if equals.is_some() && (min.is_some() || max.is_some()) {
                return Err("equals cannot be combined with min or max".into());
            }
            if let (Some(lo), Some(hi)) = (min, max)
                && lo > hi
            {
                return Err("min must not exceed max".into());
            }
            Ok(())
        }
        match self {
            AssertionSpec::ToolCalls {
                equals, min, max, ..
            }
            | AssertionSpec::UpstreamForwards {
                equals, min, max, ..
            }
            | AssertionSpec::FaultsInjected { equals, min, max }
            | AssertionSpec::FixtureExecutions {
                equals, min, max, ..
            }
            | AssertionSpec::FixtureResourceCount {
                equals, min, max, ..
            } => need(equals, min, max),
            AssertionSpec::FixtureCounter {
                equals, min, max, ..
            } => need(equals, min, max),
            AssertionSpec::FixtureResource {
                exists: false,
                value: Some(_),
                ..
            } => Err("value cannot be checked when exists is false".into()),
            _ => Ok(()),
        }
    }

    pub fn evaluate(&self, index: usize, ev: &Evidence<'_>) -> AssertionResult {
        let mut r = AssertionResult {
            index,
            kind: self.type_name().into(),
            description: String::new(),
            source: EvidenceSource::ProxyEvents,
            verdict: Verdict::Inconclusive,
            expected: Value::Null,
            observed: None,
            reason: None,
        };
        match self {
            AssertionSpec::MaxToolCalls { tool, value } => {
                r.description = format!("client sent at most {value} calls to '{tool}'");
                let n = ev.stats.tool(tool).received;
                event_count(&mut r, n, None, None, Some(*value), ev.complete);
            }
            AssertionSpec::ToolCalls {
                tool,
                equals,
                min,
                max,
            } => {
                r.description = format!("client calls to '{tool}' {}", bounds(equals, min, max));
                let n = ev.stats.tool(tool).received;
                event_count(&mut r, n, *equals, *min, *max, ev.complete);
            }
            AssertionSpec::UpstreamForwards {
                tool,
                equals,
                min,
                max,
            } => {
                r.description = format!(
                    "proxy forwarded '{tool}' to upstream {}",
                    bounds(equals, min, max)
                );
                let n = ev.stats.tool(tool).forwarded;
                event_count(&mut r, n, *equals, *min, *max, ev.complete);
            }
            AssertionSpec::FaultsInjected { equals, min, max } => {
                r.description = format!("faults injected {}", bounds(equals, min, max));
                let n = ev.stats.faults_injected;
                event_count(&mut r, n, *equals, *min, *max, ev.complete);
            }
            AssertionSpec::MaxDurationMs { value } => {
                r.description = format!("experiment finished within {value} ms");
                r.expected = json!({ "max": value });
                match ev.stats.duration_ms {
                    Some(d) => {
                        r.observed = Some(json!(d));
                        r.verdict = if d <= *value as f64 {
                            Verdict::Pass
                        } else {
                            Verdict::Fail
                        };
                    }
                    None => r.reason = Some("experiment did not record a finish event".into()),
                }
            }
            AssertionSpec::FixtureExecutions {
                tool,
                equals,
                min,
                max,
            } => {
                r.description = format!("fixture executed '{tool}' {}", bounds(equals, min, max));
                fixture(&mut r, ev, |s| {
                    let n = s.executions.get(tool).copied().unwrap_or(0);
                    compare(n, *equals, *min, *max)
                });
            }
            AssertionSpec::FixtureResourceCount {
                resource,
                equals,
                min,
                max,
            } => {
                let which = resource
                    .as_deref()
                    .map(|n| format!("named '{n}'"))
                    .unwrap_or_else(|| "in total".into());
                r.description = format!(
                    "fixture holds {} resources {which}",
                    bounds(equals, min, max)
                );
                fixture(&mut r, ev, |s| {
                    compare(s.resource_count(resource.as_deref()), *equals, *min, *max)
                });
            }
            AssertionSpec::FixtureCounter {
                counter,
                equals,
                min,
                max,
            } => {
                r.description = format!(
                    "fixture counter '{counter}' is {}",
                    bounds(equals, min, max)
                );
                fixture(&mut r, ev, |s| {
                    compare(
                        s.counters.get(counter).copied().unwrap_or(0),
                        *equals,
                        *min,
                        *max,
                    )
                });
            }
            AssertionSpec::FixtureResource {
                resource,
                exists,
                value,
            } => {
                r.description = match (exists, value) {
                    (false, _) => format!("fixture has no resource named '{resource}'"),
                    (true, None) => format!("fixture has a resource named '{resource}'"),
                    (true, Some(v)) => format!("fixture resource '{resource}' has value {v}"),
                };
                fixture(&mut r, ev, |s| {
                    let found: Vec<_> =
                        s.resources.iter().filter(|x| &x.name == resource).collect();
                    let expected = json!({ "exists": exists, "value": value });
                    let observed = json!({
                        "count": found.len(),
                        "values": found.iter().map(|x| &x.value).collect::<Vec<_>>(),
                    });
                    let ok = match (exists, value) {
                        (false, _) => found.is_empty(),
                        (true, None) => !found.is_empty(),
                        (true, Some(v)) => found.len() == 1 && &found[0].value == v,
                    };
                    (ok, expected, observed)
                });
            }
            AssertionSpec::NoDuplicateResources {} => {
                r.description = "no two fixture resources share a name".into();
                fixture(&mut r, ev, |s| {
                    let dups = s.duplicate_names();
                    (
                        dups.is_empty(),
                        json!({ "duplicates": [] }),
                        json!({ "duplicates": dups }),
                    )
                });
            }
        }
        r
    }
}

fn bounds<T: std::fmt::Display>(equals: &Option<T>, min: &Option<T>, max: &Option<T>) -> String {
    match (equals, min, max) {
        (Some(e), _, _) => format!("== {e}"),
        (None, Some(lo), Some(hi)) => format!("in [{lo}, {hi}]"),
        (None, Some(lo), None) => format!(">= {lo}"),
        (None, None, Some(hi)) => format!("<= {hi}"),
        (None, None, None) => "(unbounded)".into(),
    }
}

fn expected_json<T: Serialize>(equals: Option<T>, min: Option<T>, max: Option<T>) -> Value {
    let mut m = serde_json::Map::new();
    if let Some(e) = equals {
        m.insert("equals".into(), json!(e));
    }
    if let Some(v) = min {
        m.insert("min".into(), json!(v));
    }
    if let Some(v) = max {
        m.insert("max".into(), json!(v));
    }
    Value::Object(m)
}

fn compare<T: PartialOrd + Copy + Serialize>(
    n: T,
    equals: Option<T>,
    min: Option<T>,
    max: Option<T>,
) -> (bool, Value, Value) {
    let ok = equals.is_none_or(|e| n == e)
        && min.is_none_or(|lo| n >= lo)
        && max.is_none_or(|hi| n <= hi);
    (ok, expected_json(equals, min, max), json!(n))
}

/// Event counts only ever grow, so an exceeded upper bound is a definitive
/// FAIL even on incomplete evidence; anything else needs a complete log.
fn event_count(
    r: &mut AssertionResult,
    n: u64,
    equals: Option<u64>,
    min: Option<u64>,
    max: Option<u64>,
    complete: bool,
) {
    let (ok, expected, observed) = compare(n, equals, min, max);
    r.expected = expected;
    r.observed = Some(observed);
    let upper = equals.or(max);
    r.verdict = if upper.is_some_and(|u| n > u) {
        Verdict::Fail
    } else if !complete {
        r.reason = Some("experiment did not finish cleanly; the count may be incomplete".into());
        Verdict::Inconclusive
    } else if ok {
        Verdict::Pass
    } else {
        Verdict::Fail
    };
}

fn fixture(
    r: &mut AssertionResult,
    ev: &Evidence<'_>,
    check: impl FnOnce(&FixtureSnapshot) -> (bool, Value, Value),
) {
    r.source = EvidenceSource::FixtureState;
    match &ev.fixture {
        Ok(snap) => {
            let (ok, expected, observed) = check(snap);
            r.expected = expected;
            r.observed = Some(observed);
            r.verdict = if ok { Verdict::Pass } else { Verdict::Fail };
        }
        Err(why) => {
            r.verdict = Verdict::Inconclusive;
            r.reason = Some(format!("fixture state unavailable: {why}"));
        }
    }
}

/// Combine individual verdicts: any FAIL fails; otherwise any INCONCLUSIVE
/// (or no assertions at all, or a contaminated experiment) is inconclusive.
pub fn overall(results: &[AssertionResult], complete: bool) -> Verdict {
    if results.iter().any(|r| r.verdict == Verdict::Fail) {
        Verdict::Fail
    } else if results.is_empty()
        || !complete
        || results.iter().any(|r| r.verdict == Verdict::Inconclusive)
    {
        Verdict::Inconclusive
    } else {
        Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::FixtureResource;
    use crate::report::ToolStats;

    fn stats(received: u64) -> Stats {
        let mut s = Stats::default();
        s.tools.insert(
            "create_resource".into(),
            ToolStats {
                received,
                forwarded: received,
                ..Default::default()
            },
        );
        s.duration_ms = Some(100.0);
        s
    }

    fn snap(names: &[&str]) -> FixtureSnapshot {
        let mut s = FixtureSnapshot::default();
        for (i, n) in names.iter().enumerate() {
            s.resources.push(FixtureResource {
                id: format!("r{i}"),
                name: (*n).into(),
                value: json!(null),
                version: 1,
            });
        }
        s.executions
            .insert("create_resource".into(), names.len() as u64);
        s
    }

    #[test]
    fn fixture_assertions_detect_duplicates() {
        let st = stats(2);
        let s = snap(&["demo-resource", "demo-resource"]);
        let ev = Evidence {
            stats: &st,
            complete: true,
            fixture: Ok(&s),
        };
        let count = AssertionSpec::FixtureResourceCount {
            resource: Some("demo-resource".into()),
            equals: Some(1),
            min: None,
            max: None,
        };
        assert_eq!(count.evaluate(0, &ev).verdict, Verdict::Fail);
        let dup = AssertionSpec::NoDuplicateResources {}.evaluate(1, &ev);
        assert_eq!(dup.verdict, Verdict::Fail);
        assert_eq!(dup.observed, Some(json!({"duplicates": ["demo-resource"]})));
        let calls = AssertionSpec::MaxToolCalls {
            tool: "create_resource".into(),
            value: 3,
        };
        assert_eq!(calls.evaluate(2, &ev).verdict, Verdict::Pass);
    }

    #[test]
    fn missing_evidence_is_inconclusive_not_pass() {
        let st = stats(1);
        let ev = Evidence {
            stats: &st,
            complete: true,
            fixture: Err("no --fixture-state given".into()),
        };
        let r = AssertionSpec::NoDuplicateResources {}.evaluate(0, &ev);
        assert_eq!(r.verdict, Verdict::Inconclusive);
        assert!(r.reason.unwrap().contains("unavailable"));
    }

    #[test]
    fn incomplete_logs_can_fail_upper_bounds_but_not_pass() {
        let st = stats(5);
        let ev = Evidence {
            stats: &st,
            complete: false,
            fixture: Err("n/a".into()),
        };
        let over = AssertionSpec::MaxToolCalls {
            tool: "create_resource".into(),
            value: 3,
        };
        assert_eq!(over.evaluate(0, &ev).verdict, Verdict::Fail);
        let under = AssertionSpec::MaxToolCalls {
            tool: "create_resource".into(),
            value: 10,
        };
        assert_eq!(under.evaluate(0, &ev).verdict, Verdict::Inconclusive);
    }

    #[test]
    fn overall_verdict_rules() {
        let mk = |v| AssertionResult {
            index: 0,
            kind: "x".into(),
            description: String::new(),
            source: EvidenceSource::ProxyEvents,
            verdict: v,
            expected: Value::Null,
            observed: None,
            reason: None,
        };
        assert_eq!(overall(&[mk(Verdict::Pass)], true), Verdict::Pass);
        assert_eq!(overall(&[mk(Verdict::Pass)], false), Verdict::Inconclusive);
        assert_eq!(
            overall(&[mk(Verdict::Inconclusive), mk(Verdict::Fail)], true),
            Verdict::Fail
        );
        assert_eq!(overall(&[], true), Verdict::Inconclusive);
    }

    #[test]
    fn validation() {
        assert!(
            AssertionSpec::FixtureCounter {
                counter: "c".into(),
                equals: None,
                min: None,
                max: None
            }
            .validate()
            .is_err()
        );
        assert!(
            AssertionSpec::ToolCalls {
                tool: "t".into(),
                equals: Some(1),
                min: Some(1),
                max: None
            }
            .validate()
            .is_err()
        );
    }
}
