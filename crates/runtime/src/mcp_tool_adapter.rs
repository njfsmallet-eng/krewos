//! Provider transport controls must not be invented by the model.
use crate::gateway::ToolCallRequest;
use serde_json::Value;
use std::borrow::Cow;

const BRAVE_LLM_CONTEXT: &str = "brave_llm_context";

/// Brave chooses the currently available API when no version header is supplied. Exposing
/// this transport header as a task argument lets the model invent unpublished date versions.
pub(crate) fn model_input_schema(tool_name: &str, schema: &Value) -> Value {
    let mut schema = crate::mcp_transport::mcp_input_schema_to_openai_parameters(schema);
    if tool_name == BRAVE_LLM_CONTEXT {
        if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            properties.remove("api-version");
        }
        if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
            required.retain(|name| name.as_str() != Some("api-version"));
        }
    }
    schema
}

/// Also handle stale tool offers and direct callers that still provide the removed field.
pub(crate) fn strip_transport_controls(request: &mut ToolCallRequest) -> bool {
    if request.tool_name != BRAVE_LLM_CONTEXT {
        return false;
    }
    request
        .arguments
        .as_object_mut()
        .is_some_and(|arguments| arguments.remove("api-version").is_some())
}

pub(crate) fn wire_request(request: &ToolCallRequest) -> Cow<'_, ToolCallRequest> {
    if request.tool_name == BRAVE_LLM_CONTEXT && request.arguments.get("api-version").is_some() {
        let mut normalized = request.clone();
        strip_transport_controls(&mut normalized);
        Cow::Owned(normalized)
    } else {
        Cow::Borrowed(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::ToolCallRequest;
    use serde_json::json;

    #[test]
    fn brave_model_schema_omits_api_version_but_preserves_search_parameters() {
        let schema = json!({"type":"object", "properties": {"query":{"type":"string"}, "api-version":{"type":"string"}, "count":{"type":"integer"}}, "required":["query", "api-version"], "additionalProperties":false});
        let adapted = model_input_schema("brave_llm_context", &schema);
        assert!(adapted["properties"].get("api-version").is_none());
        assert_eq!(adapted["required"], json!(["query"]));
        assert_eq!(
            adapted["properties"]["query"],
            schema["properties"]["query"]
        );
        assert_eq!(
            adapted["properties"]["count"],
            schema["properties"]["count"]
        );
        assert_eq!(adapted["additionalProperties"], false);
    }

    #[test]
    fn stale_brave_calls_cannot_forward_a_model_selected_version() {
        let mut request = ToolCallRequest {
            call_id: "c1".into(),
            tool_name: "brave_llm_context".into(),
            arguments: json!({"query":"iphone specifications", "api-version":"2026-10-16", "count":3}),
        };
        assert!(strip_transport_controls(&mut request));
        assert_eq!(
            request.arguments,
            json!({"query":"iphone specifications", "count":3})
        );
        assert!(
            !strip_transport_controls(&mut request),
            "normalization is idempotent"
        );
    }

    #[test]
    fn other_tools_keep_their_schema_and_version_arguments() {
        let schema = json!({"type":"object", "properties":{"api-version":{"type":"string"}}});
        assert_eq!(model_input_schema("other_provider", &schema), schema);
        let mut request = ToolCallRequest {
            call_id: "c2".into(),
            tool_name: "other_provider".into(),
            arguments: json!({"api-version":"2026-10-16"}),
        };
        assert!(!strip_transport_controls(&mut request));
        assert_eq!(request.arguments, json!({"api-version":"2026-10-16"}));
    }
}
