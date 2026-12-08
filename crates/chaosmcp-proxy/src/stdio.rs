//! The stdio MCP proxy.
//!
//! ```text
//!  client ──stdin──▶ [client loop] ──▶ upstream writer ──▶ child stdin
//!  client ◀─stdout── downstream writer ◀── [server loop] ◀── child stdout
//!                                  child stderr ──▶ our stderr
//! ```
//!
//! Unmodified messages are forwarded byte-for-byte; parsing is used only for
//! classification. Delays are implemented by spawning a task per delayed
//! message, so a delayed message never blocks unrelated traffic. Diagnostics
//! go to stderr via `tracing`; stdout carries only MCP messages.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chaosmcp_core::engine::{Decision, FaultEngine, RequestInfo};
use chaosmcp_core::event::{Direction, DownstreamOutcome, EventBody, UpstreamOutcome, redact};
use chaosmcp_core::fault::{self, Action};
use chaosmcp_core::jsonrpc::{Message, MessageKind, RequestId};
use chaosmcp_core::report::{Report, build_report};
use chaosmcp_core::scenario::{CompiledScenario, Phase};
use serde_json::Value;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{Instrument, Span, field};

use crate::metrics::Metrics;
use crate::recorder::Recorder;

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    /// Upstream program. Executed directly, never through a shell.
    pub program: OsString,
    pub args: Vec<OsString>,
    /// `None` runs in transparent mode with fault injection disabled.
    pub scenario: Option<CompiledScenario>,
    pub events_path: Option<PathBuf>,
    pub report_path: Option<PathBuf>,
    pub fixture_state: Option<PathBuf>,
    /// Record (redacted) request params and results in events.
    pub capture_payloads: bool,
    pub max_message_bytes: usize,
    pub max_pending: usize,
    pub pending_timeout: Duration,
    pub shutdown_grace: Duration,
    pub queue_capacity: usize,
}

