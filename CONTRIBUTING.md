# Contributing

Thanks for helping. ChaosMCP is Apache-2.0. By contributing, you agree that
your work is licensed under it.

## Development

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo run -p chaosmcp-cli -- demo
```

The test suite needs no network, API keys or LLM, and must stay that way.
Experiments with real agents belong in separately documented, optional tests.

## Ground rules

- Write tests with every feature. Behaviour that touches the proxy needs an
  end-to-end test in `crates/chaosmcp-cli/tests/`.
- No `unwrap()` or `expect()` outside tests (enforced by clippy).
- Diagnostics go to stderr. **Never write to stdout from the proxy path.**
- Bound every queue, buffer and map that client or server input can grow.
- Keep metric attributes low-cardinality.
- Never record payloads by default.
- Do not report test or benchmark results that were not actually produced.
- Do not claim protocol or harness compatibility that is not tested. Update
  `docs/protocol-compatibility.md` and `ROADMAP.md`.
- Record significant design decisions as an ADR in `docs/adr/`.
- Before copying code from another project, check its license and keep its
  attribution.
