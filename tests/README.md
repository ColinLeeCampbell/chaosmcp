# Tests

The end-to-end tests live in `crates/chaosmcp-cli/tests/`, because Cargo only
exposes the `chaosmcp` binary to tests in its own package. Unit tests live next
to the code in each crate.

| File | Covers |
|---|---|
| `proxy.rs` | byte transparency, string and integer ids, notifications, out-of-order responses, no head-of-line blocking, cancellation, bounded pending state, child cleanup, oversized messages, invalid configuration |
| `faults.rs` | every fault type, dropped request vs dropped response, determinism, occurrence sequencing, limits, duplicate side effects and idempotent retries |
| `verification.rs` | redaction, the event log format, the `report` command and exit codes, init/validate/version, the demo |
| `interop.rs` | the official Rust SDK client (`rmcp`) through the proxy |
| `otlp.rs` | OTLP/HTTP trace and metric export |

Real-agent experiments are not part of the automated suite.
