# Local OpenTelemetry demo

`docker-compose.yaml` starts Jaeger with an OTLP/HTTP receiver. Untested in
this repository's CI. ChaosMCP's OTLP export is tested against a local capture
endpoint instead (`crates/chaosmcp-cli/tests/otlp.rs`).

```bash
docker compose -f examples/docker-compose/docker-compose.yaml up -d
cargo build --release
./target/release/chaosmcp proxy stdio --otlp-endpoint http://localhost:4318 \
  --scenario scenarios/burst-failure.yaml -- ./target/release/chaosmcp fixture-server
```

Pin a Jaeger image tag you have verified. The tag in the compose file is an
example.
