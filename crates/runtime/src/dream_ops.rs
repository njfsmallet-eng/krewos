//! Dream output contract: the model proposes memory ops; the harness validates each op.
//!
//! The model never sees fact ids or scopes. It references prompt-local aliases (`f1` writable
//! facts, `r1` read-only facts, `s1` sources); the harness maps them back and derives the scope
//! from the pass, so a peer-inbox pass can only ever write its own group scope.

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::agent_memory::content_contains_obvious_secret;
use crate::memory_ledger::{FactChange, FactId, FactSource, FactText, FactTextError, MemoryScope};

/// Forced tool the dream model calls with its ops.
pub const DREAM_OPS_TOOL_NAME: &str = "apply_memory_ops";

/// Longest single fact a dream may write (characters).
pub const DREAM_FACT_MAX_CHARS: usize = 400;

/// Ops beyond this count in one reply are dropped.
pub const DREAM_MAX_OPS_PER_PASS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireOpKind {
    Add,
    Update,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireOp {
    op: WireOpKind,
    #[serde(default)]
    fact: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    source: Option<String>,
    /// Explicit user request to remember (add) or to change the pin (update).
    #[serde(default)]
    pinned: Option<bool>,
}

/// Parsed (not yet validated) dream reply.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireOps {
    ops: Vec<WireOp>,
}

impl WireOps {
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn redact_with(&mut self, redactor: &crate::vault::VaultRedactor) {
        if redactor.is_empty() {
            return;
        }
        for op in &mut self.ops {
            if let Some(ref mut text) = op.text {
                *text = redactor.redact_text(text);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DreamParseError {
    #[error("dream reply carried no ops payload")]
    Missing,
    #[error("dream ops payload is invalid: {0}")]
    Invalid(String),
}

/// Why one op was dropped (the rest of the reply still applies).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DropReason {
    UnknownFact,
    ReadOnlyFact,
    MissingText,
    MultiLine,
    TooLong,
    Secret,
    Duplicate,
    TooManyOps,
    /// An `add` in a correction-only pass (it may only update or delete).
    AddNotAllowed,
}

impl DropReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnknownFact => "unknown_fact",
            Self::ReadOnlyFact => "read_only_fact",
            Self::MissingText => "missing_text",
            Self::MultiLine => "multi_line",
            Self::TooLong => "too_long",
            Self::Secret => "secret",
            Self::Duplicate => "duplicate",
            Self::TooManyOps => "too_many_ops",
            Self::AddNotAllowed => "add_not_allowed",
        }
    }
}

/// Prompt-local alias tables of one dream pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptAliases {
    writable: BTreeMap<String, (FactId, String)>,
    read_only: HashSet<String>,
    sources: BTreeMap<String, String>,
}

impl PromptAliases {
    /// Register a writable fact; returns its alias (`f1`, `f2`, …).
    pub fn add_writable(&mut self, id: FactId, text: &str) -> String {
        let alias = format!("f{}", self.writable.len() + 1);
        self.writable.insert(alias.clone(), (id, text.to_string()));
        alias
    }

    /// Register a read-only fact; returns its alias (`r1`, `r2`, …).
    pub fn add_read_only(&mut self) -> String {
        let alias = format!("r{}", self.read_only.len() + 1);
        self.read_only.insert(alias.clone());
        alias
    }

    /// Register a source; returns its alias (`s1`, `s2`, …). `source_ref` is the thread id.
    pub fn add_source(&mut self, source_ref: &str) -> String {
        let alias = format!("s{}", self.sources.len() + 1);
        self.sources.insert(alias.clone(), source_ref.to_string());
        alias
    }
}

