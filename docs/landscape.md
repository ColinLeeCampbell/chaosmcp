# Landscape

Reviewed 2026-12-08. ChaosMCP is **not** the first chaos engineering project for
MCP. Two open-source projects already exist, and both are good. No code from
them was copied. Both are Apache-2.0, which would permit reuse with attribution
and NOTICE preservation, but none was needed.

## MCP-specific projects

### SmartAI/mcp-chaos (Python, Apache-2.0)

A transparent MCP proxy with fault injection for stdio and Streamable HTTP. It
has a strong focus on **real-agent benchmarks**: published per-model results
for retries, runaway loops and false success.

- Faults: `timeout`, `error`, `rate_limit`, `slow`, `empty`, `corrupt`,
  `inject` (prompt-injection content).
- JSONL recording, a single-file HTML report, and record & replay (hermetic
  tool mocks).
- Deterministic verdicts (`stopped`, `retried`, `runaway`), with a `--fail-on`
  CI gate.
- **Duplicate-write detection**, judged from traffic: an identical call on a
  write-like tool after a fault (`replayed_after_fault`), or one that ran to
  success twice (`double_executed`). It acknowledges that a cancelling client
  caps the finding at `replayed_after_fault`.
- Transcript correlation ("did the agent lie?"), a config doctor, and an
  efficiency/context-cost profile.

### ajinb/mcp-chaos (Python, Apache-2.0)

A research-oriented framework with a companion paper ("The Tool-Call Plane").
It has stdio and HTTP proxies (with SSE event-level faulting), plus an
**offline simulator** for agent workloads.

- Faults: latency, dropped tools, schema drift, partial results, registry
  inconsistency, iid errors, **correlated burst errors**, and server-scoped
  degradation episodes.
- Reliability SLIs: TCSR, ETA = A × C, SCR, TCAF (amplification), deadline
  adherence, blast radius.
- Resilience patterns (retry budgets, circuit breakers with half-open probes)
  evaluated in simulation.
- Fails safe: internal errors forward the original traffic unless `--strict`.

## General chaos tools

| Project | Relevance |
|---|---|
| **Toxiproxy** (Shopify) | TCP-level "toxics" (latency, bandwidth, timeout, reset) controlled through an API. It cannot see JSON-RPC, so it cannot target "the 3rd `create_resource` call" or distinguish a tool error from a protocol error. ChaosMCP borrows its model of a transparent proxy with composable faults. |
| **Chaos Mesh** | Kubernetes CRDs (`apiVersion/kind/metadata/spec`) for pod, network and IO faults. ChaosMCP's scenario format borrows that shape. Future Kubernetes integration could pair a Chaos Mesh network fault with ChaosMCP assertions. |
| **LitmusChaos** | Experiments with probes that verify steady state. This is the closest analogue to ChaosMCP's assertion phase. |
| **Jepsen** | Checks **observed history against system state**, not what clients were told. ChaosMCP's fixture-state assertions apply this idea at small scale. |
| **OpenTelemetry** | ChaosMCP uses the GenAI/MCP semantic conventions rather than inventing its own. |

## Overlap

| Capability | SmartAI | ajinb | ChaosMCP (MVP) |
|---|---|---|---|
| Transparent stdio proxy | ✓ | ✓ | ✓ (byte-for-byte when no fault applies) |
| Streamable HTTP | ✓ | ✓ | ✗ (planned) |
| Latency / errors / empty / corrupt results | ✓ | ✓ | ✓ |
| Prompt-injection content | ✓ | — | ✗ (`replace_result` can approximate it) |
| Seeded probabilistic faults | — | ✓ (seeded simulation) | ✓ (per-rule independent streams) |
| Occurrence-based sequencing | partial | bursts / episodes | ✓ |
| JSONL + report + CI gate | ✓ (HTML) | metrics | ✓ (JSON, text; exit codes) |
| Duplicate-write detection | heuristic, from traffic | — | **ground truth, from independent fixture state** |
| Real-agent benchmark results | ✓ | paper | ✗ (none published; none fabricated) |
| OpenTelemetry export | — | — | ✓ (traces + metrics, OTLP/HTTP) |
| Offline simulator | — | ✓ | ✗ |

## Where ChaosMCP is different

1. **Ground truth separated from what the client was told.** The fixture server
   persists state that ChaosMCP reads directly from disk, never through the
   proxy and never as an agent-callable tool. This tells apart four outcomes:
   the upstream executed, the upstream returned success, the client received
   success, and the final state is correct. Traffic heuristics cannot
   distinguish "re-sent an identical write" from "created a duplicate". ChaosMCP
   measures the duplicate itself.
2. **Explicit fault phases.** Every fault is `before_upstream` (not executed)
   or `after_upstream` (executed, then the response is altered), so
   `drop_request` and `drop_response` are separate, testable faults.
3. **INCONCLUSIVE as a first-class verdict.** Missing evidence, a truncated
   log or lost tracking never becomes a PASS.
4. **OpenTelemetry-native** observability, using upstream semantic conventions.
5. **A single static Rust binary** with no runtime, which suits CI.

## Opportunities

- Interoperate rather than compete: SmartAI's real-agent benchmarks and
  transcript correlation, and ajinb's correlated-fault models and SLIs, are
  complementary. A shared scenario or event format would help users.
- Port the correlated burst and episode models into the stateful scenario
  engine (Phase 5).
- Fixture adapters for real systems (databases, queues), so state assertions
  extend beyond the built-in fixture.
