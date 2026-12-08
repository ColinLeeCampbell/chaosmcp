# CLAUDE.md

Guidance for AI coding agents working in this repository.

## Commands

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings   # unwrap/expect are denied outside tests
cargo test --workspace --locked                          # no network, keys or LLM
cargo run -p chaosmcp-cli -- demo
```

## Layout

- `crates/chaosmcp-core`: transport-independent logic (DSL, engine, faults,
  events, assertions, reports). It has no tokio dependency; keep it that way.
- `crates/chaosmcp-proxy`: the stdio runtime (`stdio.rs`), recorder and metrics.
- `crates/chaosmcp-test-server`: the fixture server and scripted client.
- `crates/chaosmcp-cli`: the `chaosmcp` binary. End-to-end tests are in
  `tests/`. The binary also hosts the hidden `fixture-server` subcommand used
  by tests and the demo.

## Invariants

- The proxy writes only MCP messages to stdout. Diagnostics use `tracing`,
  which goes to stderr.
- Unmodified messages are forwarded as their original bytes (ADR 0002).
- At most one fault per request. Each rule has its own RNG stream (ADR 0003).
- Missing evidence yields INCONCLUSIVE, never PASS.
- Fixture state is read from disk and is never exposed as an MCP tool (ADR 0004).
- Payloads are never recorded by default.
- Keep `ROADMAP.md` and `docs/protocol-compatibility.md` honest: list only what
  is tested.