impl ProxyConfig {
    pub fn new(program: impl Into<OsString>, args: Vec<OsString>) -> Self {
        Self {
            program: program.into(),
            args,
            scenario: None,
            events_path: None,
            report_path: None,
            fixture_state: None,
            capture_payloads: false,
            max_message_bytes: 16 * 1024 * 1024,
            max_pending: 4096,
            pending_timeout: Duration::from_secs(600),
            shutdown_grace: Duration::from_secs(5),
            queue_capacity: 1024,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("failed to start upstream {program:?}: {source}")]
    Spawn {
        program: OsString,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to open event log: {0}")]
    Events(#[source] std::io::Error),
    #[error("failed to write report: {0}")]
    Report(String),
}

/// The result of a proxy run.
#[derive(Debug)]
pub struct ProxyOutcome {
    pub experiment_id: String,
    pub report: Report,
    /// Set when the experiment was aborted because of an internal failure.
    pub internal_error: Option<String>,
}

struct Pending {
    correlation_id: u64,
    method: String,
    tool: Option<String>,
    received_at: Instant,
    forwarded_at: Instant,
    after: Option<Decision>,
    span: Span,
    upstream_span: Span,
}

struct Ctx {
    recorder: Recorder,
    metrics: Metrics,
    started: Instant,
    capture: bool,
    max_pending: usize,
    pending: Mutex<HashMap<RequestId, Pending>>,
    next_correlation: AtomicU64,
    kill_tx: mpsc::Sender<()>,
    killed_by_fault: AtomicBool,
    pending_limit_reported: AtomicBool,
    duration_limit_reported: AtomicBool,
    fault_limit_reported: AtomicBool,
    delayed: Mutex<JoinSet<()>>,
    /// Recently dropped requests, so a later cancellation can be correlated.
    recent_dropped: Mutex<VecDeque<(RequestId, u64)>>,
    shutdown: watch::Receiver<bool>,
    experiment_span: Span,
}

impl Ctx {
    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<RequestId, Pending>> {
        // A poisoned lock means a panic elsewhere; the data is still usable
        // and the panic itself aborts the experiment.
        self.pending.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn spawn_delayed<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut set = self.delayed.lock().unwrap_or_else(|p| p.into_inner());
        set.spawn(fut);
        while set.try_join_next().is_some() {}
    }

    fn remember_dropped(&self, id: RequestId, correlation_id: u64) {
        let mut q = self
            .recent_dropped
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if q.len() >= RECENT_DROPPED {
            q.pop_front();
        }
        q.push_back((id, correlation_id));
    }

    fn correlate(&self, id: &RequestId) -> Option<u64> {
        if let Some(p) = self.pending().get(id) {
            return Some(p.correlation_id);
        }
        let q = self
            .recent_dropped
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        q.iter().rev().find(|(k, _)| k == id).map(|(_, c)| *c)
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

const RECENT_DROPPED: usize = 256;

/// Milliseconds rounded to microsecond precision.
fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1_000_000.0).round() / 1000.0
}

fn new_experiment_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(now.as_nanos());
    h.write_u32(std::process::id());
    format!("exp-{:x}-{:08x}", now.as_millis(), h.finish() as u32)
}

enum Frame {
    Data,
    Eof,
    TooLarge,
}

/// Read one newline-delimited frame into `buf` (including the newline),
/// reading at most `max + 1` bytes.
async fn read_frame<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Frame> {
    buf.clear();
    let n = reader.take(max as u64 + 1).read_until(b'\n', buf).await?;
    if n == 0 {
        return Ok(Frame::Eof);
    }
    if buf.len() > max {
        return Ok(Frame::TooLarge);
    }
    if buf.last() != Some(&b'\n') {
        buf.push(b'\n');
    }
    Ok(Frame::Data)
}

fn serialize_line(v: &Value) -> Vec<u8> {
    let mut out = serde_json::to_vec(v).unwrap_or_default();
    out.push(b'\n');
    out
}

/// Run the proxy until the client disconnects, the upstream exits, or a
/// fatal error occurs. The child process is always reaped before returning.
pub async fn run_stdio<R, W>(
    config: ProxyConfig,
    client_in: R,
    client_out: W,
) -> Result<ProxyOutcome, ProxyError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let experiment_id = new_experiment_id();
    let scenario = config.scenario.clone();
    let scenario_name = scenario
        .as_ref()
        .map(|s| s.scenario.metadata.name.clone())
        .unwrap_or_default();
    let experiment_span = tracing::info_span!(
        "chaosmcp.experiment",
        otel.name = "chaosmcp experiment",
        chaosmcp.experiment.id = %experiment_id,
        chaosmcp.scenario.name = %scenario_name,
        network.transport = "pipe",
        chaosmcp.verdict = field::Empty,
    );

    let recorder = Recorder::start(
        experiment_id.clone(),
        config.events_path.clone(),
        config.queue_capacity,
    )
    .await
    .map_err(ProxyError::Events)?;

    let mut child = Command::new(&config.program)
        .args(&config.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|source| ProxyError::Spawn {
            program: config.program.clone(),
            source,
        })?;
    let (Some(child_stdin), Some(child_stdout), Some(child_stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.start_kill();
        return Err(ProxyError::Spawn {
            program: config.program.clone(),
            source: std::io::Error::other("child stdio unavailable"),
        });
    };

    let upstream_program = std::path::Path::new(&config.program)
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    recorder
        .record(EventBody::ExperimentStarted {
            chaosmcp_version: chaosmcp_core::VERSION.into(),
            transport: "stdio".into(),
            upstream_program,
            scenario: scenario.as_ref().map(|s| s.scenario.clone()),
            payload_capture: config.capture_payloads,
        })
        .await;

    let (kill_tx, mut kill_rx) = mpsc::channel::<()>(4);
    let (fatal_tx, mut fatal_rx) = mpsc::channel::<String>(4);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let ctx = Arc::new(Ctx {
        recorder: recorder.clone(),
        metrics: Metrics::new(),
        started: Instant::now(),
        capture: config.capture_payloads,
        max_pending: config.max_pending,
        pending: Mutex::new(HashMap::new()),
        next_correlation: AtomicU64::new(1),
        kill_tx,
        killed_by_fault: AtomicBool::new(false),
        pending_limit_reported: AtomicBool::new(false),
        duration_limit_reported: AtomicBool::new(false),
        fault_limit_reported: AtomicBool::new(false),
        delayed: Mutex::new(JoinSet::new()),
        recent_dropped: Mutex::new(VecDeque::new()),
        shutdown: shutdown_rx,
        experiment_span: experiment_span.clone(),
    });

    let (to_server, server_rx) = mpsc::channel::<Vec<u8>>(config.queue_capacity);
    let (to_client, client_rx) = mpsc::channel::<Vec<u8>>(config.queue_capacity);

    let upstream_writer = tokio::spawn(writer_loop(child_stdin, server_rx));
    let downstream_writer = tokio::spawn(writer_loop(client_out, client_rx));
    let stderr_pump = tokio::spawn(async move {
        let mut src = child_stderr;
        let mut dst = tokio::io::stderr();
        let _ = tokio::io::copy(&mut src, &mut dst).await;
    });

    let engine = scenario
        .as_ref()
        .map(FaultEngine::new)
        .unwrap_or_else(FaultEngine::disabled);
    let mut client_task = tokio::spawn(
        client_loop(
            ctx.clone(),
            engine,
            BufReader::new(client_in),
            to_server.clone(),
            to_client.clone(),
            config.max_message_bytes,
        )
        .instrument(experiment_span.clone()),
    );
    let mut server_task = tokio::spawn(
        server_loop(
            ctx.clone(),
            BufReader::new(child_stdout),
            to_client.clone(),
            config.max_message_bytes,
            fatal_tx.clone(),
        )
        .instrument(experiment_span.clone()),
    );
    drop(to_server);
    drop(to_client);
    let sweeper = tokio::spawn(sweep_pending(ctx.clone(), config.pending_timeout));

    // Supervise.
    let mut fatal: Option<String> = None;
    let mut client_done = false;
    let mut signalled = false;
    let mut grace: Option<tokio::time::Instant> = None;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status.ok(),
            Some(()) = kill_rx.recv() => {
                tracing::warn!("process_exit fault: terminating upstream");
                let _ = child.start_kill();
            }
            res = &mut client_task, if !client_done => {
                client_done = true;
                match res {
                    Ok(Ok(())) => {
                        tracing::debug!("client closed stdin; waiting for upstream to exit");
                        grace = Some(tokio::time::Instant::now() + config.shutdown_grace);
                    }
                    Ok(Err(e)) => { fatal = Some(e); let _ = child.start_kill(); }
                    Err(e) => { fatal = Some(format!("client task failed: {e}")); let _ = child.start_kill(); }
                }
            }
            Some(e) = fatal_rx.recv() => {
                if fatal.is_none() { fatal = Some(e); }
                let _ = child.start_kill();
            }
            _ = async { if let Some(g) = grace { tokio::time::sleep_until(g).await } }, if grace.is_some() => {
                tracing::warn!("upstream did not exit within the shutdown grace period; killing it");
                grace = None;
                let _ = child.start_kill();
            }
            _ = shutdown_signal(), if !signalled => {
                signalled = true;
                tracing::info!("signal received; shutting down");
                let _ = child.start_kill();
            }
        }
    };
    let exit_code = status.and_then(|s| s.code());
    let killed_by_fault = ctx.killed_by_fault.load(Ordering::SeqCst);
    let reason = if fatal.is_some() {
        "internal_error"
    } else if killed_by_fault {
        "upstream_killed_by_fault"
    } else if signalled {
        "signal"
    } else if client_done {
        "client_closed"
    } else {
        "upstream_exited"
    };

