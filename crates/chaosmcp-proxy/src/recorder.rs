//! The single event recorder.
//!
//! All events flow through one bounded channel into one task, which assigns
//! the monotonic `seq`, writes JSONL (if configured) and feeds the live
//! [`Stats`] aggregator. Producers await channel capacity rather than drop
//! events: a lossy log would silently contaminate the experiment.

use std::path::PathBuf;

use chaosmcp_core::event::{Event, EventBody, now_rfc3339};
use chaosmcp_core::report::Stats;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::{mpsc, oneshot};

enum Cmd {
    Event(String, Box<EventBody>),
    Finish(oneshot::Sender<RecorderResult>),
}

pub struct RecorderResult {
    pub stats: Stats,
    pub write_error: Option<String>,
}

#[derive(Clone)]
pub struct Recorder {
    tx: mpsc::Sender<Cmd>,
}

impl Recorder {
    /// Start the recorder. Opening the events file is done eagerly so that a
    /// bad path fails before the experiment starts.
    pub async fn start(
        experiment_id: String,
        path: Option<PathBuf>,
        capacity: usize,
    ) -> std::io::Result<Self> {
        let file = match &path {
            Some(p) => Some(BufWriter::new(tokio::fs::File::create(p).await?)),
            None => None,
        };
        let (tx, rx) = mpsc::channel(capacity.max(1));
        tokio::spawn(run(experiment_id, file, rx));
        Ok(Self { tx })
    }

    pub async fn record(&self, body: EventBody) {
        // Fails only after `finish`, when late events are irrelevant.
        let _ = self
            .tx
            .send(Cmd::Event(now_rfc3339(), Box::new(body)))
            .await;
    }

    /// Flush and stop the recorder, returning the aggregated statistics.
    pub async fn finish(&self) -> Option<RecorderResult> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(Cmd::Finish(tx)).await.ok()?;
        rx.await.ok()
    }
}

async fn run(
    experiment_id: String,
    mut file: Option<BufWriter<tokio::fs::File>>,
    mut rx: mpsc::Receiver<Cmd>,
) {
    let mut stats = Stats::default();
    let mut seq = 0u64;
    let mut write_error: Option<String> = None;
    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::Event(ts, body) => {
                seq += 1;
                let event = Event {
                    seq,
                    ts,
                    experiment_id: experiment_id.clone(),
                    body: *body,
                };
                stats.ingest(&event);
                if let Some(f) = file.as_mut()
                    && write_error.is_none()
                {
                    let res = match serde_json::to_vec(&event) {
                        Ok(mut line) => {
                            line.push(b'\n');
                            let mut r = f.write_all(&line).await;
                            if r.is_ok() && rx.is_empty() {
                                r = f.flush().await;
                            }
                            r.map_err(|e| e.to_string())
                        }
                        Err(e) => Err(e.to_string()),
                    };
                    if let Err(e) = res {
                        tracing::error!(error = %e, "failed to write event log");
                        write_error = Some(e);
                    }
                }
            }
            Cmd::Finish(reply) => {
                if let Some(f) = file.as_mut()
                    && write_error.is_none()
                    && let Err(e) = f.flush().await
                {
                    write_error = Some(e.to_string());
                }
                if write_error.is_some()
                    && !stats
                        .limits_reached
                        .iter()
                        .any(|l| l == "event_recording_failed")
                {
                    stats.limits_reached.push("event_recording_failed".into());
                }
                let _ = reply.send(RecorderResult { stats, write_error });
                return;
            }
        }
    }
}
