//! Generic OpenAI-compatible LLM client: `POST {base_url}/chat/completions` (default) or
//! `POST {base_url}/responses` ([`WireApi`]).
//!
//! API keys come from [`crate::agent_loop::ByokCredentials`] only (never `POST /api/turns`).

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::time::{Duration, Instant};

use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use serde::Serialize;
use serde_json::{Value, json};

/// Default maximum retry attempts per LLM pass (Claude Code parity: 1 initial + 10 retries).
pub const LLM_MAX_RETRIES_DEFAULT: u32 = 10;

/// Upper bound accepted by `KREWOS_LLM_MAX_RETRIES`.
pub const LLM_MAX_RETRIES_MAX: u32 = 50;

/// Retry ceiling for background memory dreams (`dream_jobs` owns long-horizon SQLite backoff).
pub const LLM_DREAM_MAX_RETRIES: u32 = 3;

/// Retry ceiling for interactive `POST /api/agents/optimize-profile` before deterministic fallback.
pub const LLM_OPTIMIZE_PROFILE_MAX_RETRIES: u32 = 1;

/// Server-side OpenAI-compatible endpoint configuration (`KREWOS_LLM_*` env).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAiCompatConfig {
    pub base_url: String,
    pub model: String,
    /// Sent as `reasoning_effort` when set; `None` leaves the provider default.
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Which OpenAI wire API the client speaks (`/chat/completions` by default).
    pub wire_api: WireApi,
    /// Maximum automatic retry attempts on transient upstream failures before visible text streams.
    pub max_retries: u32,
}

/// OpenAI or Gemini wire API for completions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WireApi {
    /// `POST {base_url}/chat/completions` (widest provider support).
    #[default]
    ChatCompletions,
    /// `POST {base_url}/responses`: needed by models that reject function tools combined with
    /// `reasoning_effort` on `/chat/completions` (e.g. gpt-6.1-sol).
    Responses,
    /// Native Google Gemini REST API (`POST {base_url}/models/{model}:streamGenerateContent?alt=sse`).
    Gemini,
}

impl WireApi {
    /// `chat_completions`, `responses`, or `gemini` (trimmed, case-insensitive); anything else is `None`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "chat_completions" => Some(Self::ChatCompletions),
            "responses" => Some(Self::Responses),
            "gemini" => Some(Self::Gemini),
            _ => None,
        }
    }
}

/// Provider-specific `reasoning_effort` value (`none`, `low`, `high`, …): trimmed, non-empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasoningEffort(String);

impl ReasoningEffort {
    pub fn new(value: &str) -> Option<Self> {
        let value = value.trim();
        (!value.is_empty()).then(|| Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl OpenAiCompatConfig {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            model: model.into(),
            reasoning_effort: None,
            wire_api: WireApi::default(),
            max_retries: LLM_MAX_RETRIES_DEFAULT,
        }
    }

    pub fn with_reasoning_effort(mut self, effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    pub fn with_wire_api(mut self, wire_api: WireApi) -> Self {
        self.wire_api = wire_api;
        self
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn with_max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }
}

/// Classified upstream failure (set where HTTP status / reqwest error kind are known).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamFailureKind {
    Unauthorized,
    RateLimited,
    Unreachable,
    Other,
    /// Provider 4xx on a turn that sent images (set by turn ingress, never by the client).
    RejectedImages,
}

/// Errors from the OpenAI-compatible provider (mapped to fail-closed bus outcomes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenAiCompatError {
    /// Transport / HTTP / parse failure (no secrets in `detail`).
    UpstreamFailed {
        kind: UpstreamFailureKind,
        detail: String,
    },
}

impl OpenAiCompatError {
    pub fn other(detail: impl Into<String>) -> Self {
        Self::UpstreamFailed {
            kind: UpstreamFailureKind::Other,
            detail: detail.into(),
        }
    }

    pub fn kind(&self) -> UpstreamFailureKind {
        match self {
            Self::UpstreamFailed { kind, .. } => *kind,
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::UpstreamFailed { detail, .. } => detail.as_str(),
        }
    }

    /// Whether this failure represents a recoverable generation glitch (malformed/unexpected
    /// tool call, truncated tool-call JSON, or output-token exhaustion with zero output) that a
    /// single recovery pass in the agent loop may salvage.
    pub fn is_recoverable_generation_glitch(&self) -> bool {
        let d = self.detail();
        d.starts_with("gemini_finish_reason:MALFORMED_FUNCTION_CALL")
            || d.starts_with("gemini_finish_reason:UNEXPECTED_TOOL_CALL")
            || d.starts_with("gemini_finish_reason:TOO_MANY_TOOL_CALLS")
            || d.starts_with("gemini_finish_reason:MAX_TOKENS")
            || d == "gemini_truncated_tool_call"
            || d == "chat_finish_reason:length"
            || d == "chat_truncated_tool_call"
            || d.starts_with("responses_incomplete:max_output_tokens")
            || d == "responses_truncated_tool_call"
    }
}

impl fmt::Display for OpenAiCompatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UpstreamFailed { kind, detail } => {
                write!(f, "llm upstream failed ({kind:?}): {detail}")
            }
        }
    }
}

fn upstream_failure_from_reqwest(err: reqwest::Error) -> OpenAiCompatError {
    let kind = if err.is_timeout() || err.is_connect() {
        UpstreamFailureKind::Unreachable
    } else {
        UpstreamFailureKind::Other
    };
    OpenAiCompatError::UpstreamFailed {
        kind,
        detail: err.without_url().to_string(),
    }
}

fn upstream_failure_from_http_status(status: reqwest::StatusCode, body: &str) -> OpenAiCompatError {
    let body = body.trim();
    let kind = match status {
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
            UpstreamFailureKind::Unauthorized
        }
        reqwest::StatusCode::TOO_MANY_REQUESTS => UpstreamFailureKind::RateLimited,
        s if s.as_u16() == 529 => UpstreamFailureKind::RateLimited,
        _ => UpstreamFailureKind::Other,
    };
    let mut detail = format!("http {}", status.as_u16());
    if !body.is_empty() {
        detail.push(' ');
        detail.push_str(body);
    }
    OpenAiCompatError::UpstreamFailed { kind, detail }
}

/// One chat message for OpenAI-compatible completions (no secrets on Debug).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatCompletionMessage {
    pub role: String,
    pub content: String,
    pub tool_call_id: Option<String>,
    pub tool_calls: Vec<OpenAiCompatToolCall>,
    /// Gemini `thoughtSignature` keyed by `call_id` for assistant tool calls.
    pub tool_thought_signatures: BTreeMap<String, String>,
    /// Image attachments of a human user row (empty for every other message).
    pub images: Vec<ChatImage>,
}

/// One image attached to a user message.
///
/// Only `inline` images (the last human user message) are sent as image parts, once
/// `data_url` has been hydrated from disk; older ones become a `[image]` text part.
#[derive(Clone, PartialEq, Eq)]
pub struct ChatImage {
    pub id: String,
    pub mime: String,
    pub inline: bool,
    /// Shared: the tool loop clones the request messages on every pass.
    pub data_url: Option<std::sync::Arc<str>>,
}

impl fmt::Debug for ChatImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatImage")
            .field("id", &self.id)
            .field("mime", &self.mime)
            .field("inline", &self.inline)
            .field("data_url_len", &self.data_url.as_ref().map(|url| url.len()))
            .finish()
    }
}

/// Text placeholder for an image of an older user message.
pub const OLDER_IMAGE_PLACEHOLDER: &str = "[image]";

/// Wire `content` of a user message: a plain string, or typed parts when it carries images.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<Value>),
}

#[derive(Clone, Copy)]
enum ImagePartWire {
    ChatCompletions,
    Responses,
}

impl ChatCompletionMessage {
    /// Whether any image of this message will be sent inline.
    pub fn has_inline_images(&self) -> bool {
        self.images
            .iter()
            .any(|image| image.inline && image.data_url.is_some())
    }

    fn content_wire(&self, wire: ImagePartWire) -> MessageContent {
        if self.images.is_empty() {
            return MessageContent::Text(self.content.clone());
        }
        // Older user messages: one `[image]` marker per image, space-joined after the text.
        if self.images.iter().all(|image| !image.inline) {
            let markers = vec![OLDER_IMAGE_PLACEHOLDER; self.images.len()].join(" ");
            return MessageContent::Text(if self.content.is_empty() {
                markers
            } else {
                format!("{} {markers}", self.content)
            });
        }
        // Last user message: text part first (omitted if empty), then the hydrated images.
        // A missing file was logged at hydration and is skipped; no image left means plain text.
        let image_parts: Vec<Value> = self
            .images
            .iter()
            .filter_map(|image| image.data_url.as_deref().filter(|_| image.inline))
            .map(|url| match wire {
                ImagePartWire::ChatCompletions => {
                    json!({ "type": "image_url", "image_url": { "url": url } })
                }
                ImagePartWire::Responses => json!({ "type": "input_image", "image_url": url }),
            })
            .collect();
        if image_parts.is_empty() {
            return MessageContent::Text(self.content.clone());
        }
        let mut parts = Vec::with_capacity(image_parts.len() + 1);
        if !self.content.is_empty() {
            parts.push(match wire {
                ImagePartWire::ChatCompletions => json!({ "type": "text", "text": self.content }),
                ImagePartWire::Responses => json!({ "type": "input_text", "text": self.content }),
            });
        }
        parts.extend(image_parts);
        MessageContent::Parts(parts)
    }

    pub fn system_user(role: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: content.into(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            tool_thought_signatures: BTreeMap::new(),
            images: Vec::new(),
        }
    }

    pub fn assistant_with_tool_calls(
        content: impl Into<String>,
        tool_calls: Vec<OpenAiCompatToolCall>,
    ) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
            tool_call_id: None,
            tool_calls,
            tool_thought_signatures: BTreeMap::new(),
            images: Vec::new(),
        }
    }

    pub fn with_tool_thought_signatures(mut self, signatures: BTreeMap<String, String>) -> Self {
        self.tool_thought_signatures = signatures;
        self
    }

    pub fn tool_result(call_id: impl Into<String>, content_json: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: content_json.into(),
            tool_call_id: Some(call_id.into()),
            tool_calls: Vec::new(),
            tool_thought_signatures: BTreeMap::new(),
            images: Vec::new(),
        }
    }
}

/// Parsed tool call from a streaming completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAiCompatToolCall {
    pub call_id: String,
    pub tool_name: String,
    pub arguments_json: String,
}

/// Token and prefix-cache telemetry reported by the upstream LLM provider.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LlmTokenUsage {
    pub prompt_tokens: Option<u64>,
    pub cached_prompt_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

impl LlmTokenUsage {
    fn merge_from(&mut self, other: Self) {
        if other.prompt_tokens.is_some() {
            self.prompt_tokens = other.prompt_tokens;
        }
        if other.cached_prompt_tokens.is_some() {
            self.cached_prompt_tokens = other.cached_prompt_tokens;
        }
        if other.cache_write_tokens.is_some() {
            self.cache_write_tokens = other.cache_write_tokens;
        }
        if other.completion_tokens.is_some() {
            self.completion_tokens = other.completion_tokens;
        }
        if other.reasoning_tokens.is_some() {
            self.reasoning_tokens = other.reasoning_tokens;
        }
        if other.total_tokens.is_some() {
            self.total_tokens = other.total_tokens;
        }
    }

    /// Whether the provider reported any token count on this pass.
    pub fn is_present(&self) -> bool {
        self.prompt_tokens.is_some()
            || self.cached_prompt_tokens.is_some()
            || self.cache_write_tokens.is_some()
            || self.completion_tokens.is_some()
            || self.total_tokens.is_some()
    }

    /// Tokens served from the prefix cache (`cached_tokens` / `cachedContentTokenCount`).
    pub fn cache_read(&self) -> u64 {
        self.cached_prompt_tokens.unwrap_or(0)
    }

    /// Tokens written to the prefix cache (`cache_write_tokens` / `cache_creation_input_tokens`).
    pub fn cache_write(&self) -> u64 {
        self.cache_write_tokens.unwrap_or(0)
    }

    /// Non-cached input tokens read (`prompt_tokens - cache_read - cache_write`).
    pub fn read(&self) -> u64 {
        self.prompt_tokens
            .unwrap_or(0)
            .saturating_sub(self.cache_read())
            .saturating_sub(self.cache_write())
    }

    /// Output completion tokens generated (`completion_tokens` / `output_tokens` / `candidatesTokenCount`).
    pub fn write(&self) -> u64 {
        self.completion_tokens.unwrap_or(0)
    }
}

/// Result of one OpenAI-compatible chat completion.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OpenAiCompatTurnResult {
    pub content_chunks: Vec<String>,
    pub tool_calls: Vec<OpenAiCompatToolCall>,
    /// Gemini `thoughtSignature` keyed by `call_id` (empty on non-Gemini wires).
    pub tool_thought_signatures: BTreeMap<String, String>,
    /// Token and cache-hit telemetry reported by the stream (when provided by upstream).
    pub usage: LlmTokenUsage,
}

/// `tools[]` offer on one chat completion request.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolOffer {
    /// No `tools[]` on the wire.
    None,
    /// `tools[]` with `tool_choice: "auto"`.
    Auto(Value),
    /// `tools[]` kept (the history carries tool calls) with `tool_choice: "none"`: text reply only.
    Withheld(Value),
    /// `tools[]` with `tool_choice` forcing a call to `function` (structured output).
    Required { tools: Value, function: String },
}

/// Whether the model may invoke tools on this completion (`tool_choice` auto or required).
pub fn tool_offer_allows_model_calls(offer: &ToolOffer) -> bool {
    matches!(offer, ToolOffer::Auto(_) | ToolOffer::Required { .. })
}

fn chat_completion_body(
    config: &OpenAiCompatConfig,
    messages: &[ChatCompletionMessage],
    tools: &ToolOffer,
) -> Value {
    let mut body = json!({
        "model": config.model,
        "stream": true,
        "messages": chat_completion_messages_wire(messages),
    });
    if let Some(effort) = &config.reasoning_effort {
        body["reasoning_effort"] = json!(effort.as_str());
    }
    match tools {
        ToolOffer::None => {}
        ToolOffer::Auto(tools) => {
            body["tools"] = tools.clone();
            body["tool_choice"] = json!("auto");
        }
        ToolOffer::Withheld(tools) => {
            body["tools"] = tools.clone();
            body["tool_choice"] = json!("none");
        }
        ToolOffer::Required { tools, function: _ } => {
            body["tools"] = tools.clone();
            body["tool_choice"] = json!("required");
        }
    }
    body
}

/// Request body for the configured [`WireApi`].
fn request_body(
    config: &OpenAiCompatConfig,
    messages: &[ChatCompletionMessage],
    tools: &ToolOffer,
) -> Value {
    match config.wire_api {
        WireApi::ChatCompletions => chat_completion_body(config, messages, tools),
        WireApi::Responses => responses_body(config, messages, tools),
        WireApi::Gemini => gemini_body(config, messages, tools),
    }
}

/// Native Google Gemini `GenerateContentRequest` body.
fn gemini_body(
    config: &OpenAiCompatConfig,
    messages: &[ChatCompletionMessage],
    tools: &ToolOffer,
) -> Value {
    let mut body = json!({
        "contents": gemini_contents_wire(messages),
    });
    if let Some(system_content) = merged_leading_system_content(messages) {
        body["systemInstruction"] = json!({
            "parts": [{ "text": system_content }]
        });
    }
    if let Some(effort) = &config.reasoning_effort {
        body["generationConfig"] = json!({
            "thinkingConfig": gemini_thinking_config(&config.model, effort)
        });
    }
    match tools {
        ToolOffer::None => {}
        ToolOffer::Auto(tools) => {
            body["tools"] = gemini_tools_wire(tools);
            body["toolConfig"] = json!({
                "functionCallingConfig": { "mode": "AUTO" }
            });
        }
        ToolOffer::Withheld(tools) => {
            body["tools"] = gemini_tools_wire(tools);
            body["toolConfig"] = json!({
                "functionCallingConfig": { "mode": "NONE" }
            });
        }
        ToolOffer::Required { tools, function } => {
            body["tools"] = gemini_tools_wire(tools);
            body["toolConfig"] = json!({
                "functionCallingConfig": {
                    "mode": "ANY",
                    "allowedFunctionNames": [function]
                }
            });
        }
    }
    body
}

/// Adaptive `thinkingConfig`:
/// - `gemini-4*` (e.g. `gemini-4-argon`): `thinkingLevel` (`LOW`, `MEDIUM`, `HIGH`; `none`/`minimal`
///   clamp to `LOW` because `gemini-4-argon` rejects `MINIMAL` and `thinkingBudget` with HTTP 400).
/// - `gemini-3*` (e.g. `gemini-3.8-flash`, `gemini-3.1-pro`) and newer defaults: `thinkingLevel`
///   (`MINIMAL`, `LOW`, `MEDIUM`, `HIGH`).
/// - `gemini-2*` (e.g. `gemini-2.5-pro`, `gemini-2.5-flash`): `thinkingBudget` (`0` for `none`,
///   token tiers for `minimal`/`low`/`medium`/`high`).
/// - Direct integer string: `thinkingBudget: <int>`.
fn gemini_thinking_config(model: &str, effort: &ReasoningEffort) -> Value {
    let raw = effort.as_str().trim();
    if let Ok(budget) = raw.parse::<i64>() {
        return json!({ "thinkingBudget": budget });
    }
    let normalized_model = gemini_model_id(model).to_ascii_lowercase();
    let is_gemini_2 = normalized_model.starts_with("gemini-2")
        || normalized_model.contains("/gemini-2")
        || normalized_model.contains("-gemini-2");
    let is_gemini_4 = normalized_model.starts_with("gemini-4")
        || normalized_model.contains("/gemini-4")
        || normalized_model.contains("-gemini-4");
    let lower = raw.to_ascii_lowercase();
    if is_gemini_2 {
        let budget = match lower.as_str() {
            "none" => 0,
            "minimal" => 512,
            "low" => 1024,
            "medium" => 8192,
            "high" | "xhigh" => 24576,
            "dynamic" | "auto" => -1,
            _ => return json!({ "thinkingLevel": raw.to_ascii_uppercase() }),
        };
        json!({ "thinkingBudget": budget })
    } else if is_gemini_4 {
        let level = match lower.as_str() {
            "none" | "minimal" | "low" => "LOW",
            "medium" => "MEDIUM",
            "high" | "xhigh" => "HIGH",
            _ => return json!({ "thinkingLevel": raw.to_ascii_uppercase() }),
        };
        json!({ "thinkingLevel": level })
    } else {
        let level = match lower.as_str() {
            "none" | "minimal" => "MINIMAL",
            "low" => "LOW",
            "medium" => "MEDIUM",
            "high" | "xhigh" => "HIGH",
            _ => return json!({ "thinkingLevel": raw.to_ascii_uppercase() }),
        };
        json!({ "thinkingLevel": level })
    }
}