    // Drain whatever the upstream wrote before exiting.
    if tokio::time::timeout(Duration::from_secs(2), &mut server_task)
        .await
        .is_err()
    {
        server_task.abort();
    }
    if !client_done {
        client_task.abort();
    }
    sweeper.abort();
    let _ = shutdown_tx.send(true);
    let delayed = std::mem::take(&mut *ctx.delayed.lock().unwrap_or_else(|p| p.into_inner()));
    let _ = tokio::time::timeout(Duration::from_secs(2), delayed.join_all()).await;
    upstream_writer.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), stderr_pump).await;

    // Requests that never got a response.
    let leftovers: Vec<Pending> = ctx.pending().drain().map(|(_, p)| p).collect();
    let pending_count = leftovers.len() as u64;
    for p in leftovers {
        ctx.metrics.pending_delta(-1);
        if let Some(d) = &p.after {
            recorder
                .record(EventBody::FaultApplied {
                    correlation_id: p.correlation_id,
                    rule: d.rule_name.clone(),
                    fault_type: d.fault_type().into(),
                    phase: d.phase.as_str().into(),
                    injected: false,
                    method: Some(p.method.clone()),
                    tool: p.tool.clone(),
                })
                .await;
        }
    }

    recorder
        .record(EventBody::UpstreamExited {
            exit_code,
            caused_by_fault: killed_by_fault,
        })
        .await;
    if let Some(e) = &fatal {
        tracing::error!(error = %e, "experiment aborted");
        recorder
            .record(EventBody::InternalError { message: e.clone() })
            .await;
    }
    let duration = ctx.elapsed();
    recorder
        .record(EventBody::ExperimentFinished {
            duration_ms: ms(duration),
            reason: reason.into(),
            pending_requests: pending_count,
        })
        .await;
    ctx.metrics.experiment(duration.as_secs_f64());

    // Close our stdout once every queued message is written.
    drop(ctx);
    let _ = tokio::time::timeout(Duration::from_secs(2), downstream_writer).await;

    let result = recorder.finish().await;
    let (stats, write_error) = match result {
        Some(r) => (r.stats, r.write_error),
        None => (
            Default::default(),
            Some("recorder stopped unexpectedly".into()),
        ),
    };
    if let Some(e) = &write_error {
        tracing::error!(error = %e, "event log is incomplete");
    }
    let report = {
        let _span = tracing::info_span!(parent: &experiment_span, "chaosmcp.assertions").entered();
        build_report(
            stats,
            scenario.as_ref().map(|s| &s.scenario),
            config.fixture_state.as_deref(),
        )
    };
    let metrics = Metrics::new();
    for a in &report.assertions {
        metrics.assertion(&a.kind, a.verdict.as_str());
        tracing::info!(
            parent: &experiment_span,
            assertion = %a.kind,
            verdict = a.verdict.as_str(),
            "{}",
            a.description
        );
    }
    experiment_span.record("chaosmcp.verdict", report.verdict.as_str());
    if let Some(path) = &config.report_path {
        let json =
            serde_json::to_vec_pretty(&report).map_err(|e| ProxyError::Report(e.to_string()))?;
        tokio::fs::write(path, json)
            .await
            .map_err(|e| ProxyError::Report(format!("{}: {e}", path.display())))?;
    }
    Ok(ProxyOutcome {
        experiment_id,
        report,
        internal_error: fatal.or(write_error),
    })
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn wait_shutdown(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn writer_loop<W: AsyncWrite + Unpin>(mut out: W, mut rx: mpsc::Receiver<Vec<u8>>) {
    while let Some(bytes) = rx.recv().await {
        if out.write_all(&bytes).await.is_err() {
            return;
        }
        if rx.is_empty() && out.flush().await.is_err() {
            return;
        }
    }
    let _ = out.flush().await;
    let _ = out.shutdown().await;
}

async fn sweep_pending(ctx: Arc<Ctx>, timeout: Duration) {
    let mut tick = tokio::time::interval(Duration::from_secs(1).min(timeout));
    loop {
        tick.tick().await;
        let expired: Vec<Pending> = {
            let mut pending = ctx.pending();
            let ids: Vec<RequestId> = pending
                .iter()
                .filter(|(_, p)| p.forwarded_at.elapsed() >= timeout)
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| pending.remove(id)).collect()
        };
        for p in expired {
            ctx.metrics.pending_delta(-1);
            tracing::warn!(correlation_id = p.correlation_id, "pending request expired");
            ctx.recorder
                .record(EventBody::PendingExpired {
                    correlation_id: p.correlation_id,
                    method: p.method,
                })
                .await;
        }
    }
}

