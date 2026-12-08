# Observability

ChaosMCP works without any collector. JSONL events and the JSON report are the
primary record. OpenTelemetry export is optional: pass `--otlp-endpoint
http://host:4318`, or `--otlp` to use the standard `OTEL_EXPORTER_OTLP_*`
environment variables. The transport is OTLP/HTTP protobuf.

**Limitation:** the binary includes no TLS stack, so only `http://` endpoints
work, which typically means a local or sidecar collector. Export to `https://`
endpoints is on the roadmap.

## Attribute naming

MCP semantic conventions now live in the OpenTelemetry **GenAI**
semantic-conventions repository. ChaosMCP follows them where they apply:

| Attribute | Source |
|---|---|
| `mcp.method.name` | OTel GenAI/MCP semconv |
| `gen_ai.tool.name` | OTel GenAI semconv. The handoff proposed `mcp.tool.name`; the convention uses this name |
| `jsonrpc.request.id` | OTel semconv (spans only, never metrics) |
| `network.transport` = `pipe` | OTel semconv |
| `chaosmcp.experiment.id`, `chaosmcp.scenario.name`, `chaosmcp.fault.type`, `chaosmcp.fault.phase`, `chaosmcp.fault.rule`, `chaosmcp.fault.injected`, `chaosmcp.correlation.id`, `chaosmcp.upstream.outcome`, `chaosmcp.downstream.outcome`, `chaosmcp.verdict` | ChaosMCP-specific |

## Traces

- `chaosmcp experiment`: the root span for the whole run.
  - `{method} {tool}` (`mcp.request`, kind server): one per client request.
    - `chaosmcp.fault.match`: rule evaluation.
    - `upstream forward` (kind client): from forwarding to the upstream response.
    - `chaosmcp.fault.delay`: time spent held by a delay fault.
  - `chaosmcp.assertions`: assertion evaluation, with an event per assertion.

## Metrics

| Metric | Type | Attributes |
|---|---|---|
| `chaosmcp.tool.calls` | counter | `mcp.method.name`, `gen_ai.tool.name`, `chaosmcp.stage` (`upstream` / `downstream`), `chaosmcp.outcome` |
| `chaosmcp.faults.injected` | counter | method, tool, `chaosmcp.fault.type`, `chaosmcp.fault.phase` |
| `chaosmcp.tool.duration` | histogram (s) | method, tool, stage |
| `chaosmcp.experiment.duration` | histogram (s) | — |
| `chaosmcp.assertions.evaluated` | counter | `chaosmcp.assertion.type`, `chaosmcp.verdict` |
| `chaosmcp.pending.requests` | up-down counter | — |

Upstream outcomes (`ok`, `tool_error`, `rpc_error`) and downstream delivery
outcomes (`delivered`, `modified`, `synthetic`, `dropped`) are recorded
separately. Request ids, experiment ids and arguments never appear as metric
labels. Tool names come from client input, so at most 64 distinct names are
used as labels and the rest become `_other`.

## Events (JSONL)

Each line has `seq` (strictly increasing, authoritative order), `ts` (RFC 3339
UTC), `experiment_id` and `event`. Event kinds: `experiment_started`,
`request_received`, `fault_decided`, `fault_suppressed`, `fault_applied`,
`upstream_forwarded`, `upstream_response`, `downstream_response`, `cancelled`,
`notification`, `passthrough`, `pending_expired`, `limit_reached`,
`upstream_exited`, `internal_error`, `experiment_finished`.

**Redaction.** By default, events contain no arguments, results, environment
variables, or upstream arguments; only the upstream program's file name is
recorded. `--capture-payloads` adds params and results, with values under
sensitive-looking keys (`password`, `token`, `secret`, `authorization`,
`api_key`, `cookie`, `credential`, `session`, …) replaced by `[REDACTED]`.
Key-based redaction cannot catch secrets embedded in free text, so do not
capture payloads from production data.