/// Converts OpenAI-style `tools[]` into Gemini `[{ "functionDeclarations": [...] }]`, stripping
/// JSON Schema keywords rejected by Gemini's OpenAPI schema validator (`additionalProperties`, `$schema`).
fn gemini_tools_wire(tools: &Value) -> Value {
    let Some(tools) = tools.as_array() else {
        return json!([]);
    };
    let declarations: Vec<Value> = tools
        .iter()
        .filter_map(|tool| {
            let func = tool
                .get("function")
                .and_then(Value::as_object)
                .or_else(|| tool.as_object())?;
            let name = func.get("name")?.as_str()?;
            let mut decl = serde_json::Map::new();
            decl.insert("name".into(), json!(name));
            if let Some(desc) = func.get("description").and_then(Value::as_str) {
                decl.insert("description".into(), json!(desc));
            }
            if let Some(params) = func.get("parameters") {
                decl.insert("parameters".into(), sanitize_gemini_schema(params));
            }
            Some(Value::Object(decl))
        })
        .collect();
    json!([{ "functionDeclarations": declarations }])
}

const GEMINI_SCHEMA_MAX_REF_DEPTH: usize = 8;

const GEMINI_ALLOWED_FORMATS: &[&str] = &["enum", "date-time", "int32", "int64", "float", "double"];

fn is_valid_gemini_type(t: &str) -> bool {
    matches!(
        t.to_ascii_lowercase().as_str(),
        "string" | "number" | "integer" | "boolean" | "array" | "object"
    )
}

fn scalar_to_enum_string(val: &Value) -> Option<(String, &'static str)> {
    match val {
        Value::String(s) => Some((s.clone(), "string")),
        Value::Number(n) => {
            let inferred = if n.is_i64() || n.is_u64() {
                "integer"
            } else {
                "number"
            };
            Some((n.to_string(), inferred))
        }
        Value::Bool(b) => Some((b.to_string(), "boolean")),
        _ => None,
    }
}

fn is_null_schema_branch(branch: &Value) -> bool {
    let Some(map) = branch.as_object() else {
        return false;
    };
    if map
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("null"))
    {
        return true;
    }
    if map.get("const").is_some_and(Value::is_null) {
        return true;
    }
    false
}

fn sanitize_gemini_schema(schema: &Value) -> Value {
    let mut defs = serde_json::Map::new();
    if let Some(root) = schema.as_object() {
        for key in ["$defs", "definitions"] {
            if let Some(Value::Object(d)) = root.get(key) {
                for (k, v) in d {
                    defs.insert(k.clone(), v.clone());
                }
            }
        }
    }
    sanitize_gemini_schema_node(schema, &defs, 0)
}

fn sanitize_gemini_schema_node(
    schema: &Value,
    defs: &serde_json::Map<String, Value>,
    depth: usize,
) -> Value {
    let Some(map) = schema.as_object() else {
        return if depth == 0 {
            json!({ "type": "object" })
        } else {
            json!({ "type": "string" })
        };
    };

    if depth < GEMINI_SCHEMA_MAX_REF_DEPTH
        && let Some(ref_str) = map.get("$ref").and_then(Value::as_str)
    {
        let ref_name = ref_str
            .strip_prefix("#/$defs/")
            .or_else(|| ref_str.strip_prefix("#/definitions/"));
        if let Some(Value::Object(target)) = ref_name.and_then(|name| defs.get(name)) {
            let mut merged = target.clone();
            for (k, v) in map {
                if k != "$ref" {
                    merged.insert(k.clone(), v.clone());
                }
            }
            return sanitize_gemini_schema_node(&Value::Object(merged), defs, depth + 1);
        }
    }

    let mut cleaned = serde_json::Map::new();
    let mut nullable = map
        .get("nullable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut schema_type: Option<String> = None;

    match map.get("type") {
        Some(Value::String(s)) => {
            if s.eq_ignore_ascii_case("null") {
                nullable = true;
            } else if is_valid_gemini_type(s) {
                schema_type = Some(s.to_ascii_lowercase());
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    if s.eq_ignore_ascii_case("null") {
                        nullable = true;
                    } else if schema_type.is_none() && is_valid_gemini_type(s) {
                        schema_type = Some(s.to_ascii_lowercase());
                    }
                }
            }
        }
        _ => {}
    }

    let mut enum_values: Option<Vec<Value>> = None;
    if let Some(Value::Array(items)) = map.get("enum") {
        let mut strings = Vec::new();
        for item in items {
            if item.is_null() {
                nullable = true;
            } else if let Some((s, inferred)) = scalar_to_enum_string(item) {
                if schema_type.is_none() {
                    schema_type = Some(inferred.to_string());
                }
                strings.push(Value::String(s));
            }
        }
        if !strings.is_empty() {
            enum_values = Some(strings);
        }
    } else if let Some(const_val) = map.get("const") {
        if const_val.is_null() {
            nullable = true;
        } else if let Some((s, inferred)) = scalar_to_enum_string(const_val) {
            if schema_type.is_none() {
                schema_type = Some(inferred.to_string());
            }
            enum_values = Some(vec![Value::String(s)]);
        }
    }

    if let Some(Value::Array(branches)) = map
        .get("anyOf")
        .or_else(|| map.get("oneOf"))
        .or_else(|| map.get("allOf"))
    {
        let mut sanitized_branches = Vec::new();
        for branch in branches {
            if is_null_schema_branch(branch) {
                nullable = true;
            } else {
                sanitized_branches.push(sanitize_gemini_schema_node(branch, defs, depth + 1));
            }
        }
        if sanitized_branches.len() == 1 {
            if let Some(Value::Object(single)) = sanitized_branches.into_iter().next() {
                for (k, v) in single {
                    match k.as_str() {
                        "type" => {
                            if schema_type.is_none() {
                                schema_type = v.as_str().map(str::to_string);
                            }
                        }
                        "nullable" => {
                            if v.as_bool() == Some(true) {
                                nullable = true;
                            }
                        }
                        "enum" => {
                            if enum_values.is_none() {
                                enum_values = v.as_array().cloned();
                            }
                        }
                        _ => {
                            cleaned.insert(k, v);
                        }
                    }
                }
            }
        } else if !sanitized_branches.is_empty() {
            let all_string_enums = sanitized_branches.iter().all(|b| {
                b.get("type").and_then(Value::as_str) == Some("string")
                    && b.get("enum").and_then(Value::as_array).is_some()
                    && b.get("properties").is_none()
                    && b.get("items").is_none()
            });
            if all_string_enums {
                let mut merged_enums = Vec::new();
                for b in &sanitized_branches {
                    if let Some(arr) = b.get("enum").and_then(Value::as_array) {
                        for item in arr {
                            if !merged_enums.contains(item) {
                                merged_enums.push(item.clone());
                            }
                        }
                    }
                }
                schema_type = Some("string".to_string());
                enum_values = Some(merged_enums);
            } else {
                cleaned.insert("anyOf".into(), Value::Array(sanitized_branches));
            }
        }
    }

    if let Some(Value::Object(props)) = map.get("properties") {
        let mut sanitized_props = serde_json::Map::new();
        for (prop_name, prop_schema) in props {
            sanitized_props.insert(
                prop_name.clone(),
                sanitize_gemini_schema_node(prop_schema, defs, depth + 1),
            );
        }
        if schema_type.is_none() {
            schema_type = Some("object".to_string());
        }
        if let Some(Value::Array(req)) = map.get("required") {
            let filtered_req: Vec<Value> = req
                .iter()
                .filter_map(Value::as_str)
                .filter(|name| sanitized_props.contains_key(*name))
                .map(|name| Value::String(name.to_string()))
                .collect();
            if !filtered_req.is_empty() {
                cleaned.insert("required".into(), Value::Array(filtered_req));
            }
        }
        cleaned.insert("properties".into(), Value::Object(sanitized_props));
    }

    if let Some(items_val) = map.get("items") {
        if items_val.is_object() {
            cleaned.insert(
                "items".into(),
                sanitize_gemini_schema_node(items_val, defs, depth + 1),
            );
        } else if let Some(first) = items_val.as_array().and_then(|arr| arr.first()) {
            cleaned.insert(
                "items".into(),
                sanitize_gemini_schema_node(first, defs, depth + 1),
            );
        }
        if schema_type.is_none() {
            schema_type = Some("array".to_string());
        }
    }

    if schema_type.as_deref() == Some("array") && !cleaned.contains_key("items") {
        cleaned.insert("items".into(), json!({ "type": "string" }));
    }

    if let Some(Value::String(title)) = map.get("title") {
        cleaned.insert("title".into(), Value::String(title.clone()));
    }
    if let Some(Value::String(desc)) = map.get("description") {
        cleaned.insert("description".into(), Value::String(desc.clone()));
    }
    if let Some(Value::String(fmt)) = map.get("format")
        && GEMINI_ALLOWED_FORMATS.contains(&fmt.as_str())
    {
        cleaned.insert("format".into(), Value::String(fmt.clone()));
    }
    if let Some(Value::String(pattern)) = map.get("pattern") {
        cleaned.insert("pattern".into(), Value::String(pattern.clone()));
    }
    for num_key in ["minimum", "maximum"] {
        if let Some(Value::Number(n)) = map.get(num_key) {
            cleaned.insert(num_key.into(), Value::Number(n.clone()));
        }
    }
    for int_key in [
        "minItems",
        "maxItems",
        "minLength",
        "maxLength",
        "minProperties",
        "maxProperties",
    ] {
        if let Some(Value::Number(n)) = map.get(int_key)
            && (n.is_i64() || n.is_u64())
        {
            cleaned.insert(int_key.into(), Value::Number(n.clone()));
        }
    }
    if let Some(Value::Array(ordering)) = map.get("propertyOrdering") {
        let strings: Vec<Value> = ordering
            .iter()
            .filter_map(Value::as_str)
            .map(|s| Value::String(s.to_string()))
            .collect();
        if !strings.is_empty() {
            cleaned.insert("propertyOrdering".into(), Value::Array(strings));
        }
    }

    if nullable {
        cleaned.insert("nullable".into(), Value::Bool(true));
    }
    if let Some(enums) = enum_values {
        cleaned.insert("enum".into(), Value::Array(enums));
    }
    if let Some(t) = schema_type {
        cleaned.insert("type".into(), Value::String(t));
    } else if !cleaned.contains_key("anyOf") {
        let fallback = if depth == 0 { "object" } else { "string" };
        cleaned.insert("type".into(), Value::String(fallback.to_string()));
    }

    Value::Object(cleaned)
}

fn push_or_merge_gemini_content(items: &mut Vec<Value>, role: &str, mut parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(last) = items.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(existing_parts) = last.get_mut("parts").and_then(Value::as_array_mut)
    {
        existing_parts.append(&mut parts);
        return;
    }
    items.push(json!({
        "role": role,
        "parts": parts,
    }));
}

fn gemini_user_parts(message: &ChatCompletionMessage) -> Vec<Value> {
    if message.images.is_empty() {
        return vec![json!({ "text": message.content })];
    }
    if message.images.iter().all(|image| !image.inline) {
        let markers = vec![OLDER_IMAGE_PLACEHOLDER; message.images.len()].join(" ");
        let text = if message.content.is_empty() {
            markers
        } else {
            format!("{} {markers}", message.content)
        };
        return vec![json!({ "text": text })];
    }
    let image_parts: Vec<Value> = message
        .images
        .iter()
        .filter(|image| image.inline)
        .filter_map(|image| {
            let url = image.data_url.as_deref()?;
            let (mime, b64) = parse_data_url_or_fallback(url, &image.mime);
            Some(json!({
                "inlineData": {
                    "mimeType": mime,
                    "data": b64,
                }
            }))
        })
        .collect();
    if image_parts.is_empty() {
        return vec![json!({ "text": message.content })];
    }
    let mut parts = Vec::with_capacity(image_parts.len() + 1);
    if !message.content.is_empty() {
        parts.push(json!({ "text": message.content }));
    }
    parts.extend(image_parts);
    parts
}

fn parse_data_url_or_fallback<'a>(url: &'a str, fallback_mime: &'a str) -> (&'a str, &'a str) {
    if let Some(rest) = url.strip_prefix("data:")
        && let Some((mime, b64)) = rest.split_once(";base64,")
    {
        let mime = if mime.is_empty() { fallback_mime } else { mime };
        return (mime, b64);
    }
    (fallback_mime, url)
}