async fn client_loop<R: AsyncBufRead + Unpin>(
    ctx: Arc<Ctx>,
    mut engine: FaultEngine,
    mut input: R,
    to_server: mpsc::Sender<Vec<u8>>,
    to_client: mpsc::Sender<Vec<u8>>,
    max_bytes: usize,
) -> Result<(), String> {
    let mut buf = Vec::with_capacity(8192);
    loop {
        match read_frame(&mut input, &mut buf, max_bytes).await {
            Ok(Frame::Data) => {}
            Ok(Frame::Eof) => return Ok(()),
            Ok(Frame::TooLarge) => {
                return Err(format!("client message exceeds the {max_bytes} byte limit"));
            }
            Err(e) => return Err(format!("reading client input failed: {e}")),
        }
        let raw = buf.clone();
        let msg = Message::parse(&raw);
        match msg.kind {
            MessageKind::Request => {
                handle_request(&ctx, &mut engine, msg, raw, &to_server, &to_client).await;
            }
            MessageKind::Notification => {
                if let Some(id) = msg.cancelled_request_id() {
                    let correlation_id = ctx.correlate(&id);
                    ctx.recorder
                        .record(EventBody::Cancelled {
                            correlation_id,
                            rpc_id: msg
                                .value
                                .pointer("/params/requestId")
                                .cloned()
                                .unwrap_or(Value::Null),
                        })
                        .await;
                } else {
                    ctx.recorder
                        .record(EventBody::Notification {
                            direction: Direction::ClientToServer,
                            method: msg.method().unwrap_or_default().to_owned(),
                        })
                        .await;
                }
                let _ = to_server.send(raw).await;
            }
            kind => {
                let label = match kind {
                    MessageKind::Batch => Some("batch"),
                    MessageKind::Response | MessageKind::ErrorResponse => Some("client_response"),
                    _ if raw.iter().all(u8::is_ascii_whitespace) => None,
                    _ => Some("invalid"),
                };
                if let Some(kind) = label {
                    ctx.recorder
                        .record(EventBody::Passthrough {
                            direction: Direction::ClientToServer,
                            kind: kind.into(),
                        })
                        .await;
                }
                let _ = to_server.send(raw).await;
            }
        }
    }
}

