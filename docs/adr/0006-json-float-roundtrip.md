# ADR 0006: Exact float round-trips in events

**Status:** accepted (2026-12-08)

`chaosmcp report` rebuilds a report from JSONL and must match the live report
exactly. Without the `float_roundtrip` feature, `serde_json`'s float parser can
be off by one ULP. In about 1 run in 25, a summed latency differed between the
live and offline reports.

**Decision:** enable `serde_json/float_roundtrip`, and round durations to
microsecond precision when recording. A regression test round-trips 500
pseudo-random durations.
