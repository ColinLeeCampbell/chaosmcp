//! The `chaosmcp` command-line interface.

mod demo;
mod telemetry;

use std::ffi::OsString;
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use chaosmcp_core::assertion::Verdict;
use chaosmcp_core::report::{Stats, build_report, render_text};
use chaosmcp_core::scenario::Scenario;
use chaosmcp_proxy::{ProxyConfig, ProxyError, run_stdio};
use clap::{Args, Parser, Subcommand, ValueEnum};

/// Documented process exit codes.
pub mod exit {
    /// Success; for verdict-producing commands, the verdict was PASS.
    pub const SUCCESS: u8 = 0;
    /// At least one assertion FAILED.
    pub const ASSERTION_FAILED: u8 = 1;
    /// Command-line usage error (reported by the argument parser).
    pub const USAGE: u8 = 2;
    /// The verdict was INCONCLUSIVE.
    pub const INCONCLUSIVE: u8 = 3;
    /// The scenario or other configuration is invalid, or the upstream could
    /// not be started.
    pub const INVALID_CONFIG: u8 = 4;
    /// Internal error; the experiment was aborted.
    pub const INTERNAL: u8 = 5;
}

const LOST_WRITE_SCENARIO: &str = include_str!("../../../scenarios/lost-write-response.yaml");

