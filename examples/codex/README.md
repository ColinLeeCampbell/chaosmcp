# Codex CLI

See [`config.toml`](config.toml). Untested with Codex. The key names come from
a summary of the Codex MCP docs (2026-12-08), so check them against your Codex
version.

CLI alternative:

```bash
codex mcp add chaos-fixture -- /abs/chaosmcp proxy stdio \
  --scenario /abs/lost-write-response.yaml --events /abs/runs/events.jsonl \
  --report /abs/runs/report.json --fixture-state /abs/runs/state.json \
  -- /abs/chaosmcp fixture-server --state-file /abs/runs/state.json
```
