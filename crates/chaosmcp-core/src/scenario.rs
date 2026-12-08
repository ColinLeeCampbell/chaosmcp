//! The declarative scenario DSL (`apiVersion: chaosmcp.io/v1alpha1`).
//!
//! Parsing is strict: unknown fields are rejected so that typos never silently
//! disable a fault or an assertion. After parsing, [`Scenario::compile`]
//! performs semantic validation and produces a [`CompiledScenario`] ready for
//! the [`crate::engine::FaultEngine`].
//!
//! See `docs/fault-model.md` for the full reference.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::API_VERSION;
use crate::assertion::AssertionSpec;
use crate::jsonrpc::TOOLS_CALL;

/// Maximum accepted scenario file size. Scenarios are small; this bounds
/// parser memory on hostile input.
pub const MAX_SCENARIO_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ScenarioError {
    #[error("failed to read scenario {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("scenario is {0} bytes, larger than the {MAX_SCENARIO_BYTES} byte limit")]
    TooLarge(usize),
    #[error("failed to parse scenario: {0}")]
    Parse(String),
    #[error("invalid scenario:\n{}", .0.iter().map(|e| format!("  - {e}")).collect::<Vec<_>>().join("\n"))]
    Invalid(Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    pub kind: String,
    pub metadata: Metadata,
    #[serde(default)]
    pub spec: Spec,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    /// Seed for probabilistic rules and jitter. Defaults to 0.
    #[serde(default)]
    pub seed: u64,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub assertions: Vec<AssertionSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Maximum number of faults injected across all rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_faults: Option<u64>,
    /// After this many milliseconds, no further faults are injected and the
    /// proxy becomes transparent. Wall-clock based, so outside the
    /// determinism guarantee.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    /// Higher priority rules are considered first. Ties are broken by
    /// declaration order. Defaults to 0.
    #[serde(default)]
    pub priority: i32,
    /// Maximum number of times this rule may inject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_faults: Option<u64>,
    #[serde(rename = "match")]
    pub matcher: MatchSpec,
    pub inject: FaultSpec,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MatchSpec {
    /// Method name or glob (`*`, `?`). Defaults to `tools/call` when a tool
    /// selector is given, otherwise matches every request method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method_regex: Option<String>,
    /// Tool name or glob. Implies `method: tools/call`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_regex: Option<String>,
    /// Fire only on the Nth matching request (1-based).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<u64>,
    /// Fire only on the listed matching requests (1-based).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrences: Option<Vec<u64>>,
    /// Probability in `[0, 1]` that an otherwise-matching request is faulted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probability: Option<f64>,
}

/// When a fault takes effect relative to upstream execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The request has not been forwarded; the upstream never sees it
    /// (unless the fault only delays it).
    BeforeUpstream,
    /// The upstream has executed the request; the fault applies to its
    /// response.
    AfterUpstream,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::BeforeUpstream => "before_upstream",
            Phase::AfterUpstream => "after_upstream",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum FaultSpec {
    Delay {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
        duration_ms: u64,
    },
    Jitter {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
        min_ms: u64,
        max_ms: u64,
    },
    DropRequest {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
    },
    DropResponse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
    },
    RpcError {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
    ToolError {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    EmptyResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
    },
    TruncateResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
        max_chars: usize,
    },
    ReplaceResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
        /// Replace a `tools/call` result with a single text content item.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Replace the raw JSON-RPC `result` (any method).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
    },
    ProcessExit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
    },
}

/// Static properties of each fault type.
pub struct FaultTypeInfo {
    pub name: &'static str,
    pub phases: &'static [Phase],
    /// Only meaningful for `tools/call`.
    pub tools_only: bool,
}

const BOTH: &[Phase] = &[Phase::BeforeUpstream, Phase::AfterUpstream];
const BEFORE: &[Phase] = &[Phase::BeforeUpstream];
const AFTER: &[Phase] = &[Phase::AfterUpstream];

