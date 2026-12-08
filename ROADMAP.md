# Roadmap and implementation status

Updated 2026-12-08. "Tested" means covered by the automated suite (`cargo test
--workspace`), which needs no network, API keys or LLM.

## MVP acceptance criteria

| # | Criterion | Status | Evidence |
|---|---|---|---|
| 1 | A standard stdio MCP client works through ChaosMCP with no faults | ✅ | `tests/interop.rs` (official `rmcp` 3.12.1 client); `tests/proxy.rs` byte-transparency and direct-vs-proxied equality |
| 2 | A YAML scenario can target a specific tool invocation | ✅ | `tests/faults.rs`, core engine tests |
| 3 | Delay, tool error, dropped request and dropped response work | ✅ | `tests/faults.rs`, `tests/proxy.rs` |
| 4 | A dropped response after a write is distinguishable from a dropped request | ✅ | `dropped_request_and_dropped_response_are_distinguishable` |
| 5 | A controlled client can demonstrate duplicate side effects | ✅ | `lost_write_detects_unsafe_retries`, `chaosmcp demo` |
| 6 | Independent state assertions detect them | ✅ | same, using fixture-state assertions |
| 7 | A repeated deterministic experiment reproduces fault decisions | ✅ | `seeded_experiments_reproduce_fault_decisions` |
| 8 | JSONL recording and JSON reports work | ✅ | `tests/verification.rs` |
| 9 | OTLP export can be enabled | ✅ | `tests/otlp.rs` (local capture endpoint) |
| 10 | All automated tests pass | ✅ | 63 tests |
| 11 | README quickstart works | ✅ | demo output in the README is real; CI runs `chaosmcp demo` |
| 12 | No API keys needed for the demo | ✅ | `demo_runs_offline_and_detects_the_duplicate` |

## Phases

- **Phase 1, foundation:** ✅ workspace, CLI, transparent stdio forwarding,
  fixture server, integration tests.
- **Phase 2, fault engine:** ✅ scenario parser and validation, deterministic
  matching, all 10 MVP fault types, concurrent outstanding requests.
- **Phase 3, verification:** ✅ fixture-state assertions, JSONL events, JSON and
  text reports, the lost-write demo.
- **Phase 4, observability:** ✅ tracing spans, metrics, optional OTLP/HTTP
  export. ⚠️ The docker-compose Jaeger example has not been run in CI.

## Known limitations (MVP)

- stdio only. Streamable HTTP is not implemented.
- OTLP export works over plain `http://` only (no TLS stack).
- Batches, server-initiated requests and their responses are never faulted.
- The 2026-07-28 protocol revision (no `initialize`) is passed through but not
  tested. The fixture does not implement `server/discover`.
- Shutdown sends SIGKILL after the grace period, with no SIGTERM step.
- Claude Code, Codex and OpenCode configs follow their docs but have not been
  integration-tested with those harnesses.
- No real-agent experiments or benchmarks have been run, and none are reported.
- Redaction is key-based and cannot catch secrets inside free text.
- Not yet run on Windows.

## Next priorities

1. Run optional real-agent experiments (Claude Code, Codex) against the
   fixture, kept separate from the automated suite.
2. A fixture mode for the 2026-07-28 revision (`server/discover`, `_meta`),
   plus interop tests.
3. A JUnit XML report format for CI systems.
4. Streamable HTTP transport (axum + reqwest), reusing `chaosmcp-core`.
5. OTLP over HTTPS (rustls).
6. Graceful SIGTERM before SIGKILL on shutdown.

## Phase 5 (not started; after MVP)

Streamable HTTP; multi-server coordination and correlated outages; a general
stateful scenario state machine (beyond occurrence sequencing); HTML reports;
cross-harness benchmarking; Kubernetes fault integration; distributed
execution; CI regression comparison; assertion plugins; fixture adapters for
real systems.
