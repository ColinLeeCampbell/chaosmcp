# ADR 0001: Consolidated crate layout

**Status:** accepted (2026-12-08)

The handoff proposed six crates, including separate `chaosmcp-scenario` and
`chaosmcp-report` crates. The scenario DSL, engine, events, assertions and
reports are tightly coupled. For example, reports embed scenarios, and
assertions read report statistics. Splitting them now would add API surface
without enabling any reuse.

**Decision:** four crates.

- `chaosmcp-core`: everything transport-independent.
- `chaosmcp-proxy`: the stdio runtime.
- `chaosmcp-test-server`: the fixture server and scripted client.
- `chaosmcp-cli`: the binary and end-to-end tests.

The core crate has no tokio dependency, so a future HTTP transport can reuse it
unchanged. Split crates later only if an external consumer needs one piece.
