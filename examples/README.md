# Harness integration examples

ChaosMCP sits in an MCP client's server configuration in place of the real
server command. The client starts `chaosmcp proxy stdio ... -- <real server>`.

| Harness | Example | Config format checked against docs | Tested end-to-end with the harness |
|---|---|---|---|
| Claude Code | [claude-code/](claude-code/) | 2026-12-08 | **No** |
| Codex CLI | [codex/](codex/) | 2026-12-08 (from a summary of the docs page) | **No** |
| OpenCode | [opencode/](opencode/) | 2026-12-08 | **No** |
| Generic stdio client | [generic/](generic/) | n/a | Yes: the official Rust SDK (`rmcp` 3.12) in `crates/chaosmcp-cli/tests/interop.rs` |
| OpenTelemetry stack | [docker-compose/](docker-compose/) | n/a | **No** (OTLP export itself is tested against a local capture endpoint) |

Use absolute paths. Each harness spawns the server from its own working
directory.

**Client timeouts matter.** A `drop_response` fault leaves the request
unanswered until the client gives up, and how long that takes depends on the
harness. Codex documents a default `tool_timeout_sec` of 60. OpenCode documents
an `execution` timeout of 12 hours, and Claude Code documents `MCP_TOOL_TIMEOUT`.
Set a short tool timeout when you run lost-response scenarios against a real
agent.
