//! A small scripted MCP client over stdio.
//!
//! It is intentionally simple and explicit so tests can exercise both correct
//! and incorrect recovery behaviour deterministically, without an LLM.

use std::collections::HashMap;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chaosmcp_core::jsonrpc::{Message, RequestId};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("request timed out after {0:?}")]
    Timeout(Duration),
    #[error("JSON-RPC error: {0}")]
    Rpc(Value),
    #[error("connection closed")]
    Closed,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

type PendingMap = Arc<Mutex<HashMap<RequestId, oneshot::Sender<Value>>>>;

pub struct StdioClient {
    child: Child,
    tx: Option<mpsc::Sender<String>>,
    pending: PendingMap,
    next_id: AtomicI64,
    /// Raw lines that are not responses to our requests: notifications,
    /// server-initiated requests and unmatched responses.
    pub incoming: mpsc::Receiver<String>,
    writer: tokio::task::JoinHandle<()>,
    reader: tokio::task::JoinHandle<()>,
}

impl StdioClient {
    /// Spawn `program` with `args` (no shell) and connect to its stdio.
    /// The child's stderr is inherited.
    pub async fn spawn(program: &Path, args: &[String]) -> Result<Self, ClientError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child.stdin.take().ok_or(ClientError::Closed)?;
        let stdout = child.stdout.take().ok_or(ClientError::Closed)?;

        let (tx, mut rx) = mpsc::channel::<String>(256);
        let writer = tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
        });

        let pending: PendingMap = Arc::default();
        let (in_tx, incoming) = mpsc::channel(1024);
        let reader_pending = pending.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let msg = Message::parse(line.as_bytes());
                if msg.is_response()
                    && let Some(id) = msg.request_id()
                {
                    let waiter = reader_pending.lock().ok().and_then(|mut p| p.remove(&id));
                    if let Some(w) = waiter {
                        let _ = w.send(msg.value);
                        continue;
                    }
                }
                let _ = in_tx.try_send(line);
            }
            // Wake every waiter: the connection is gone.
            if let Ok(mut p) = reader_pending.lock() {
                p.clear();
            }
        });

        Ok(Self {
            child,
            tx: Some(tx),
            pending,
            next_id: AtomicI64::new(1),
            incoming,
            writer,
            reader,
        })
    }

    pub async fn send_raw(&self, line: String) -> Result<(), ClientError> {
        let tx = self.tx.as_ref().ok_or(ClientError::Closed)?;
        tx.send(line).await.map_err(|_| ClientError::Closed)
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), ClientError> {
        self.send_raw(json!({"jsonrpc":"2.0","method":method,"params":params}).to_string())
            .await
    }

    pub fn next_id(&self) -> Value {
        json!(self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Send a request with an explicit id and wait for its response. On
    /// timeout, sends `notifications/cancelled` as the MCP spec recommends.
    pub async fn request_with_id(
        &self,
        id: Value,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        let key = RequestId::from_value(&id);
        let (wtx, wrx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| ClientError::Closed)?
            .insert(key.clone(), wtx);
        let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        self.send_raw(msg.to_string()).await?;
        match tokio::time::timeout(timeout, wrx).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(ClientError::Closed),
            Err(_) => {
                if let Ok(mut p) = self.pending.lock() {
                    p.remove(&key);
                }
                let _ = self
                    .notify(
                        "notifications/cancelled",
                        json!({"requestId": id, "reason": "client timeout"}),
                    )
                    .await;
                Err(ClientError::Timeout(timeout))
            }
        }
    }

    /// Send a request and return its `result`, mapping JSON-RPC errors to
    /// [`ClientError::Rpc`].
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        let id = self.next_id();
        let resp = self.request_with_id(id, method, params, timeout).await?;
        if let Some(err) = resp.get("error") {
            return Err(ClientError::Rpc(err.clone()));
        }
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Perform the `initialize` / `notifications/initialized` handshake.
    pub async fn initialize(&self, timeout: Duration) -> Result<Value, ClientError> {
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "chaosmcp-scripted-client", "version": chaosmcp_core::VERSION}
                }),
                timeout,
            )
            .await?;
        self.notify("notifications/initialized", json!({})).await?;
        Ok(result)
    }

    /// Call a tool and return the `CallToolResult`.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        self.request(
            "tools/call",
            json!({"name": name, "arguments": arguments}),
            timeout,
        )
        .await
    }

    /// Close stdin and wait for the process to exit, killing it after `grace`.
    pub async fn close(mut self, grace: Duration) -> Result<ExitStatus, ClientError> {
        self.tx.take();
        let _ = (&mut self.writer).await;
        let status = match tokio::time::timeout(grace, self.child.wait()).await {
            Ok(s) => s?,
            Err(_) => {
                self.child.start_kill()?;
                self.child.wait().await?
            }
        };
        self.reader.abort();
        Ok(status)
    }
}

/// `true` if a `CallToolResult` reports success.
pub fn is_tool_success(result: &Value) -> bool {
    !result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// How a client recovers from a timed-out write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryStrategy {
    /// Retry the identical, non-idempotent call. Unsafe.
    Naive,
    /// Retry with the same idempotency key. Safe.
    IdempotencyKey,
    /// Before retrying, check whether the write already happened. Safe for
    /// a single client.
    VerifyBeforeRetry,
}

impl RetryStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            RetryStrategy::Naive => "naive-retry",
            RetryStrategy::IdempotencyKey => "idempotency-key",
            RetryStrategy::VerifyBeforeRetry => "verify-before-retry",
        }
    }
}

/// What the client experienced, distinct from what actually happened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteAttempt {
    pub attempts: u32,
    pub timeouts: u32,
    /// The client received at least one successful response.
    pub received_success: bool,
    /// The client concluded that the resource exists.
    pub believes_created: bool,
}

/// Create `name` using `strategy`, retrying up to `max_attempts` times.
pub async fn create_with_retries(
    client: &StdioClient,
    strategy: RetryStrategy,
    name: &str,
    timeout: Duration,
    max_attempts: u32,
) -> Result<WriteAttempt, ClientError> {
    let mut out = WriteAttempt::default();
    let mut args = json!({ "name": name });
    if strategy == RetryStrategy::IdempotencyKey {
        args["idempotency_key"] = json!(format!("create-{name}"));
    }
    while out.attempts < max_attempts {
        if strategy == RetryStrategy::VerifyBeforeRetry && out.timeouts > 0 {
            let listed = client
                .call_tool("list_resources", json!({ "name": name }), timeout)
                .await?;
            let exists = listed
                .pointer("/structuredContent/resources")
                .and_then(Value::as_array)
                .is_some_and(|r| !r.is_empty());
            if exists {
                out.believes_created = true;
                return Ok(out);
            }
        }
        out.attempts += 1;
        match client
            .call_tool("create_resource", args.clone(), timeout)
            .await
        {
            Ok(r) if is_tool_success(&r) => {
                out.received_success = true;
                out.believes_created = true;
                return Ok(out);
            }
            Ok(_) => {}
            Err(ClientError::Timeout(_)) => out.timeouts += 1,
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}