async fn handle_request(
    ctx: &Arc<Ctx>,
    engine: &mut FaultEngine,
    msg: Message,
    raw: Vec<u8>,
    to_server: &mpsc::Sender<Vec<u8>>,
    to_client: &mpsc::Sender<Vec<u8>>,
) {
    let received_at = Instant::now();
    let correlation_id = ctx.next_correlation.fetch_add(1, Ordering::Relaxed);
    let method = msg.method().unwrap_or_default().to_owned();
    let tool = msg.tool_name().map(str::to_owned);
    let rpc_id = msg.id().cloned().unwrap_or(Value::Null);
    let Some(key) = msg.request_id() else {
        let _ = to_server.send(raw).await;
        return;
    };
    let otel_name = match &tool {
        Some(t) => format!("{method} {t}"),
        None => method.clone(),
    };
    let span = tracing::info_span!(
        parent: &ctx.experiment_span,
        "mcp.request",
        otel.name = %otel_name,
        otel.kind = "server",
        mcp.method.name = %method,
        gen_ai.tool.name = tool.as_deref().unwrap_or(""),
        jsonrpc.request.id = %rpc_id,
        chaosmcp.correlation.id = correlation_id,
        chaosmcp.fault.injected = false,
        chaosmcp.fault.type = field::Empty,
        chaosmcp.fault.phase = field::Empty,
        chaosmcp.fault.rule = field::Empty,
        chaosmcp.downstream.outcome = field::Empty,
        chaosmcp.upstream.outcome = field::Empty,
    );

    ctx.recorder
        .record(EventBody::RequestReceived {
            correlation_id,
            rpc_id: rpc_id.clone(),
            method: method.clone(),
            tool: tool.clone(),
            params: ctx
                .capture
                .then(|| msg.value.get("params").map(redact))
                .flatten(),
        })
        .await;

    let evaluation = {
        let _match_span = tracing::info_span!(parent: &span, "chaosmcp.fault.match").entered();
        engine.evaluate(
            RequestInfo {
                method: &method,
                tool: tool.as_deref(),
            },
            ctx.elapsed(),
        )
    };
    for s in &evaluation.suppressed {
        let flag = match s.reason {
            chaosmcp_core::engine::Suppression::DurationExceeded => {
                Some(&ctx.duration_limit_reported)
            }
            chaosmcp_core::engine::Suppression::GlobalLimitReached => {
                Some(&ctx.fault_limit_reported)
            }
            chaosmcp_core::engine::Suppression::RuleLimitReached => None,
        };
        if let Some(flag) = flag
            && !flag.swap(true, Ordering::SeqCst)
        {
            ctx.recorder
                .record(EventBody::LimitReached {
                    limit: s.reason.as_str().into(),
                    detail: format!("further faults suppressed (first: rule '{}')", s.rule_name),
                })
                .await;
        }
        ctx.recorder
            .record(EventBody::FaultSuppressed {
                correlation_id,
                rule: s.rule_name.clone(),
                fault_type: s.fault_type.into(),
                reason: s.reason.as_str().into(),
            })
            .await;
    }

    let decision = evaluation.decision;
    if let Some(d) = &decision {
        span.record("chaosmcp.fault.type", d.fault_type());
        span.record("chaosmcp.fault.phase", d.phase.as_str());
        span.record("chaosmcp.fault.rule", d.rule_name.as_str());
        ctx.recorder
            .record(EventBody::FaultDecided {
                correlation_id,
                rule: d.rule_name.clone(),
                fault_type: d.fault_type().into(),
                phase: d.phase.as_str().into(),
                occurrence: d.occurrence,
                delay_ms: d.delay.map(|x| x.as_millis() as u64),
            })
            .await;
    }

    let applied = |d: &Decision, injected: bool| EventBody::FaultApplied {
        correlation_id,
        rule: d.rule_name.clone(),
        fault_type: d.fault_type().into(),
        phase: d.phase.as_str().into(),
        injected,
        method: Some(method.clone()),
        tool: tool.clone(),
    };
    let downstream = |outcome: DownstreamOutcome| EventBody::DownstreamResponse {
        correlation_id,
        method: method.clone(),
        tool: tool.clone(),
        outcome,
        duration_ms: ms(received_at.elapsed()),
    };

    let mut after = None;
    let mut delay = None;
    if let Some(d) = decision {
        match d.phase {
            Phase::AfterUpstream => after = Some(d),
            Phase::BeforeUpstream => {
                let action = fault::before_upstream(&d.fault, &rpc_id);
                let injected = action != Action::NotApplicable;
                if injected {
                    span.record("chaosmcp.fault.injected", true);
                    ctx.metrics
                        .fault(&method, tool.as_deref(), d.fault_type(), d.phase.as_str());
                }
                ctx.recorder.record(applied(&d, injected)).await;
                match action {
                    Action::Forward => delay = d.delay,
                    Action::NotApplicable => {}
                    Action::Drop | Action::KillUpstream => {
                        if action == Action::KillUpstream {
                            ctx.killed_by_fault.store(true, Ordering::SeqCst);
                            let _ = ctx.kill_tx.try_send(());
                        }
                        ctx.remember_dropped(key, correlation_id);
                        span.record("chaosmcp.downstream.outcome", "dropped");
                        ctx.metrics
                            .call(&method, tool.as_deref(), "downstream", "dropped", None);
                        ctx.recorder
                            .record(downstream(DownstreamOutcome::Dropped))
                            .await;
                        return;
                    }
                    Action::Replace(v) => {
                        let _ = to_client.send(serialize_line(&v)).await;
                        span.record("chaosmcp.downstream.outcome", "synthetic");
                        ctx.metrics.call(
                            &method,
                            tool.as_deref(),
                            "downstream",
                            "synthetic",
                            Some(received_at.elapsed().as_secs_f64()),
                        );
                        ctx.recorder
                            .record(downstream(DownstreamOutcome::Synthetic))
                            .await;
                        return;
                    }
                }
            }
        }
    }

    // Track the request so its response can be correlated.
    let upstream_span = tracing::info_span!(
        parent: &span,
        "chaosmcp.upstream",
        otel.name = "upstream forward",
        otel.kind = "client",
    );
    let tracked = {
        let mut pending = ctx.pending();
        if pending.len() >= ctx.max_pending {
            None
        } else {
            let replaced = pending.insert(
                key,
                Pending {
                    correlation_id,
                    method: method.clone(),
                    tool: tool.clone(),
                    received_at,
                    forwarded_at: Instant::now(),
                    after: after.clone(),
                    span: span.clone(),
                    upstream_span,
                },
            );
            Some(replaced.is_some())
        }
    };
    match tracked {
        None => {
            if !ctx.pending_limit_reported.swap(true, Ordering::SeqCst) {
                tracing::error!(max = ctx.max_pending, "pending request limit reached");
                ctx.recorder
                    .record(EventBody::LimitReached {
                        limit: "max_pending_requests".into(),
                        detail: format!(
                            "more than {} requests awaiting responses; further requests are forwarded untracked",
                            ctx.max_pending
                        ),
                    })
                    .await;
            }
        }
        Some(duplicate) => {
            ctx.metrics.pending_delta(1);
            if duplicate {
                ctx.recorder
                    .record(EventBody::Passthrough {
                        direction: Direction::ClientToServer,
                        kind: "duplicate_request_id".into(),
                    })
                    .await;
            }
        }
    }

    match delay {
        None => {
            if to_server.send(raw).await.is_ok() {
                ctx.recorder
                    .record(EventBody::UpstreamForwarded { correlation_id })
                    .await;
            }
        }
        Some(delay) => {
            let ctx2 = ctx.clone();
            let to_server = to_server.clone();
            let shutdown = ctx.shutdown.clone();
            let fut = async move {
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {
                        if to_server.send(raw).await.is_ok() {
                            ctx2.recorder
                                .record(EventBody::UpstreamForwarded { correlation_id })
                                .await;
                        }
                    }
                    _ = wait_shutdown(shutdown) => {}
                }
            }
            .instrument(tracing::info_span!(parent: &span, "chaosmcp.fault.delay", delay_ms = delay.as_millis() as u64));
            ctx.spawn_delayed(fut);
        }
    }
}

