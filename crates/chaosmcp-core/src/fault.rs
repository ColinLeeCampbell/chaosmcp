//! Construction of synthetic and mutated JSON-RPC responses.
//!
//! JSON-RPC protocol errors (`{"error": {...}}`) and MCP tool execution errors
//! (`{"result": {"isError": true, ...}}`) are deliberately different faults:
//! clients and models handle them very differently.

use serde_json::{Map, Value, json};

use crate::scenario::FaultSpec;

/// Default JSON-RPC error used by `rpc_error` when no code is configured.
pub const DEFAULT_RPC_ERROR_CODE: i64 = -32603;
pub const DEFAULT_RPC_ERROR_MESSAGE: &str = "Internal error (injected by ChaosMCP)";
pub const DEFAULT_TOOL_ERROR_MESSAGE: &str = "Tool execution failed (injected by ChaosMCP)";

/// What a fault does to a message.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Forward the original message unchanged (possibly after a delay).
    Forward,
    /// Do not forward anything.
    Drop,
    /// Deliver this message instead of (or in place of) the original.
    Replace(Value),
    /// Terminate the controlled upstream process; deliver nothing.
    KillUpstream,
    /// The fault does not apply to this message (for example truncating an
    /// error response). The original is forwarded unchanged.
    NotApplicable,
}

fn rpc_error_object(code: &Option<i64>, message: &Option<String>, data: &Option<Value>) -> Value {
    let mut err = Map::new();
    err.insert("code".into(), json!(code.unwrap_or(DEFAULT_RPC_ERROR_CODE)));
    err.insert(
        "message".into(),
        json!(message.as_deref().unwrap_or(DEFAULT_RPC_ERROR_MESSAGE)),
    );
    if let Some(d) = data {
        err.insert("data".into(), d.clone());
    }
    Value::Object(err)
}

fn tool_error_result(message: &Option<String>) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": message.as_deref().unwrap_or(DEFAULT_TOOL_ERROR_MESSAGE),
        }],
        "isError": true,
    })
}

