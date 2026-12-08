//! Deterministic fault matching.
//!
//! # Semantics
//!
//! For every request the engine is shown (in arrival order):
//!
//! 1. Every rule whose method/tool selector matches increments its own
//!    occurrence counter, whether or not it ends up firing. "The 4th call to
//!    `get_resource`" therefore means the 4th call the proxy saw, regardless
//!    of what other rules did.
//! 2. A rule is a *candidate* if its occurrence condition holds and, when it
//!    has a probability, its draw from its own seeded stream succeeds. Jitter
//!    delays are drawn at the same time. Every rule draws independently of
//!    every other rule, so editing one rule never perturbs another's
//!    randomness.
//! 3. The first candidate in evaluation order (priority descending, then
//!    declaration order) that is within its `max_faults` and the global
//!    limits *fires*. At most one fault applies to any request.
//!
//! Given the same compiled scenario, the same seed and the same ordered
//! sequence of requests, the decisions are identical. The wall-clock
//! `max_duration_ms` limit is the only time-dependent input.

use std::time::Duration;

use crate::rng::SplitMix64;
use crate::scenario::{CompiledRule, CompiledScenario, FaultSpec, Phase};

/// The parts of a request the engine matches on.
#[derive(Debug, Clone, Copy)]
pub struct RequestInfo<'a> {
    pub method: &'a str,
    pub tool: Option<&'a str>,
}

/// A fault the engine decided to inject.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub rule_index: usize,
    pub rule_name: String,
    pub fault: FaultSpec,
    pub phase: Phase,
    /// The rule's occurrence count for this request (1-based).
    pub occurrence: u64,
    /// Resolved delay for `delay` / `jitter` faults.
    pub delay: Option<Duration>,
}

impl Decision {
    pub fn fault_type(&self) -> &'static str {
        self.fault.type_name()
    }
}

/// Why a candidate rule did not fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Suppression {
    RuleLimitReached,
    GlobalLimitReached,
    DurationExceeded,
}

impl Suppression {
    pub fn as_str(self) -> &'static str {
        match self {
            Suppression::RuleLimitReached => "rule_max_faults_reached",
            Suppression::GlobalLimitReached => "max_faults_reached",
            Suppression::DurationExceeded => "max_duration_exceeded",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Suppressed {
    pub rule_name: String,
    pub fault_type: &'static str,
    pub reason: Suppression,
}

/// Result of evaluating one request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Evaluation {
    pub decision: Option<Decision>,
    /// Candidates that would have fired but were blocked by a limit.
    pub suppressed: Vec<Suppressed>,
}

#[derive(Debug, Clone)]
struct RuleState {
    seen: u64,
    fired: u64,
    rng: SplitMix64,
}

#[derive(Debug, Clone)]
pub struct FaultEngine {
    rules: Vec<CompiledRule>,
    state: Vec<RuleState>,
    max_faults: Option<u64>,
    max_duration: Option<Duration>,
    total_fired: u64,
}

impl FaultEngine {
    pub fn new(scenario: &CompiledScenario) -> Self {
        let seed = scenario.scenario.spec.seed;
        let state = scenario
            .rules
            .iter()
            .map(|r| RuleState {
                seen: 0,
                fired: 0,
                rng: SplitMix64::for_stream(seed, r.index as u64),
            })
            .collect();
        let limits = &scenario.scenario.spec.limits;
        Self {
            rules: scenario.rules.clone(),
            state,
            max_faults: limits.max_faults,
            max_duration: limits.max_duration_ms.map(Duration::from_millis),
            total_fired: 0,
        }
    }

    /// An engine with no rules: every request passes through.
    pub fn disabled() -> Self {
        Self {
            rules: Vec::new(),
            state: Vec::new(),
            max_faults: None,
            max_duration: None,
            total_fired: 0,
        }
    }