/// OpenAI-compatible `tools[]` payload for [`DREAM_OPS_TOOL_NAME`].
pub fn dream_ops_openai_tool_wire() -> Value {
    json!([{
        "type": "function",
        "function": {
            "name": DREAM_OPS_TOOL_NAME,
            "description": "Apply memory changes: add new durable facts, update or delete existing writable facts.",
            "parameters": {
                "type": "object",
                "properties": {
                    "ops": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "op": { "type": "string", "enum": ["add", "update", "delete"] },
                                "fact": { "type": "string", "description": "Writable fact alias (f1, f2, …) for update/delete." },
                                "text": { "type": "string", "description": "One-line fact text for add/update." },
                                "source": { "type": "string", "description": "Source alias (s1, s2, …) the fact comes from." },
                                "pinned": { "type": "boolean", "description": "true when the user explicitly asked to remember this fact." }
                            },
                            "required": ["op"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["ops"],
                "additionalProperties": false
            }
        }
    }])
}

fn strip_code_fence(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(body) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let body = body.strip_prefix("json").unwrap_or(body);
    body.strip_suffix("```").unwrap_or(body).trim()
}

/// Ops from the forced tool call's arguments, else from the text reply (code fence tolerated).
pub fn parse_dream_ops(
    tool_arguments: Option<&str>,
    text: &str,
) -> Result<WireOps, DreamParseError> {
    let payload = match tool_arguments.map(str::trim).filter(|a| !a.is_empty()) {
        Some(arguments) => arguments,
        None => strip_code_fence(text),
    };
    if payload.is_empty() {
        return Err(DreamParseError::Missing);
    }
    serde_json::from_str(payload).map_err(|err| DreamParseError::Invalid(err.to_string()))
}

fn validated_text(raw: Option<&str>) -> Result<FactText, DropReason> {
    let raw = raw.ok_or(DropReason::MissingText)?;
    let text = FactText::parse(raw).map_err(|err| match err {
        FactTextError::Empty => DropReason::MissingText,
        FactTextError::MultiLine => DropReason::MultiLine,
    })?;
    if text.as_str().chars().count() > DREAM_FACT_MAX_CHARS {
        return Err(DropReason::TooLong);
    }
    if content_contains_obvious_secret(text.as_str()) {
        return Err(DropReason::Secret);
    }
    Ok(text)
}

/// Validated ops of one pass plus the reasons of every dropped op.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidatedOps {
    pub changes: Vec<FactChange>,
    pub dropped: Vec<DropReason>,
}

/// Map aliases back, force `writable` scope on adds, and drop invalid ops one by one.
/// `existing` holds the texts already visible to the pass (duplicates are dropped).
pub fn validate_ops(
    wire: WireOps,
    aliases: &PromptAliases,
    writable: &MemoryScope,
    source: FactSource,
    existing: &HashSet<String>,
) -> ValidatedOps {
    let mut seen: HashSet<String> = existing.clone();
    let mut touched: HashSet<FactId> = HashSet::new();
    let mut out = ValidatedOps::default();
    for (index, op) in wire.ops.into_iter().enumerate() {
        if index >= DREAM_MAX_OPS_PER_PASS {
            out.dropped.push(DropReason::TooManyOps);
            continue;
        }
        let source_ref = op
            .source
            .as_deref()
            .and_then(|alias| aliases.sources.get(alias.trim()))
            .cloned();
        let target = |alias: Option<&str>| -> Result<FactId, DropReason> {
            let alias = alias.map(str::trim).unwrap_or_default();
            match aliases.writable.get(alias) {
                Some((id, _)) => Ok(*id),
                None if aliases.read_only.contains(alias) => Err(DropReason::ReadOnlyFact),
                None => Err(DropReason::UnknownFact),
            }
        };
        let change = match op.op {
            WireOpKind::Add => validated_text(op.text.as_deref()).and_then(|text| {
                if seen.insert(text.as_str().to_string()) {
                    Ok(FactChange::Add {
                        scope: writable.clone(),
                        text,
                        source,
                        source_ref,
                        pinned: op.pinned.unwrap_or(false),
                    })
                } else {
                    Err(DropReason::Duplicate)
                }
            }),
            WireOpKind::Update => target(op.fact.as_deref()).and_then(|id| {
                let text = validated_text(op.text.as_deref())?;
                if !touched.insert(id) || !seen.insert(text.as_str().to_string()) {
                    return Err(DropReason::Duplicate);
                }
                Ok(FactChange::Update {
                    id,
                    text,
                    source,
                    source_ref,
                    pinned: op.pinned,
                })
            }),
            WireOpKind::Delete => target(op.fact.as_deref()).and_then(|id| {
                if touched.insert(id) {
                    Ok(FactChange::Delete { id })
                } else {
                    Err(DropReason::Duplicate)
                }
            }),
        };
        match change {
            Ok(change) => out.changes.push(change),
            Err(reason) => out.dropped.push(reason),
        }
    }
    out
}

