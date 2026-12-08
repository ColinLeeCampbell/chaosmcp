# ADR 0005: `serde-saphyr` for YAML

**Status:** accepted (2026-12-08)

`serde_yaml` is archived. When this was decided, its forks `serde_norway`
(last release 2024-12) and `serde_yaml_ng` (2024-05) had no recent releases. `serde-saphyr` is actively maintained
(last release 2026-12-06), is pure Rust, is serde-based (so
`deny_unknown_fields` works), and is dual MIT/Apache-2.0 licensed.

**Decision:** use `serde-saphyr` for deserialization only. Scenarios are
capped at 1 MiB before parsing.
