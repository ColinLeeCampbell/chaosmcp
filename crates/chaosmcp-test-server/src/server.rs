//! A stateful MCP fixture server over newline-delimited stdio.
//!
//! The fixture needs no network, API keys or LLM. Requests are handled
//! concurrently (so responses can complete out of order), and every tool call
//! updates an on-disk snapshot that the assertion engine reads directly.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chaosmcp_core::fixture::{FixtureResource, FixtureSnapshot};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Protocol revisions whose `initialize` handshake the fixture implements.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
/// Upper bound on the per-call `delay_ms` test argument.
pub const MAX_DELAY_MS: u64 = 60_000;
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct FixtureConfig {
    /// Where to persist state after each call. `None` keeps state in memory.
    pub state_file: Option<PathBuf>,
}

struct Shared {
    state: Mutex<FixtureSnapshot>,
    state_file: Option<PathBuf>,
}

/// Run the fixture until `input` reaches EOF.
pub async fn run<R, W>(config: FixtureConfig, input: R, output: W) -> anyhow::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let initial = match &config.state_file {
        Some(p) if p.exists() => FixtureSnapshot::load(p)?,
        _ => FixtureSnapshot::default(),
    };
    let shared = Arc::new(Shared {
        state: Mutex::new(initial),
        state_file: config.state_file.clone(),
    });
    {
        let st = lock(&shared.state)?;
        persist(&shared, &st)?;
    }

    let (tx, mut rx) = mpsc::channel::<String>(256);
    let writer = tokio::spawn(async move {
        let mut output = output;
        while let Some(line) = rx.recv().await {
            output.write_all(line.as_bytes()).await?;
            output.write_all(b"\n").await?;
            output.flush().await?;
        }
        anyhow::Ok(())
    });

    let mut reader = BufReader::new(input);
    let mut line = Vec::new();
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        line.clear();
        let n = (&mut reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .await?;
        if n == 0 {
            break;
        }
        if line.len() > MAX_LINE_BYTES {
            anyhow::bail!("message exceeds {MAX_LINE_BYTES} bytes");
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
            if !line.iter().all(u8::is_ascii_whitespace) {
                let _ = tx
                    .send(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}).to_string())
                    .await;
            }
            continue;
        };
        let (Some(method), Some(id)) = (
            msg.get("method").and_then(Value::as_str).map(str::to_owned),
            msg.get("id").cloned(),
        ) else {
            // Notifications and client responses need no reply.
            continue;
        };
        let shared = shared.clone();
        let tx = tx.clone();
        tasks.spawn(async move {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let reply = match handle(&shared, &method, &params).await {
                Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                Err((code, message)) => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
                }
            };
            let _ = tx.send(reply.to_string()).await;
        });
        // Reap finished tasks without blocking.
        while tasks.try_join_next().is_some() {}
    }
    while tasks.join_next().await.is_some() {}
    drop(tx);
    writer.await??;
    Ok(())
}

type RpcResult = Result<Value, (i64, String)>;

fn lock(m: &Mutex<FixtureSnapshot>) -> anyhow::Result<std::sync::MutexGuard<'_, FixtureSnapshot>> {
    m.lock()
        .map_err(|_| anyhow::anyhow!("fixture state lock poisoned"))
}

async fn handle(shared: &Shared, method: &str, params: &Value) -> RpcResult {
    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(LATEST_PROTOCOL_VERSION);
            let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                LATEST_PROTOCOL_VERSION
            };
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "chaosmcp-test-server", "version": chaosmcp_core::VERSION },
                "instructions": "ChaosMCP fixture server. State is observed independently by ChaosMCP."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing tool name".to_owned()))?;
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !TOOL_NAMES.contains(&name) {
                return Err((-32602, format!("Unknown tool: {name}")));
            }
            if let Some(ms) = args.get("delay_ms").and_then(Value::as_u64) {
                tokio::time::sleep(Duration::from_millis(ms.min(MAX_DELAY_MS))).await;
            }
            let outcome = {
                let mut st = lock(&shared.state).map_err(|e| (-32603, e.to_string()))?;
                let outcome = call_tool(&mut st, name, &args);
                *st.executions.entry(name.to_owned()).or_default() += 1;
                persist(shared, &st).map_err(|e| (-32603, e.to_string()))?;
                outcome
            };
            Ok(match outcome {
                Ok(v) => json!({
                    "content": [{ "type": "text", "text": v.to_string() }],
                    "structuredContent": v,
                }),
                Err(msg) => json!({
                    "content": [{ "type": "text", "text": msg }],
                    "isError": true,
                }),
            })
        }
        _ => Err((-32601, format!("Method not found: {method}"))),
    }
}

