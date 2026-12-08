# Protocol compatibility

ChaosMCP does **not** claim full MCP compatibility. This page lists what is
implemented and what has been tested.

## Transport

| Transport | Status |
|---|---|
| stdio (newline-delimited JSON-RPC) | Implemented and tested |
| Streamable HTTP | Not implemented (planned) |
| Legacy HTTP+SSE (2024-11-05) | Not planned |

## The proxy is version-agnostic

The proxy does not negotiate or validate protocol versions. It classifies
messages by JSON-RPC shape alone: `method` plus `id`, `method` without `id`,
`id` plus `result` or `error`, or an array. Anything it does not recognise is
forwarded byte-for-byte. Only `tools/call` (tool name in `params.name`) and
`notifications/cancelled` (`params.requestId`) get MCP-specific handling.

Because of this, the proxy has no dependency on the `initialize` handshake.
That matters for the **2026-07-28** revision, which replaces `initialize` with
`server/discover` and per-request `_meta` (SEP-2567). Those messages pass
through as ordinary requests and can be matched by method. **2026-07-28
traffic has not been tested**, because the fixture server does not implement
it yet.

| Revision | Notable for the proxy | Proxy | Fixture server | Tested |
|---|---|---|---|---|
| 2024-11-05 | baseline | passes through | `initialize` supported | fixture unit level only |
| 2025-03-26 | JSON-RPC batching | batches forwarded verbatim, never faulted | supported | batch pass-through tested |
| 2025-06-18 | batching removed; `structuredContent` | — | supported | — |
| 2025-11-25 | latest with `initialize` | — | supported (default) | **yes**: `rmcp` 3.12.1 requests 2026-07-28 in `initialize`, and the fixture negotiates it down to 2025-11-25 (asserted in `tests/interop.rs`) |
| 2026-07-28 | no `initialize`; `server/discover`; `_meta` | passes through | answers `server/discover` with `-32601` (legacy) | **no** |

The fixture answers `initialize` with the client's requested version when it
supports it, and with `2025-11-25` otherwise.

## Known limitations

- **Batches** are never faulted and their member requests are not correlated.
  Responses to batched requests are recorded as `unmatched_response`.
- **Server-initiated requests** (sampling, elicitation, roots) and the client's
  responses to them pass through and are never faulted.
- **Progress notifications** pass through and are not tied to requests.
- **Duplicate in-flight request ids** from the client are a protocol violation.
  The newer request replaces the older one in tracking, and a
  `duplicate_request_id` event is recorded.
- **Embedded newlines** in stdio messages are forbidden by the spec. Lines are
  framed on `\n`, and a CRLF line ending is forwarded unchanged.
- **Shutdown** closes the upstream's stdin, waits, then sends SIGKILL. There is
  no intermediate SIGTERM step yet.