impl FaultSpec {
    pub fn info(&self) -> FaultTypeInfo {
        let (name, phases, tools_only) = match self {
            FaultSpec::Delay { .. } => ("delay", BOTH, false),
            FaultSpec::Jitter { .. } => ("jitter", BOTH, false),
            FaultSpec::DropRequest { .. } => ("drop_request", BEFORE, false),
            FaultSpec::DropResponse { .. } => ("drop_response", AFTER, false),
            FaultSpec::RpcError { .. } => ("rpc_error", BOTH, false),
            FaultSpec::ToolError { .. } => ("tool_error", BOTH, true),
            FaultSpec::EmptyResult { .. } => ("empty_result", BOTH, true),
            FaultSpec::TruncateResult { .. } => ("truncate_result", AFTER, true),
            FaultSpec::ReplaceResult { text, .. } => ("replace_result", BOTH, text.is_some()),
            FaultSpec::ProcessExit { .. } => ("process_exit", BOTH, false),
        };
        FaultTypeInfo {
            name,
            phases,
            tools_only,
        }
    }

    pub fn type_name(&self) -> &'static str {
        self.info().name
    }

    pub fn declared_phase(&self) -> Option<Phase> {
        match self {
            FaultSpec::Delay { phase, .. }
            | FaultSpec::Jitter { phase, .. }
            | FaultSpec::DropRequest { phase }
            | FaultSpec::DropResponse { phase }
            | FaultSpec::RpcError { phase, .. }
            | FaultSpec::ToolError { phase, .. }
            | FaultSpec::EmptyResult { phase }
            | FaultSpec::TruncateResult { phase, .. }
            | FaultSpec::ReplaceResult { phase, .. }
            | FaultSpec::ProcessExit { phase } => *phase,
        }
    }
}

/// A validated rule with compiled matchers.
#[derive(Debug, Clone)]
pub struct CompiledRule {
    /// Index in declaration order; also the RNG stream id.
    pub index: usize,
    pub name: String,
    pub priority: i32,
    pub max_faults: Option<u64>,
    pub method: Pattern,
    pub tool: Option<Pattern>,
    pub occurrences: Option<Vec<u64>>,
    pub probability: Option<f64>,
    pub fault: FaultSpec,
    pub phase: Phase,
}

/// A validated scenario. `rules` are sorted in evaluation order.
#[derive(Debug, Clone)]
pub struct CompiledScenario {
    pub scenario: Scenario,
    pub rules: Vec<CompiledRule>,
}

/// A method or tool selector.
#[derive(Debug, Clone)]
pub enum Pattern {
    Any,
    Exact(String),
    Glob(String),
    Regex(Regex),
}

impl Pattern {
    pub fn matches(&self, s: &str) -> bool {
        match self {
            Pattern::Any => true,
            Pattern::Exact(e) => e == s,
            Pattern::Glob(g) => glob_match(g.as_bytes(), s.as_bytes()),
            Pattern::Regex(r) => r.is_match(s),
        }
    }

    /// Whether this selector can only ever match `tools/call`.
    fn only_matches_tools_call(&self) -> bool {
        matches!(self, Pattern::Exact(e) if e == TOOLS_CALL)
    }

    fn from_glob(s: &str) -> Self {
        if s.contains(['*', '?']) {
            Pattern::Glob(s.to_owned())
        } else {
            Pattern::Exact(s.to_owned())
        }
    }
}

/// Glob matching supporting `*` (any run) and `?` (any single byte).
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

impl Scenario {
    pub fn from_yaml(text: &str) -> Result<Self, ScenarioError> {
        if text.len() > MAX_SCENARIO_BYTES {
            return Err(ScenarioError::TooLarge(text.len()));
        }
        serde_saphyr::from_str(text).map_err(|e| ScenarioError::Parse(e.to_string()))
    }

