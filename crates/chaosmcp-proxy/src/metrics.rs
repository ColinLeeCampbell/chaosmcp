//! OpenTelemetry metric instruments.
//!
//! Instruments are created from the global meter provider. When no provider
//! is installed (the default, and whenever OTLP export is off) they are
//! no-ops, so ChaosMCP never requires a collector.
//!
//! Attributes are deliberately low-cardinality: no request ids, experiment
//! ids or arguments. Tool names come from client input, so at most
//! [`MAX_TOOL_LABELS`] distinct names are used as label values; further names
//! are reported as `_other`.

use std::collections::HashSet;
use std::sync::Mutex;

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Histogram, UpDownCounter};

pub const MAX_TOOL_LABELS: usize = 64;

pub mod attr {
    // OpenTelemetry GenAI/MCP semantic conventions.
    pub const MCP_METHOD_NAME: &str = "mcp.method.name";
    pub const GEN_AI_TOOL_NAME: &str = "gen_ai.tool.name";
    pub const JSONRPC_REQUEST_ID: &str = "jsonrpc.request.id";
    pub const ERROR_TYPE: &str = "error.type";
    // ChaosMCP-specific.
    pub const STAGE: &str = "chaosmcp.stage";
    pub const OUTCOME: &str = "chaosmcp.outcome";
    pub const FAULT_TYPE: &str = "chaosmcp.fault.type";
    pub const FAULT_PHASE: &str = "chaosmcp.fault.phase";
    pub const ASSERTION_TYPE: &str = "chaosmcp.assertion.type";
    pub const VERDICT: &str = "chaosmcp.verdict";
}

pub struct Metrics {
    tool_calls: Counter<u64>,
    faults: Counter<u64>,
    tool_duration: Histogram<f64>,
    experiment_duration: Histogram<f64>,
    assertions: Counter<u64>,
    pending: UpDownCounter<i64>,
    tool_labels: Mutex<HashSet<String>>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        let meter = opentelemetry::global::meter("chaosmcp");
        Self {
            tool_calls: meter
                .u64_counter("chaosmcp.tool.calls")
                .with_description(
                    "MCP requests by stage (upstream result, downstream delivery) and outcome",
                )
                .with_unit("{call}")
                .build(),
            faults: meter
                .u64_counter("chaosmcp.faults.injected")
                .with_description("Faults injected")
                .with_unit("{fault}")
                .build(),
            tool_duration: meter
                .f64_histogram("chaosmcp.tool.duration")
                .with_description("Request duration by stage")
                .with_unit("s")
                .build(),
            experiment_duration: meter
                .f64_histogram("chaosmcp.experiment.duration")
                .with_description("Experiment wall-clock duration")
                .with_unit("s")
                .build(),
            assertions: meter
                .u64_counter("chaosmcp.assertions.evaluated")
                .with_description("Assertions evaluated, by verdict")
                .with_unit("{assertion}")
                .build(),
            pending: meter
                .i64_up_down_counter("chaosmcp.pending.requests")
                .with_description("Requests forwarded upstream and awaiting a response")
                .with_unit("{request}")
                .build(),
            tool_labels: Mutex::new(HashSet::new()),
        }
    }

    fn tool_label(&self, tool: Option<&str>) -> Option<String> {
        let tool = tool?;
        let Ok(mut seen) = self.tool_labels.lock() else {
            return Some("_other".into());
        };
        if seen.contains(tool) {
            return Some(tool.to_owned());
        }
        if seen.len() < MAX_TOOL_LABELS {
            seen.insert(tool.to_owned());
            Some(tool.to_owned())
        } else {
            Some("_other".into())
        }
    }

    fn base(&self, method: &str, tool: Option<&str>) -> Vec<KeyValue> {
        let mut attrs = vec![KeyValue::new(attr::MCP_METHOD_NAME, method.to_owned())];
        if let Some(t) = self.tool_label(tool) {
            attrs.push(KeyValue::new(attr::GEN_AI_TOOL_NAME, t));
        }
        attrs
    }

    pub fn call(
        &self,
        method: &str,
        tool: Option<&str>,
        stage: &'static str,
        outcome: &'static str,
        seconds: Option<f64>,
    ) {
        let mut attrs = self.base(method, tool);
        attrs.push(KeyValue::new(attr::STAGE, stage));
        if let Some(s) = seconds {
            self.tool_duration.record(s, &attrs);
        }
        attrs.push(KeyValue::new(attr::OUTCOME, outcome));
        self.tool_calls.add(1, &attrs);
    }

    pub fn fault(
        &self,
        method: &str,
        tool: Option<&str>,
        fault_type: &'static str,
        phase: &'static str,
    ) {
        let mut attrs = self.base(method, tool);
        attrs.push(KeyValue::new(attr::FAULT_TYPE, fault_type));
        attrs.push(KeyValue::new(attr::FAULT_PHASE, phase));
        self.faults.add(1, &attrs);
    }

    pub fn pending_delta(&self, delta: i64) {
        self.pending.add(delta, &[]);
    }

    pub fn experiment(&self, seconds: f64) {
        self.experiment_duration.record(seconds, &[]);
    }

    pub fn assertion(&self, kind: &str, verdict: &'static str) {
        self.assertions.add(
            1,
            &[
                KeyValue::new(attr::ASSERTION_TYPE, kind.to_owned()),
                KeyValue::new(attr::VERDICT, verdict),
            ],
        );
    }
}
