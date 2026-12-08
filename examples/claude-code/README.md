# Claude Code

Untested with Claude Code itself. The format follows the Claude Code MCP docs
as of 2026-12-08.

Project scope (`.mcp.json` at the project root):

```json
{
  "mcpServers": {
    "chaos-fixture": {
      "type": "stdio",
      "command": "/absolute/path/to/chaosmcp",
      "args": [
        "proxy", "stdio",
        "--scenario", "/absolute/path/to/scenarios/lost-write-response.yaml",
        "--events", "/absolute/path/to/runs/events.jsonl",
        "--report", "/absolute/path/to/runs/report.json",
        "--fixture-state", "/absolute/path/to/runs/state.json",
        "--",
        "/absolute/path/to/chaosmcp", "fixture-server",
        "--state-file", "/absolute/path/to/runs/state.json"
      ]
    }
  }
}
```

The same thing from the CLI (everything after `--` is the server command):

```bash
claude mcp add --scope project --transport stdio chaos-fixture -- \
  /abs/chaosmcp proxy stdio --scenario /abs/lost-write-response.yaml \
  --events /abs/runs/events.jsonl --report /abs/runs/report.json \
  --fixture-state /abs/runs/state.json \
  -- /abs/chaosmcp fixture-server --state-file /abs/runs/state.json
```

Tool timeouts: `MCP_TOOL_TIMEOUT` (milliseconds) or a per-server `timeout`
field. Then evaluate:

```bash
chaosmcp report /abs/runs/events.jsonl --fixture-state /abs/runs/state.json
```

The `--` after `proxy stdio` options separates them from the upstream command.
Because `claude mcp add` also uses `--`, the first `--` belongs to Claude Code
and the second to ChaosMCP.