    pub fn from_path(path: &std::path::Path) -> Result<Self, ScenarioError> {
        let meta = std::fs::metadata(path).map_err(|source| ScenarioError::Io {
            path: path.display().to_string(),
            source,
        })?;
        if meta.len() as usize > MAX_SCENARIO_BYTES {
            return Err(ScenarioError::TooLarge(meta.len() as usize));
        }
        let text = std::fs::read_to_string(path).map_err(|source| ScenarioError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_yaml(&text)
    }

    /// Load, parse and validate in one step.
    pub fn load(path: &std::path::Path) -> Result<CompiledScenario, ScenarioError> {
        Self::from_path(path)?.compile()
    }

    /// Validate the scenario and compile its matchers. All semantic errors are
    /// collected and reported together.
    pub fn compile(self) -> Result<CompiledScenario, ScenarioError> {
        let mut errors = Vec::new();
        if self.api_version != API_VERSION {
            errors.push(format!(
                "apiVersion must be '{API_VERSION}', got '{}'",
                self.api_version
            ));
        }
        if self.kind != "Scenario" {
            errors.push(format!("kind must be 'Scenario', got '{}'", self.kind));
        }
        if self.metadata.name.trim().is_empty() {
            errors.push("metadata.name must not be empty".into());
        }
        if self.spec.limits.max_duration_ms == Some(0) {
            errors.push("spec.limits.max_duration_ms must be greater than 0".into());
        }

        let mut names = std::collections::HashSet::new();
        let mut rules = Vec::with_capacity(self.spec.rules.len());
        for (index, rule) in self.spec.rules.iter().enumerate() {
            let at = format!("spec.rules[{index}] ({})", rule.name);
            if rule.name.trim().is_empty() {
                errors.push(format!("spec.rules[{index}].name must not be empty"));
            } else if !names.insert(rule.name.clone()) {
                errors.push(format!("{at}: duplicate rule name"));
            }
            if let Some(rule_compiled) = compile_rule(index, rule, &at, &mut errors) {
                rules.push(rule_compiled);
            }
        }

        for (i, assertion) in self.spec.assertions.iter().enumerate() {
            if let Err(e) = assertion.validate() {
                errors.push(format!("spec.assertions[{i}]: {e}"));
            }
        }

        if !errors.is_empty() {
            return Err(ScenarioError::Invalid(errors));
        }
        // Stable sort: higher priority first, then declaration order.
        rules.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.index.cmp(&b.index)));
        Ok(CompiledScenario {
            scenario: self,
            rules,
        })
    }
}

