use std::sync::Arc;

use adk_rust::{AdkError, Tool, ToolContext};
use async_trait::async_trait;
use serde_json::{json, Value};

/// 固定 JSON 断言工具。不启动进程，也不读取文件、网络或环境变量。
/// ADK 的 ProcessBackend 没有提供这里需要的文件系统/网络隔离。
pub struct JsonAssertionTool;

#[async_trait]
impl Tool for JsonAssertionTool {
    fn name(&self) -> &str {
        "assert_json_value"
    }

    fn description(&self) -> &str {
        "使用 JSON Pointer 验证给定 JSON 的某个值是否等于预期值。不执行脚本。"
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "document": {},
                "pointer": {"type": "string", "description": "RFC 6901 JSON Pointer；空字符串表示根"},
                "expected": {}
            },
            "required": ["document", "pointer", "expected"],
            "additionalProperties": false
        }))
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_rust::Result<Value> {
        evaluate_json_assertion(&args)
    }
}

fn evaluate_json_assertion(args: &Value) -> adk_rust::Result<Value> {
    let fields = args
        .as_object()
        .filter(|fields| fields.len() == 3)
        .ok_or_else(|| AdkError::tool("断言只接受 document、pointer、expected"))?;
    let document = fields
        .get("document")
        .ok_or_else(|| AdkError::tool("缺少 document"))?;
    let expected = fields
        .get("expected")
        .ok_or_else(|| AdkError::tool("缺少 expected"))?;
    let pointer = fields
        .get("pointer")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= 512 && (s.is_empty() || s.starts_with('/')))
        .ok_or_else(|| AdkError::tool("pointer 不是有效的 JSON Pointer"))?;
    let actual = document.pointer(pointer);
    Ok(json!({
        "found": actual.is_some(),
        "matches": actual == Some(expected),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_missing_values_from_null_and_rejects_scripts() {
        let value = json!({"a/b": null});
        let args = json!({"document": value, "pointer": "/a~1b", "expected": null});
        assert_eq!(
            evaluate_json_assertion(&args).unwrap(),
            json!({"found": true, "matches": true})
        );
        let args = json!({"document": value, "pointer": "/other", "expected": null});
        assert_eq!(
            evaluate_json_assertion(&args).unwrap(),
            json!({"found": false, "matches": false})
        );
        assert!(
            evaluate_json_assertion(&json!({"language": "python", "code": "print(2)"})).is_err()
        );
    }
}