fn gemini_contents_wire(messages: &[ChatCompletionMessage]) -> Value {
    let mut items: Vec<Value> = Vec::with_capacity(messages.len());
    let mut call_id_to_name: BTreeMap<String, String> = BTreeMap::new();
    let leading_len = leading_system_prefix_len(messages);
    for message in &messages[leading_len..] {
        if message.role == "system" {
            if !message.content.is_empty() {
                push_or_merge_gemini_content(
                    &mut items,
                    "user",
                    vec![json!({ "text": message.content })],
                );
            }
            continue;
        }
        if message.role == "tool" {
            let call_id = message.tool_call_id.as_deref().unwrap_or("");
            let name = call_id_to_name
                .get(call_id)
                .map(String::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(call_id);
            let response_obj = match serde_json::from_str::<Value>(&message.content) {
                Ok(Value::Object(map)) => Value::Object(map),
                _ => json!({ "result": message.content }),
            };
            let mut fr = serde_json::Map::new();
            if !call_id.is_empty() && !call_id.starts_with("gemini_call_") {
                fr.insert("id".into(), json!(call_id));
            }
            fr.insert("name".into(), json!(name));
            fr.insert("response".into(), response_obj);
            push_or_merge_gemini_content(
                &mut items,
                "user",
                vec![json!({ "functionResponse": Value::Object(fr) })],
            );
            continue;
        }
        if !message.tool_calls.is_empty() {
            let mut parts = Vec::with_capacity(message.tool_calls.len() + 1);
            if !message.content.is_empty() {
                parts.push(json!({ "text": message.content }));
            }
            for tc in &message.tool_calls {
                call_id_to_name.insert(tc.call_id.clone(), tc.tool_name.clone());
                let args = match serde_json::from_str::<Value>(&tc.arguments_json) {
                    Ok(Value::Object(map)) => Value::Object(map),
                    _ => json!({}),
                };
                let mut fc = serde_json::Map::new();
                if !tc.call_id.is_empty() && !tc.call_id.starts_with("gemini_call_") {
                    fc.insert("id".into(), json!(tc.call_id));
                }
                fc.insert("name".into(), json!(tc.tool_name));
                fc.insert("args".into(), args);
                let mut part = serde_json::Map::new();
                part.insert("functionCall".into(), Value::Object(fc));
                if let Some(sig) = message
                    .tool_thought_signatures
                    .get(&tc.call_id)
                    .filter(|s| !s.is_empty())
                {
                    part.insert("thoughtSignature".into(), json!(sig));
                }
                parts.push(Value::Object(part));
            }
            push_or_merge_gemini_content(&mut items, "model", parts);
            continue;
        }
        let role = if message.role == "assistant" {
            "model"
        } else {
            "user"
        };
        let parts = gemini_user_parts(message);
        push_or_merge_gemini_content(&mut items, role, parts);
    }
    Value::Array(items)
}

/// `POST /responses` body: stateless (`store: false`), effort nested under `reasoning`.
fn responses_body(
    config: &OpenAiCompatConfig,
    messages: &[ChatCompletionMessage],
    tools: &ToolOffer,
) -> Value {
    let mut body = json!({
        "model": config.model,
        "stream": true,
        "store": false,
        "input": responses_input_wire(messages),
    });
    if let Some(effort) = &config.reasoning_effort {
        body["reasoning"] = json!({ "effort": effort.as_str() });
    }
    match tools {
        ToolOffer::None => {}
        ToolOffer::Auto(tools) => {
            body["tools"] = responses_tools_wire(tools);
            body["tool_choice"] = json!("auto");
        }
        ToolOffer::Withheld(tools) => {
            body["tools"] = responses_tools_wire(tools);
            body["tool_choice"] = json!("none");
        }
        ToolOffer::Required { tools, function } => {
            body["tools"] = responses_tools_wire(tools);
            body["tool_choice"] = json!({ "type": "function", "name": function });
        }
    }
    body
}

/// Chat-style `{type, function: {name, …}}` tool offers flattened to Responses `{type, name, …}`.
fn responses_tools_wire(tools: &Value) -> Value {
    let Some(tools) = tools.as_array() else {
        return tools.clone();
    };
    Value::Array(
        tools
            .iter()
            .map(
                |tool| match tool.get("function").and_then(Value::as_object) {
                    Some(function) => {
                        let mut flat = function.clone();
                        flat.insert("type".into(), json!("function"));
                        Value::Object(flat)
                    }
                    None => tool.clone(),
                },
            )
            .collect(),
    )
}

fn leading_system_prefix_len(messages: &[ChatCompletionMessage]) -> usize {
    messages.iter().take_while(|m| m.role == "system").count()
}

/// Collects leading contiguous `role == "system"` messages into a single `\n\n`-joined string, so
/// strict Jinja chat templates (`llama.cpp` / LM Studio / Qwen) only ever see one `system` message
/// at index 0 and trailing hints never mutate the cached system prefix.
fn merged_leading_system_content(messages: &[ChatCompletionMessage]) -> Option<String> {
    let leading_len = leading_system_prefix_len(messages);
    let mut parts: Vec<&str> = Vec::new();
    for message in &messages[..leading_len] {
        if !message.content.is_empty() {
            parts.push(message.content.as_str());
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn responses_input_wire(messages: &[ChatCompletionMessage]) -> Value {
    let mut items = Vec::with_capacity(messages.len());
    if let Some(system_content) = merged_leading_system_content(messages) {
        items.push(json!({
            "role": "system",
            "content": system_content,
        }));
    }
    let leading_len = leading_system_prefix_len(messages);
    for message in &messages[leading_len..] {
        if message.role == "system" {
            if !message.content.is_empty() {
                items.push(json!({
                    "role": "user",
                    "content": message.content,
                }));
            }
            continue;
        }
        if message.role == "tool" {
            items.push(json!({
                "type": "function_call_output",
                "call_id": message.tool_call_id.as_deref().unwrap_or(""),
                "output": message.content,
            }));
            continue;
        }
        if !message.tool_calls.is_empty() {
            if !message.content.is_empty() {
                items.push(json!({ "role": "assistant", "content": message.content }));
            }
            items.extend(message.tool_calls.iter().map(|tc| {
                json!({
                    "type": "function_call",
                    "call_id": tc.call_id,
                    "name": tc.tool_name,
                    "arguments": tc.arguments_json,
                })
            }));
            continue;
        }
        items.push(json!({
            "role": message.role,
            "content": message.content_wire(ImagePartWire::Responses),
        }));
    }
    Value::Array(items)
}

static SHARED_LLM_CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();

fn shared_blocking_llm_client() -> Result<&'static Client, OpenAiCompatError> {
    if let Some(client) = SHARED_LLM_CLIENT.get() {
        return Ok(client);
    }
    let built = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(LLM_CONNECT_TIMEOUT)
        .timeout(LLM_IDLE_TIMEOUT)
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
        .map_err(upstream_failure_from_reqwest)?;
    let _ = SHARED_LLM_CLIENT.set(built);
    SHARED_LLM_CLIENT
        .get()
        .ok_or_else(|| OpenAiCompatError::other("blocking client init race"))
}

/// OpenAI-compatible chat-completions client (BYOK bearer per request).
#[derive(Debug, Clone)]
pub struct OpenAiCompatProvider {
    config: OpenAiCompatConfig,
}

impl OpenAiCompatProvider {
    pub fn new(config: OpenAiCompatConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &OpenAiCompatConfig {
        &self.config
    }

    fn blocking_client(&self) -> Result<&Client, OpenAiCompatError> {
        shared_blocking_llm_client()
    }

    /// Complete one turn from a precompiled chat transcript; returns text chunks for [`message.delta`].
    pub fn complete_one_turn(
        &self,
        api_key: &str,
        messages: &[ChatCompletionMessage],
    ) -> Result<Vec<String>, OpenAiCompatError> {
        self.complete_turn(api_key, messages, &ToolOffer::None)
            .map(|result| result.content_chunks)
    }

    /// Like [`complete_one_turn`] with an OpenAI `tools` offer (e.g. agent `memory_write`).
    pub fn complete_turn(
        &self,
        api_key: &str,
        messages: &[ChatCompletionMessage],
        tools: &ToolOffer,
    ) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
        self.complete_turn_streaming(api_key, messages, tools, |_| {})
    }

    /// Same as [`Self::complete_turn`], but reports each non-empty `delta.content` piece to
    /// `on_content` as soon as its SSE line arrives. Tool-call fragments only accumulate.
    ///
    /// **Blocking:** uses the synchronous reqwest client. Call only from [`tokio::task::spawn_blocking`]
    /// (see [`crate::agent_loop::stream_openai_pass`]) so 429 backoff sleeps do not block async workers.
    pub fn complete_turn_streaming(
        &self,
        api_key: &str,
        messages: &[ChatCompletionMessage],
        tools: &ToolOffer,
        on_content: impl FnMut(&str),
    ) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
        self.complete_turn_streaming_with_cancel(api_key, messages, tools, || false, on_content)
    }

    /// Same as [`Self::complete_turn_streaming`], but stops reading the SSE stream and returns an
    /// empty completion as soon as `is_cancelled` returns `true` (dropping the HTTP response).
    pub fn complete_turn_streaming_with_cancel(
        &self,
        api_key: &str,
        messages: &[ChatCompletionMessage],
        tools: &ToolOffer,
        mut is_cancelled: impl FnMut() -> bool,
        mut on_content: impl FnMut(&str),
    ) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
        if is_cancelled() {
            return Ok(OpenAiCompatTurnResult::default());
        }
        let url = endpoint_url_for_config(&self.config);
        let body = request_body(&self.config, messages, tools);
        let headers = request_headers(api_key, self.config.wire_api)?;
        let max_retries = self.config.max_retries;
        let client = self.blocking_client()?;

        let mut attempt = 0u32;
        loop {
            if is_cancelled() {
                return Ok(OpenAiCompatTurnResult::default());
            }
            let send_result = client
                .post(url.clone())
                .headers(headers.clone())
                .json(&body)
                .send();

            let response = match send_result {
                Ok(resp) => resp,
                Err(req_err) => {
                    let retryable = reqwest_error_is_retryable(&req_err);
                    let err = upstream_failure_from_reqwest(req_err);
                    if retryable && attempt < max_retries {
                        let delay = llm_retry_delay_with_jitter(attempt, None);
                        log_llm_upstream_retry(
                            attempt + 1,
                            max_retries,
                            delay,
                            "transport_error",
                            &err,
                        );
                        if sleep_for_llm_retry_cancellable(delay, &mut is_cancelled) {
                            return Ok(OpenAiCompatTurnResult::default());
                        }
                        attempt += 1;
                        continue;
                    }
                    return Err(err);
                }
            };

            if is_cancelled() {
                return Ok(OpenAiCompatTurnResult::default());
            }

            if !response.status().is_success() {
                let status = response.status();
                let resp_headers = response.headers().clone();
                let err_body = if status == reqwest::StatusCode::UNAUTHORIZED
                    || status == reqwest::StatusCode::FORBIDDEN
                {
                    String::new()
                } else {
                    read_error_body(response)
                };
                let (err, retry_plan) =
                    http_failure_retry_decision(status, &resp_headers, &err_body);
                if let Some((retry_after, reason)) = retry_plan
                    && attempt < max_retries
                {
                    let delay = llm_retry_delay_with_jitter(attempt, retry_after);
                    log_llm_upstream_retry(attempt + 1, max_retries, delay, reason, &err);
                    if sleep_for_llm_retry_cancellable(delay, &mut is_cancelled) {
                        return Ok(OpenAiCompatTurnResult::default());
                    }
                    attempt += 1;
                    continue;
                }
                return Err(err);
            }

            let deadline = Instant::now() + LLM_STREAM_DEADLINE;
            let mut emitted_visible_content = false;
            let stream_result = {
                let mut tracked_on_content = |piece: &str| {
                    if !piece.is_empty() {
                        emitted_visible_content = true;
                    }
                    on_content(piece);
                };
                read_sse_turn_cancellable(
                    BufReader::new(DeadlineRead::new(response, move || {
                        Instant::now() >= deadline
                    })),
                    self.config.wire_api,
                    &mut is_cancelled,
                    &mut tracked_on_content,
                )
            };

            match stream_result {
                Ok(turn) => return Ok(turn),
                Err(stream_err) => {
                    if !emitted_visible_content
                        && attempt < max_retries
                        && let Some((retry_after, reason)) =
                            classify_stream_error_for_retry(&stream_err)
                    {
                        let delay = llm_retry_delay_with_jitter(attempt, retry_after);
                        log_llm_upstream_retry(
                            attempt + 1,
                            max_retries,
                            delay,
                            reason,
                            &stream_err,
                        );
                        if sleep_for_llm_retry_cancellable(delay, &mut is_cancelled) {
                            return Ok(OpenAiCompatTurnResult::default());
                        }
                        attempt += 1;
                        continue;
                    }
                    return Err(stream_err);
                }
            }
        }
    }
}

/// TCP/TLS connect budget for the LLM endpoint.
const LLM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const LLM_RETRY_BACKOFF_BASE_MS: u64 = 500;

/// Exponential backoff plateau (32 s, with ±25 % jitter applied around the base curve).
const LLM_RETRY_MAX_BACKOFF_MS: u64 = 32_000;

/// Ceiling applied to explicit `retry-after-ms` / `Retry-After` hints so a single saturated
/// backend behind an AI gateway cannot stall a turn indefinitely.
const LLM_RETRY_AFTER_MAX_WAIT: Duration = Duration::from_secs(60);

/// Poll interval while sleeping on a blocking worker so turn stop / preemption wakes promptly.
const LLM_CANCEL_POLL_SLICE: Duration = Duration::from_millis(50);

static JITTER_FALLBACK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn uniform_jitter_bps() -> u64 {
    let mut bytes = [0u8; 8];
    let sample = if getrandom::getrandom(&mut bytes).is_ok() {
        u64::from_le_bytes(bytes)
    } else {
        let seq = JITTER_FALLBACK_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0);
        seq.wrapping_mul(6364136223846793005).wrapping_add(nanos)
    };
    // Maps uniformly onto 7_500..=12_500 basis points (0.75x ..= 1.25x, i.e. ±25 % jitter).
    7_500 + (sample % 5_001)
}

fn llm_exponential_backoff_base_ms(attempt: u32) -> u64 {
    let factor = 1u64.checked_shl(attempt.min(16)).unwrap_or(u64::MAX);
    LLM_RETRY_BACKOFF_BASE_MS
        .saturating_mul(factor)
        .min(LLM_RETRY_MAX_BACKOFF_MS)
}

fn llm_retry_delay_with_jitter(attempt: u32, retry_after: Option<Duration>) -> Duration {
    if let Some(explicit) = retry_after {
        return explicit.min(LLM_RETRY_AFTER_MAX_WAIT);
    }
    let base_ms = llm_exponential_backoff_base_ms(attempt);
    let jittered_ms = base_ms.saturating_mul(uniform_jitter_bps()) / 10_000;
    Duration::from_millis(jittered_ms)
}

fn parse_should_retry_header(headers: &HeaderMap) -> Option<bool> {
    let raw = headers.get("x-should-retry")?.to_str().ok()?.trim();
    if raw.eq_ignore_ascii_case("true") {
        Some(true)
    } else if raw.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

fn parse_retry_after_ms_str(raw: &str) -> Option<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(ms) = trimmed.parse::<u64>() {
        return Some(Duration::from_millis(ms).min(LLM_RETRY_AFTER_MAX_WAIT));
    }
    if let Ok(ms) = trimmed.parse::<f64>()
        && ms.is_finite()
        && ms >= 0.0
    {
        let clamped_secs = (ms / 1000.0).min(LLM_RETRY_AFTER_MAX_WAIT.as_secs_f64());
        return Some(Duration::from_secs_f64(clamped_secs));
    }
    None
}

fn parse_retry_after_value_str(raw: &str) -> Option<Duration> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds).min(LLM_RETRY_AFTER_MAX_WAIT));
    }
    if let Ok(seconds) = value.parse::<f64>()
        && seconds.is_finite()
        && seconds >= 0.0
    {
        return Some(Duration::from_secs_f64(
            seconds.min(LLM_RETRY_AFTER_MAX_WAIT.as_secs_f64()),
        ));
    }
    if let Ok(until) = httpdate::parse_http_date(value) {
        let now = std::time::SystemTime::now();
        let delta = until.duration_since(now).unwrap_or(Duration::ZERO);
        return Some(delta.min(LLM_RETRY_AFTER_MAX_WAIT));
    }
    None
}

fn parse_retry_after_header(headers: &HeaderMap) -> Option<Duration> {
    if let Some(ms_hdr) = headers.get("retry-after-ms").and_then(|v| v.to_str().ok())
        && let Some(delay) = parse_retry_after_ms_str(ms_hdr)
    {
        return Some(delay);
    }
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after_value_str(value)
}

/// Interruptible backoff sleep for the synchronous reqwest client (runs on Tokio's blocking pool).
/// Returns `true` when `is_cancelled` triggered before the wait completed.
fn sleep_for_llm_retry_cancellable(
    delay: Duration,
    is_cancelled: &mut impl FnMut() -> bool,
) -> bool {
    if is_cancelled() {
        return true;
    }
    if delay.is_zero() {
        return false;
    }
    let deadline = Instant::now() + delay;
    loop {
        if is_cancelled() {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let slice = (deadline - now).min(LLM_CANCEL_POLL_SLICE);
        std::thread::sleep(slice);
    }
}

fn log_llm_upstream_retry(
    attempt: u32,
    max_retries: u32,
    delay: Duration,
    reason: &'static str,
    err: &OpenAiCompatError,
) {
    tracing::warn!(
        attempt,
        max_retries,
        wait_ms = delay.as_millis() as u64,
        reason,
        upstream_detail = %crate::turn_trace::redact_upstream_detail(err.detail()),
        "llm_upstream_retry"
    );
}

fn reqwest_error_is_retryable(err: &reqwest::Error) -> bool {
    !err.is_builder() && !err.is_redirect() && !err.is_status()
}

fn http_failure_retry_decision(
    status: reqwest::StatusCode,
    headers: &HeaderMap,
    body: &str,
) -> (OpenAiCompatError, Option<(Option<Duration>, &'static str)>) {
    let err = upstream_failure_from_http_status(status, body);
    if err.kind() == UpstreamFailureKind::Unauthorized {
        return (err, None);
    }
    let json_meta = serde_json::from_str::<Value>(body.trim())
        .ok()
        .map(|val| inspect_error_json(&val));
    let should_retry_override = parse_should_retry_header(headers)
        .or_else(|| json_meta.as_ref().and_then(|m| m.explicit_should_retry));
    if should_retry_override == Some(false) {
        return (err, None);
    }
    let code = status.as_u16();
    let status_retryable =
        matches!(code, 408 | 409 | 429 | 500..=599) || should_retry_override == Some(true);
    if !status_retryable {
        return (err, None);
    }
    let retry_after = parse_retry_after_header(headers)
        .or_else(|| json_meta.as_ref().and_then(|m| m.retry_after));
    let reason = if code == 429 || code == 529 || err.kind() == UpstreamFailureKind::RateLimited {
        "http_rate_limited"
    } else if (500..=599).contains(&code) {
        "http_5xx"
    } else {
        "http_transient"
    };
    (err, Some((retry_after, reason)))
}

#[derive(Debug, Clone, Copy)]
struct ParsedErrorMeta {
    kind: UpstreamFailureKind,
    retryable: bool,
    retry_after: Option<Duration>,
    explicit_should_retry: Option<bool>,
    reason: &'static str,
}

fn inspect_embedded_json_headers(
    headers_map: &serde_json::Map<String, Value>,
) -> (Option<Duration>, Option<bool>) {
    let get_str = |target: &str| -> Option<&str> {
        headers_map
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(target))
            .and_then(|(_, v)| v.as_str())
    };
    let should_retry = get_str("x-should-retry").and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("true") {
            Some(true)
        } else if trimmed.eq_ignore_ascii_case("false") {
            Some(false)
        } else {
            None
        }
    });
    let retry_after = get_str("retry-after-ms")
        .and_then(parse_retry_after_ms_str)
        .or_else(|| get_str("retry-after").and_then(parse_retry_after_value_str));
    (retry_after, should_retry)
}

fn classify_error_token(token: &str) -> Option<(UpstreamFailureKind, bool, &'static str)> {
    let norm = token.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    if norm.is_empty() || norm == "error" || norm == "response.failed" || norm == "failed" {
        return None;
    }
    if matches!(
        norm.as_str(),
        "unauthorized"
            | "forbidden"
            | "unauthenticated"
            | "permission_denied"
            | "authentication_error"
            | "permission_error"
            | "invalid_api_key"
    ) {
        return Some((UpstreamFailureKind::Unauthorized, false, "sse_unauthorized"));
    }
    if matches!(
        norm.as_str(),
        "invalid_request_error"
            | "invalid_request"
            | "invalid_argument"
            | "bad_request"
            | "context_length_exceeded"
            | "content_filter"
            | "not_found"
            | "not_found_error"
            | "model_not_found"
            | "failed_precondition"
            | "unimplemented"
            | "out_of_range"
            | "billing_not_active"
    ) {
        return Some((UpstreamFailureKind::Other, false, "sse_non_retryable"));
    }
    if matches!(
        norm.as_str(),
        "too_many_requests"
            | "no_capacity"
            | "rate_limit_exceeded"
            | "rate_limit_error"
            | "rate_limited"
            | "throttling"
            | "throttling_exception"
            | "throttled"
            | "overloaded"
            | "overloaded_error"
            | "engine_overloaded"
            | "model_overloaded"
            | "resource_exhausted"
            | "service_quota_exceeded"
            | "insufficient_capacity"
            | "capacity_exceeded"
    ) || norm.contains("rate_limit")
        || norm.contains("throttl")
        || norm.contains("no_capacity")
        || norm.contains("overload")
        || norm.contains("resource_exhausted")
    {
        return Some((UpstreamFailureKind::RateLimited, true, "sse_rate_limited"));
    }
    if matches!(
        norm.as_str(),
        "server_error"
            | "internal_error"
            | "internal"
            | "internal_server_error"
            | "service_unavailable"
            | "service_unavailable_exception"
            | "unavailable"
            | "bad_gateway"
            | "gateway_timeout"
            | "timeout"
            | "request_timeout"
            | "deadline_exceeded"
            | "model_not_ready"
            | "model_not_ready_exception"
            | "model_error"
            | "upstream_error"
            | "api_error"
            | "aborted"
    ) {
        return Some((UpstreamFailureKind::Other, true, "sse_server_error"));
    }
    None
}

