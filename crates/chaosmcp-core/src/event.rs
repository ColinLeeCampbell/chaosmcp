//! The JSONL experiment event model.
//!
//! One [`Event`] is written per line. `seq` is a strictly increasing sequence
//! number assigned by the single recorder and is the authoritative ordering;
//! `ts` is the wall-clock time the event was produced.
//!
//! By default events contain **no payloads**: no tool arguments, no results,
//! no environment, and only the file name of the upstream program. Payload
//! capture is opt-in, and even then values under sensitive-looking keys are
//! redacted by [`redact`].

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::scenario::Scenario;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub ts: String,
    pub experiment_id: String,
    #[serde(flatten)]
    pub body: EventBody,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    ClientToServer,
    ServerToClient,
}

/// What the upstream server did with a forwarded request, as observed by the
/// proxy. This is *not* ground truth about side effects; see the fixture
/// state for that.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamOutcome {
    /// A JSON-RPC `result` (for `tools/call`: without `isError`).
    Ok,
    /// A `tools/call` result with `isError: true`.
    ToolError,
    /// A JSON-RPC `error`.
    RpcError,
}

/// What the downstream client received for a request.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum DownstreamOutcome {
    /// The upstream response, unmodified.
    Delivered,
    /// The upstream response, modified by an after-upstream fault.
    Modified,
    /// A synthetic response; the request was never forwarded.
    Synthetic,
    /// Nothing was delivered: the request or response was dropped.
    Dropped,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EventBody {
    ExperimentStarted {
        chaosmcp_version: String,
        transport: String,
        /// File name of the upstream program only; arguments are not recorded.
        upstream_program: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scenario: Option<Scenario>,
        payload_capture: bool,
    },
    RequestReceived {
        correlation_id: u64,
        rpc_id: Value,
        method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        params: Option<Value>,
    },
    FaultDecided {
        correlation_id: u64,
        rule: String,
        fault_type: String,
        phase: String,
        occurrence: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delay_ms: Option<u64>,
    },
    FaultSuppressed {
        correlation_id: u64,
        rule: String,
        fault_type: String,
        reason: String,
    },
    FaultApplied {
        correlation_id: u64,
        rule: String,
        fault_type: String,
        phase: String,
        /// `false` when the fault did not apply to the message it met, for
        /// example truncating an error response, or the request never got a
        /// response to fault.
        injected: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        method: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
    },
    UpstreamForwarded {
        correlation_id: u64,
    },
    UpstreamResponse {
        correlation_id: u64,
        method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        outcome: UpstreamOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<i64>,
        duration_ms: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
    },
    DownstreamResponse {
        correlation_id: u64,
        method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        outcome: DownstreamOutcome,
        duration_ms: f64,
    },
    Cancelled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        correlation_id: Option<u64>,
        rpc_id: Value,
    },
    Notification {
        direction: Direction,
        method: String,
    },
    Passthrough {
        direction: Direction,
        /// `batch`, `invalid`, `server_request`, `client_response`,
        /// `unmatched_response`.
        kind: String,
    },
    PendingExpired {
        correlation_id: u64,
        method: String,
    },
    LimitReached {
        limit: String,
        detail: String,
    },
    UpstreamExited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        caused_by_fault: bool,
    },
    InternalError {
        message: String,
    },
    ExperimentFinished {
        duration_ms: f64,
        reason: String,
        /// Requests still awaiting a response at shutdown.
        pending_requests: u64,
    },
}

const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "authorization",
    "auth",
    "cookie",
    "credential",
    "private_key",
    "session",
];

pub const REDACTED: &str = "[REDACTED]";

fn is_sensitive(key: &str) -> bool {
    let k = key.to_ascii_lowercase().replace('-', "_");
    SENSITIVE_KEYS.iter().any(|s| k.contains(s))
}

/// Recursively replace values under sensitive-looking keys.
pub fn redact(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive(k) {
                    out.insert(k.clone(), Value::String(REDACTED.into()));
                } else {
                    out.insert(k.clone(), redact(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
        other => other.clone(),
    }
}

/// RFC 3339 UTC timestamp with millisecond precision.
pub fn now_rfc3339() -> String {
    let fmt = time::macros::format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
    );
    time::OffsetDateTime::now_utc()
        .format(&fmt)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_nested_sensitive_keys() {
        let v = json!({
            "name": "x",
            "API-Key": "k",
            "nested": {"Authorization": "Bearer abc", "list": [{"password": "hunter2", "ok": 1}]}
        });
        let r = redact(&v);
        let s = r.to_string();
        assert!(!s.contains("hunter2") && !s.contains("Bearer abc") && !s.contains("\"k\""));
        assert_eq!(r["name"], "x");
        assert_eq!(r["nested"]["list"][0]["ok"], 1);
    }

    #[test]
    fn events_round_trip_as_flat_json() {
        let e = Event {
            seq: 3,
            ts: now_rfc3339(),
            experiment_id: "exp-1".into(),
            body: EventBody::DownstreamResponse {
                correlation_id: 9,
                method: "tools/call".into(),
                tool: Some("get_counter".into()),
                outcome: DownstreamOutcome::Dropped,
                duration_ms: 1.5,
            },
        };
        let line = serde_json::to_string(&e).unwrap();
        assert!(line.contains("\"event\":\"downstream_response\""), "{line}");
        assert!(line.contains("\"outcome\":\"dropped\""), "{line}");
        let back: Event = serde_json::from_str(&line).unwrap();
        assert_eq!(back, e);
    }
}