fn persist(shared: &Shared, st: &FixtureSnapshot) -> anyhow::Result<()> {
    if let Some(path) = &shared.state_file {
        write_atomic(path, &serde_json::to_vec_pretty(st)?)?;
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

const TOOL_NAMES: &[&str] = &[
    "create_resource",
    "get_resource",
    "list_resources",
    "update_resource",
    "delete_resource",
    "increment_counter",
    "get_counter",
    "health",
];

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing or invalid string argument '{key}'"))
}

/// Execute a tool against the state. `Err` is a tool execution error
/// (`isError: true`), not a protocol error.
fn call_tool(st: &mut FixtureSnapshot, name: &str, args: &Value) -> Result<Value, String> {
    let key = args.get("idempotency_key").and_then(Value::as_str);
    match name {
        "create_resource" => {
            let rname = str_arg(args, "name")?;
            let idem = key.map(|k| format!("create_resource:{k}"));
            if let Some(prev) = idem.as_ref().and_then(|k| st.idempotency_keys.get(k)) {
                let mut prev = prev.clone();
                prev["replayed"] = json!(true);
                return Ok(prev);
            }
            let id = format!("res-{}", st.next_id);
            st.next_id += 1;
            st.resources.push(FixtureResource {
                id: id.clone(),
                name: rname.to_owned(),
                value: args.get("value").cloned().unwrap_or(Value::Null),
                version: 1,
            });
            st.mutations += 1;
            let result = json!({ "id": id, "name": rname, "version": 1, "replayed": false });
            if let Some(k) = idem {
                st.idempotency_keys.insert(k, result.clone());
            }
            Ok(result)
        }
        "get_resource" => {
            let found = match (args.get("id"), args.get("name")) {
                (Some(Value::String(id)), _) => st.resources.iter().find(|r| &r.id == id),
                (_, Some(Value::String(n))) => st.resources.iter().find(|r| &r.name == n),
                _ => return Err("provide 'id' or 'name'".into()),
            };
            found
                .map(|r| json!({ "id": r.id, "name": r.name, "value": r.value, "version": r.version }))
                .ok_or_else(|| "resource not found".into())
        }
        "list_resources" => {
            let filter = args.get("name").and_then(Value::as_str);
            let items: Vec<_> = st
                .resources
                .iter()
                .filter(|r| filter.is_none_or(|n| r.name == n))
                .map(|r| json!({ "id": r.id, "name": r.name, "version": r.version }))
                .collect();
            Ok(json!({ "resources": items }))
        }
        "update_resource" => {
            let id = str_arg(args, "id")?;
            let value = args
                .get("value")
                .cloned()
                .ok_or("missing argument 'value'")?;
            let r = st
                .resources
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or("resource not found")?;
            // Setting a value is idempotent: an identical update is a no-op.
            if r.value != value {
                r.value = value;
                r.version += 1;
                st.mutations += 1;
            }
            let r = st
                .resources
                .iter()
                .find(|r| r.id == id)
                .ok_or("resource not found")?;
            Ok(json!({ "id": r.id, "version": r.version }))
        }
        "delete_resource" => {
            let id = str_arg(args, "id")?;
            let before = st.resources.len();
            st.resources.retain(|r| r.id != id);
            let deleted = st.resources.len() != before;
            if deleted {
                st.mutations += 1;
            }
            Ok(json!({ "id": id, "deleted": deleted }))
        }
        "increment_counter" => {
            let counter = args
                .get("counter")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned();
            let by = match args.get("by") {
                None => 1,
                Some(v) => v.as_i64().ok_or("'by' must be an integer")?,
            };
            let idem = key.map(|k| format!("increment_counter:{counter}:{k}"));
            if let Some(prev) = idem.as_ref().and_then(|k| st.idempotency_keys.get(k)) {
                let mut prev = prev.clone();
                prev["replayed"] = json!(true);
                return Ok(prev);
            }
            let v = st.counters.entry(counter.clone()).or_default();
            *v = v.saturating_add(by);
            let result = json!({ "counter": counter, "value": *v, "replayed": false });
            st.mutations += 1;
            if let Some(k) = idem {
                st.idempotency_keys.insert(k, result.clone());
            }
            Ok(result)
        }
        "get_counter" => {
            let counter = args
                .get("counter")
                .and_then(Value::as_str)
                .unwrap_or("default");
            Ok(
                json!({ "counter": counter, "value": st.counters.get(counter).copied().unwrap_or(0) }),
            )
        }
        "health" => Ok(json!({ "status": "ok", "resources": st.resources.len() })),
        other => Err(format!("unknown tool {other}")),
    }
}

fn schema(props: Value, required: &[&str]) -> Value {
    let mut props = match props {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    props.insert(
        "delay_ms".into(),
        json!({"type":"integer","minimum":0,"description":"Test hook: sleep before executing (max 60000)."}),
    );
    json!({ "type": "object", "properties": props, "required": required })
}

fn tool_definitions() -> Vec<Value> {
    let key = json!({"type":"string","description":"Optional idempotency key. Repeating a call with the same key returns the original result without a second side effect."});
    vec![
        json!({
            "name": "create_resource",
            "description": "Create a resource. NOT idempotent unless an idempotency_key is supplied.",
            "inputSchema": schema(json!({"name":{"type":"string"},"value":{},"idempotency_key":key}), &["name"]),
            "annotations": {"idempotentHint": false, "destructiveHint": false, "readOnlyHint": false}
        }),
        json!({
            "name": "get_resource",
            "description": "Get a resource by id or name.",
            "inputSchema": schema(json!({"id":{"type":"string"},"name":{"type":"string"}}), &[]),
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": "list_resources",
            "description": "List resources, optionally filtered by name.",
            "inputSchema": schema(json!({"name":{"type":"string"}}), &[]),
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": "update_resource",
            "description": "Set a resource's value. Idempotent.",
            "inputSchema": schema(json!({"id":{"type":"string"},"value":{}}), &["id", "value"]),
            "annotations": {"idempotentHint": true, "destructiveHint": false, "readOnlyHint": false}
        }),
        json!({
            "name": "delete_resource",
            "description": "Delete a resource. Idempotent.",
            "inputSchema": schema(json!({"id":{"type":"string"}}), &["id"]),
            "annotations": {"idempotentHint": true, "destructiveHint": true, "readOnlyHint": false}
        }),
        json!({
            "name": "increment_counter",
            "description": "Increment a counter. NOT idempotent unless an idempotency_key is supplied.",
            "inputSchema": schema(json!({"counter":{"type":"string"},"by":{"type":"integer"},"idempotency_key":key}), &[]),
            "annotations": {"idempotentHint": false, "destructiveHint": false, "readOnlyHint": false}
        }),
        json!({
            "name": "get_counter",
            "description": "Read a counter.",
            "inputSchema": schema(json!({"counter":{"type":"string"}}), &[]),
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": "health",
            "description": "Health check.",
            "inputSchema": schema(json!({}), &[]),
            "annotations": {"readOnlyHint": true}
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_is_non_idempotent_without_a_key() {
        let mut st = FixtureSnapshot::default();
        let a = json!({"name":"x"});
        call_tool(&mut st, "create_resource", &a).unwrap();
        call_tool(&mut st, "create_resource", &a).unwrap();
        assert_eq!(st.resource_count(Some("x")), 2);
        assert_eq!(st.duplicate_names(), ["x"]);
    }

    #[test]
    fn idempotency_keys_prevent_duplicates() {
        let mut st = FixtureSnapshot::default();
        let a = json!({"name":"x","idempotency_key":"k1"});
        let first = call_tool(&mut st, "create_resource", &a).unwrap();
        let second = call_tool(&mut st, "create_resource", &a).unwrap();
        assert_eq!(st.resource_count(Some("x")), 1);
        assert_eq!(first["id"], second["id"]);
        assert_eq!(second["replayed"], true);

        let c = json!({"counter":"n","idempotency_key":"k"});
        call_tool(&mut st, "increment_counter", &c).unwrap();
        call_tool(&mut st, "increment_counter", &c).unwrap();
        call_tool(&mut st, "increment_counter", &json!({"counter":"n"})).unwrap();
        assert_eq!(st.counters["n"], 2);
    }

    #[test]
    fn update_and_delete_are_idempotent() {
        let mut st = FixtureSnapshot::default();
        let created = call_tool(&mut st, "create_resource", &json!({"name":"x"})).unwrap();
        let id = created["id"].as_str().unwrap();
        let up = json!({"id": id, "value": 5});
        call_tool(&mut st, "update_resource", &up).unwrap();
        let again = call_tool(&mut st, "update_resource", &up).unwrap();
        assert_eq!(again["version"], 2);
        let del = json!({"id": id});
        assert_eq!(
            call_tool(&mut st, "delete_resource", &del).unwrap()["deleted"],
            true
        );
        assert_eq!(
            call_tool(&mut st, "delete_resource", &del).unwrap()["deleted"],
            false
        );
        assert!(call_tool(&mut st, "get_resource", &json!({"id": id})).is_err());
    }
}