fn classify_numeric_code(code: u64) -> Option<(UpstreamFailureKind, bool, &'static str)> {
    match code {
        401 | 403 => Some((UpstreamFailureKind::Unauthorized, false, "sse_unauthorized")),
        429 | 529 => Some((UpstreamFailureKind::RateLimited, true, "sse_rate_limited")),
        408 | 409 | 500..=599 => Some((UpstreamFailureKind::Other, true, "sse_server_error")),
        400..=499 => Some((UpstreamFailureKind::Other, false, "sse_non_retryable")),
        _ => None,
    }
}

fn classify_error_message_fallback(
    message: &str,
) -> Option<(UpstreamFailureKind, bool, &'static str)> {
    let lower = message.to_ascii_lowercase();
    if [
        "no capacity",
        "out of capacity",
        "too many requests",
        "rate limit",
        "throttl",
        "overloaded",
        "resource exhausted",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return Some((UpstreamFailureKind::RateLimited, true, "sse_rate_limited"));
    }
    if [
        "temporarily unavailable",
        "service unavailable",
        "bad gateway",
        "gateway timeout",
        "internal server error",
        "connection reset",
        "model not ready",
        "try again",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return Some((UpstreamFailureKind::Other, true, "sse_server_error"));
    }
    None
}

fn inspect_error_json(value: &Value) -> ParsedErrorMeta {
    let err_node = value
        .get("error")
        .or_else(|| value.pointer("/response/error"));

    let (retry_after, explicit_should_retry) = err_node
        .and_then(|e| e.get("headers"))
        .or_else(|| value.get("headers"))
        .and_then(Value::as_object)
        .map(inspect_embedded_json_headers)
        .unwrap_or((None, None));

    let mut verdict: Option<(UpstreamFailureKind, bool, &'static str)> = None;

    if let Some(obj) = err_node.and_then(Value::as_object) {
        for field in ["code", "type", "status"] {
            if verdict.is_some() {
                break;
            }
            match obj.get(field) {
                Some(Value::String(s)) => verdict = classify_error_token(s),
                Some(Value::Number(n)) => {
                    if let Some(code) = n.as_u64() {
                        verdict = classify_numeric_code(code);
                    }
                }
                _ => {}
            }
        }
        if verdict.is_none()
            && let Some(msg) = obj.get("message").and_then(Value::as_str)
        {
            verdict = classify_error_message_fallback(msg);
        }
    } else if let Some(err_str) = err_node.and_then(Value::as_str) {
        verdict =
            classify_error_token(err_str).or_else(|| classify_error_message_fallback(err_str));
    }

    if verdict.is_none() {
        for field in ["code", "status", "type"] {
            if verdict.is_some() {
                break;
            }
            match value.get(field) {
                Some(Value::String(s)) => verdict = classify_error_token(s),
                Some(Value::Number(n)) => {
                    if let Some(code) = n.as_u64() {
                        verdict = classify_numeric_code(code);
                    }
                }
                _ => {}
            }
        }
    }
    if verdict.is_none()
        && let Some(msg) = value.get("message").and_then(Value::as_str)
    {
        verdict = classify_error_message_fallback(msg);
    }

    let (kind, mut retryable, reason) =
        verdict.unwrap_or((UpstreamFailureKind::Other, false, "sse_error"));
    if kind == UpstreamFailureKind::Unauthorized {
        retryable = false;
    } else if let Some(explicit) = explicit_should_retry {
        retryable = explicit;
    }

    ParsedErrorMeta {
        kind,
        retryable,
        retry_after,
        explicit_should_retry,
        reason,
    }
}

fn upstream_error_from_json_payload(value: &Value, payload: &str) -> OpenAiCompatError {
    let meta = inspect_error_json(value);
    OpenAiCompatError::UpstreamFailed {
        kind: meta.kind,
        detail: payload.to_string(),
    }
}

fn classify_stream_error_for_retry(
    err: &OpenAiCompatError,
) -> Option<(Option<Duration>, &'static str)> {
    if err.kind() == UpstreamFailureKind::Unauthorized {
        return None;
    }
    let detail = err.detail();
    if detail == "upstream_stream_idle" {
        return Some((None, "stream_idle_timeout"));
    }
    if detail == "upstream_empty_body" {
        return Some((None, "empty_body"));
    }
    if detail.starts_with("upstream_stream_io:") {
        return Some((None, "stream_io_error"));
    }
    if detail.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(detail)
    {
        let meta = inspect_error_json(&val);
        if meta.retryable {
            return Some((meta.retry_after, meta.reason));
        }
    }
    None
}

/// Silence budget: blocking reqwest applies its `timeout` to the response headers and again to
/// every body read, so this is how long a provider may send nothing before the pass fails
/// (reqwest's blocking default of 30 s would cut off models that think before streaming).
const LLM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// Whole-pass budget, checked between body reads: a provider that keeps trickling bytes never
/// trips [`LLM_IDLE_TIMEOUT`], so long reasoning streams still end within this (plus one idle read).
const LLM_STREAM_DEADLINE: Duration = Duration::from_secs(600);

/// Longest single SSE line accepted (one event's JSON); a provider never needs more.
const SSE_LINE_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Largest non-SSE completion body buffered for the JSON fallback.
const NON_SSE_BODY_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Maximum cumulative text + tool-call bytes retained by one SSE stream pass.
const MAX_SSE_ACCUMULATED_BYTES: usize = 16 * 1024 * 1024;

/// Maximum distinct tool calls accumulated during a single SSE stream pass.
const MAX_SSE_TOOL_CALLS: usize = 128;

/// Bytes of a non-2xx body kept for the failure detail (truncated again before logging).
const ERROR_BODY_MAX_BYTES: usize = 16 * 1024;

/// Marker carried by the `TimedOut` error of a [`DeadlineRead`] past its deadline.
#[derive(Debug)]
struct StreamDeadlineElapsed;

impl fmt::Display for StreamDeadlineElapsed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("upstream_stream_deadline")
    }
}

impl std::error::Error for StreamDeadlineElapsed {}

/// Reader that refuses further reads once `expired` says the pass is over.
struct DeadlineRead<R, F> {
    inner: R,
    expired: F,
}

impl<R: Read, F: FnMut() -> bool> DeadlineRead<R, F> {
    fn new(inner: R, expired: F) -> Self {
        Self { inner, expired }
    }
}

impl<R: Read, F: FnMut() -> bool> Read for DeadlineRead<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if (self.expired)() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                StreamDeadlineElapsed,
            ));
        }
        self.inner.read(buf)
    }
}

/// At most [`ERROR_BODY_MAX_BYTES`] of an error body; a failed read keeps what arrived, since the
/// status already says what went wrong.
fn read_error_body(reader: impl Read) -> String {
    let mut bytes = Vec::new();
    if let Err(err) = reader
        .take(ERROR_BODY_MAX_BYTES as u64)
        .read_to_end(&mut bytes)
    {
        tracing::debug!(error = %err, "llm_error_body_read_failed");
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn upstream_body_failure(detail: &str) -> OpenAiCompatError {
    OpenAiCompatError::UpstreamFailed {
        kind: UpstreamFailureKind::Other,
        detail: detail.into(),
    }
}

/// Body read failures: past the deadline, or silent past the idle budget (reqwest wraps its
/// timeout in an `io::Error`), the provider is unreachable. Other transport read failures carry
/// the `upstream_stream_io:` prefix so pre-content retries can distinguish them while mid-stream
/// aborts stay `UpstreamFailureKind::Other`.
fn stream_read_failure(err: std::io::Error) -> OpenAiCompatError {
    let detail = match err.get_ref() {
        Some(inner) if inner.is::<StreamDeadlineElapsed>() => "upstream_stream_deadline",
        Some(inner)
            if inner
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout) =>
        {
            "upstream_stream_idle"
        }
        _ => return OpenAiCompatError::other(format!("upstream_stream_io: {err}")),
    };
    OpenAiCompatError::UpstreamFailed {
        kind: UpstreamFailureKind::Unreachable,
        detail: detail.into(),
    }
}

fn chat_completion_messages_wire(messages: &[ChatCompletionMessage]) -> Value {
    let mut items = Vec::with_capacity(messages.len());
    if let Some(system_content) = merged_leading_system_content(messages) {
        items.push(json!({
            "role": "system",
            "content": system_content,
        }));
    }
    let leading_len = leading_system_prefix_len(messages);
    for message in &messages[leading_len..] {
        if message.role == "system" {
            if !message.content.is_empty() {
                items.push(json!({
                    "role": "user",
                    "content": message.content,
                }));
            }
            continue;
        }
        if message.role == "tool" {
            items.push(json!({
                "role": "tool",
                "tool_call_id": message.tool_call_id.as_deref().unwrap_or(""),
                "content": message.content,
            }));
            continue;
        }
        if !message.tool_calls.is_empty() {
            let tool_calls: Vec<Value> = message
                .tool_calls
                .iter()
                .enumerate()
                .map(|(index, tc)| {
                    json!({
                        "id": tc.call_id,
                        "type": "function",
                        "index": index,
                        "function": {
                            "name": tc.tool_name,
                            "arguments": tc.arguments_json,
                        }
                    })
                })
                .collect();
            let content = if message.content.is_empty() {
                Value::Null
            } else {
                Value::String(message.content.clone())
            };
            items.push(json!({
                "role": "assistant",
                "content": content,
                "tool_calls": tool_calls,
            }));
            continue;
        }
        items.push(json!({
            "role": message.role,
            "content": message.content_wire(ImagePartWire::ChatCompletions),
        }));
    }
    Value::Array(items)
}

fn gemini_model_id(model: &str) -> &str {
    let trimmed = model.trim();
    trimmed.strip_prefix("models/").unwrap_or(trimmed)
}

fn endpoint_url_for_config(config: &OpenAiCompatConfig) -> String {
    let base = config.base_url.trim_end_matches('/');
    match config.wire_api {
        WireApi::ChatCompletions => format!("{base}/chat/completions"),
        WireApi::Responses => format!("{base}/responses"),
        WireApi::Gemini => {
            let model = gemini_model_id(&config.model);
            format!("{base}/models/{model}:streamGenerateContent?alt=sse")
        }
    }
}

#[cfg(test)]
fn endpoint_url(base_url: &str, wire_api: WireApi) -> String {
    endpoint_url_for_config(
        &OpenAiCompatConfig::new(base_url, "gemini-2.5-pro").with_wire_api(wire_api),
    )
}

fn request_headers(api_key: &str, wire_api: WireApi) -> Result<HeaderMap, OpenAiCompatError> {
    let mut headers = HeaderMap::new();
    match wire_api {
        WireApi::ChatCompletions | WireApi::Responses => {
            let auth = format!("Bearer {api_key}");
            let mut val = HeaderValue::from_str(&auth)
                .map_err(|_| OpenAiCompatError::other("invalid authorization header"))?;
            val.set_sensitive(true);
            headers.insert(AUTHORIZATION, val);
        }
        WireApi::Gemini => {
            let mut val = HeaderValue::from_str(api_key)
                .map_err(|_| OpenAiCompatError::other("invalid x-goog-api-key header"))?;
            val.set_sensitive(true);
            headers.insert(
                reqwest::header::HeaderName::from_static("x-goog-api-key"),
                val,
            );
        }
    }
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(headers)
}

#[derive(Debug, Default)]
struct StreamingToolCallBuilder {
    call_id: Option<String>,
    name: Option<String>,
    arguments: String,
    thought_signature: Option<String>,
}

fn parse_chat_usage(usage: &Value) -> LlmTokenUsage {
    let prompt_tokens = usage.get("prompt_tokens").and_then(Value::as_u64);
    let cached_prompt_tokens = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| usage.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
        .or_else(|| usage.get("cache_read_input_tokens").and_then(Value::as_u64));
    let cache_write_tokens = usage
        .pointer("/prompt_tokens_details/cache_write_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            usage
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
        });
    let completion_tokens = usage.get("completion_tokens").and_then(Value::as_u64);
    let reasoning_tokens = usage
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64);
    let total_tokens = usage.get("total_tokens").and_then(Value::as_u64);
    LlmTokenUsage {
        prompt_tokens,
        cached_prompt_tokens,
        cache_write_tokens,
        completion_tokens,
        reasoning_tokens,
        total_tokens,
    }
}

