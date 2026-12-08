# Generic stdio MCP clients

Any client that launches a stdio MCP server can use ChaosMCP. Replace

    command: /path/to/server, args: [A, B]

with

    command: /path/to/chaosmcp
    args: [proxy, stdio, --scenario, /abs/scenario.yaml, --events, /abs/events.jsonl, --, /path/to/server, A, B]

The upstream command runs directly, never through a shell. Diagnostics go to
stderr; stdout carries only MCP messages.

Without `--scenario`, the proxy injects no faults and forwards every message
byte-for-byte. You can still use `--events` to record traffic.

Tested clients: the official Rust SDK (`rmcp` 3.12), plus ChaosMCP's own
scripted client (`chaosmcp-test-server::client`).
