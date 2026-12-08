# ChaosMCP

**Break your agent infrastructure before production does.**

ChaosMCP is a protocol-aware chaos engineering proxy for the
[Model Context Protocol](https://modelcontextprotocol.io). It sits between an
MCP client (your agent) and an MCP server. It injects controlled,
reproducible faults, records exactly what happened, and then checks the
**actual system state**, not just what the agent was told.

> Status: **v0.1 MVP**, stdio only. See [ROADMAP.md](ROADMAP.md) for what
> works, what doesn't, and what's next. Not the first MCP chaos tool: see
> [docs/landscape.md](docs/landscape.md) for prior work and how this one differs.

## Why

When a tool call times out, did the write happen?

| Outcome | Seen by |
|---|---|
| 1. The upstream executed the operation | fixture state (independent) |
| 2. The upstream returned success | proxy |
| 3. The client received success | proxy |
| 4. The desired final state was reached | fixture state (independent) |

These are four separate facts. An agent that retries a write whose *response*
was lost creates a duplicate. ChaosMCP makes that failure reproducible and
detects it from ground truth.

## Quickstart (no API keys, network or model)

```bash
cargo build --release
./target/release/chaosmcp demo
```

Real output from this repository:

```text
client strategy      attempts  got success resp believes created upstream executed resources exist  verdict
naive-retry                 2              true             true                 2               2  FAIL
idempotency-key             2              true             true                 2               1  PASS
verify-before-retry         1             false             true                 1               1  PASS
```

The response to the first `create_resource` is dropped **after** the fixture
executed it. All three clients end up believing the resource exists. Only the
independently read fixture state shows that the naive retry created two.

## Use it with any stdio MCP server

```bash
chaosmcp init my-scenario.yaml          # writes an example scenario
chaosmcp validate my-scenario.yaml

chaosmcp proxy stdio \
  --scenario my-scenario.yaml \
  --events runs/events.jsonl \
  --report runs/report.json \
  -- /path/to/your-mcp-server --its --args

chaosmcp report runs/events.jsonl --format text
```

Point your agent's MCP configuration at `chaosmcp` instead of the server:

```json
{
  "mcpServers": {
    "chaos-fixture": {
      "command": "chaosmcp",
      "args": ["proxy", "stdio", "--scenario", "/abs/scenario.yaml",
               "--", "/abs/path/to/server"]
    }
  }
}
```

There are examples for [Claude Code](examples/claude-code/),
[Codex](examples/codex/), [OpenCode](examples/opencode/) and
[generic clients](examples/generic/). Their config formats were checked against
current docs, but the harnesses themselves are **not yet integration-tested**.
The official Rust SDK client (`rmcp`) is tested end to end.

Without `--scenario`, ChaosMCP injects nothing and forwards every byte
unchanged.

## Scenarios

```yaml
apiVersion: chaosmcp.io/v1alpha1
kind: Scenario
metadata:
  name: lost-write-response
spec:
  seed: 42
  limits: { max_faults: 5, max_duration_ms: 60000 }
  rules:
    - name: lose-first-create-response
      match: { tool: create_resource, occurrence: 1 }
      inject: { type: drop_response, phase: after_upstream }
  assertions:
    - { type: faults_injected, min: 1 }
    - { type: fixture_resource_count, resource: demo-resource, equals: 1 }
    - { type: no_duplicate_resources }
    - { type: max_tool_calls, tool: create_resource, value: 3 }
```

Fault types: `delay`, `jitter`, `drop_request`, `drop_response`, `rpc_error`,
`tool_error`, `empty_result`, `truncate_result`, `replace_result`,
`process_exit`. Each one applies either `before_upstream` (not executed) or
`after_upstream` (executed, then the response is altered).

Matching supports exact, glob and regex selectors, occurrences, seeded
probability, priorities, and per-rule and global limits. With the same scenario,
seed and request order, the fault decisions are identical. Full reference:
[docs/fault-model.md](docs/fault-model.md).

## Verdicts and exit codes

Assertions return **PASS**, **FAIL** or **INCONCLUSIVE**. Missing evidence
(no fixture state, a truncated log, an aborted run) is INCONCLUSIVE, never PASS.

| Code | Meaning |
|---|---|
| 0 | success / PASS |
| 1 | an assertion FAILED |
| 2 | command-line usage error |
| 3 | INCONCLUSIVE |
| 4 | invalid configuration (including an upstream that cannot be started) |
| 5 | internal error (experiment aborted) |

`chaosmcp report` exits with the verdict code, so it can gate CI.
`chaosmcp proxy stdio` exits 0 unless it hit an internal or configuration
error, because MCP clients treat a server's non-zero exit as a crash.

## Observability

- **JSONL events**: monotonic `seq`, timestamps, correlation ids, fault
  decisions, and upstream versus downstream outcomes. Payloads are **not**
  recorded by default. `--capture-payloads` records them with sensitive keys
  redacted.
- **JSON reports**: configuration, seed, fault summary, per-tool statistics,
  assertion results and verdict.
- **OpenTelemetry**: `--otlp-endpoint http://localhost:4318` exports traces
  and metrics using the GenAI/MCP semantic conventions (`mcp.method.name`,
  `gen_ai.tool.name`, …). No collector is required for anything else. See
  [docs/observability.md](docs/observability.md).

## Safety

ChaosMCP is for authorized development and test environments.

- Faults run only when you pass a scenario. The upstream is always explicit and
  is executed without a shell.
- `process_exit` kills only the proxy's own child process.
- The proxy never retries anything itself.
- Experiments are bounded (`max_faults`, `max_duration_ms`, message size,
  pending requests). An internal failure aborts the experiment instead of
  contaminating results.

See [SECURITY.md](SECURITY.md).

## Documentation

[Architecture](docs/architecture.md) ·
[Fault model](docs/fault-model.md) ·
[Protocol compatibility](docs/protocol-compatibility.md) ·
[Observability](docs/observability.md) ·
[Landscape](docs/landscape.md) ·
[ADRs](docs/adr/) ·
[Roadmap](ROADMAP.md)

## License

Apache-2.0. See [LICENSE](LICENSE).