fn parse_responses_usage(usage: &Value) -> LlmTokenUsage {
    let prompt_tokens = usage.get("input_tokens").and_then(Value::as_u64);
    let cached_prompt_tokens = usage
        .pointer("/input_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| usage.get("cache_read_input_tokens").and_then(Value::as_u64));
    let cache_write_tokens = usage
        .pointer("/input_tokens_details/cache_write_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            usage
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
        });
    let completion_tokens = usage.get("output_tokens").and_then(Value::as_u64);
    let reasoning_tokens = usage
        .pointer("/output_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64);
    let total_tokens = usage.get("total_tokens").and_then(Value::as_u64);
    LlmTokenUsage {
        prompt_tokens,
        cached_prompt_tokens,
        cache_write_tokens,
        completion_tokens,
        reasoning_tokens,
        total_tokens,
    }
}

fn parse_gemini_usage(usage: &Value) -> LlmTokenUsage {
    let prompt_tokens = usage.get("promptTokenCount").and_then(Value::as_u64);
    let cached_prompt_tokens = usage.get("cachedContentTokenCount").and_then(Value::as_u64);
    let cache_write_tokens = usage.get("cacheWriteTokenCount").and_then(Value::as_u64);
    let completion_tokens = usage.get("candidatesTokenCount").and_then(Value::as_u64);
    let reasoning_tokens = usage.get("thoughtsTokenCount").and_then(Value::as_u64);
    let total_tokens = usage.get("totalTokenCount").and_then(Value::as_u64);
    LlmTokenUsage {
        prompt_tokens,
        cached_prompt_tokens,
        cache_write_tokens,
        completion_tokens,
        reasoning_tokens,
        total_tokens,
    }
}

/// Incremental SSE parser (chat-completions chunks, Responses events, or Gemini chunks): one
/// `feed_line` per wire line.
#[derive(Debug, Default)]
struct SseTurnAccumulator {
    wire_api: WireApi,
    chunks: Vec<String>,
    /// Keyed by `choices[0].delta.tool_calls[].index` (chat), `output_index` (Responses), or sequential index (Gemini).
    tool_builders: BTreeMap<u64, StreamingToolCallBuilder>,
    pending_thought_signature: Option<String>,
    finish_truncation: Option<String>,
    usage: LlmTokenUsage,
    accumulated_bytes: usize,
}

impl SseTurnAccumulator {
    fn new(wire_api: WireApi) -> Self {
        Self {
            wire_api,
            ..Self::default()
        }
    }

    fn record_accumulated_bytes(&mut self, added: usize) -> Result<(), OpenAiCompatError> {
        self.accumulated_bytes = self.accumulated_bytes.saturating_add(added);
        if self.accumulated_bytes > MAX_SSE_ACCUMULATED_BYTES {
            return Err(upstream_body_failure("upstream_stream_too_large"));
        }
        Ok(())
    }

    fn ensure_tool_call_slot(&self, index: u64) -> Result<(), OpenAiCompatError> {
        if !self.tool_builders.contains_key(&index)
            && self.tool_builders.len() >= MAX_SSE_TOOL_CALLS
        {
            return Err(upstream_body_failure("upstream_too_many_tool_calls"));
        }
        Ok(())
    }

    fn feed_line(
        &mut self,
        line: &str,
        on_content: &mut impl FnMut(&str),
    ) -> Result<(), OpenAiCompatError> {
        let line = line.trim();
        if line.is_empty() {
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
        }
        if !line.starts_with("data:") {
            return Ok(());
        }
        let payload = line.strip_prefix("data:").map(str::trim).unwrap_or("");
        if payload.is_empty() || payload == "[DONE]" {
            return Ok(());
        }
        let value: Value = serde_json::from_str(payload)
            .map_err(|_| OpenAiCompatError::other(line.to_string()))?;
        match self.wire_api {
            WireApi::ChatCompletions => self.apply_chat_chunk(&value, payload, on_content),
            WireApi::Responses => self.apply_responses_event(&value, payload, on_content),
            WireApi::Gemini => self.apply_gemini_event(&value, payload, on_content),
        }
    }

    fn apply_chat_chunk(
        &mut self,
        value: &Value,
        payload: &str,
        on_content: &mut impl FnMut(&str),
    ) -> Result<(), OpenAiCompatError> {
        if value.get("error").is_some()
            && value
                .get("choices")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
        {
            return Err(upstream_error_from_json_payload(value, payload));
        }
        if let Some(usage) = value.get("usage").filter(|v| v.is_object()) {
            self.usage.merge_from(parse_chat_usage(usage));
        }
        if let Some(content) = value
            .pointer("/choices/0/delta/content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            self.record_accumulated_bytes(content.len())?;
            on_content(content);
            self.chunks.push(content.to_string());
        }
        if let Some(tool_calls) = value
            .pointer("/choices/0/delta/tool_calls")
            .and_then(|v| v.as_array())
        {
            for entry in tool_calls {
                let index = entry.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
                self.ensure_tool_call_slot(index)?;
                if let Some(args) = entry
                    .pointer("/function/arguments")
                    .and_then(|v| v.as_str())
                {
                    self.record_accumulated_bytes(args.len())?;
                }
                let builder = self.tool_builders.entry(index).or_default();
                if let Some(id) = entry.get("id").and_then(|v| v.as_str()) {
                    builder.call_id = Some(id.to_string());
                }
                if let Some(name) = entry.pointer("/function/name").and_then(|v| v.as_str()) {
                    builder.name = Some(name.to_string());
                }
                if let Some(args) = entry
                    .pointer("/function/arguments")
                    .and_then(|v| v.as_str())
                {
                    builder.arguments.push_str(args);
                }
            }
        }
        if let Some(reason) = value
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            match reason {
                "stop" | "tool_calls" | "function_call" => {}
                "length" => {
                    self.finish_truncation = Some("chat_finish_reason:length".to_string());
                }
                "content_filter" => {
                    return Err(OpenAiCompatError::other(
                        "chat_finish_reason:content_filter",
                    ));
                }
                other => {
                    return Err(OpenAiCompatError::other(format!(
                        "chat_finish_reason:{other}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// One Responses stream event; reasoning items and unknown events are ignored.
    fn apply_responses_event(
        &mut self,
        value: &Value,
        payload: &str,
        on_content: &mut impl FnMut(&str),
    ) -> Result<(), OpenAiCompatError> {
        if let Some(usage) = value
            .pointer("/response/usage")
            .or_else(|| value.get("usage"))
            .filter(|v| v.is_object())
        {
            self.usage.merge_from(parse_responses_usage(usage));
        }
        let output_index = value.get("output_index").and_then(Value::as_u64);
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "response.output_text.delta" => {
                if let Some(delta) = value
                    .get("delta")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.record_accumulated_bytes(delta.len())?;
                    on_content(delta);
                    self.chunks.push(delta.to_string());
                }
            }
            "response.output_item.added" | "response.output_item.done" => {
                let item = value.get("item").unwrap_or(&Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let key = output_index.unwrap_or(0);
                    self.ensure_tool_call_slot(key)?;
                    if let Some(args) = item
                        .get("arguments")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        self.record_accumulated_bytes(args.len())?;
                    }
                    let builder = self.tool_builders.entry(key).or_default();
                    if let Some(id) = item.get("call_id").and_then(Value::as_str) {
                        builder.call_id = Some(id.to_string());
                    }
                    if let Some(name) = item.get("name").and_then(Value::as_str) {
                        builder.name = Some(name.to_string());
                    }
                    // `done` carries the complete arguments; `added` usually starts empty.
                    if let Some(args) = item
                        .get("arguments")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        builder.arguments = args.to_string();
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    let key = output_index.unwrap_or(0);
                    self.ensure_tool_call_slot(key)?;
                    self.record_accumulated_bytes(delta.len())?;
                    self.tool_builders
                        .entry(key)
                        .or_default()
                        .arguments
                        .push_str(delta);
                }
            }
            "response.incomplete" => {
                let reason = value
                    .pointer("/response/incomplete_details/reason")
                    .or_else(|| value.pointer("/incomplete_details/reason"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown");
                if reason == "content_filter" {
                    return Err(OpenAiCompatError::other(
                        "responses_incomplete:content_filter",
                    ));
                }
                self.finish_truncation = Some(format!("responses_incomplete:{reason}"));
            }
            "response.failed" | "error" => {
                return Err(upstream_error_from_json_payload(value, payload));
            }
            _ => {
                if value.get("error").is_some() {
                    return Err(upstream_error_from_json_payload(value, payload));
                }
            }
        }
        Ok(())
    }

    /// One Gemini `GenerateContentResponse` chunk; `thought: true` text parts are ignored while
    /// `thoughtSignature` is captured for tool-loop round-tripping.
    fn apply_gemini_event(
        &mut self,
        value: &Value,
        payload: &str,
        on_content: &mut impl FnMut(&str),
    ) -> Result<(), OpenAiCompatError> {
        if value.get("error").is_some() {
            return Err(upstream_error_from_json_payload(value, payload));
        }
        if let Some(usage) = value.get("usageMetadata").filter(|v| v.is_object()) {
            self.usage.merge_from(parse_gemini_usage(usage));
        }
        if let Some(reason) = value
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && *s != "BLOCK_REASON_UNSPECIFIED")
        {
            return Err(OpenAiCompatError::other(format!(
                "gemini_prompt_blocked:{reason}"
            )));
        }
        if let Some(parts) = value
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
        {
            for part in parts {
                let part_sig = part
                    .get("thoughtSignature")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if let Some(fc) = part.get("functionCall").and_then(Value::as_object) {
                    let next_index = self
                        .tool_builders
                        .keys()
                        .next_back()
                        .map(|idx| idx + 1)
                        .unwrap_or(0);
                    self.ensure_tool_call_slot(next_index)?;
                    let call_id = fc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("gemini_call_{next_index}"));
                    let name = fc
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let arguments = match fc.get("args") {
                        Some(args) if !args.is_null() => {
                            serde_json::to_string(args).unwrap_or_else(|_| "{}".into())
                        }
                        _ => "{}".into(),
                    };
                    self.record_accumulated_bytes(arguments.len())?;
                    let thought_signature =
                        part_sig.or_else(|| self.pending_thought_signature.take());
                    self.tool_builders.insert(
                        next_index,
                        StreamingToolCallBuilder {
                            call_id: Some(call_id),
                            name,
                            arguments,
                            thought_signature,
                        },
                    );
                    continue;
                }
                if let Some(sig) = part_sig {
                    if let Some(unsigned) = self
                        .tool_builders
                        .values_mut()
                        .rev()
                        .find(|b| b.thought_signature.is_none())
                    {
                        unsigned.thought_signature = Some(sig);
                    } else {
                        self.pending_thought_signature = Some(sig);
                    }
                }
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let Some(text) = part
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.record_accumulated_bytes(text.len())?;
                    on_content(text);
                    self.chunks.push(text.to_string());
                }
            }
        }
        if let Some(reason) = value
            .pointer("/candidates/0/finishReason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            match reason {
                "STOP" | "FINISH_REASON_UNSPECIFIED" => {}
                "MAX_TOKENS" => {
                    self.finish_truncation = Some("gemini_finish_reason:MAX_TOKENS".to_string());
                }
                other => {
                    return Err(OpenAiCompatError::other(format!(
                        "gemini_finish_reason:{other}"
                    )));
                }
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
        if self.finish_truncation.is_some() && !self.tool_builders.is_empty() {
            let any_invalid = self.tool_builders.values().any(|builder| {
                builder.call_id.as_deref().is_none_or(str::is_empty)
                    || builder.name.as_deref().is_none_or(str::is_empty)
                    || serde_json::from_str::<Value>(&builder.arguments).is_err()
            });
            if any_invalid {
                let detail = match self.wire_api {
                    WireApi::ChatCompletions => "chat_truncated_tool_call",
                    WireApi::Responses => "responses_truncated_tool_call",
                    WireApi::Gemini => "gemini_truncated_tool_call",
                };
                return Err(OpenAiCompatError::other(detail));
            }
        }
        let mut tool_calls = Vec::new();
        let mut tool_thought_signatures = BTreeMap::new();
        for builder in self.tool_builders.into_values() {
            let Some(call_id) = builder.call_id.filter(|id| !id.is_empty()) else {
                continue;
            };
            let Some(tool_name) = builder.name.filter(|n| !n.is_empty()) else {
                continue;
            };
            if let Some(sig) = builder.thought_signature.filter(|s| !s.is_empty()) {
                tool_thought_signatures.insert(call_id.clone(), sig);
            }
            tool_calls.push(OpenAiCompatToolCall {
                call_id,
                tool_name,
                arguments_json: builder.arguments,
            });
        }
        if let Some(reason) = self.finish_truncation {
            if self.chunks.iter().all(|c| c.trim().is_empty()) && tool_calls.is_empty() {
                return Err(OpenAiCompatError::other(reason));
            }
            tracing::warn!(reason = %reason, "llm_stream_truncated_with_partial_text");
        }
        Ok(OpenAiCompatTurnResult {
            content_chunks: self.chunks,
            tool_calls,
            tool_thought_signatures,
            usage: self.usage,
        })
    }
}

#[cfg(test)]
fn read_sse_turn(
    reader: impl BufRead,
    wire_api: WireApi,
    on_content: &mut impl FnMut(&str),
) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
    read_sse_turn_cancellable(reader, wire_api, &mut || false, on_content)
}

/// Reads an SSE body line by line as it arrives. Lines are split on raw `\n` bytes before UTF-8
/// decoding, so a multi-byte character split across network reads is never cut.
///
/// Stops reading immediately and returns an empty [`OpenAiCompatTurnResult`] when `is_cancelled`
/// returns `true`.
fn read_sse_turn_cancellable(
    mut reader: impl BufRead,
    wire_api: WireApi,
    is_cancelled: &mut impl FnMut() -> bool,
    on_content: &mut impl FnMut(&str),
) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
    let mut accumulator = SseTurnAccumulator::new(wire_api);
    // Raw body is only needed for the non-SSE fallback; stop buffering at the first `data:` line.
    let mut had_sse = false;
    let mut body = String::new();
    let mut line = Vec::new();
    let line_limit = SSE_LINE_MAX_BYTES as u64 + 1;
    loop {
        if is_cancelled() {
            return Ok(OpenAiCompatTurnResult::default());
        }
        line.clear();
        let read = (&mut reader)
            .take(line_limit)
            .read_until(b'\n', &mut line)
            .map_err(stream_read_failure)?;
        if is_cancelled() {
            return Ok(OpenAiCompatTurnResult::default());
        }
        if read == 0 {
            break;
        }
        if read as u64 == line_limit && !line.ends_with(b"\n") {
            return Err(upstream_body_failure("upstream_line_too_long"));
        }
        let text =
            std::str::from_utf8(&line).map_err(|err| OpenAiCompatError::other(err.to_string()))?;
        if !had_sse {
            if text.trim().starts_with("data:") {
                had_sse = true;
                body = String::new();
            } else if body.len() + text.len() > NON_SSE_BODY_MAX_BYTES {
                return Err(upstream_body_failure("upstream_body_too_large"));
            } else {
                body.push_str(text);
            }
        }
        accumulator.feed_line(text, on_content)?;
        if is_cancelled() {
            return Ok(OpenAiCompatTurnResult::default());
        }
    }
    if had_sse {
        return accumulator.finish();
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(OpenAiCompatError::UpstreamFailed {
            kind: UpstreamFailureKind::Other,
            detail: "upstream_empty_body".into(),
        });
    }
    if trimmed.starts_with('{') {
        return parse_non_stream_completion(trimmed, wire_api, on_content);
    }
    if trimmed.starts_with('[') {
        return Err(OpenAiCompatError::UpstreamFailed {
            kind: UpstreamFailureKind::Other,
            detail: "upstream_json_array_body".into(),
        });
    }
    if trimmed.starts_with('<') {
        return Err(OpenAiCompatError::UpstreamFailed {
            kind: UpstreamFailureKind::Other,
            detail: "upstream_html_body".into(),
        });
    }
    Err(OpenAiCompatError::UpstreamFailed {
        kind: UpstreamFailureKind::Other,
        detail: "upstream_unrecognized_body".into(),
    })
}

fn parse_non_stream_completion(
    body: &str,
    wire_api: WireApi,
    on_content: &mut impl FnMut(&str),
) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
    let value: Value =
        serde_json::from_str(body).map_err(|err| OpenAiCompatError::UpstreamFailed {
            kind: UpstreamFailureKind::Other,
            detail: format!("non_stream_json_parse_failed: {err}"),
        })?;
    if (value.get("error").is_some() || value.pointer("/response/error").is_some())
        && value.get("choices").is_none()
        && value.get("candidates").is_none()
        && value.get("output_text").is_none()
    {
        return Err(upstream_error_from_json_payload(&value, body));
    }
    match wire_api {
        WireApi::ChatCompletions => parse_non_stream_chat_completion(&value, on_content),
        WireApi::Responses => {
            if let Some(text) = value
                .pointer("/output_text")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                on_content(text);
                let usage = value
                    .get("usage")
                    .filter(|v| v.is_object())
                    .map(parse_responses_usage)
                    .unwrap_or_default();
                return Ok(OpenAiCompatTurnResult {
                    content_chunks: vec![text.to_string()],
                    tool_calls: Vec::new(),
                    tool_thought_signatures: BTreeMap::new(),
                    usage,
                });
            }
            Err(OpenAiCompatError::UpstreamFailed {
                kind: UpstreamFailureKind::Other,
                detail: "non_stream_responses_body_unrecognized".into(),
            })
        }
        WireApi::Gemini => {
            let mut acc = SseTurnAccumulator::new(WireApi::Gemini);
            acc.apply_gemini_event(&value, body, on_content)?;
            let result = acc.finish()?;
            if result.content_chunks.is_empty() && result.tool_calls.is_empty() {
                return Err(OpenAiCompatError::UpstreamFailed {
                    kind: UpstreamFailureKind::Other,
                    detail: "non_stream_gemini_body_unrecognized".into(),
                });
            }
            Ok(result)
        }
    }
}

fn parse_non_stream_chat_completion(
    value: &Value,
    on_content: &mut impl FnMut(&str),
) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
    if let Some(reason) = value
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && reason == "content_filter"
    {
        return Err(OpenAiCompatError::other(
            "chat_finish_reason:content_filter",
        ));
    }
    let message =
        value
            .pointer("/choices/0/message")
            .ok_or_else(|| OpenAiCompatError::UpstreamFailed {
                kind: UpstreamFailureKind::Other,
                detail: "non_stream_chat_completion_missing_message".into(),
            })?;
    let mut content_chunks = Vec::new();
    if let Some(text) = message.get("content").and_then(|v| v.as_str()) {
        if !text.is_empty() {
            on_content(text);
            content_chunks.push(text.to_string());
        }
    } else if let Some(parts) = message.get("content").and_then(|v| v.as_array()) {
        for part in parts {
            if let Some(text) = part.get("text").and_then(|v| v.as_str())
                && !text.is_empty()
            {
                on_content(text);
                content_chunks.push(text.to_string());
            }
        }
    }
    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(|v| v.as_array()) {
        for entry in calls {
            let call_id = entry
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let tool_name = entry
                .pointer("/function/name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let arguments_json = entry
                .pointer("/function/arguments")
                .and_then(|v| v.as_str())
                .unwrap_or("{}")
                .to_string();
            if let (Some(call_id), Some(tool_name)) = (call_id, tool_name) {
                tool_calls.push(OpenAiCompatToolCall {
                    call_id: call_id.to_string(),
                    tool_name: tool_name.to_string(),
                    arguments_json,
                });
            }
        }
    }
    if content_chunks.is_empty() && tool_calls.is_empty() {
        let detail = match value
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
        {
            Some("length") => "chat_finish_reason:length",
            _ => "non_stream_chat_completion_empty",
        };
        return Err(OpenAiCompatError::UpstreamFailed {
            kind: UpstreamFailureKind::Other,
            detail: detail.into(),
        });
    }
    let usage = value
        .get("usage")
        .filter(|v| v.is_object())
        .map(parse_chat_usage)
        .unwrap_or_default();
    Ok(OpenAiCompatTurnResult {
        content_chunks,
        tool_calls,
        tool_thought_signatures: BTreeMap::new(),
        usage,
    })
}

#[cfg(test)]
fn parse_sse_turn_result(body: &str) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
    let mut accumulator = SseTurnAccumulator::default();
    for line in body.lines() {
        accumulator.feed_line(line, &mut |_| {})?;
    }
    accumulator.finish()
}

/// Wire detail for upstream provider HTTP 401 (`agent.status` / `error`).
pub const PROVIDER_UNAUTHORIZED_DETAIL: &str = "provider_unauthorized";

/// Wire detail for upstream provider failures other than 401 (5xx, transport, bad stream).
pub const PROVIDER_UPSTREAM_FAILED_DETAIL: &str = "provider_upstream_failed";

#[cfg(test)]
mod tests {
    use super::*;

    fn config(model: &str) -> OpenAiCompatConfig {
        OpenAiCompatConfig::new("https://api.example.test/v1", model)
    }

    #[test]
    fn body_without_tools_omits_tools_and_tool_choice() {
        let body = chat_completion_body(&config("m"), &[], &ToolOffer::None);
        assert!(body.get("tools").is_none());
        assert!(body.get("tool_choice").is_none());
        assert_eq!(body["model"], "m");
        assert_eq!(body["stream"], true);
    }

    #[test]
    fn body_with_offered_tools_uses_auto_choice() {
        let tools = json!([{ "type": "function" }]);
        let body = chat_completion_body(&config("m"), &[], &ToolOffer::Auto(tools.clone()));
        assert_eq!(body["tools"], tools);
        assert_eq!(body["tool_choice"], "auto");
    }

    #[test]
    fn body_with_withheld_tools_keeps_definitions_but_forbids_calls() {
        let tools = json!([{ "type": "function" }]);
        let body = chat_completion_body(&config("m"), &[], &ToolOffer::Withheld(tools.clone()));
        assert_eq!(
            body["tools"], tools,
            "history with tool_calls needs the definitions"
        );
        assert_eq!(body["tool_choice"], "none");
    }

    #[test]
    fn body_with_required_tool_forces_that_function() {
        let tools = json!([{ "type": "function", "function": { "name": "apply_ops" } }]);
        let offer = ToolOffer::Required {
            tools: tools.clone(),
            function: "apply_ops".into(),
        };
        let body = chat_completion_body(&config("m"), &[], &offer);
        assert_eq!(body["tools"], tools);
        assert_eq!(body["tool_choice"], "required");
    }

