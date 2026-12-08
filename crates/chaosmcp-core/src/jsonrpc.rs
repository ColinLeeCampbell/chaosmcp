//! Classification of JSON-RPC 2.0 messages as used by MCP.
//!
//! The classifier is deliberately permissive: it never rejects a message.
//! Anything it cannot classify is reported as [`MessageKind::Invalid`] or
//! [`MessageKind::Batch`] so the transport can pass it through untouched.

use serde_json::Value;

/// The MCP method whose requests carry a tool name in `params.name`.
pub const TOOLS_CALL: &str = "tools/call";
/// The MCP cancellation notification.
pub const CANCELLED: &str = "notifications/cancelled";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    /// Has `method` and `id`.
    Request,
    /// Has `method` and no `id`.
    Notification,
    /// Has `id` and `result`.
    Response,
    /// Has `id` and `error`.
    ErrorResponse,
    /// A JSON array. Batching existed in MCP 2025-03-26 only; batches are
    /// forwarded verbatim and never faulted.
    Batch,
    /// Valid JSON that is not a recognisable JSON-RPC message, or invalid JSON.
    Invalid,
}

/// A request identifier in canonical form.
///
/// JSON-RPC ids may be strings or integers, and `1` and `"1"` are *different*
/// ids. The canonical form is the compact JSON encoding of the id value, which
/// keeps them distinct and makes the key hashable.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(String);

impl RequestId {
    pub fn from_value(value: &Value) -> Self {
        Self(value.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A parsed and classified message. The original [`Value`] is retained (with
/// key order preserved) so that it can be mutated when a fault applies.
#[derive(Debug, Clone)]
pub struct Message {
    pub value: Value,
    pub kind: MessageKind,
}

impl Message {
    /// Parse and classify raw bytes. Never fails: unparseable input yields
    /// [`MessageKind::Invalid`] with a `Null` value.
    pub fn parse(bytes: &[u8]) -> Self {
        match serde_json::from_slice::<Value>(bytes) {
            Ok(value) => Self::classify(value),
            Err(_) => Self {
                value: Value::Null,
                kind: MessageKind::Invalid,
            },
        }
    }

    pub fn classify(value: Value) -> Self {
        let kind = match &value {
            Value::Array(_) => MessageKind::Batch,
            Value::Object(map) => {
                let has_id = map.contains_key("id");
                let method = map.get("method").and_then(Value::as_str);
                match (method, has_id) {
                    (Some(_), true) => MessageKind::Request,
                    (Some(_), false) => MessageKind::Notification,
                    (None, true) if map.contains_key("result") => MessageKind::Response,
                    (None, true) if map.contains_key("error") => MessageKind::ErrorResponse,
                    _ => MessageKind::Invalid,
                }
            }
            _ => MessageKind::Invalid,
        };
        Self { value, kind }
    }

    pub fn method(&self) -> Option<&str> {
        self.value.get("method").and_then(Value::as_str)
    }

    pub fn id(&self) -> Option<&Value> {
        self.value.get("id")
    }

    pub fn request_id(&self) -> Option<RequestId> {
        self.id().map(RequestId::from_value)
    }

    pub fn is_response(&self) -> bool {
        matches!(
            self.kind,
            MessageKind::Response | MessageKind::ErrorResponse
        )
    }

    /// For `tools/call` requests, the tool name in `params.name`.
    pub fn tool_name(&self) -> Option<&str> {
        if self.method() != Some(TOOLS_CALL) {
            return None;
        }
        self.value
            .get("params")
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
    }

    /// For `notifications/cancelled`, the id of the cancelled request.
    pub fn cancelled_request_id(&self) -> Option<RequestId> {
        if self.method() != Some(CANCELLED) {
            return None;
        }
        self.value
            .get("params")
            .and_then(|p| p.get("requestId"))
            .map(RequestId::from_value)
    }

    /// For responses to `tools/call`, whether the result reports a tool
    /// execution error (`result.isError == true`). This is distinct from a
    /// JSON-RPC protocol error.
    pub fn is_tool_error_result(&self) -> bool {
        self.value
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// The JSON-RPC error code, for error responses.
    pub fn error_code(&self) -> Option<i64> {
        self.value
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_all_kinds() {
        let cases = [
            (
                json!({"jsonrpc":"2.0","id":1,"method":"ping"}),
                MessageKind::Request,
            ),
            (
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                MessageKind::Notification,
            ),
            (
                json!({"jsonrpc":"2.0","id":"a","result":{}}),
                MessageKind::Response,
            ),
            (
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"x"}}),
                MessageKind::ErrorResponse,
            ),
            (json!([{"jsonrpc":"2.0","method":"x"}]), MessageKind::Batch),
            (json!({"jsonrpc":"2.0"}), MessageKind::Invalid),
            (json!(42), MessageKind::Invalid),
        ];
        for (value, kind) in cases {
            assert_eq!(Message::classify(value.clone()).kind, kind, "{value}");
        }
        assert_eq!(Message::parse(b"{not json").kind, MessageKind::Invalid);
    }

    #[test]
    fn string_and_integer_ids_are_distinct() {
        let a = Message::classify(json!({"jsonrpc":"2.0","id":1,"method":"ping"}));
        let b = Message::classify(json!({"jsonrpc":"2.0","id":"1","method":"ping"}));
        assert_ne!(a.request_id(), b.request_id());
        assert_eq!(
            a.request_id().map(|i| i.as_str().to_owned()),
            Some("1".into())
        );
        assert_eq!(
            b.request_id().map(|i| i.as_str().to_owned()),
            Some("\"1\"".into())
        );
    }

    #[test]
    fn extracts_tool_and_cancellation() {
        let call = Message::classify(json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"create_resource","arguments":{}}
        }));
        assert_eq!(call.tool_name(), Some("create_resource"));
        let not_call = Message::classify(json!({
            "jsonrpc":"2.0","id":3,"method":"prompts/get","params":{"name":"p"}
        }));
        assert_eq!(not_call.tool_name(), None);
        let cancel = Message::classify(json!({
            "jsonrpc":"2.0","method":"notifications/cancelled",
            "params":{"requestId":"abc","reason":"timeout"}
        }));
        assert_eq!(
            cancel.cancelled_request_id(),
            Some(RequestId::from_value(&json!("abc")))
        );
    }

    #[test]
    fn distinguishes_tool_errors_from_rpc_errors() {
        let tool_err = Message::classify(json!({
            "jsonrpc":"2.0","id":1,"result":{"content":[],"isError":true}
        }));
        assert!(tool_err.is_tool_error_result());
        assert_eq!(tool_err.kind, MessageKind::Response);
        let rpc_err = Message::classify(json!({
            "jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"bad"}
        }));
        assert!(!rpc_err.is_tool_error_result());
        assert_eq!(rpc_err.error_code(), Some(-32602));
    }
}