#[derive(Parser)]
#[command(
    name = "chaosmcp",
    version,
    about = "Break your agent infrastructure before production does.",
    long_about = "Protocol-aware chaos engineering for MCP. ChaosMCP sits between an MCP client and server, injects controlled faults, records what happened, and verifies the resulting system state.\n\nExit codes: 0 success/PASS, 1 assertion FAIL, 2 usage error, 3 INCONCLUSIVE, 4 invalid configuration, 5 internal error."
)]
struct Cli {
    /// Increase diagnostic verbosity on stderr (-v info, -vv debug).
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    verbose: u8,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write an example scenario file.
    Init {
        #[arg(default_value = "chaosmcp-scenario.yaml")]
        path: PathBuf,
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Validate one or more scenario files.
    Validate {
        #[arg(required = true)]
        scenarios: Vec<PathBuf>,
    },
    /// Run the fault-injecting proxy.
    #[command(subcommand)]
    Proxy(ProxyCommand),
    /// Build a report from a recorded JSONL event log.
    Report(ReportArgs),
    /// Run a self-contained lost-write experiment (no network, keys or LLM).
    Demo {
        /// Keep the working directory with events, reports and fixture state.
        #[arg(long)]
        keep: bool,
        /// Print machine-readable results.
        #[arg(long)]
        json: bool,
    },
    /// Print version information.
    Version,
    /// Run the built-in stateful MCP fixture server on stdio.
    #[command(hide = true)]
    FixtureServer {
        #[arg(long)]
        state_file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ProxyCommand {
    /// Proxy an MCP server spawned as a child process over stdio.
    Stdio(ProxyStdioArgs),
}

#[derive(Args)]
struct ProxyStdioArgs {
    /// Scenario file. Without one, the proxy is transparent and injects no faults.
    #[arg(long)]
    scenario: Option<PathBuf>,
    /// Write JSONL experiment events to this file.
    #[arg(long)]
    events: Option<PathBuf>,
    /// Write the JSON report to this file when the experiment ends.
    #[arg(long)]
    report: Option<PathBuf>,
    /// Fixture state file to read, bypassing the proxy, for assertions.
    #[arg(long)]
    fixture_state: Option<PathBuf>,
    /// Record request params and results (with sensitive keys redacted).
    #[arg(long)]
    capture_payloads: bool,
    #[arg(long, default_value_t = 16 * 1024 * 1024)]
    max_message_bytes: usize,
    /// Maximum requests tracked while awaiting a response.
    #[arg(long, default_value_t = 4096)]
    max_pending: usize,
    /// Forget a forwarded request after this many seconds without a response.
    #[arg(long, default_value_t = 600)]
    pending_timeout_secs: u64,
    /// After the client disconnects, wait this long for the upstream to exit.
    #[arg(long, default_value_t = 5000)]
    shutdown_grace_ms: u64,
    #[command(flatten)]
    otlp: OtlpArgs,
    /// Upstream server command and arguments, after `--`. Run without a shell.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    command: Vec<OsString>,
}

#[derive(Args, Clone, Default)]
pub struct OtlpArgs {
    /// Export traces and metrics over OTLP/HTTP. Uses the standard
    /// OTEL_EXPORTER_OTLP_* environment variables unless --otlp-endpoint is set.
    #[arg(long)]
    pub otlp: bool,
    /// OTLP/HTTP base endpoint, e.g. http://localhost:4318 (implies --otlp).
    #[arg(long)]
    pub otlp_endpoint: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Text,
    Json,
}

#[derive(Args)]
struct ReportArgs {
    /// JSONL event log written by `chaosmcp proxy --events`.
    events: PathBuf,
    #[arg(long, value_enum, default_value_t = Format::Text)]
    format: Format,
    /// Fixture state file for fixture assertions.
    #[arg(long)]
    fixture_state: Option<PathBuf>,
    /// Evaluate this scenario's assertions instead of the recorded one.
    #[arg(long)]
    scenario: Option<PathBuf>,
    /// Write the report here instead of stdout.
    #[arg(long, short)]
    output: Option<PathBuf>,
}

fn verdict_code(v: Verdict) -> u8 {
    match v {
        Verdict::Pass => exit::SUCCESS,
        Verdict::Fail => exit::ASSERTION_FAILED,
        Verdict::Inconclusive => exit::INCONCLUSIVE,
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let code = match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("chaosmcp: error: {e:#}");
            exit::INTERNAL
        }
    };
    ExitCode::from(code)
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to start async runtime")
}

#[allow(clippy::print_stdout)]
fn run(cli: Cli) -> anyhow::Result<u8> {
    match cli.command {
        Command::Version => {
            println!("chaosmcp {}", chaosmcp_core::VERSION);
            println!("scenario apiVersion: {}", chaosmcp_core::API_VERSION);
            println!("transports: stdio");
            println!(
                "fixture MCP protocol revisions: {}",
                chaosmcp_test_server::server::SUPPORTED_PROTOCOL_VERSIONS.join(", ")
            );
            println!(
                "otlp export: {}",
                if cfg!(feature = "otlp") {
                    "available"
                } else {
                    "not compiled in"
                }
            );
            Ok(exit::SUCCESS)
        }
        Command::Init { path, force } => {
            if path.exists() && !force {
                eprintln!(
                    "chaosmcp: {} already exists (use --force to overwrite)",
                    path.display()
                );
                return Ok(exit::INVALID_CONFIG);
            }
            std::fs::write(&path, LOST_WRITE_SCENARIO)
                .with_context(|| format!("writing {}", path.display()))?;
            println!("wrote {}", path.display());
            println!("next: chaosmcp validate {}", path.display());
            Ok(exit::SUCCESS)
        }
        Command::Validate { scenarios } => {
            let mut code = exit::SUCCESS;
            for path in scenarios {
                match Scenario::load(&path) {
                    Ok(s) => println!(
                        "{}: OK ({} rule(s), {} assertion(s))",
                        path.display(),
                        s.rules.len(),
                        s.scenario.spec.assertions.len()
                    ),
                    Err(e) => {
                        eprintln!("{}: {e}", path.display());
                        code = exit::INVALID_CONFIG;
                    }
                }
            }
            Ok(code)
        }
        Command::Report(args) => report(args),
        Command::Proxy(ProxyCommand::Stdio(args)) => proxy_stdio(args, cli.verbose),
        Command::Demo { keep, json } => {
            telemetry::init(&OtlpArgs::default(), cli.verbose)?;
            let rt = runtime()?;
            let code = rt.block_on(demo::run(keep, json, LOST_WRITE_SCENARIO))?;
            Ok(code)
        }
        Command::FixtureServer { state_file } => {
            let rt = runtime()?;
            let config = chaosmcp_test_server::server::FixtureConfig { state_file };
            rt.block_on(chaosmcp_test_server::server::run(
                config,
                tokio::io::stdin(),
                tokio::io::stdout(),
            ))?;
            rt.shutdown_timeout(Duration::from_millis(100));
            Ok(exit::SUCCESS)
        }
    }
}

fn report(args: ReportArgs) -> anyhow::Result<u8> {
    let scenario = match &args.scenario {
        Some(p) => match Scenario::load(p) {
            Ok(s) => Some(s.scenario),
            Err(e) => {
                eprintln!("{}: {e}", p.display());
                return Ok(exit::INVALID_CONFIG);
            }
        },
        None => None,
    };
    let file = std::fs::File::open(&args.events)
        .with_context(|| format!("opening {}", args.events.display()))?;
    let stats = Stats::from_jsonl(BufReader::new(file))
        .with_context(|| format!("reading {}", args.events.display()))?;
    let report = build_report(stats, scenario.as_ref(), args.fixture_state.as_deref());
    let rendered = match args.format {
        Format::Json => serde_json::to_string_pretty(&report)? + "\n",
        Format::Text => render_text(&report),
    };
    match &args.output {
        Some(p) => {
            std::fs::write(p, rendered).with_context(|| format!("writing {}", p.display()))?
        }
        None => std::io::stdout().write_all(rendered.as_bytes())?,
    }
    Ok(verdict_code(report.verdict))
}

fn proxy_stdio(args: ProxyStdioArgs, verbose: u8) -> anyhow::Result<u8> {
    let scenario = match &args.scenario {
        Some(p) => match Scenario::load(p) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("chaosmcp: {}: {e}", p.display());
                return Ok(exit::INVALID_CONFIG);
            }
        },
        None => None,
    };
    let mut command = args.command.into_iter();
    let Some(program) = command.next() else {
        eprintln!("chaosmcp: an upstream command is required after `--`");
        return Ok(exit::USAGE);
    };
    let mut config = ProxyConfig::new(program, command.collect());
    config.scenario = scenario;
    config.events_path = args.events;
    config.report_path = args.report;
    config.fixture_state = args.fixture_state;
    config.capture_payloads = args.capture_payloads;
    config.max_message_bytes = args.max_message_bytes.max(1024);
    config.max_pending = args.max_pending.max(1);
    config.pending_timeout = Duration::from_secs(args.pending_timeout_secs.max(1));
    config.shutdown_grace = Duration::from_millis(args.shutdown_grace_ms);

    // Telemetry is initialised before the runtime: the OTLP HTTP client uses
    // its own threads and must not be created inside an async context.
    let telemetry = telemetry::init(&args.otlp, verbose)?;
    let rt = runtime()?;
    let result = rt.block_on(run_stdio(config, tokio::io::stdin(), tokio::io::stdout()));
    // Reading stdin occupies a blocking thread that cannot be cancelled.
    rt.shutdown_timeout(Duration::from_millis(200));
    telemetry.shutdown();
    match result {
        Ok(outcome) => {
            tracing::info!(
                experiment = %outcome.experiment_id,
                verdict = outcome.report.verdict.as_str(),
                "experiment finished"
            );
            if let Some(e) = outcome.internal_error {
                eprintln!("chaosmcp: experiment aborted: {e}");
                return Ok(exit::INTERNAL);
            }
            Ok(exit::SUCCESS)
        }
        Err(e @ ProxyError::Spawn { .. }) => {
            eprintln!("chaosmcp: {e}");
            Ok(exit::INVALID_CONFIG)
        }
        Err(e) => {
            eprintln!("chaosmcp: {e}");
            Ok(exit::INTERNAL)
        }
    }
}