fn text_result(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

fn response(id: &Value, body_key: &str, body: Value) -> Value {
    let mut m = Map::new();
    m.insert("jsonrpc".into(), json!("2.0"));
    m.insert("id".into(), id.clone());
    m.insert(body_key.into(), body);
    Value::Object(m)
}

/// The action for a `before_upstream` fault on the request with id `id`.
/// Delays are handled by the transport; they map to [`Action::Forward`].
pub fn before_upstream(fault: &FaultSpec, id: &Value) -> Action {
    match fault {
        FaultSpec::Delay { .. } | FaultSpec::Jitter { .. } => Action::Forward,
        FaultSpec::DropRequest { .. } => Action::Drop,
        FaultSpec::RpcError {
            code,
            message,
            data,
            ..
        } => Action::Replace(response(id, "error", rpc_error_object(code, message, data))),
        FaultSpec::ToolError { message, .. } => {
            Action::Replace(response(id, "result", tool_error_result(message)))
        }
        FaultSpec::EmptyResult { .. } => {
            Action::Replace(response(id, "result", json!({ "content": [] })))
        }
        FaultSpec::ReplaceResult { text, result, .. } => {
            let body = match (text, result) {
                (Some(t), _) => text_result(t),
                (None, Some(r)) => r.clone(),
                (None, None) => json!({}),
            };
            Action::Replace(response(id, "result", body))
        }
        FaultSpec::ProcessExit { .. } => Action::KillUpstream,
        // Validation forbids these phases; behave transparently if reached.
        FaultSpec::DropResponse { .. } | FaultSpec::TruncateResult { .. } => Action::NotApplicable,
    }
}

/// The action for an `after_upstream` fault applied to `upstream_response`.
pub fn after_upstream(fault: &FaultSpec, upstream_response: &Value) -> Action {
    let id = upstream_response.get("id").cloned().unwrap_or(Value::Null);
    // Both JSON-RPC errors and MCP tool errors (`result.isError`) count as
    // errors here: truncation simulates partial *successful* content.
    let is_error = upstream_response.get("error").is_some()
        || upstream_response
            .pointer("/result/isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    match fault {
        FaultSpec::Delay { .. } | FaultSpec::Jitter { .. } => Action::Forward,
        FaultSpec::DropResponse { .. } => Action::Drop,
        FaultSpec::ProcessExit { .. } => Action::KillUpstream,
        FaultSpec::RpcError {
            code,
            message,
            data,
            ..
        } => Action::Replace(response(
            &id,
            "error",
            rpc_error_object(code, message, data),
        )),
        FaultSpec::ToolError { message, .. } => {
            Action::Replace(response(&id, "result", tool_error_result(message)))
        }
        FaultSpec::EmptyResult { .. } => {
            Action::Replace(response(&id, "result", json!({ "content": [] })))
        }
        FaultSpec::ReplaceResult { text, result, .. } => {
            let body = match (text, result) {
                (Some(t), _) => text_result(t),
                (None, Some(r)) => r.clone(),
                (None, None) => json!({}),
            };
            Action::Replace(response(&id, "result", body))
        }
        FaultSpec::TruncateResult { max_chars, .. } => {
            if is_error {
                return Action::NotApplicable;
            }
            match truncate_result(upstream_response, *max_chars) {
                Some(v) => Action::Replace(v),
                None => Action::NotApplicable,
            }
        }
        FaultSpec::DropRequest { .. } => Action::NotApplicable,
    }
}

/// Truncate the text content of a `tools/call` result to `max_chars`
/// characters in total. Content items after the budget is exhausted are
/// removed. `structuredContent` is removed because it would otherwise
/// contradict the truncated text. Returns `None` if there is no `content`
/// array to truncate.
fn truncate_result(resp: &Value, max_chars: usize) -> Option<Value> {
    let mut out = resp.clone();
    let result = out.get_mut("result")?.as_object_mut()?;
    let content = result.get_mut("content")?.as_array_mut()?;
    let mut budget = max_chars;
    let mut kept = Vec::with_capacity(content.len());
    for mut item in content.drain(..) {
        if budget == 0 {
            break;
        }
        let is_text = item.get("type").and_then(Value::as_str) == Some("text");
        if is_text && let Some(text) = item.get("text").and_then(Value::as_str) {
            let n = text.chars().count();
            if n > budget {
                let cut: String = text.chars().take(budget).collect();
                item["text"] = Value::String(cut);
                budget = 0;
            } else {
                budget -= n;
            }
        }
        kept.push(item);
    }
    *content = kept;
    result.remove("structuredContent");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upstream_ok() -> Value {
        json!({"jsonrpc":"2.0","id":"r1","result":{
            "content":[{"type":"text","text":"hello world"},{"type":"text","text":"second"}],
            "structuredContent":{"a":1}
        }})
    }

    #[test]
    fn before_phase_faults_preserve_the_request_id() {
        let id = json!(17);
        let Action::Replace(v) = before_upstream(
            &FaultSpec::RpcError {
                phase: None,
                code: Some(-32001),
                message: Some("nope".into()),
                data: None,
            },
            &id,
        ) else {
            panic!()
        };
        assert_eq!(
            v,
            json!({"jsonrpc":"2.0","id":17,"error":{"code":-32001,"message":"nope"}})
        );

        let Action::Replace(v) = before_upstream(
            &FaultSpec::ToolError {
                phase: None,
                message: None,
            },
            &id,
        ) else {
            panic!()
        };
        assert_eq!(v["id"], 17);
        assert_eq!(v["result"]["isError"], true);
        assert!(
            v.get("error").is_none(),
            "tool errors are not protocol errors"
        );

        assert_eq!(
            before_upstream(&FaultSpec::DropRequest { phase: None }, &id),
            Action::Drop
        );
    }

    #[test]
    fn after_phase_mutations() {
        let up = upstream_ok();
        let Action::Replace(v) = after_upstream(&FaultSpec::EmptyResult { phase: None }, &up)
        else {
            panic!()
        };
        assert_eq!(
            v,
            json!({"jsonrpc":"2.0","id":"r1","result":{"content":[]}})
        );

        let Action::Replace(v) = after_upstream(
            &FaultSpec::TruncateResult {
                phase: None,
                max_chars: 5,
            },
            &up,
        ) else {
            panic!()
        };
        assert_eq!(
            v["result"]["content"],
            json!([{"type":"text","text":"hello"}])
        );
        assert!(v["result"].get("structuredContent").is_none());

        let err = json!({"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"x"}});
        assert_eq!(
            after_upstream(
                &FaultSpec::TruncateResult {
                    phase: None,
                    max_chars: 5
                },
                &err
            ),
            Action::NotApplicable
        );
        let tool_err = json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"bad"}],"isError":true}});
        assert_eq!(
            after_upstream(
                &FaultSpec::TruncateResult {
                    phase: None,
                    max_chars: 1
                },
                &tool_err
            ),
            Action::NotApplicable
        );
        assert_eq!(
            after_upstream(&FaultSpec::DropResponse { phase: None }, &up),
            Action::Drop
        );

        let Action::Replace(v) = after_upstream(
            &FaultSpec::ReplaceResult {
                phase: None,
                text: None,
                result: Some(json!({"tools":[]})),
            },
            &up,
        ) else {
            panic!()
        };
        assert_eq!(v["result"], json!({"tools":[]}));
    }

    #[test]
    fn truncation_is_char_safe() {
        let up = json!({"id":1,"result":{"content":[{"type":"text","text":"héllo"}]}});
        let Action::Replace(v) = after_upstream(
            &FaultSpec::TruncateResult {
                phase: None,
                max_chars: 2,
            },
            &up,
        ) else {
            panic!()
        };
        assert_eq!(v["result"]["content"][0]["text"], "hé");
    }
}
