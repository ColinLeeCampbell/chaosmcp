# Architecture

```text
             ┌──────────────────────── chaosmcp proxy stdio ────────────────────────┐
 MCP client  │  client loop ── classify ── FaultEngine ── before-phase action ──▶ │  upstream MCP server
  (agent) ◀──│  downstream writer ◀── after-phase action ◀── correlate ◀── server loop │◀── (child process)
             │        │                                                            │
             │        └── Recorder ──▶ events.jsonl + live Stats ──▶ Report ◀── fixture state file
             └──────────────────────────────────────────────────────────────────────┘
                                   tracing spans + OTel metrics (optional OTLP)
```

## Crates

| Crate | Responsibility | Depends on transport? |
|---|---|---|
| `chaosmcp-core` | JSON-RPC classification, scenario DSL and validation, seeded fault engine, response construction, event model, redaction, fixture snapshot format, assertions, report aggregation | No |
| `chaosmcp-proxy` | stdio proxy runtime: child process, bidirectional forwarding, phases, delays, pending-request tracking, recorder, metrics | Yes (stdio) |
| `chaosmcp-test-server` | Stateful MCP fixture server and scripted MCP client | stdio |
| `chaosmcp-cli` | The `chaosmcp` binary: commands, telemetry setup, demo, end-to-end tests | — |

The handoff proposed separate `scenario` and `report` crates. They are
consolidated into `chaosmcp-core` for now ([ADR 0001](adr/0001-crate-layout.md)).

## Message flow

1. **Framing.** Both directions read newline-delimited frames with a hard size
   limit (`--max-message-bytes`, default 16 MiB). An oversized frame aborts the
   experiment, because a partial message cannot be forwarded safely.
2. **Classification.** Every frame is parsed only to classify it: request,
   notification, response, error response, batch, or invalid. Unmodified frames
   are forwarded as the **original bytes**, so unknown fields, key order and
   whitespace survive ([ADR 0002](adr/0002-raw-forwarding.md)).
3. **Client → server requests** go through the `FaultEngine`, and at most one
   rule fires per request.
   - `before_upstream` faults act here: delay the forward, drop it, answer with
     a synthetic response, or kill the upstream.
   - Otherwise the request is registered in the pending map (keyed by the
     canonical JSON of its id, so `1` ≠ `"1"`) and forwarded.
4. **Server → client responses** are correlated with the pending map.
   `after_upstream` faults act here: delay, drop, mutate, or kill.
5. **Everything else** passes through untouched and is recorded:
   notifications, server-initiated requests (sampling, elicitation, roots),
   client responses to them, batches, and invalid JSON.
6. **Delays** run in their own task per message, so a delayed message never
   blocks unrelated traffic. Undelayed messages keep their relative order.

## Process lifecycle

- The upstream runs with `Command::new(program).args(args)`. There is never a
  shell, and stdin, stdout and stderr are piped. `kill_on_drop` guarantees
  cleanup if the proxy itself fails.
- Upstream stderr is copied to the proxy's stderr. Proxy diagnostics use
  `tracing` on stderr. **stdout carries only MCP messages.**
- When the client closes stdin, the proxy closes the upstream's stdin after any
  queued messages, waits `--shutdown-grace-ms`, then kills the upstream.
- When the upstream exits, the proxy drains its remaining output and closes
  stdout. The client sees the same thing it would see from a crashed server.
- SIGINT or SIGTERM kills the upstream and finalises the report.
- An internal failure aborts the experiment, records `internal_error`, and
  makes the verdict INCONCLUSIVE at best.

## Bounded resources

| Resource | Bound |
|---|---|
| Message size | `--max-message-bytes` (abort on exceed) |
| Queues to each side | 1024 messages (back-pressure) |
| Pending requests | `--max-pending` (excess forwarded untracked; evidence marked incomplete) |
| Pending age | `--pending-timeout-secs` (expired entries evicted and recorded) |
| Recently dropped ids kept for cancel correlation | 256 |
| Event channel | bounded, producers wait (events are never dropped) |
| Metric label cardinality | 64 distinct tool names, then `_other` |
| Scenario file | 1 MiB |
| Fixture snapshot | 64 MiB |

## Evidence model

ChaosMCP keeps four outcomes apart:

| Outcome | Evidence |
|---|---|
| The upstream executed the operation | Fixture state file (`executions`, `resources`, `counters`), read from disk and never through the proxy |
| The upstream returned success | `upstream_response` events (`ok` / `tool_error` / `rpc_error`) |
| The client received success | `downstream_response` events (`delivered` / `modified` / `synthetic` / `dropped`) |
| The desired final state was reached | Fixture-state assertions |

What the agent *believes* is outside the proxy's view. The scripted client
reports it in the demo, but for a real agent it must come from the transcript.

See also: [fault-model.md](fault-model.md),
[protocol-compatibility.md](protocol-compatibility.md),
[observability.md](observability.md), and [adr/](adr/).
