# ADR 0002: Forward raw bytes; do not use an MCP SDK in the proxy path

**Status:** accepted (2026-12-08)

An SDK such as `rmcp` parses messages into typed structures and re-serialises
them. That loses unknown fields, key order and formatting, rejects messages
from protocol revisions it does not know, and owns the request/response
lifecycle (ids, cancellation, the `initialize` handshake). A chaos proxy needs
the opposite: to observe traffic without changing it.

**Decision:** the proxy frames newline-delimited messages, parses each one into
a `serde_json::Value` **for classification only**, and forwards the **original
bytes** unless a fault replaces them. Synthetic and mutated messages are
re-serialised from a `Value` with `preserve_order`.

**Consequences.**

- No-fault transparency is exact, and the tests verify it byte-for-byte.
- New protocol revisions, such as 2026-07-28 with no `initialize`, pass through
  without code changes.
- `rmcp` is used where it fits: as the "standard client" in interop tests.