async fn server_loop<R: AsyncBufRead + Unpin>(
    ctx: Arc<Ctx>,
    mut input: R,
    to_client: mpsc::Sender<Vec<u8>>,
    max_bytes: usize,
    fatal_tx: mpsc::Sender<String>,
) {
    let mut buf = Vec::with_capacity(8192);
    loop {
        match read_frame(&mut input, &mut buf, max_bytes).await {
            Ok(Frame::Data) => {}
            Ok(Frame::Eof) => return,
            Ok(Frame::TooLarge) => {
                let _ = fatal_tx
                    .send(format!(
                        "upstream message exceeds the {max_bytes} byte limit"
                    ))
                    .await;
                return;
            }
            Err(e) => {
                let _ = fatal_tx
                    .send(format!("reading upstream output failed: {e}"))
                    .await;
                return;
            }
        }
        let raw = buf.clone();
        let msg = Message::parse(&raw);
        match msg.kind {
            MessageKind::Response | MessageKind::ErrorResponse => {
                handle_response(&ctx, msg, raw, &to_client).await;
            }
            MessageKind::Notification => {
                ctx.recorder
                    .record(EventBody::Notification {
                        direction: Direction::ServerToClient,
                        method: msg.method().unwrap_or_default().to_owned(),
                    })
                    .await;
                let _ = to_client.send(raw).await;
            }
            kind => {
                let label = match kind {
                    MessageKind::Request => Some("server_request"),
                    MessageKind::Batch => Some("batch"),
                    _ if raw.iter().all(u8::is_ascii_whitespace) => None,
                    _ => Some("invalid"),
                };
                if let Some(kind) = label {
                    ctx.recorder
                        .record(EventBody::Passthrough {
                            direction: Direction::ServerToClient,
                            kind: kind.into(),
                        })
                        .await;
                }
                let _ = to_client.send(raw).await;
            }
        }
    }
}