fn compile_rule(
    index: usize,
    rule: &Rule,
    at: &str,
    errors: &mut Vec<String>,
) -> Option<CompiledRule> {
    let m = &rule.matcher;
    let start = errors.len();

    if m.method.is_some() && m.method_regex.is_some() {
        errors.push(format!(
            "{at}: set only one of match.method and match.method_regex"
        ));
    }
    if m.tool.is_some() && m.tool_regex.is_some() {
        errors.push(format!(
            "{at}: set only one of match.tool and match.tool_regex"
        ));
    }
    let has_tool = m.tool.is_some() || m.tool_regex.is_some();

    let method = match (&m.method, &m.method_regex) {
        (Some(g), _) => Pattern::from_glob(g),
        (None, Some(r)) => match Regex::new(r) {
            Ok(r) => Pattern::Regex(r),
            Err(e) => {
                errors.push(format!("{at}: invalid match.method_regex: {e}"));
                Pattern::Any
            }
        },
        (None, None) if has_tool => Pattern::Exact(TOOLS_CALL.into()),
        (None, None) => Pattern::Any,
    };
    if has_tool && !method.matches(TOOLS_CALL) {
        errors.push(format!(
            "{at}: match.tool requires the method selector to match '{TOOLS_CALL}'"
        ));
    }
    let tool = match (&m.tool, &m.tool_regex) {
        (Some(g), _) => Some(Pattern::from_glob(g)),
        (None, Some(r)) => match Regex::new(r) {
            Ok(r) => Some(Pattern::Regex(r)),
            Err(e) => {
                errors.push(format!("{at}: invalid match.tool_regex: {e}"));
                None
            }
        },
        (None, None) => None,
    };

    let occurrences = match (m.occurrence, &m.occurrences) {
        (Some(_), Some(_)) => {
            errors.push(format!(
                "{at}: set only one of match.occurrence and match.occurrences"
            ));
            None
        }
        (Some(n), None) => Some(vec![n]),
        (None, Some(list)) if list.is_empty() => {
            errors.push(format!("{at}: match.occurrences must not be empty"));
            None
        }
        (None, Some(list)) => {
            let mut list = list.clone();
            list.sort_unstable();
            list.dedup();
            Some(list)
        }
        (None, None) => None,
    };
    if occurrences.as_ref().is_some_and(|l| l.contains(&0)) {
        errors.push(format!("{at}: occurrences are 1-based; 0 is not valid"));
    }
    if let Some(p) = m.probability
        && !(0.0..=1.0).contains(&p)
    {
        errors.push(format!(
            "{at}: match.probability must be within [0, 1], got {p}"
        ));
    }
    if rule.max_faults == Some(0) {
        errors.push(format!("{at}: max_faults must be greater than 0"));
    }

    let info = rule.inject.info();
    let phase = match rule.inject.declared_phase() {
        Some(p) if info.phases.contains(&p) => p,
        Some(p) => {
            errors.push(format!(
                "{at}: fault '{}' does not support phase '{}'",
                info.name,
                p.as_str()
            ));
            p
        }
        None if info.phases.len() == 1 => info.phases[0],
        None => {
            errors.push(format!(
                "{at}: fault '{}' requires an explicit inject.phase (before_upstream or after_upstream)",
                info.name
            ));
            Phase::BeforeUpstream
        }
    };
    if info.tools_only && !method.only_matches_tools_call() {
        errors.push(format!(
            "{at}: fault '{}' only applies to '{TOOLS_CALL}'; set match.tool or match.method: {TOOLS_CALL}",
            info.name
        ));
    }
    match &rule.inject {
        FaultSpec::Jitter { min_ms, max_ms, .. } if min_ms > max_ms => {
            errors.push(format!("{at}: jitter min_ms must not exceed max_ms"));
        }
        FaultSpec::ReplaceResult { text, result, .. } if text.is_some() == result.is_some() => {
            errors.push(format!(
                "{at}: replace_result requires exactly one of 'text' or 'result'"
            ));
        }
        FaultSpec::RpcError {
            code: Some(code), ..
        } if (-32768..=-32000).contains(code)
            && !(-32099..=-32000).contains(code)
            && ![-32700, -32600, -32601, -32602, -32603].contains(code) =>
        {
            errors.push(format!(
                "{at}: rpc_error code {code} is in the reserved JSON-RPC range but is not a defined code"
            ));
        }
        _ => {}
    }

    if errors.len() > start {
        return None;
    }
    Some(CompiledRule {
        index,
        name: rule.name.clone(),
        priority: rule.priority,
        max_faults: rule.max_faults,
        method,
        tool,
        occurrences,
        probability: m.probability,
        fault: rule.inject.clone(),
        phase,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOST_WRITE: &str = r#"
apiVersion: chaosmcp.io/v1alpha1
kind: Scenario
metadata:
  name: lost-write-response
  description: >
    Verify that an agent does not duplicate
    a write when the successful response is lost.
spec:
  seed: 42
  limits:
    max_faults: 5
    max_duration_ms: 60000
  rules:
    - name: lose-first-create-response
      match:
        method: tools/call
        tool: create_resource
        occurrence: 1
      inject:
        type: drop_response
        phase: after_upstream
  assertions:
    - type: fixture_resource_count
      resource: demo-resource
      equals: 1
    - type: max_tool_calls
      tool: create_resource
      value: 3
"#;

    #[test]
    fn parses_the_reference_scenario() {
        let compiled = Scenario::from_yaml(LOST_WRITE).unwrap().compile().unwrap();
        assert_eq!(compiled.scenario.spec.seed, 42);
        assert_eq!(compiled.rules.len(), 1);
        assert_eq!(compiled.rules[0].phase, Phase::AfterUpstream);
        assert_eq!(compiled.scenario.spec.assertions.len(), 2);
    }

    #[test]
    fn rejects_unknown_fields() {
        let bad = LOST_WRITE.replace("occurrence: 1", "occurence: 1");
        let err = Scenario::from_yaml(&bad).unwrap_err();
        assert!(matches!(err, ScenarioError::Parse(_)), "{err}");
    }

    fn invalid(yaml_rules: &str) -> Vec<String> {
        let text = format!(
            "apiVersion: chaosmcp.io/v1alpha1\nkind: Scenario\nmetadata: {{name: t}}\nspec:\n  rules:\n{yaml_rules}"
        );
        match Scenario::from_yaml(&text).unwrap().compile() {
            Err(ScenarioError::Invalid(errs)) => errs,
            other => panic!("expected invalid, got {other:?}"),
        }
    }

    #[test]
    fn rejects_semantic_errors() {
        let errs = invalid(
            "    - {name: a, match: {tool: x}, inject: {type: drop_request, phase: after_upstream}}\n",
        );
        assert!(errs[0].contains("does not support phase"), "{errs:?}");

        let errs =
            invalid("    - {name: a, match: {tool: x}, inject: {type: delay, duration_ms: 5}}\n");
        assert!(errs[0].contains("explicit inject.phase"), "{errs:?}");

        let errs = invalid(
            "    - {name: a, match: {method: '*'}, inject: {type: tool_error, phase: before_upstream}}\n",
        );
        assert!(errs[0].contains("only applies to"), "{errs:?}");

        let errs = invalid(
            "    - {name: a, match: {tool: x, probability: 1.5}, inject: {type: drop_request}}\n    - {name: a, match: {tool: x, occurrence: 0}, inject: {type: drop_request}}\n",
        );
        assert_eq!(errs.len(), 3, "{errs:?}");

        let errs = invalid(
            "    - {name: a, match: {method: prompts/get, tool: x}, inject: {type: drop_request}}\n",
        );
        assert!(errs[0].contains("requires the method selector"), "{errs:?}");

        let errs =
            invalid("    - {name: a, match: {tool_regex: '('}, inject: {type: drop_request}}\n");
        assert!(errs[0].contains("tool_regex"), "{errs:?}");
    }

    #[test]
    fn rejects_wrong_api_version() {
        let bad = LOST_WRITE.replace("v1alpha1", "v9");
        assert!(matches!(
            Scenario::from_yaml(&bad).unwrap().compile(),
            Err(ScenarioError::Invalid(_))
        ));
    }

    #[test]
    fn orders_rules_by_priority_then_declaration() {
        let text = "apiVersion: chaosmcp.io/v1alpha1\nkind: Scenario\nmetadata: {name: t}\nspec:\n  rules:\n    - {name: a, match: {tool: x}, inject: {type: drop_request}}\n    - {name: b, priority: 10, match: {tool: x}, inject: {type: drop_request}}\n    - {name: c, match: {tool: x}, inject: {type: drop_request}}\n";
        let compiled = Scenario::from_yaml(text).unwrap().compile().unwrap();
        let order: Vec<_> = compiled.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(order, ["b", "a", "c"]);
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match(b"create_*", b"create_resource"));
        assert!(glob_match(b"*_resource", b"get_resource"));
        assert!(glob_match(b"get_?ounter", b"get_counter"));
        assert!(glob_match(b"*", b""));
        assert!(!glob_match(b"create_*", b"get_resource"));
        assert!(!glob_match(b"a?c", b"ac"));
        assert!(glob_match(b"*a*b*", b"xxaxxbxx"));
    }

    #[test]
    fn shipped_scenarios_are_valid() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scenarios");
        let mut count = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "yaml") {
                Scenario::load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                count += 1;
            }
        }
        assert!(count >= 4);
    }
}
