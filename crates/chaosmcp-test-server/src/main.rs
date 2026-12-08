//! `chaosmcp-test-server`: the ChaosMCP stateful MCP fixture over stdio.
//!
//! Usage: `chaosmcp-test-server [--state-file PATH]`

use std::path::PathBuf;

use chaosmcp_test_server::server::{FixtureConfig, run};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut config = FixtureConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state-file" => {
                let path = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--state-file requires a path"))?;
                config.state_file = Some(PathBuf::from(path));
            }
            "-h" | "--help" => {
                eprintln!("usage: chaosmcp-test-server [--state-file PATH]");
                return Ok(());
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }
    run(config, tokio::io::stdin(), tokio::io::stdout()).await
}
