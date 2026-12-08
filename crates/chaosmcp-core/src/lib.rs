//! Transport-independent core of ChaosMCP.
//!
//! This crate has no knowledge of stdio, HTTP or processes. It provides:
//!
//! - [`jsonrpc`]: classification of JSON-RPC 2.0 / MCP messages.
//! - [`scenario`]: the versioned YAML scenario DSL and its validation.
//! - [`engine`]: deterministic, seeded fault matching.
//! - [`fault`]: construction of synthetic and mutated responses.
//! - [`event`]: the JSONL experiment event model and redaction.
//! - [`fixture`]: the independent fixture-state snapshot format.
//! - [`assertion`]: PASS / FAIL / INCONCLUSIVE assertion evaluation.
//! - [`report`]: aggregation of events into a machine-readable report.

pub mod assertion;
pub mod engine;
pub mod event;
pub mod fault;
pub mod fixture;
pub mod jsonrpc;
pub mod report;
pub mod rng;
pub mod scenario;

/// The ChaosMCP version string, embedded in events and reports.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// API version accepted in scenario files and emitted in reports.
pub const API_VERSION: &str = "chaosmcp.io/v1alpha1";