    #[test]
    fn body_without_reasoning_effort_omits_the_field() {
        let tools = json!([{ "type": "function" }]);
        let body = chat_completion_body(&config("m"), &[], &ToolOffer::Auto(tools));
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn body_with_reasoning_effort_sends_it_alongside_tools() {
        let tools = json!([{ "type": "function" }]);
        let config =
            config("gpt-6-luna").with_reasoning_effort(ReasoningEffort::new("none").expect("set"));
        let body = chat_completion_body(&config, &[], &ToolOffer::Auto(tools.clone()));
        assert_eq!(body["reasoning_effort"], "none");
        assert_eq!(body["tools"], tools);
    }

    #[test]
    fn reasoning_effort_trims_and_rejects_blank() {
        assert_eq!(ReasoningEffort::new("  low ").expect("set").as_str(), "low");
        assert!(ReasoningEffort::new("").is_none());
        assert!(ReasoningEffort::new("  \t ").is_none());
    }

    fn user_with_images(text: &str, inline: bool, data_url: Option<&str>) -> ChatCompletionMessage {
        let mut message = ChatCompletionMessage::system_user("user", text);
        message.images = vec![ChatImage {
            id: "att_01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
            mime: "image/png".into(),
            inline,
            data_url: data_url.map(std::sync::Arc::from),
        }];
        message
    }

    #[test]
    fn wire_without_images_keeps_plain_string_content() {
        let messages = [ChatCompletionMessage::system_user("user", "hi")];
        assert_eq!(
            chat_completion_messages_wire(&messages).to_string(),
            r#"[{"content":"hi","role":"user"}]"#
        );
        assert_eq!(
            responses_input_wire(&messages).to_string(),
            r#"[{"content":"hi","role":"user"}]"#
        );
    }

    fn older_with_images(text: &str, n: usize) -> ChatCompletionMessage {
        let mut message = ChatCompletionMessage::system_user("user", text);
        message.images = (0..n)
            .map(|i| ChatImage {
                id: format!("att_{i}"),
                mime: "image/png".into(),
                inline: false,
                data_url: None,
            })
            .collect();
        message
    }

    #[test]
    fn older_user_messages_with_images_become_space_joined_markers_on_both_wires() {
        let messages = [
            older_with_images("", 1),
            older_with_images("", 3),
            older_with_images("look", 2),
            ChatCompletionMessage::system_user("user", "plain"),
        ];
        let expected = json!([
            { "role": "user", "content": "[image]" },
            { "role": "user", "content": "[image] [image] [image]" },
            { "role": "user", "content": "look [image] [image]" },
            { "role": "user", "content": "plain" },
        ]);
        assert_eq!(chat_completion_messages_wire(&messages), expected);
        assert_eq!(responses_input_wire(&messages), expected);
    }

    #[test]
    fn chat_wire_last_user_with_images_is_text_then_image_url_parts() {
        let messages = [
            user_with_images("look", true, Some("data:image/png;base64,AAA=")),
            user_with_images("", true, Some("data:image/png;base64,BBB=")),
            user_with_images("gone", true, None),
        ];
        assert_eq!(
            chat_completion_messages_wire(&messages),
            json!([
                { "role": "user", "content": [
                    { "type": "text", "text": "look" },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAA=" } },
                ] },
                { "role": "user", "content": [
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,BBB=" } },
                ] },
                { "role": "user", "content": "gone" },
            ])
        );
    }

    #[test]
    fn responses_wire_last_user_with_images_uses_input_image() {
        let messages = [
            older_with_images("", 1),
            user_with_images("look", true, Some("data:image/png;base64,AAA=")),
        ];
        assert_eq!(
            responses_input_wire(&messages),
            json!([
                { "role": "user", "content": "[image]" },
                { "role": "user", "content": [
                    { "type": "input_text", "text": "look" },
                    { "type": "input_image", "image_url": "data:image/png;base64,AAA=" },
                ] },
            ])
        );
    }

    #[test]
    fn wire_messages_preserve_order() {
        let messages = vec![
            ChatCompletionMessage::system_user("system", "skill"),
            ChatCompletionMessage::system_user("user", "hi"),
        ];
        let wire = chat_completion_messages_wire(&messages);
        let array = wire.as_array().expect("array");
        assert_eq!(array.len(), 2);
        assert_eq!(array[0]["role"], "system");
        assert_eq!(array[1]["content"], "hi");
    }

    #[test]
    fn wire_merges_leading_system_messages_and_emits_trailing_system_hints_at_tail() {
        let messages = vec![
            ChatCompletionMessage::system_user("system", "identity"),
            ChatCompletionMessage::system_user("system", "current date"),
            ChatCompletionMessage::system_user("system", "tool instructions"),
            ChatCompletionMessage::system_user("user", "hello"),
            ChatCompletionMessage::system_user("assistant", "thinking"),
            ChatCompletionMessage::system_user("system", "budget exhausted"),
        ];
        let expected = json!([
            {
                "role": "system",
                "content": "identity\n\ncurrent date\n\ntool instructions"
            },
            {
                "role": "user",
                "content": "hello"
            },
            {
                "role": "assistant",
                "content": "thinking"
            },
            {
                "role": "user",
                "content": "budget exhausted"
            }
        ]);
        assert_eq!(chat_completion_messages_wire(&messages), expected);
        assert_eq!(responses_input_wire(&messages), expected);
    }

    #[test]
    fn parse_sse_captures_token_usage_across_chat_completions_and_responses() {
        let chat_sse = format!(
            "{}data: {}\n\ndata: [DONE]\n\n",
            content_line("hi"),
            json!({
                "choices": [],
                "usage": {
                    "prompt_tokens": 1024,
                    "prompt_tokens_details": { "cached_tokens": 896 },
                    "completion_tokens": 32,
                    "completion_tokens_details": { "reasoning_tokens": 12 },
                    "total_tokens": 1056
                }
            })
        );
        let chat_res = parse_sse_turn_result(&chat_sse).expect("chat sse");
        assert_eq!(
            chat_res.usage,
            LlmTokenUsage {
                prompt_tokens: Some(1024),
                cached_prompt_tokens: Some(896),
                cache_write_tokens: None,
                completion_tokens: Some(32),
                reasoning_tokens: Some(12),
                total_tokens: Some(1056),
            }
        );

        let resp_sse = [
            responses_event(
                json!({ "type": "response.output_text.delta", "output_index": 0, "delta": "ok" }),
            ),
            responses_event(json!({
                "type": "response.completed",
                "response": {
                    "usage": {
                        "input_tokens": 2048,
                        "input_tokens_details": { "cached_tokens": 1536 },
                        "output_tokens": 64,
                        "output_tokens_details": { "reasoning_tokens": 24 },
                        "total_tokens": 2112
                    }
                }
            })),
        ]
        .concat();
        let (resp_res, _) = parse_responses_sse(&resp_sse);
        let resp_res = resp_res.expect("responses sse");
        assert_eq!(
            resp_res.usage,
            LlmTokenUsage {
                prompt_tokens: Some(2048),
                cached_prompt_tokens: Some(1536),
                cache_write_tokens: None,
                completion_tokens: Some(64),
                reasoning_tokens: Some(24),
                total_tokens: Some(2112),
            }
        );
    }

    #[test]
    fn wire_tool_result_message() {
        let messages = vec![ChatCompletionMessage::tool_result(
            "call-1",
            r#"{"ok":true}"#,
        )];
        let wire = chat_completion_messages_wire(&messages);
        let array = wire.as_array().expect("array");
        assert_eq!(array[0]["role"], "tool");
        assert_eq!(array[0]["tool_call_id"], "call-1");
    }

    #[test]
    fn parse_sse_tool_call_delta() {
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_mem_1",
                            "function": { "name": "memory_write", "arguments": "{\"content\":\"" }
                        }]
                    }
                }]
            }),
            json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "function": { "arguments": "Nicolas\"}" }
                        }]
                    }
                }]
            })
        );
        let result = parse_sse_turn_result(&sse).expect("parse");
        assert!(result.content_chunks.is_empty());
        assert_eq!(result.tool_calls.len(), 1);
        let tool = &result.tool_calls[0];
        assert_eq!(tool.tool_name, "memory_write");
        assert_eq!(tool.call_id, "call_mem_1");
        assert_eq!(tool.arguments_json, "{\"content\":\"Nicolas\"}");
    }

    #[test]
    fn parse_sse_multi_tool_call_indices() {
        let sse = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": "call_a",
                                "function": { "name": "send_to_agent", "arguments": "{\"a\":1}" }
                            },
                            {
                                "index": 1,
                                "id": "call_b",
                                "function": { "name": "send_to_agent", "arguments": "{\"b\":2}" }
                            }
                        ]
                    }
                }]
            })
        );
        let result = parse_sse_turn_result(&sse).expect("parse");
        assert_eq!(result.tool_calls.len(), 2);
        assert_eq!(result.tool_calls[0].call_id, "call_a");
        assert_eq!(result.tool_calls[1].call_id, "call_b");
    }

    #[test]
    fn read_sse_turn_keepalive_before_data_lines_is_streamed() {
        let body = b": keepalive\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
        let mut streamed = String::new();
        let result = read_sse_turn(body.as_ref(), WireApi::ChatCompletions, &mut |delta| {
            streamed.push_str(delta)
        })
        .expect("sse after keepalive");
        assert_eq!(streamed, "hi");
        assert_eq!(result.content_chunks.concat(), "hi");
    }

    fn upstream_detail(err: OpenAiCompatError) -> (UpstreamFailureKind, String) {
        let OpenAiCompatError::UpstreamFailed { kind, detail } = err;
        (kind, detail)
    }

    #[test]
    fn a_stream_still_trickling_past_its_deadline_fails_as_unreachable() {
        let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n";
        let body = chunk.repeat(64);
        let mut reads = 0;
        let reader = DeadlineRead::new(body.as_bytes(), move || {
            reads += 1;
            reads > 2
        });
        let mut streamed = String::new();
        let err = read_sse_turn(
            BufReader::with_capacity(chunk.len(), reader),
            WireApi::ChatCompletions,
            &mut |piece| streamed.push_str(piece),
        )
        .expect_err("deadline");
        assert_eq!(
            upstream_detail(err),
            (
                UpstreamFailureKind::Unreachable,
                "upstream_stream_deadline".to_string()
            )
        );
        assert!(!streamed.is_empty(), "what arrived in time was streamed");
    }

    #[test]
    fn a_stream_within_its_deadline_reads_to_the_end() {
        let body = b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
        let reader = DeadlineRead::new(body.as_ref(), || false);
        let result = read_sse_turn(
            BufReader::new(reader),
            WireApi::ChatCompletions,
            &mut |_| {},
        )
        .expect("in time");
        assert_eq!(result.content_chunks.concat(), "hi");
    }

    #[test]
    fn an_sse_line_beyond_the_cap_is_upstream_failed() {
        let mut body = b"data: ".to_vec();
        body.resize(SSE_LINE_MAX_BYTES + 16, b'x');
        let err = read_sse_turn(body.as_slice(), WireApi::ChatCompletions, &mut |_| {})
            .expect_err("line cap");
        assert_eq!(upstream_detail(err).1, "upstream_line_too_long");
    }

    #[test]
    fn a_non_sse_body_beyond_the_cap_is_upstream_failed() {
        let line = format!("{}\n", "y".repeat(1023));
        let body = line.repeat(NON_SSE_BODY_MAX_BYTES / line.len() + 2);
        let err = read_sse_turn(body.as_bytes(), WireApi::ChatCompletions, &mut |_| {})
            .expect_err("body cap");
        assert_eq!(upstream_detail(err).1, "upstream_body_too_large");
    }

    #[test]
    fn an_error_body_is_read_only_up_to_its_cap() {
        let body = "e".repeat(ERROR_BODY_MAX_BYTES * 8);
        let read = read_error_body(body.as_bytes());
        assert_eq!(read.len(), ERROR_BODY_MAX_BYTES);
        assert_eq!(read_error_body("bad gateway".as_bytes()), "bad gateway");
    }

    #[test]
    fn read_sse_turn_empty_body_is_upstream_failed() {
        let err =
            read_sse_turn("".as_bytes(), WireApi::ChatCompletions, &mut |_| {}).expect_err("empty");
        assert!(matches!(
            err,
            OpenAiCompatError::UpstreamFailed { detail, .. }
                if detail == "upstream_empty_body"
        ));
    }

    #[test]
    fn read_sse_turn_html_body_is_upstream_failed() {
        let err = read_sse_turn(
            b"<html><body>error</body></html>".as_ref(),
            WireApi::ChatCompletions,
            &mut |_| {},
        )
        .expect_err("html");
        assert!(matches!(
            err,
            OpenAiCompatError::UpstreamFailed { detail, .. }
                if detail == "upstream_html_body"
        ));
    }

    #[test]
    fn read_sse_turn_json_array_body_is_upstream_failed() {
        let err = read_sse_turn(b"[1,2,3]".as_ref(), WireApi::ChatCompletions, &mut |_| {})
            .expect_err("array");
        assert!(matches!(
            err,
            OpenAiCompatError::UpstreamFailed { detail, .. }
                if detail == "upstream_json_array_body"
        ));
    }

    #[test]
    fn non_stream_chat_completion_json_is_parsed() {
        let body = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "hello from json"
                }
            }]
        })
        .to_string();
        let mut pieces = Vec::new();
        let result = read_sse_turn(body.as_bytes(), WireApi::ChatCompletions, &mut |piece| {
            pieces.push(piece.to_string())
        })
        .expect("parse");
        assert_eq!(pieces, vec!["hello from json".to_string()]);
        assert_eq!(result.content_chunks, vec!["hello from json".to_string()]);
        assert!(result.tool_calls.is_empty());
    }

    #[test]
    fn non_stream_empty_chat_completion_is_upstream_failed() {
        let body = json!({ "choices": [{ "message": { "role": "assistant", "content": "" } }] })
            .to_string();
        let err = read_sse_turn(body.as_bytes(), WireApi::ChatCompletions, &mut |_| {})
            .expect_err("empty");
        assert!(matches!(
            err,
            OpenAiCompatError::UpstreamFailed {
                kind: UpstreamFailureKind::Other,
                detail,
            } if detail.contains("non_stream_chat_completion_empty")
        ));
    }

    #[test]
    fn parse_sse_done_only_yields_empty_completion() {
        let result = parse_sse_turn_result("data: [DONE]\n\n").expect("parse");
        assert!(result.content_chunks.is_empty());
        assert!(result.tool_calls.is_empty());
    }

    #[test]
    fn parse_sse_whitespace_only_yields_empty_completion() {
        let result = parse_sse_turn_result("\n\n  \ndata:\n\ndata: [DONE]\n\n").expect("parse");
        assert!(result.content_chunks.is_empty());
        assert!(result.tool_calls.is_empty());
    }

    /// Reader that hands out one byte per `read`, like a slow chunked HTTP body.
    struct OneByteAtATime {
        bytes: Vec<u8>,
        pos: usize,
    }

    impl std::io::Read for OneByteAtATime {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match (self.bytes.get(self.pos), buf.first_mut()) {
                (Some(byte), Some(slot)) => {
                    *slot = *byte;
                    self.pos += 1;
                    Ok(1)
                }
                _ => Ok(0),
            }
        }
    }

    fn content_line(text: &str) -> String {
        format!(
            "data: {}\n\n",
            json!({ "choices": [{ "delta": { "content": text } }] })
        )
    }

    fn stream_one_byte_at_a_time(
        body: &str,
    ) -> (
        Result<OpenAiCompatTurnResult, OpenAiCompatError>,
        Vec<String>,
    ) {
        let reader = std::io::BufReader::with_capacity(
            1,
            OneByteAtATime {
                bytes: body.as_bytes().to_vec(),
                pos: 0,
            },
        );
        let mut seen = Vec::new();
        let result = read_sse_turn(reader, WireApi::ChatCompletions, &mut |piece: &str| {
            seen.push(piece.to_string())
        });
        (result, seen)
    }

    #[test]
    fn byte_by_byte_stream_equals_whole_body_parse_and_reports_content_in_order() {
        let body = format!(
            "{}{}{}data: [DONE]\n\n",
            content_line("Hél"),
            content_line("lo 🌟"),
            content_line(" world")
        );
        let (streamed, seen) = stream_one_byte_at_a_time(&body);
        let whole = parse_sse_turn_result(&body).expect("whole parse");
        assert_eq!(streamed.expect("streamed parse"), whole);
        assert_eq!(seen, vec!["Hél", "lo 🌟", " world"]);
    }

    #[test]
    fn stream_accepts_crlf_and_data_without_space() {
        let body = "data:{\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\r\n\r\ndata: [DONE]\r\n";
        let (streamed, seen) = stream_one_byte_at_a_time(body);
        assert_eq!(streamed.expect("parse").content_chunks, vec!["a", "b"]);
        assert_eq!(seen, vec!["a", "b"]);
    }

    #[test]
    fn tool_call_fragments_never_reach_on_content() {
        let body = format!(
            "data: {}\n\n{}data: [DONE]\n\n",
            json!({ "choices": [{ "delta": { "tool_calls": [{
                "index": 0, "id": "call_1",
                "function": { "name": "memory_write", "arguments": "{\"content\":\"x\"}" }
            }] } }] }),
            content_line("visible")
        );
        let (streamed, seen) = stream_one_byte_at_a_time(&body);
        assert_eq!(seen, vec!["visible"]);
        assert_eq!(streamed.expect("parse").tool_calls.len(), 1);
    }

    #[test]
    fn malformed_line_mid_stream_fails_after_earlier_content_was_reported() {
        let body = format!("{}data: {{not json\n\n", content_line("early"));
        let (streamed, seen) = stream_one_byte_at_a_time(&body);
        assert!(matches!(
            streamed,
            Err(OpenAiCompatError::UpstreamFailed { .. })
        ));
        assert_eq!(seen, vec!["early"]);
    }

    #[test]
    fn invalid_sse_line_error_carries_raw_line_not_serde_text() {
        let bad_line = "data: {not-json";
        let mut acc = SseTurnAccumulator::default();
        let err = acc.feed_line(bad_line, &mut |_| {}).unwrap_err();
        let OpenAiCompatError::UpstreamFailed { detail, .. } = err;
        assert_eq!(detail, bad_line);
        assert!(!detail.contains("expected"));
    }

    #[test]
    fn parse_sse_skips_comment_keep_alive_between_content_chunks() {
        let sse = format!(
            "{}: keep-alive\n\n{}:OPENROUTER PROCESSING\n\ndata: [DONE]\n\n",
            content_line("first"),
            content_line("second")
        );
        let result = parse_sse_turn_result(&sse).expect("parse");
        assert_eq!(result.content_chunks, vec!["first", "second"]);
    }

    #[test]
    fn parse_sse_skips_event_and_bare_non_data_lines() {
        let with_event = format!("{}event: message\n\ndata: [DONE]\n\n", content_line("only"));
        let result = parse_sse_turn_result(&with_event).expect("parse with event");
        assert_eq!(result.content_chunks, vec!["only"]);

        let with_bare = format!("{}hello\n\ndata: [DONE]\n\n", content_line("chunk"));
        let result = parse_sse_turn_result(&with_bare).expect("parse with bare line");
        assert_eq!(result.content_chunks, vec!["chunk"]);
    }

    #[test]
    fn parse_sse_data_prefix_payload_starting_with_colon_fails() {
        let bad_line = "data: :not-json";
        let mut acc = SseTurnAccumulator::default();
        let err = acc.feed_line(bad_line, &mut |_| {}).unwrap_err();
        let OpenAiCompatError::UpstreamFailed { detail, .. } = err;
        assert_eq!(detail, bad_line);
    }

    #[test]
    fn parse_sse_uppercase_data_prefix_is_skipped_not_parsed() {
        let sse = format!(
            "{}DATA: {{\"choices\":[{{\"delta\":{{\"content\":\"nope\"}}}}]}}\n\ndata: [DONE]\n\n",
            content_line("yes")
        );
        let result = parse_sse_turn_result(&sse).expect("parse");
        assert_eq!(result.content_chunks, vec!["yes"]);
    }

    fn responses_config() -> OpenAiCompatConfig {
        config("gpt-6.1-sol").with_wire_api(WireApi::Responses)
    }

    fn chat_tools() -> Value {
        json!([{
            "type": "function",
            "function": {
                "name": "memory_write",
                "description": "Save a fact",
                "parameters": { "type": "object", "properties": {} }
            }
        }])
    }

    fn one_tool_call(call_id: &str, name: &str, args: &str) -> OpenAiCompatToolCall {
        OpenAiCompatToolCall {
            call_id: call_id.into(),
            tool_name: name.into(),
            arguments_json: args.into(),
        }
    }

    #[test]
    fn wire_api_parses_known_values_case_insensitively() {
        assert_eq!(WireApi::parse(" Responses "), Some(WireApi::Responses));
        assert_eq!(WireApi::parse(" Gemini "), Some(WireApi::Gemini));
        assert_eq!(
            WireApi::parse("chat_completions"),
            Some(WireApi::ChatCompletions)
        );
        assert_eq!(WireApi::parse("bogus"), None);
        assert_eq!(WireApi::default(), WireApi::ChatCompletions);
    }

    #[test]
    fn endpoint_url_follows_wire_api() {
        assert_eq!(
            endpoint_url("https://x.test/v1/", WireApi::ChatCompletions),
            "https://x.test/v1/chat/completions"
        );
        assert_eq!(
            endpoint_url("https://x.test/v1", WireApi::Responses),
            "https://x.test/v1/responses"
        );
        assert_eq!(
            endpoint_url(
                "https://generativelanguage.googleapis.com/v1beta/",
                WireApi::Gemini
            ),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        let prefixed = OpenAiCompatConfig::new(
            "https://generativelanguage.googleapis.com/v1beta",
            "models/gemini-3-pro-preview",
        )
        .with_wire_api(WireApi::Gemini);
        assert_eq!(
            endpoint_url_for_config(&prefixed),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro-preview:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn request_headers_use_x_goog_api_key_for_gemini_and_bearer_otherwise() {
        let gemini_headers = request_headers("gem-key", WireApi::Gemini).expect("gemini headers");
        assert_eq!(
            gemini_headers
                .get("x-goog-api-key")
                .and_then(|v| v.to_str().ok()),
            Some("gem-key")
        );
        assert!(gemini_headers.get(AUTHORIZATION).is_none());

        let chat_headers =
            request_headers("chat-key", WireApi::ChatCompletions).expect("chat headers");
        assert_eq!(
            chat_headers
                .get(AUTHORIZATION)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer chat-key")
        );
        assert!(chat_headers.get("x-goog-api-key").is_none());
    }

    #[test]
    fn chat_completions_body_is_unchanged_by_request_body_dispatch() {
        let body = request_body(&config("m"), &[], &ToolOffer::Auto(chat_tools()));
        assert_eq!(
            body,
            chat_completion_body(&config("m"), &[], &ToolOffer::Auto(chat_tools()))
        );
        assert!(body.get("messages").is_some());
    }

    #[test]
    fn responses_body_flattens_tools_and_nests_reasoning_effort() {
        let config =
            responses_config().with_reasoning_effort(ReasoningEffort::new("medium").expect("set"));
        let body = request_body(&config, &[], &ToolOffer::Auto(chat_tools()));
        assert_eq!(body["model"], "gpt-6.1-sol");
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["reasoning"]["effort"], "medium");
        assert!(body.get("reasoning_effort").is_none());
        assert!(body.get("messages").is_none());
        assert_eq!(body["tool_choice"], "auto");
        let tool = &body["tools"][0];
        assert_eq!(tool["type"], "function");
        assert_eq!(tool["name"], "memory_write");
        assert_eq!(tool["description"], "Save a fact");
        assert_eq!(tool["parameters"]["type"], "object");
        assert!(tool.get("function").is_none());
    }

    #[test]
    fn responses_body_withheld_tools_and_no_effort() {
        let body = request_body(&responses_config(), &[], &ToolOffer::Withheld(chat_tools()));
        assert_eq!(body["tool_choice"], "none");
        assert_eq!(body["tools"][0]["name"], "memory_write");
        assert!(body.get("reasoning").is_none());

        let body = request_body(&responses_config(), &[], &ToolOffer::None);
        assert!(body.get("tools").is_none());
        assert!(body.get("tool_choice").is_none());
    }

    #[test]
    fn responses_body_required_tool_uses_flat_tool_choice() {
        let offer = ToolOffer::Required {
            tools: chat_tools(),
            function: "memory_write".into(),
        };
        let body = request_body(&responses_config(), &[], &offer);
        assert_eq!(body["tools"][0]["name"], "memory_write");
        assert_eq!(
            body["tool_choice"],
            json!({ "type": "function", "name": "memory_write" })
        );
    }

    #[test]
    fn responses_input_maps_messages_tool_calls_and_outputs() {
        let messages = vec![
            ChatCompletionMessage::system_user("system", "skill"),
            ChatCompletionMessage::system_user("user", "hi"),
            ChatCompletionMessage::assistant_with_tool_calls(
                "thinking aloud",
                vec![one_tool_call(
                    "call_1",
                    "memory_write",
                    "{\"content\":\"x\"}",
                )],
            ),
            ChatCompletionMessage::tool_result("call_1", r#"{"ok":true}"#),
            ChatCompletionMessage::system_user("assistant", "done"),
        ];
        let body = request_body(&responses_config(), &messages, &ToolOffer::None);
        let input = body["input"].as_array().expect("input array");
        assert_eq!(input.len(), 6);
        assert_eq!(input[0], json!({ "role": "system", "content": "skill" }));
        assert_eq!(input[1], json!({ "role": "user", "content": "hi" }));
        assert_eq!(
            input[2],
            json!({ "role": "assistant", "content": "thinking aloud" })
        );
        assert_eq!(
            input[3],
            json!({
                "type": "function_call",
                "call_id": "call_1",
                "name": "memory_write",
                "arguments": "{\"content\":\"x\"}",
            })
        );
        assert_eq!(
            input[4],
            json!({ "type": "function_call_output", "call_id": "call_1", "output": "{\"ok\":true}" })
        );
        assert_eq!(input[5], json!({ "role": "assistant", "content": "done" }));
    }

    #[test]
    fn responses_input_skips_empty_assistant_text_before_tool_calls() {
        let messages = vec![ChatCompletionMessage::assistant_with_tool_calls(
            "",
            vec![one_tool_call("call_1", "t", "{}")],
        )];
        let body = request_body(&responses_config(), &messages, &ToolOffer::None);
        let input = body["input"].as_array().expect("input array");
        assert_eq!(input.len(), 1);
        assert_eq!(input[0]["type"], "function_call");
    }

    fn responses_event(value: Value) -> String {
        format!(
            "event: {}\ndata: {}\n\n",
            value["type"].as_str().unwrap_or(""),
            value
        )
    }

    fn parse_responses_sse(
        body: &str,
    ) -> (
        Result<OpenAiCompatTurnResult, OpenAiCompatError>,
        Vec<String>,
    ) {
        let mut seen = Vec::new();
        let result = read_sse_turn(body.as_bytes(), WireApi::Responses, &mut |piece: &str| {
            seen.push(piece.to_string())
        });
        (result, seen)
    }

    #[test]
    fn responses_sse_streams_text_deltas() {
        let body = [
            responses_event(json!({ "type": "response.created", "response": {} })),
            responses_event(
                json!({ "type": "response.output_text.delta", "output_index": 1, "delta": "Hel" }),
            ),
            responses_event(
                json!({ "type": "response.output_text.delta", "output_index": 1, "delta": "lo" }),
            ),
            responses_event(
                json!({ "type": "response.output_text.done", "output_index": 1, "text": "Hello" }),
            ),
            responses_event(json!({ "type": "response.completed", "response": {} })),
        ]
        .concat();
        let (result, seen) = parse_responses_sse(&body);
        let result = result.expect("parse");
        assert_eq!(seen, vec!["Hel", "lo"]);
        assert_eq!(result.content_chunks, vec!["Hel", "lo"]);
        assert!(result.tool_calls.is_empty());
    }

    #[test]
    fn responses_sse_accumulates_function_calls_by_output_index() {
        let body = [
            responses_event(
                json!({ "type": "response.output_item.added", "output_index": 0,
                "item": { "type": "reasoning", "id": "rs_1" } }),
            ),
            responses_event(
                json!({ "type": "response.output_item.added", "output_index": 1,
                "item": { "type": "function_call", "id": "fc_1", "call_id": "call_a",
                          "name": "memory_write", "arguments": "" } }),
            ),
            responses_event(json!({ "type": "response.function_call_arguments.delta",
                "output_index": 1, "item_id": "fc_1", "delta": "{\"content\":" })),
            responses_event(json!({ "type": "response.function_call_arguments.delta",
                "output_index": 1, "item_id": "fc_1", "delta": "\"x\"}" })),
            responses_event(
                json!({ "type": "response.output_item.added", "output_index": 2,
                "item": { "type": "function_call", "id": "fc_2", "call_id": "call_b",
                          "name": "send_to_agent", "arguments": "" } }),
            ),
            responses_event(
                json!({ "type": "response.output_item.done", "output_index": 2,
                "item": { "type": "function_call", "id": "fc_2", "call_id": "call_b",
                          "name": "send_to_agent", "arguments": "{\"b\":2}" } }),
            ),
            responses_event(json!({ "type": "response.completed", "response": {} })),
        ]
        .concat();
        let (result, seen) = parse_responses_sse(&body);
        let result = result.expect("parse");
        assert!(
            seen.is_empty(),
            "function call arguments never reach on_content"
        );
        assert_eq!(
            result.tool_calls,
            vec![
                one_tool_call("call_a", "memory_write", "{\"content\":\"x\"}"),
                one_tool_call("call_b", "send_to_agent", "{\"b\":2}"),
            ]
        );
    }

    #[test]
    fn responses_sse_failed_and_error_events_fail_the_turn() {
        let failed = responses_event(json!({ "type": "response.failed",
            "response": { "error": { "code": "server_error", "message": "boom" } } }));
        match parse_responses_sse(&failed).0 {
            Err(OpenAiCompatError::UpstreamFailed { detail, .. }) => {
                assert!(detail.contains("boom"))
            }
            other => panic!("unexpected: {other:?}"),
        }

        let error = responses_event(
            json!({ "type": "error", "code": "rate_limit", "message": "slow down" }),
        );
        match parse_responses_sse(&error).0 {
            Err(OpenAiCompatError::UpstreamFailed { detail, .. }) => {
                assert!(detail.contains("slow down"))
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn responses_sse_ignores_chat_completion_shaped_chunks() {
        let (result, seen) = parse_responses_sse(&content_line("chat shaped"));
        assert!(seen.is_empty());
        assert!(result.expect("parse").content_chunks.is_empty());
    }

    #[test]
    fn read_sse_turn_cancellable_stops_immediately_when_cancelled_mid_stream() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct PanicAfterFirstLineRead {
            first_line: Vec<u8>,
            pos: usize,
        }

        impl std::io::Read for PanicAfterFirstLineRead {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.pos >= self.first_line.len() {
                    panic!("reader must not be polled after cancellation");
                }
                let n = (self.first_line.len() - self.pos).min(buf.len());
                buf[..n].copy_from_slice(&self.first_line[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_on_chunk = Arc::clone(&cancelled);
        let first_line = format!(
            "data: {}\n",
            json!({ "choices": [{ "delta": { "content": "first" } }] })
        )
        .into_bytes();
        let reader =
            std::io::BufReader::with_capacity(1, PanicAfterFirstLineRead { first_line, pos: 0 });
        let mut seen = Vec::new();
        let result = read_sse_turn_cancellable(
            reader,
            WireApi::ChatCompletions,
            &mut || cancelled.load(Ordering::SeqCst),
            &mut |piece: &str| {
                seen.push(piece.to_string());
                cancelled_on_chunk.store(true, Ordering::SeqCst);
            },
        )
        .expect("cancelled stream returns empty Ok");
        assert_eq!(seen, vec!["first"]);
        assert!(result.content_chunks.is_empty());
        assert!(result.tool_calls.is_empty());
    }

    fn gemini_config(model: &str) -> OpenAiCompatConfig {
        OpenAiCompatConfig::new("https://generativelanguage.googleapis.com/v1beta", model)
            .with_wire_api(WireApi::Gemini)
    }

    #[test]
    fn gemini_thinking_config_maps_gemini_4_gemini_3_and_gemini_2_5() {
        let g4_high = gemini_config("gemini-4-argon")
            .with_reasoning_effort(ReasoningEffort::new("high").expect("set"));
        let body = request_body(&g4_high, &[], &ToolOffer::None);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingLevel": "HIGH" })
        );

        let g4_none = gemini_config("gemini-4-argon")
            .with_reasoning_effort(ReasoningEffort::new("none").expect("set"));
        let body = request_body(&g4_none, &[], &ToolOffer::None);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingLevel": "LOW" }),
            "gemini-4-argon clamps none/minimal to LOW (rejects MINIMAL)"
        );

        let g3 = gemini_config("gemini-3.8-flash")
            .with_reasoning_effort(ReasoningEffort::new("high").expect("set"));
        let body = request_body(&g3, &[], &ToolOffer::None);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingLevel": "HIGH" })
        );

        let g3_none = gemini_config("models/gemini-3.8-flash")
            .with_reasoning_effort(ReasoningEffort::new("none").expect("set"));
        let body = request_body(&g3_none, &[], &ToolOffer::None);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingLevel": "MINIMAL" })
        );

        let g25_none = gemini_config("gemini-2.5-flash")
            .with_reasoning_effort(ReasoningEffort::new("none").expect("set"));
        let body = request_body(&g25_none, &[], &ToolOffer::None);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingBudget": 0 })
        );

        let g25_med = gemini_config("gemini-2.5-pro")
            .with_reasoning_effort(ReasoningEffort::new("medium").expect("set"));
        let body = request_body(&g25_med, &[], &ToolOffer::None);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingBudget": 8192 })
        );

        let numeric = gemini_config("gemini-3-pro-preview")
            .with_reasoning_effort(ReasoningEffort::new("4096").expect("set"));
        let body = request_body(&numeric, &[], &ToolOffer::None);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingBudget": 4096 })
        );

        let no_effort = gemini_config("gemini-2.5-pro");
        let body = request_body(&no_effort, &[], &ToolOffer::None);
        assert!(body.get("generationConfig").is_none());
    }

    #[test]
    fn gemini_body_maps_tool_offers_and_strips_unsupported_schema_keywords() {
        let tools = json!([{
            "type": "function",
            "function": {
                "name": "apply_memory_ops",
                "description": "Apply ops",
                "parameters": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "properties": {
                        "ops": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "additionalProperties": false
                            }
                        }
                    },
                    "additionalProperties": false
                }
            }
        }]);
        let cfg = gemini_config("gemini-2.5-pro");

        let auto_body = request_body(&cfg, &[], &ToolOffer::Auto(tools.clone()));
        assert_eq!(
            auto_body["toolConfig"]["functionCallingConfig"],
            json!({ "mode": "AUTO" })
        );
        let decl = &auto_body["tools"][0]["functionDeclarations"][0];
        assert_eq!(decl["name"], "apply_memory_ops");
        assert!(decl["parameters"].get("$schema").is_none());
        assert!(decl["parameters"].get("additionalProperties").is_none());
        assert!(
            decl["parameters"]["properties"]["ops"]["items"]
                .get("additionalProperties")
                .is_none()
        );

        let withheld_body = request_body(&cfg, &[], &ToolOffer::Withheld(tools.clone()));
        assert_eq!(
            withheld_body["toolConfig"]["functionCallingConfig"],
            json!({ "mode": "NONE" })
        );

        let req_body = request_body(
            &cfg,
            &[],
            &ToolOffer::Required {
                tools,
                function: "apply_memory_ops".into(),
            },
        );
        assert_eq!(
            req_body["toolConfig"]["functionCallingConfig"],
            json!({
                "mode": "ANY",
                "allowedFunctionNames": ["apply_memory_ops"]
            })
        );
    }

    #[test]
    fn gemini_schema_sanitizer_normalizes_mcp_const_unions_defs_and_formats() {
        let mcp_tools = json!([{
            "type": "function",
            "function": {
                "name": "browser_complex_tool",
                "description": "MCP tool with Zod/Pydantic JSON Schema constructs",
                "parameters": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "object",
                    "additionalProperties": false,
                    "$defs": {
                        "FieldItem": {
                            "type": "object",
                            "properties": {
                                "kind": { "const": "textbox" },
                                "value": { "type": ["string", "null"], "default": null }
                            },
                            "required": ["kind", "missing_prop"],
                            "additionalProperties": false
                        }
                    },
                    "properties": {
                        "mode": {
                            "type": "string",
                            "const": "strict",
                            "default": "strict"
                        },
                        "image_type": {
                            "description": "Screenshot format",
                            "anyOf": [
                                { "type": "string", "const": "png" },
                                { "type": "string", "const": "jpeg" }
                            ]
                        },
                        "optional_query": {
                            "description": "Optional search query",
                            "anyOf": [
                                { "type": "string", "format": "uri" },
                                { "type": "null" }
                            ],
                            "default": null
                        },
                        "priority": {
                            "type": "integer",
                            "enum": [1, 2, 3],
                            "exclusiveMinimum": 0
                        },
                        "tags": {
                            "type": "array"
                        },
                        "field": {
                            "$ref": "#/$defs/FieldItem",
                            "description": "Form field"
                        },
                        "const": {
                            "type": "string",
                            "description": "Property literally named const"
                        }
                    },
                    "required": ["mode", "non_existent"]
                }
            }
        }]);

        let body = request_body(
            &gemini_config("gemini-3.8-flash"),
            &[],
            &ToolOffer::Auto(mcp_tools),
        );
        let params = &body["tools"][0]["functionDeclarations"][0]["parameters"];

        // Root unsupported keywords stripped
        assert!(params.get("$schema").is_none());
        assert!(params.get("additionalProperties").is_none());
        assert!(params.get("$defs").is_none());
        assert_eq!(params["required"], json!(["mode"]));

        // `const` converted to single-element string `enum`
        assert_eq!(
            params["properties"]["mode"],
            json!({
                "type": "string",
                "enum": ["strict"]
            })
        );

        // `anyOf` of string `const` literals collapsed into string `enum`
        assert_eq!(
            params["properties"]["image_type"],
            json!({
                "type": "string",
                "description": "Screenshot format",
                "enum": ["png", "jpeg"]
            })
        );

        // `anyOf` with `{"type": "null"}` unwrapped to `nullable: true` and unsupported `format: "uri"` stripped
        assert_eq!(
            params["properties"]["optional_query"],
            json!({
                "type": "string",
                "description": "Optional search query",
                "nullable": true
            })
        );

        // Integer `enum` values stringified and `exclusiveMinimum` stripped
        assert_eq!(
            params["properties"]["priority"],
            json!({
                "type": "integer",
                "enum": ["1", "2", "3"]
            })
        );

        // Array without `items` gets default `items: {"type": "string"}`
        assert_eq!(
            params["properties"]["tags"],
            json!({
                "type": "array",
                "items": { "type": "string" }
            })
        );

        // `$ref` inlined from `$defs`, nested `const` and array `type: ["string", "null"]` normalized
        assert_eq!(
            params["properties"]["field"],
            json!({
                "type": "object",
                "description": "Form field",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["textbox"]
                    },
                    "value": {
                        "type": "string",
                        "nullable": true
                    }
                },
                "required": ["kind"]
            })
        );

        // Property literally named `const` is preserved in `properties`
        assert_eq!(
            params["properties"]["const"],
            json!({
                "type": "string",
                "description": "Property literally named const"
            })
        );
    }

    #[test]
    fn gemini_contents_groups_tool_responses_and_preserves_thought_signatures_and_images() {
        let mut sigs = BTreeMap::new();
        sigs.insert("gemini_call_0".to_string(), "sig_0".to_string());
        sigs.insert("call_explicit".to_string(), "sig_1".to_string());
        let messages = vec![
            ChatCompletionMessage::system_user("system", "sys1"),
            ChatCompletionMessage::system_user("system", "sys2"),
            older_with_images("earlier", 1),
            user_with_images("look", true, Some("data:image/png;base64,AAA=")),
            ChatCompletionMessage::assistant_with_tool_calls(
                "checking",
                vec![
                    one_tool_call("gemini_call_0", "tool_a", "{\"x\":1}"),
                    one_tool_call("call_explicit", "tool_b", "{\"y\":2}"),
                ],
            )
            .with_tool_thought_signatures(sigs),
            ChatCompletionMessage::tool_result("gemini_call_0", r#"{"ok":true}"#),
            ChatCompletionMessage::tool_result("call_explicit", "plain text output"),
            ChatCompletionMessage::system_user("assistant", "done"),
        ];
        let body = request_body(
            &gemini_config("gemini-2.5-pro"),
            &messages,
            &ToolOffer::None,
        );
        assert_eq!(
            body["systemInstruction"],
            json!({ "parts": [{ "text": "sys1\n\nsys2" }] })
        );
        let contents = body["contents"].as_array().expect("contents");
        // Two consecutive user messages at start merge into one user content item
        assert_eq!(contents.len(), 4);
        assert_eq!(
            contents[0],
            json!({
                "role": "user",
                "parts": [
                    { "text": "earlier [image]" },
                    { "text": "look" },
                    { "inlineData": { "mimeType": "image/png", "data": "AAA=" } }
                ]
            })
        );
        assert_eq!(
            contents[1],
            json!({
                "role": "model",
                "parts": [
                    { "text": "checking" },
                    {
                        "functionCall": { "name": "tool_a", "args": { "x": 1 } },
                        "thoughtSignature": "sig_0"
                    },
                    {
                        "functionCall": { "id": "call_explicit", "name": "tool_b", "args": { "y": 2 } },
                        "thoughtSignature": "sig_1"
                    }
                ]
            })
        );
        assert_eq!(
            contents[2],
            json!({
                "role": "user",
                "parts": [
                    {
                        "functionResponse": {
                            "name": "tool_a",
                            "response": { "ok": true }
                        }
                    },
                    {
                        "functionResponse": {
                            "id": "call_explicit",
                            "name": "tool_b",
                            "response": { "result": "plain text output" }
                        }
                    }
                ]
            })
        );
        assert_eq!(
            contents[3],
            json!({ "role": "model", "parts": [{ "text": "done" }] })
        );
    }

    #[test]
    fn non_stream_gemini_response_json_is_parsed() {
        let body = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "text": "hidden thought", "thought": true },
                        { "text": "hello from gemini json" }
                    ]
                }
            }]
        })
        .to_string();
        let mut pieces = Vec::new();
        let result = read_sse_turn(body.as_bytes(), WireApi::Gemini, &mut |piece| {
            pieces.push(piece.to_string())
        })
        .expect("parse gemini json");
        assert_eq!(pieces, vec!["hello from gemini json".to_string()]);
        assert_eq!(
            result.content_chunks,
            vec!["hello from gemini json".to_string()]
        );
        assert!(result.tool_calls.is_empty());
    }

    #[test]
    fn usage_metrics_read_write_cache_read_and_cache_write_are_computed() {
        let chat_usage = parse_chat_usage(&json!({
            "prompt_tokens": 1000,
            "prompt_tokens_details": {
                "cached_tokens": 700,
                "cache_write_tokens": 100
            },
            "completion_tokens": 150,
            "completion_tokens_details": {
                "reasoning_tokens": 50
            },
            "total_tokens": 1150
        }));
        assert!(chat_usage.is_present());
        assert_eq!(chat_usage.cache_read(), 700);
        assert_eq!(chat_usage.cache_write(), 100);
        assert_eq!(chat_usage.read(), 200);
        assert_eq!(chat_usage.write(), 150);
    }

    #[test]
    fn gemini_sse_malformed_function_call_and_safety_finish_reasons_fail_stream() {
        let malformed = format!(
            "data: {}\n\n",
            json!({
                "candidates": [{
                    "finishReason": "MALFORMED_FUNCTION_CALL"
                }]
            })
        );
        let err = read_sse_turn(malformed.as_bytes(), WireApi::Gemini, &mut |_| {})
            .expect_err("MALFORMED_FUNCTION_CALL without parts must fail");
        assert!(
            err.detail().contains("MALFORMED_FUNCTION_CALL"),
            "unexpected detail: {}",
            err.detail()
        );

        let safety = format!(
            "data: {}\n\n",
            json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": "partial" }] },
                    "finishReason": "SAFETY"
                }]
            })
        );
        let err = read_sse_turn(safety.as_bytes(), WireApi::Gemini, &mut |_| {})
            .expect_err("SAFETY finishReason must fail even after partial text");
        assert!(
            err.detail().contains("SAFETY"),
            "unexpected detail: {}",
            err.detail()
        );

        let blocked = format!(
            "data: {}\n\n",
            json!({
                "promptFeedback": { "blockReason": "PROHIBITED_CONTENT" }
            })
        );
        let err = read_sse_turn(blocked.as_bytes(), WireApi::Gemini, &mut |_| {})
            .expect_err("promptFeedback.blockReason must fail");
        assert!(
            err.detail().contains("PROHIBITED_CONTENT"),
            "unexpected detail: {}",
            err.detail()
        );
    }

    #[test]
    fn gemini_sse_max_tokens_fails_when_only_thoughts_and_keeps_visible_text_when_present() {
        let thoughts_only = format!(
            "data: {}\n\n",
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "text": "thinking forever...", "thought": true }]
                    },
                    "finishReason": "MAX_TOKENS"
                }]
            })
        );
        let err = read_sse_turn(thoughts_only.as_bytes(), WireApi::Gemini, &mut |_| {})
            .expect_err("MAX_TOKENS with zero visible text and zero tool calls must fail");
        assert!(
            err.detail().contains("MAX_TOKENS"),
            "unexpected detail: {}",
            err.detail()
        );

        let partial_visible = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "text": "Visible partial synthesis" }]
                    }
                }]
            }),
            json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [] },
                    "finishReason": "MAX_TOKENS"
                }]
            })
        );
        let ok = read_sse_turn(partial_visible.as_bytes(), WireApi::Gemini, &mut |_| {}).expect(
            "MAX_TOKENS after visible text without truncated tool calls keeps partial text",
        );
        assert_eq!(
            ok.content_chunks,
            vec!["Visible partial synthesis".to_string()]
        );
    }

    #[test]
    fn chat_completions_sse_handles_content_filter_and_length_finish_reasons() {
        let filtered = format!(
            "{}data: {}\n\ndata: [DONE]\n\n",
            content_line("partial"),
            json!({ "choices": [{ "delta": {}, "finish_reason": "content_filter" }] })
        );
        let err = parse_sse_turn_result(&filtered).expect_err("content_filter must fail");
        assert!(
            err.detail().contains("content_filter"),
            "unexpected detail: {}",
            err.detail()
        );

        let empty_length = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] })
        );
        let err =
            parse_sse_turn_result(&empty_length).expect_err("empty length truncation must fail");
        assert!(
            err.detail().contains("length"),
            "unexpected detail: {}",
            err.detail()
        );

        let truncated_tool = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_trunc",
                            "function": { "name": "shell_exec", "arguments": "{\"command\":\"aws ec2" }
                        }]
                    }
                }]
            }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] })
        );
        let err = parse_sse_turn_result(&truncated_tool)
            .expect_err("truncated tool call JSON at length must fail");
        assert!(
            err.detail().contains("truncated_tool_call"),
            "unexpected detail: {}",
            err.detail()
        );

        let partial_visible = format!(
            "{}data: {}\n\ndata: [DONE]\n\n",
            content_line("Visible partial answer"),
            json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] })
        );
        let ok = parse_sse_turn_result(&partial_visible)
            .expect("length after visible text without tool calls keeps partial text");
        assert_eq!(
            ok.content_chunks,
            vec!["Visible partial answer".to_string()]
        );
    }

    #[test]
    fn responses_sse_handles_incomplete_content_filter_and_max_output_tokens() {
        let filtered = responses_event(json!({
            "type": "response.incomplete",
            "response": { "incomplete_details": { "reason": "content_filter" } }
        }));
        let err = parse_responses_sse(&filtered)
            .0
            .expect_err("responses content_filter must fail");
        assert!(
            err.detail().contains("content_filter"),
            "unexpected detail: {}",
            err.detail()
        );

        let empty_max_tokens = responses_event(json!({
            "type": "response.incomplete",
            "response": { "incomplete_details": { "reason": "max_output_tokens" } }
        }));
        let err = parse_responses_sse(&empty_max_tokens)
            .0
            .expect_err("responses max_output_tokens with no output must fail");
        assert!(
            err.detail().contains("max_output_tokens"),
            "unexpected detail: {}",
            err.detail()
        );

        let partial_visible = [
            responses_event(json!({
                "type": "response.output_text.delta",
                "delta": "Partial responses text"
            })),
            responses_event(json!({
                "type": "response.incomplete",
                "response": { "incomplete_details": { "reason": "max_output_tokens" } }
            })),
        ]
        .concat();
        let ok = parse_responses_sse(&partial_visible)
            .0
            .expect("responses max_output_tokens after visible text keeps partial text");
        assert_eq!(
            ok.content_chunks,
            vec!["Partial responses text".to_string()]
        );
    }

    #[test]
    fn exponential_backoff_matches_claude_code_curve_with_plus_or_minus_25_percent_jitter() {
        let expected_bases = [
            500u64, 1_000, 2_000, 4_000, 8_000, 16_000, 32_000, 32_000, 32_000, 32_000,
        ];
        for (attempt, &expected_base) in expected_bases.iter().enumerate() {
            assert_eq!(
                llm_exponential_backoff_base_ms(attempt as u32),
                expected_base
            );
            let min_ms = expected_base * 75 / 100;
            let max_ms = expected_base * 125 / 100;
            for _ in 0..32 {
                let sample = llm_retry_delay_with_jitter(attempt as u32, None).as_millis() as u64;
                assert!(
                    (min_ms..=max_ms).contains(&sample),
                    "attempt {attempt}: sample {sample}ms outside [{min_ms}..={max_ms}]"
                );
            }
        }
        let samples: std::collections::BTreeSet<u128> = (0..16)
            .map(|_| llm_retry_delay_with_jitter(6, None).as_millis())
            .collect();
        assert!(
            samples.len() > 1,
            "jitter at the 32s plateau must spread concurrent retries: {samples:?}"
        );
    }

    #[test]
    fn retry_after_headers_parse_milliseconds_seconds_and_cap_at_sixty_seconds() {
        let mut h = HeaderMap::new();
        h.insert("retry-after-ms", HeaderValue::from_static("1500"));
        h.insert(RETRY_AFTER, HeaderValue::from_static("10"));
        assert_eq!(
            parse_retry_after_header(&h),
            Some(Duration::from_millis(1500)),
            "retry-after-ms takes precedence over Retry-After"
        );

        let mut capped = HeaderMap::new();
        capped.insert(RETRY_AFTER, HeaderValue::from_static("9999"));
        assert_eq!(
            parse_retry_after_header(&capped),
            Some(Duration::from_secs(60)),
            "explicit Retry-After must cap at 60s"
        );

        let mut sr_true = HeaderMap::new();
        sr_true.insert("x-should-retry", HeaderValue::from_static("true"));
        assert_eq!(parse_should_retry_header(&sr_true), Some(true));

        let mut sr_false = HeaderMap::new();
        sr_false.insert("x-should-retry", HeaderValue::from_static("FALSE"));
        assert_eq!(parse_should_retry_header(&sr_false), Some(false));
    }

    #[test]
    fn inspect_error_json_classifies_envoy_bedrock_azure_gemini_and_permanent_errors() {
        let envoy = json!({
            "type": "error",
            "error": {
                "type": "too_many_requests",
                "code": "no_capacity",
                "headers": { "skip-error-remapping": "true" },
                "message": "No capacity available"
            }
        });
        let envoy_meta = inspect_error_json(&envoy);
        assert_eq!(envoy_meta.kind, UpstreamFailureKind::RateLimited);
        assert!(envoy_meta.retryable);

        let bedrock_unavail = json!({
            "type": "response.failed",
            "response": {
                "error": {
                    "code": "service_unavailable_exception",
                    "message": "Bedrock ConverseStream failed"
                }
            }
        });
        let bedrock_meta = inspect_error_json(&bedrock_unavail);
        assert_eq!(bedrock_meta.kind, UpstreamFailureKind::Other);
        assert!(bedrock_meta.retryable);

        let invalid_req = json!({
            "error": {
                "type": "invalid_request_error",
                "code": "context_length_exceeded",
                "message": "Context window exceeded"
            }
        });
        let invalid_meta = inspect_error_json(&invalid_req);
        assert_eq!(invalid_meta.kind, UpstreamFailureKind::Other);
        assert!(!invalid_meta.retryable);
    }
}
