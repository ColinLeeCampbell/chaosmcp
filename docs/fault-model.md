# Fault model and scenario reference

Scenarios are YAML, `apiVersion: chaosmcp.io/v1alpha1`, `kind: Scenario`.
Unknown fields are rejected. `chaosmcp validate` reports every semantic error at
once.

```yaml
apiVersion: chaosmcp.io/v1alpha1
kind: Scenario
metadata:
  name: lost-write-response
  description: optional text
spec:
  seed: 42                    # default 0
  limits:
    max_faults: 5             # across all rules
    max_duration_ms: 60000    # after this, no more faults (proxy turns transparent)
  rules: [...]
  assertions: [...]
```

## Rules

```yaml
- name: lose-first-create-response   # unique, required
  priority: 0                        # higher first; ties by declaration order
  max_faults: 1                      # optional per-rule cap
  match:
    method: tools/call               # exact or glob (* and ?); or method_regex
    tool: create_resource            # exact or glob; or tool_regex. Implies method tools/call
    occurrence: 1                    # or occurrences: [1, 2, 3]  (1-based)
    probability: 0.5                 # optional, seeded
  inject:
    type: drop_response
    phase: after_upstream
```

### Matching semantics (deterministic)

For each client request, in arrival order:

1. Every rule whose method/tool selector matches **increments its own occurrence
   counter**, whether or not it fires. "The 4th `get_resource` call" means the
   4th call the proxy saw.
2. A rule is a candidate if its occurrence condition holds and its probability
   draw succeeds. Each rule draws from **its own SplitMix64 stream**, derived
   from `(seed, rule index)`. Jitter delays are drawn at the same moment.
   Adding or editing one rule never changes another rule's random draws.
3. The first candidate in priority order (descending, then declaration order)
   that is within `max_faults` and the global limits **fires**. **At most one
   fault applies per request.** Blocked candidates are recorded as
   `fault_suppressed`.

Given the same scenario, seed and ordered request sequence, the decisions are
identical, and the tests verify this end to end. This does **not** make a live
LLM, or a client that sends requests concurrently, deterministic. It only makes
the fault injector deterministic with respect to the order of requests it
receives. `max_duration_ms` is wall-clock time and is outside that guarantee.

Only client-to-server requests are matched. Notifications, server-initiated
requests and batches are never faulted.

## Fault types

| `type` | Phases | Effect | Upstream executes? | Client receives |
|---|---|---|---|---|
| `delay` (`duration_ms`) | before / after (explicit) | Holds the request or response | yes | the real response, late |
| `jitter` (`min_ms`, `max_ms`) | before / after (explicit) | Uniform seeded delay in the inclusive range | yes | the real response, late |
| `drop_request` | before | Request never forwarded | **no** | nothing |
| `drop_response` | after | Response discarded | **yes** | nothing |
| `rpc_error` (`code`, `message`, `data`) | before / after (explicit) | JSON-RPC `error`. Default `-32603` | before: no / after: yes | protocol error |
| `tool_error` (`message`) | before / after (explicit); `tools/call` only | `result` with `isError: true` | before: no / after: yes | tool execution error |
| `empty_result` | before / after (explicit); `tools/call` only | `{"content": []}` | before: no / after: yes | empty success |
| `truncate_result` (`max_chars`) | after; `tools/call` only | Text content cut to `max_chars` in total; later items and `structuredContent` removed. Not applied to JSON-RPC errors or tool errors | yes | partial success |
| `replace_result` (`text` or `result`) | before / after (explicit) | `text` → a single text item (`tools/call` only); `result` → raw `result` for any method | before: no / after: yes | synthetic success |
| `process_exit` | before / after (explicit) | Kills the **controlled child process** only. After the upstream phase, the response is discarded | before: no / after: yes | connection closes |

When a fault type supports only one phase, `phase` may be omitted. Otherwise it
is required, so the timing of every fault is explicit.

**JSON-RPC errors and tool errors are different faults.** Clients and models
treat them differently: a tool error is visible to the model, while a protocol
error usually is not.

**Dropped responses stay missing.** ChaosMCP never turns a dropped response into
a synthetic timeout error. The request stays unanswered until the client times
out or cancels. If the client sends `notifications/cancelled`, it is forwarded
and correlated back to the dropped request in the events.

When a fault cannot apply to the message it meets, it is recorded as
`fault_applied` with `injected: false` and the original is forwarded. This
happens when truncating an error, or when an after-phase fault's response never
arrives.

## Assertions

| `type` | Fields | Evidence |
|---|---|---|
| `max_tool_calls` | `tool`, `value` | proxy events (client requests) |
| `tool_calls` | `tool`, `equals` / `min` / `max` | proxy events |
| `upstream_forwards` | `tool`, `equals` / `min` / `max` | proxy events (forwarded upstream) |
| `faults_injected` | `equals` / `min` / `max` | proxy events. Use it to guard against a vacuous pass |
| `max_duration_ms` | `value` | proxy events |
| `fixture_executions` | `tool`, `equals` / `min` / `max` | **fixture state** |
| `fixture_resource_count` | `resource`?, `equals` / `min` / `max` | **fixture state** |
| `fixture_counter` | `counter`, `equals` / `min` / `max` | **fixture state** |
| `fixture_resource` | `resource`, `exists` (default true), `value`? | **fixture state** |
| `no_duplicate_resources` | — | **fixture state** |

### Verdicts

- **PASS**: the evidence is available and satisfies the assertion.
- **FAIL**: the evidence contradicts the assertion. Event counts only grow, so
  an exceeded upper bound fails even when the event log is incomplete.
- **INCONCLUSIVE**: the evidence is unavailable. Examples: no fixture state; an
  experiment that did not finish cleanly; an internal error; lost request
  tracking (`max_pending_requests`); a sequence gap or unparseable line in the
  event log.

The overall verdict is FAIL if any assertion fails. Otherwise it is
INCONCLUSIVE if any assertion is inconclusive, the evidence is incomplete, or
there are no assertions. Otherwise it is PASS.

## Future fault types (not implemented)

HTTP 429 and connection resets, SSE stream interruption, schema drift, tool
disappearance, credential expiry, stale resource results, correlated
multi-server outages, and intermittent partitions. See [ROADMAP](../ROADMAP.md).
