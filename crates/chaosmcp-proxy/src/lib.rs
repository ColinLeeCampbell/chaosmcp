//! Transport runtime for ChaosMCP.
//!
//! Currently provides the stdio proxy ([`stdio::run_stdio`]). The fault
//! engine, event model and assertions live in `chaosmcp-core` and are
//! transport-independent, so Streamable HTTP can reuse them.

pub mod metrics;
pub mod recorder;
pub mod stdio;

pub use stdio::{ProxyConfig, ProxyError, ProxyOutcome, run_stdio};