/// Correction-only passes: every `add` becomes a drop (updates and deletes stay).
pub fn drop_adds(validated: ValidatedOps) -> ValidatedOps {
    let mut out = ValidatedOps {
        changes: Vec::with_capacity(validated.changes.len()),
        dropped: validated.dropped,
    };
    for change in validated.changes {
        match change {
            FactChange::Add { .. } => out.dropped.push(DropReason::AddNotAllowed),
            FactChange::Update { .. } | FactChange::Delete { .. } => out.changes.push(change),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ThreadId;

    fn aliases() -> PromptAliases {
        let mut aliases = PromptAliases::default();
        aliases.add_writable(FactId::from_raw(10), "old fact");
        aliases.add_read_only();
        aliases.add_source("thread-1");
        aliases
    }

    fn parse(json: &str) -> WireOps {
        parse_dream_ops(Some(json), "").expect("parse")
    }

    #[test]
    fn parses_tool_arguments_then_falls_back_to_fenced_text() {
        let ops = parse_dream_ops(Some(r#"{"ops":[{"op":"delete","fact":"f1"}]}"#), "ignored")
            .expect("args");
        assert_eq!(ops.len(), 1);
        let fenced = "```json\n{\"ops\":[]}\n```";
        assert!(parse_dream_ops(None, fenced).expect("text").is_empty());
        assert_eq!(parse_dream_ops(None, "  "), Err(DreamParseError::Missing));
    }

    #[test]
    fn rejects_invalid_json_and_unknown_fields() {
        assert!(matches!(
            parse_dream_ops(Some("not json"), ""),
            Err(DreamParseError::Invalid(_))
        ));
        assert!(matches!(
            parse_dream_ops(
                Some(r#"{"ops":[{"op":"add","text":"x","scope":"global"}]}"#),
                ""
            ),
            Err(DreamParseError::Invalid(_))
        ));
        assert!(matches!(
            parse_dream_ops(Some(r#"{"ops":[],"memory":"x"}"#), ""),
            Err(DreamParseError::Invalid(_))
        ));
    }

    #[test]
    fn maps_aliases_and_forces_the_pass_scope() {
        let group = MemoryScope::Group(ThreadId::parse("g1").expect("g1"));
        let wire = parse(
            r#"{"ops":[
                {"op":"add","text":"new fact","source":"s1","pinned":true},
                {"op":"update","fact":"f1","text":"newer fact"}
            ]}"#,
        );
        let out = validate_ops(
            wire,
            &aliases(),
            &group,
            FactSource::DreamPeer,
            &HashSet::new(),
        );
        assert!(out.dropped.is_empty(), "{:?}", out.dropped);
        assert_eq!(
            out.changes,
            vec![
                FactChange::Add {
                    scope: group,
                    text: FactText::parse("new fact").expect("t"),
                    source: FactSource::DreamPeer,
                    source_ref: Some("thread-1".into()),
                    pinned: true,
                },
                FactChange::Update {
                    id: FactId::from_raw(10),
                    text: FactText::parse("newer fact").expect("t"),
                    source: FactSource::DreamPeer,
                    source_ref: None,
                    pinned: None,
                },
            ]
        );
    }

    #[test]
    fn drops_each_invalid_op_with_its_reason() {
        let secret = format!("key {}{}", "ghp_", "x".repeat(30));
        let long = "y".repeat(DREAM_FACT_MAX_CHARS + 1);
        let wire = parse(
            &json!({ "ops": [
                { "op": "delete", "fact": "f9" },
                { "op": "delete", "fact": "r1" },
                { "op": "add" },
                { "op": "add", "text": "two\nlines" },
                { "op": "add", "text": long },
                { "op": "add", "text": secret },
                { "op": "add", "text": "already known" },
                { "op": "add", "text": "kept" },
                { "op": "add", "text": "kept" },
                { "op": "delete", "fact": "f1" },
                { "op": "update", "fact": "f1", "text": "again" }
            ]})
            .to_string(),
        );
        let existing: HashSet<String> = ["already known".to_string()].into();
        let out = validate_ops(
            wire,
            &aliases(),
            &MemoryScope::Global,
            FactSource::DreamThread,
            &existing,
        );
        assert_eq!(
            out.dropped,
            vec![
                DropReason::UnknownFact,
                DropReason::ReadOnlyFact,
                DropReason::MissingText,
                DropReason::MultiLine,
                DropReason::TooLong,
                DropReason::Secret,
                DropReason::Duplicate,
                DropReason::Duplicate,
                DropReason::Duplicate,
            ]
        );
        assert_eq!(out.changes.len(), 2, "one add and one delete survive");
    }

    #[test]
    fn caps_ops_per_reply() {
        let ops: Vec<Value> = (0..DREAM_MAX_OPS_PER_PASS + 2)
            .map(|i| json!({ "op": "add", "text": format!("fact {i}") }))
            .collect();
        let wire = parse(&json!({ "ops": ops }).to_string());
        let out = validate_ops(
            wire,
            &aliases(),
            &MemoryScope::Global,
            FactSource::DreamThread,
            &HashSet::new(),
        );
        assert_eq!(out.changes.len(), DREAM_MAX_OPS_PER_PASS);
        assert_eq!(out.dropped, vec![DropReason::TooManyOps; 2]);
    }

    #[test]
    fn tool_wire_names_the_forced_function() {
        let tools = dream_ops_openai_tool_wire();
        assert_eq!(tools[0]["function"]["name"], DREAM_OPS_TOOL_NAME);
    }
}