    pub fn total_fired(&self) -> u64 {
        self.total_fired
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Evaluate one request. `elapsed` is the time since the experiment began.
    pub fn evaluate(&mut self, req: RequestInfo<'_>, elapsed: Duration) -> Evaluation {
        let mut eval = Evaluation::default();
        let duration_exceeded = self.max_duration.is_some_and(|max| elapsed >= max);

        for (rule, state) in self.rules.iter().zip(self.state.iter_mut()) {
            if !rule.method.matches(req.method) {
                continue;
            }
            if let Some(tool_pattern) = &rule.tool {
                match req.tool {
                    Some(tool) if tool_pattern.matches(tool) => {}
                    _ => continue,
                }
            }
            state.seen += 1;
            let occurrence = state.seen;
            if let Some(list) = &rule.occurrences
                && list.binary_search(&occurrence).is_err()
            {
                continue;
            }
            if let Some(p) = rule.probability
                && state.rng.next_f64() >= p
            {
                continue;
            }
            let delay = match &rule.fault {
                FaultSpec::Delay { duration_ms, .. } => Some(Duration::from_millis(*duration_ms)),
                FaultSpec::Jitter { min_ms, max_ms, .. } => Some(Duration::from_millis(
                    state.rng.range_inclusive(*min_ms, *max_ms),
                )),
                _ => None,
            };

            if eval.decision.is_some() {
                // Lower-precedence candidate: drawn for stream independence,
                // but at most one fault applies per request.
                continue;
            }
            let reason = if duration_exceeded {
                Some(Suppression::DurationExceeded)
            } else if rule.max_faults.is_some_and(|max| state.fired >= max) {
                Some(Suppression::RuleLimitReached)
            } else if self.max_faults.is_some_and(|max| self.total_fired >= max) {
                Some(Suppression::GlobalLimitReached)
            } else {
                None
            };
            if let Some(reason) = reason {
                eval.suppressed.push(Suppressed {
                    rule_name: rule.name.clone(),
                    fault_type: rule.fault.type_name(),
                    reason,
                });
                continue;
            }
            state.fired += 1;
            self.total_fired += 1;
            eval.decision = Some(Decision {
                rule_index: rule.index,
                rule_name: rule.name.clone(),
                fault: rule.fault.clone(),
                phase: rule.phase,
                occurrence,
                delay,
            });
        }
        eval
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::Scenario;

    fn engine(rules: &str, extra: &str) -> FaultEngine {
        let text = format!(
            "apiVersion: chaosmcp.io/v1alpha1\nkind: Scenario\nmetadata: {{name: t}}\nspec:\n  seed: 7\n{extra}  rules:\n{rules}"
        );
        FaultEngine::new(&Scenario::from_yaml(&text).unwrap().compile().unwrap())
    }

    fn call(tool: &str) -> RequestInfo<'_> {
        RequestInfo {
            method: "tools/call",
            tool: Some(tool),
        }
    }

    fn fired(e: &mut FaultEngine, tool: &str) -> Option<String> {
        e.evaluate(call(tool), Duration::ZERO)
            .decision
            .map(|d| d.rule_name)
    }

    #[test]
    fn occurrence_sequencing() {
        let mut e = engine(
            "    - {name: outage, match: {tool: get_resource, occurrences: [1, 2, 3]}, inject: {type: tool_error, phase: before_upstream}}\n    - {name: recovery, match: {tool: get_resource, occurrence: 4}, inject: {type: delay, phase: after_upstream, duration_ms: 500}}\n",
            "",
        );
        let got: Vec<_> = (0..6).map(|_| fired(&mut e, "get_resource")).collect();
        assert_eq!(
            got,
            [
                Some("outage".into()),
                Some("outage".into()),
                Some("outage".into()),
                Some("recovery".into()),
                None,
                None
            ]
        );
        // Unrelated tools never match and do not advance counters.
        let mut e = engine(
            "    - {name: r, match: {tool: get_resource, occurrence: 2}, inject: {type: drop_request}}\n",
            "",
        );
        assert_eq!(fired(&mut e, "create_resource"), None);
        assert_eq!(fired(&mut e, "get_resource"), None);
        assert_eq!(fired(&mut e, "create_resource"), None);
        assert_eq!(fired(&mut e, "get_resource"), Some("r".into()));
    }

    #[test]
    fn method_selector_counts_non_tool_requests() {
        let mut e = engine(
            "    - {name: slow-list, match: {method: 'tools/*', occurrence: 2}, inject: {type: delay, phase: before_upstream, duration_ms: 10}}\n",
            "",
        );
        let list = RequestInfo {
            method: "tools/list",
            tool: None,
        };
        assert!(e.evaluate(list, Duration::ZERO).decision.is_none());
        let d = e.evaluate(call("x"), Duration::ZERO).decision.unwrap();
        assert_eq!(d.delay, Some(Duration::from_millis(10)));
        let ping = RequestInfo {
            method: "ping",
            tool: None,
        };
        assert!(e.evaluate(ping, Duration::ZERO).decision.is_none());
    }

    #[test]
    fn probability_is_seeded_and_reproducible() {
        let rules = "    - {name: flaky, match: {tool: '*', probability: 0.3}, inject: {type: tool_error, phase: before_upstream}}\n    - {name: jit, match: {tool: '*'}, inject: {type: jitter, phase: after_upstream, min_ms: 1, max_ms: 1000}}\n";
        let run = || {
            let mut e = engine(rules, "");
            (0..200)
                .map(|i| {
                    let tool = if i % 3 == 0 { "a" } else { "b" };
                    e.evaluate(call(tool), Duration::ZERO).decision
                })
                .collect::<Vec<_>>()
        };
        let first = run();
        assert_eq!(first, run());
        let flaky = first
            .iter()
            .filter(|d| d.as_ref().is_some_and(|d| d.rule_name == "flaky"))
            .count();
        assert!(
            (30..90).contains(&flaky),
            "{flaky} faults out of 200 at p=0.3"
        );
        let delays: std::collections::HashSet<_> =
            first.iter().flatten().filter_map(|d| d.delay).collect();
        assert!(delays.len() > 10, "jitter should vary");

        let text = |seed: u64| {
            format!(
                "apiVersion: chaosmcp.io/v1alpha1\nkind: Scenario\nmetadata: {{name: t}}\nspec:\n  seed: {seed}\n  rules:\n{rules}"
            )
        };
        let mut other =
            FaultEngine::new(&Scenario::from_yaml(&text(8)).unwrap().compile().unwrap());
        let second: Vec<_> = (0..200)
            .map(|i| {
                let tool = if i % 3 == 0 { "a" } else { "b" };
                other.evaluate(call(tool), Duration::ZERO).decision
            })
            .collect();
        assert_ne!(first, second, "different seeds should differ");
    }

    #[test]
    fn adding_a_rule_does_not_perturb_another_rules_stream() {
        let base = "    - {name: flaky, match: {tool: a, probability: 0.5}, inject: {type: drop_request}}\n";
        let extra = "    - {name: other, priority: -1, match: {tool: b, probability: 0.5}, inject: {type: drop_request}}\n";
        let decisions = |rules: &str| {
            let mut e = engine(rules, "");
            (0..100)
                .map(|i| {
                    let tool = if i % 2 == 0 { "a" } else { "b" };
                    (
                        tool,
                        e.evaluate(call(tool), Duration::ZERO)
                            .decision
                            .map(|d| d.rule_name),
                    )
                })
                .filter(|(t, _)| *t == "a")
                .collect::<Vec<_>>()
        };
        assert_eq!(decisions(base), decisions(&format!("{base}{extra}")));
    }

    #[test]
    fn priority_resolves_conflicts() {
        let mut e = engine(
            "    - {name: low, match: {tool: x}, inject: {type: drop_request}}\n    - {name: high, priority: 5, match: {tool: x}, inject: {type: tool_error, phase: before_upstream}}\n",
            "",
        );
        assert_eq!(fired(&mut e, "x"), Some("high".into()));
    }

    #[test]
    fn limits_are_enforced_and_reported() {
        let mut e = engine(
            "    - {name: a, max_faults: 1, match: {tool: x}, inject: {type: drop_request}}\n    - {name: b, match: {tool: x}, inject: {type: drop_response}}\n",
            "  limits: {max_faults: 2, max_duration_ms: 1000}\n",
        );
        assert_eq!(fired(&mut e, "x"), Some("a".into()));
        // `a` is exhausted, so `b` fires.
        let ev = e.evaluate(call("x"), Duration::ZERO);
        assert_eq!(ev.decision.unwrap().rule_name, "b");
        assert_eq!(ev.suppressed[0].reason, Suppression::RuleLimitReached);
        // Global limit of 2 reached.
        let ev = e.evaluate(call("x"), Duration::ZERO);
        assert!(ev.decision.is_none());
        assert!(
            ev.suppressed
                .iter()
                .any(|s| s.reason == Suppression::GlobalLimitReached)
        );
        let ev = e.evaluate(call("x"), Duration::from_secs(2));
        assert!(ev.decision.is_none());
        assert!(
            ev.suppressed
                .iter()
                .all(|s| s.reason == Suppression::DurationExceeded)
        );
        assert_eq!(e.total_fired(), 2);
    }
}
