# ADR 0004: Independent fixture state as assertion ground truth

**Status:** accepted (2026-12-08)

A successful response proves nothing about side effects, and a missing response
does not prove that nothing happened. Assertions about side effects need a
source of truth that the fault injector cannot alter and the agent cannot call.

**Decision:** the fixture server writes a versioned JSON snapshot
(`chaosmcp.io/fixture-state/v1`) after every tool execution, atomically (write
to a temporary file, then rename). The snapshot holds resources, counters,
per-tool execution counts and idempotency keys. ChaosMCP reads it directly from
disk after the experiment. It is not exposed as an MCP tool.

**Consequences.** Duplicate side effects are measured, not inferred. Fixture
assertions are INCONCLUSIVE when no snapshot is available. Future adapters (for
databases or queues) can provide the same snapshot interface for real systems.