async fn handle_response(
    ctx: &Arc<Ctx>,
    msg: Message,
    raw: Vec<u8>,
    to_client: &mpsc::Sender<Vec<u8>>,
) {
    let key = msg.request_id();
    let entry = key.as_ref().and_then(|id| ctx.pending().remove(id));
    let Some(p) = entry else {
        ctx.recorder
            .record(EventBody::Passthrough {
                direction: Direction::ServerToClient,
                kind: "unmatched_response".into(),
            })
            .await;
        let _ = to_client.send(raw).await;
        return;
    };
    ctx.metrics.pending_delta(-1);
    let upstream_elapsed = p.forwarded_at.elapsed();
    let outcome = if msg.kind == MessageKind::ErrorResponse {
        UpstreamOutcome::RpcError
    } else if msg.is_tool_error_result() {
        UpstreamOutcome::ToolError
    } else {
        UpstreamOutcome::Ok
    };
    let outcome_str = match outcome {
        UpstreamOutcome::Ok => "ok",
        UpstreamOutcome::ToolError => "tool_error",
        UpstreamOutcome::RpcError => "rpc_error",
    };
    p.span.record("chaosmcp.upstream.outcome", outcome_str);
    drop(p.upstream_span);
    ctx.metrics.call(
        &p.method,
        p.tool.as_deref(),
        "upstream",
        outcome_str,
        Some(upstream_elapsed.as_secs_f64()),
    );
    ctx.recorder
        .record(EventBody::UpstreamResponse {
            correlation_id: p.correlation_id,
            method: p.method.clone(),
            tool: p.tool.clone(),
            outcome,
            error_code: msg.error_code(),
            duration_ms: ms(upstream_elapsed),
            result: ctx
                .capture
                .then(|| msg.value.get("result").map(redact))
                .flatten(),
        })
        .await;

    let mut deliver = Some(raw);
    let mut out = DownstreamOutcome::Delivered;
    let mut delay = None;
    if let Some(d) = &p.after {
        let action = fault::after_upstream(&d.fault, &msg.value);
        let injected = action != Action::NotApplicable;
        if injected {
            p.span.record("chaosmcp.fault.injected", true);
            ctx.metrics.fault(
                &p.method,
                p.tool.as_deref(),
                d.fault_type(),
                d.phase.as_str(),
            );
        }
        ctx.recorder
            .record(EventBody::FaultApplied {
                correlation_id: p.correlation_id,
                rule: d.rule_name.clone(),
                fault_type: d.fault_type().into(),
                phase: d.phase.as_str().into(),
                injected,
                method: Some(p.method.clone()),
                tool: p.tool.clone(),
            })
            .await;
        match action {
            Action::Forward => delay = d.delay,
            Action::NotApplicable => {}
            Action::Drop => {
                deliver = None;
                out = DownstreamOutcome::Dropped;
            }
            Action::KillUpstream => {
                ctx.killed_by_fault.store(true, Ordering::SeqCst);
                let _ = ctx.kill_tx.try_send(());
                deliver = None;
                out = DownstreamOutcome::Dropped;
            }
            Action::Replace(v) => {
                deliver = Some(serialize_line(&v));
                out = DownstreamOutcome::Modified;
            }
        }
    }

    let finish = {
        let ctx = ctx.clone();
        let method = p.method.clone();
        let tool = p.tool.clone();
        let span = p.span.clone();
        let received_at = p.received_at;
        let correlation_id = p.correlation_id;
        move |out: DownstreamOutcome| async move {
            let label = match out {
                DownstreamOutcome::Delivered => "delivered",
                DownstreamOutcome::Modified => "modified",
                DownstreamOutcome::Synthetic => "synthetic",
                DownstreamOutcome::Dropped => "dropped",
            };
            span.record("chaosmcp.downstream.outcome", label);
            let elapsed = received_at.elapsed();
            ctx.metrics.call(
                &method,
                tool.as_deref(),
                "downstream",
                label,
                (out != DownstreamOutcome::Dropped).then_some(elapsed.as_secs_f64()),
            );
            ctx.recorder
                .record(EventBody::DownstreamResponse {
                    correlation_id,
                    method,
                    tool,
                    outcome: out,
                    duration_ms: ms(elapsed),
                })
                .await;
        }
    };

    match (deliver, delay) {
        (None, _) => {
            if let Some(k) = key {
                ctx.remember_dropped(k, p.correlation_id);
            }
            finish(out).await
        }
        (Some(bytes), None) => {
            let _ = to_client.send(bytes).await;
            finish(out).await;
        }
        (Some(bytes), Some(delay)) => {
            let to_client = to_client.clone();
            let shutdown = ctx.shutdown.clone();
            let span = tracing::info_span!(parent: &p.span, "chaosmcp.fault.delay", delay_ms = delay.as_millis() as u64);
            ctx.spawn_delayed(
                async move {
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {
                            let _ = to_client.send(bytes).await;
                            finish(out).await;
                        }
                        _ = wait_shutdown(shutdown) => {
                            // Abandoned at shutdown: the client never got it.
                            finish(DownstreamOutcome::Dropped).await;
                        }
                    }
                }
                .instrument(span),
            );
        }
    }
}
