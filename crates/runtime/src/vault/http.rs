//! HTTP API DTOs, handlers (`/api/vault*`), and SSR console loader for the Vault.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    VaultKey, VaultRequestStatus, VaultScope, VaultSecretRequestRow, VaultSecretRow,
    materialize_secret_file_for_agent, remove_secret_file_for_agent, validate_secret_description,
    validate_secret_label, validate_secret_name, validate_secret_target_path,
    validate_secret_value,
};
use crate::api_http_errors::{ApiPath, api_error, parse_json_body, store_error_response};
use crate::api_state::RuntimeApiState;
use crate::shell_exec::ShellExecConfig;
use crate::store::SqliteStore;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSecretViewDto {
    pub id: String,
    pub scope: String,
    pub scope_label: String,
    pub name: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostVaultSecretBody {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub scope: String,
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub target_path: Option<String>,
    pub value: String,
}

impl std::fmt::Debug for PostVaultSecretBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostVaultSecretBody")
            .field("id", &self.id)
            .field("scope", &self.scope)
            .field("name", &self.name)
            .field("label", &self.label)
            .field("description", &self.description)
            .field("target_path", &self.target_path)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSubmittedNameValue {
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for VaultSubmittedNameValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultSubmittedNameValue")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SubmitVaultValuesWire {
    Map(BTreeMap<String, String>),
    List(Vec<VaultSubmittedNameValue>),
}

impl std::fmt::Debug for SubmitVaultValuesWire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Map(map) => {
                let redacted: BTreeMap<&str, &str> =
                    map.keys().map(|k| (k.as_str(), "[REDACTED]")).collect();
                f.debug_tuple("Map").field(&redacted).finish()
            }
            Self::List(list) => f.debug_tuple("List").field(list).finish(),
        }
    }
}

impl SubmitVaultValuesWire {
    pub fn into_map(self) -> BTreeMap<String, String> {
        match self {
            Self::Map(m) => m,
            Self::List(list) => list.into_iter().map(|kv| (kv.name, kv.value)).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitVaultRequestBody {
    #[serde(default)]
    pub scope: Option<String>,
    /// Map of `SECRET_NAME -> plaintext_value` or array of `{ name, value }`.
    pub values: SubmitVaultValuesWire,
}

pub fn secret_to_dto(store: &SqliteStore, row: &VaultSecretRow) -> VaultSecretViewDto {
    let VaultScope::Agent(agent_id) = &row.scope;
    let scope_label = store
        .get_agent(agent_id)
        .ok()
        .map(|a| a.name)
        .unwrap_or_else(|| agent_id.clone());
    VaultSecretViewDto {
        id: row.id.clone(),
        scope: row.scope.as_str(),
        scope_label,
        name: row.name.clone(),
        label: row.label.clone(),
        description: row.description.clone(),
        target_path: row.target_path.clone(),
        created_at_ms: row.created_at_ms,
        updated_at_ms: row.updated_at_ms,
    }
}

fn resolve_agent_shell_cfg(
    state: &RuntimeApiState,
    store: &SqliteStore,
    agent_id: &str,
) -> Option<ShellExecConfig> {
    let base = state.shell_exec_config()?;
    Some(match store.get_agent(agent_id) {
        Ok(agent) => base.for_agent_uid(agent.sandbox_uid),
        Err(_) => (**base).clone(),
    })
}

struct PendingVaultSideEffects {
    agent_id: String,
    shell_cfg: Option<ShellExecConfig>,
    remove_paths: Vec<String>,
    materialize_files: Vec<(String, String)>,
    resolved_secrets: Vec<super::ResolvedVaultSecret>,
}

fn run_vault_side_effects_sync(state: &RuntimeApiState, effects: PendingVaultSideEffects) {
    let Some(shell_cfg) = effects.shell_cfg else {
        return;
    };
    for old_path in &effects.remove_paths {
        remove_secret_file_for_agent(&shell_cfg, &effects.agent_id, old_path);
    }
    for (rel_path, value) in &effects.materialize_files {
        let _ = materialize_secret_file_for_agent(&shell_cfg, &effects.agent_id, rel_path, value);
    }
    let _ = state.terminal_manager().sync_agent_tabs_secrets(
        &shell_cfg,
        &effects.agent_id,
        &effects.resolved_secrets,
    );
}

async fn apply_vault_side_effects(state: &RuntimeApiState, effects: PendingVaultSideEffects) {
    if effects.shell_cfg.is_none() {
        return;
    }
    let state_cloned = state.clone();
    let _ = tokio::task::spawn_blocking(move || {
        run_vault_side_effects_sync(&state_cloned, effects);
    })
    .await;
}

/// `GET /api/vault`: list all Vault secret metadata (never values) and pending requests.
pub async fn get_api_vault(State(state): State<RuntimeApiState>) -> Response {
    let result = state
        .call_store(|store| {
            let rows = store.list_vault_secrets(None)?;
            let secrets: Vec<VaultSecretViewDto> =
                rows.iter().map(|r| secret_to_dto(store, r)).collect();
            let requests = store.list_pending_vault_secret_requests(None)?;
            Ok((secrets, requests))
        })
        .await;
    match result {
        Ok((secrets, requests)) => (
            StatusCode::OK,
            Json(json!({ "secrets": secrets, "requests": requests })),
        )
            .into_response(),
        Err(err) => store_error_response(err),
    }
}

/// `POST /api/vault`: create or rotate a secret in the Vault (encrypted at rest).
pub async fn post_api_vault(
    State(state): State<RuntimeApiState>,
    body: axum::body::Bytes,
) -> Response {
    let payload: PostVaultSecretBody = match parse_json_body(&body) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let Some(scope) = VaultScope::parse(&payload.scope) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_vault_scope",
            "scope must be `agent:<id>`",
        );
    };
    let name = match validate_secret_name(&payload.name) {
        Ok(n) => n,
        Err(detail) => return api_error(StatusCode::BAD_REQUEST, "invalid_secret_name", detail),
    };
    let label = match validate_secret_label(&payload.label, &name) {
        Ok(l) => l,
        Err(detail) => return api_error(StatusCode::BAD_REQUEST, "invalid_secret_label", detail),
    };
    let description = match validate_secret_description(payload.description.as_deref()) {
        Ok(d) => d,
        Err(detail) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_secret_description",
                detail,
            );
        }
    };
    let target_path = match validate_secret_target_path(payload.target_path.as_deref()) {
        Ok(p) => p,
        Err(detail) => return api_error(StatusCode::BAD_REQUEST, "invalid_target_path", detail),
    };
    let value = match validate_secret_value(&payload.value) {
        Ok(v) => v,
        Err(detail) => return api_error(StatusCode::BAD_REQUEST, "invalid_secret_value", detail),
    };

    let vault_key = VaultKey::from_env();
    let ciphertext_b64 = match vault_key.encrypt(&scope, &name, &value) {
        Ok(c) => c,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "vault_crypto_failed",
                err.to_string(),
            );
        }
    };

    let state_for_store = state.clone();
    let value_for_file = value.clone();
    let existing_id = payload.id.clone();
    let result = state
        .call_store(move |store| {
            let _ = store.get_agent(scope.agent_id())?;
            let (row, old_target_path, outbox) = store.save_vault_secret(
                existing_id.as_deref(),
                &scope,
                &name,
                &label,
                description.as_deref(),
                target_path.as_deref(),
                &ciphertext_b64,
                None,
            )?;
            let agent_id = row.scope.agent_id().to_string();
            let shell_cfg = resolve_agent_shell_cfg(&state_for_store, store, &agent_id);
            let resolved_secrets = store
                .resolve_vault_secrets_for_agent(&agent_id, &vault_key)
                .unwrap_or_default();
            let mut remove_paths = Vec::new();
            if let Some(old_path) = old_target_path {
                remove_paths.push(old_path);
            }
            let mut materialize_files = Vec::new();
            if let Some(rel_path) = row.target_path.clone() {
                materialize_files.push((rel_path, value_for_file));
            }
            let dto = secret_to_dto(store, &row);
            let effects = PendingVaultSideEffects {
                agent_id,
                shell_cfg,
                remove_paths,
                materialize_files,
                resolved_secrets,
            };
            Ok((dto, outbox, effects))
        })
        .await;

    match result {
        Ok((dto, outbox, effects)) => {
            apply_vault_side_effects(&state, effects).await;
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            state.routine_runtime().notify_wake();
            (StatusCode::OK, Json(json!({ "secret": dto }))).into_response()
        }
        Err(err) => store_error_response(err),
    }
}

/// `GET /api/vault/:id`: decrypt and return a single Vault secret (metadata + value) for editing.
pub async fn get_api_vault_item(
    State(state): State<RuntimeApiState>,
    ApiPath(secret_id): ApiPath<String>,
) -> Response {
    let id = secret_id.trim().to_string();
    if id.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_secret_id",
            "secret id is required",
        );
    }
    let result = state
        .call_store(move |store| {
            let row =
                store
                    .get_vault_secret(&id)?
                    .ok_or_else(|| crate::store::StoreError::NotFound {
                        entity: format!("vault_secret:{id}"),
                    })?;
            let dto = secret_to_dto(store, &row);
            Ok((row, dto))
        })
        .await;

    let (row, dto) = match result {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };

    let vault_key = VaultKey::from_env();
    let value = match vault_key.decrypt(&row.scope, &row.name, &row.ciphertext_b64) {
        Ok(v) => v,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "vault_crypto_failed",
                err.to_string(),
            );
        }
    };

    let mut secret_json = serde_json::to_value(&dto).unwrap_or_else(|_| json!({}));
    if let Some(obj) = secret_json.as_object_mut() {
        obj.insert("value".to_string(), Value::String(value));
    }
    (StatusCode::OK, Json(json!({ "secret": secret_json }))).into_response()
}

/// `DELETE /api/vault/:id`: delete a secret from the Vault and remove its materialized workspace file.
pub async fn delete_api_vault_item(
    State(state): State<RuntimeApiState>,
    ApiPath(secret_id): ApiPath<String>,
) -> Response {
    let id = secret_id.trim().to_string();
    if id.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_secret_id",
            "secret id is required",
        );
    }
    let state_for_store = state.clone();
    let result = state
        .call_store(move |store| {
            let (deleted, outbox) = store.delete_vault_secret(&id)?;
            let agent_id = deleted.scope.agent_id().to_string();
            let shell_cfg = resolve_agent_shell_cfg(&state_for_store, store, &agent_id);
            let vault_key = VaultKey::from_env();
            let resolved_secrets = store
                .resolve_vault_secrets_for_agent(&agent_id, &vault_key)
                .unwrap_or_default();
            let mut remove_paths = Vec::new();
            if let Some(old_path) = deleted.target_path {
                remove_paths.push(old_path);
            }
            let effects = PendingVaultSideEffects {
                agent_id,
                shell_cfg,
                remove_paths,
                materialize_files: Vec::new(),
                resolved_secrets,
            };
            Ok((outbox, effects))
        })
        .await;

    match result {
        Ok((outbox, effects)) => {
            apply_vault_side_effects(&state, effects).await;
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            state.routine_runtime().notify_wake();
            (StatusCode::OK, Json(json!({ "deleted": true }))).into_response()
        }
        Err(err) => store_error_response(err),
    }
}

/// Fulfill a pending `request_secret` card, store encrypted secrets, and trigger an automatic resume turn.
#[allow(clippy::result_large_err)]
pub async fn submit_vault_request_core(
    state: &RuntimeApiState,
    request_id: &str,
    requested_scope: Option<&str>,
    values: &BTreeMap<String, String>,
) -> Result<(VaultSecretRequestRow, Vec<String>), Response> {
    let req_id = request_id.trim().to_string();
    if req_id.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_id",
            "request id is required",
        ));
    }

    let req = state
        .call_store({
            let req_id = req_id.clone();
            move |store| store.get_vault_secret_request(&req_id)
        })
        .await
        .map_err(store_error_response)?;

    let Some(req) = req else {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "secret_request_not_found",
            "secret request not found",
        ));
    };

    if req.status != VaultRequestStatus::Pending {
        return Err(api_error(
            StatusCode::CONFLICT,
            "secret_request_not_pending",
            format!("secret request is already {}", req.status.as_str()),
        ));
    }

    let scope = VaultScope::Agent(req.agent_id.clone());
    if let Some(raw_scope) = requested_scope.map(str::trim).filter(|s| !s.is_empty())
        && VaultScope::parse(raw_scope).as_ref() != Some(&scope)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_vault_scope",
            "secret request scope is strictly bound to the requesting agent",
        ));
    }
    let vault_key = VaultKey::from_env();
    let mut prepared = Vec::with_capacity(req.items.len());
    for item in &req.items {
        let raw_val = values.get(&item.name).or_else(|| {
            values
                .iter()
                .find(|(k, _)| k.trim().eq_ignore_ascii_case(&item.name))
                .map(|(_, v)| v)
        });
        let Some(raw_val) = raw_val.filter(|v| !v.trim().is_empty()) else {
            if !item.is_required() {
                continue;
            }
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "missing_secret_value",
                format!("missing value for `{}`", item.name),
            ));
        };
        let valid_val = validate_secret_value(raw_val)
            .map_err(|detail| api_error(StatusCode::BAD_REQUEST, "invalid_secret_value", detail))?;
        let cipher = vault_key
            .encrypt(&scope, &item.name, &valid_val)
            .map_err(|err| {
                api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "vault_crypto_failed",
                    err.to_string(),
                )
            })?;
        prepared.push((item.clone(), valid_val, cipher));
    }
    if prepared.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "missing_secret_value",
            "at least one secret value is required",
        ));
    }

    let state_for_store = state.clone();
    let (updated_req, stored_names, outboxes, effects) = state
        .call_store(move |store| {
            let mut outboxes = Vec::new();
            let mut names = Vec::new();
            let mut materialize_files = Vec::new();
            for (item, plain_val, cipher) in &prepared {
                let (row, outbox) = store.upsert_vault_secret(
                    &scope,
                    &item.name,
                    &item.label,
                    item.description.as_deref(),
                    item.target_path.as_deref(),
                    cipher,
                    Some(&req.thread_id),
                )?;
                if let Some(rel_path) = row.target_path {
                    materialize_files.push((rel_path, plain_val.clone()));
                }
                names.push(item.name.clone());
                outboxes.push(outbox);
            }
            let agent_id = scope.agent_id().to_string();
            let shell_cfg = resolve_agent_shell_cfg(&state_for_store, store, &agent_id);
            let resolved_secrets = store
                .resolve_vault_secrets_for_agent(&agent_id, &vault_key)
                .unwrap_or_default();
            let (updated, req_outbox) =
                store.resolve_vault_secret_request(&req.id, VaultRequestStatus::Submitted)?;
            outboxes.push(req_outbox);
            let effects = PendingVaultSideEffects {
                agent_id,
                shell_cfg,
                remove_paths: Vec::new(),
                materialize_files,
                resolved_secrets,
            };
            Ok((updated, names, outboxes, effects))
        })
        .await
        .map_err(store_error_response)?;

    apply_vault_side_effects(state, effects).await;

    for outbox in outboxes {
        state.event_bus().publish_with_seq(outbox.seq, outbox.event);
    }
    state.routine_runtime().notify_wake();
    state.dream_runtime().notify_wake();

    spawn_vault_resume_turn(
        state.clone(),
        updated_req.thread_id.clone(),
        updated_req.agent_id.clone(),
        VaultResumeAction::Submitted(stored_names.clone()),
    );

    Ok((updated_req, stored_names))
}

/// Decline a pending `request_secret` card and trigger an automatic resume turn.
#[allow(clippy::result_large_err)]
pub async fn decline_vault_request_core(
    state: &RuntimeApiState,
    request_id: &str,
) -> Result<VaultSecretRequestRow, Response> {
    let req_id = request_id.trim().to_string();
    if req_id.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_id",
            "request id is required",
        ));
    }

    let (updated_req, outbox) = state
        .call_store(move |store| {
            store.resolve_vault_secret_request(&req_id, VaultRequestStatus::Declined)
        })
        .await
        .map_err(store_error_response)?;

    state.event_bus().publish_with_seq(outbox.seq, outbox.event);
    state.routine_runtime().notify_wake();
    state.dream_runtime().notify_wake();

    let names: Vec<String> = updated_req.items.iter().map(|i| i.name.clone()).collect();
    spawn_vault_resume_turn(
        state.clone(),
        updated_req.thread_id.clone(),
        updated_req.agent_id.clone(),
        VaultResumeAction::Declined(names),
    );

    Ok(updated_req)
}

#[derive(Debug, Clone)]
pub enum VaultResumeAction {
    Submitted(Vec<String>),
    Declined(Vec<String>),
}

impl VaultResumeAction {
    pub fn continuation_message(&self) -> String {
        match self {
            Self::Submitted(names) => {
                let list = names
                    .iter()
                    .map(|n| format!("`${n}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "[Vault: secret(s) {list} stored in your Vault. Please continue your task using {list} in your environment.]"
                )
            }
            Self::Declined(names) => {
                let list = names
                    .iter()
                    .map(|n| format!("`${n}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("[Vault: secret request for {list} was declined by the user.]")
            }
        }
    }
}

fn spawn_vault_resume_turn(
    state: RuntimeApiState,
    thread_id: String,
    agent_id: String,
    action: VaultResumeAction,
) {
    if state.is_shutting_down() {
        return;
    }
    let in_flight = state.lifecycle().begin_in_flight_work();
    let task_id = in_flight.task_id();
    let state_for_abort = state.clone();
    let join = tokio::spawn(async move {
        let _in_flight = in_flight;
        let msg = action.continuation_message();
        crate::turns::submit_system_continuation_turn(&state, &thread_id, &agent_id, msg).await;
    });
    state_for_abort
        .lifecycle()
        .register_abort_handle_for_task(task_id, join.abort_handle());
}

/// `POST /api/vault/requests/:id/submit`: submit secret value(s) for a pending `request_secret` card.
pub async fn post_api_vault_request_submit(
    State(state): State<RuntimeApiState>,
    ApiPath(request_id): ApiPath<String>,
    body: axum::body::Bytes,
) -> Response {
    let payload: SubmitVaultRequestBody = match parse_json_body(&body) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let values_map = payload.values.into_map();
    match submit_vault_request_core(&state, &request_id, payload.scope.as_deref(), &values_map)
        .await
    {
        Ok((req, stored)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "request_id": req.id,
                "status": req.status.as_str(),
                "stored": stored,
            })),
        )
            .into_response(),
        Err(resp) => resp,
    }
}

/// Load the [`krewos_web::vault::VaultConsoleModel`] for `GET /ui/vault`.
pub async fn load_vault_console_model(
    state: &RuntimeApiState,
    bootstrap: &krewos_web::bootstrap::ShellBootstrap,
    filter_scope: &str,
    notice: Option<String>,
) -> krewos_web::vault::VaultConsoleModel {
    let raw_agent = filter_scope
        .trim()
        .strip_prefix("agent:")
        .unwrap_or(filter_scope.trim())
        .trim();
    let selected_agent_id = if !raw_agent.is_empty() && bootstrap.agent(raw_agent).is_some() {
        raw_agent.to_string()
    } else {
        match &bootstrap.view {
            krewos_web::bootstrap::CosmosView::Intimate(id) if bootstrap.agent(id).is_some() => {
                id.clone()
            }
            _ => bootstrap
                .agents
                .first()
                .map(|a| a.id.clone())
                .unwrap_or_default(),
        }
    };
    let normalized_filter = if selected_agent_id.is_empty() {
        String::new()
    } else {
        format!("agent:{selected_agent_id}")
    };
    let filter_agent = selected_agent_id.clone();
    let rows = if filter_agent.is_empty() {
        Vec::new()
    } else {
        state
            .call_store(move |store| store.list_vault_secrets_for_agent(&filter_agent))
            .await
            .unwrap_or_default()
    };

    let secrets = rows
        .into_iter()
        .map(|row| {
            let VaultScope::Agent(agent_id) = &row.scope;
            let scope_label = bootstrap.display_name(agent_id);
            let scope_hue = bootstrap.agent(agent_id).map(|a| a.persona.hue());
            krewos_web::vault::VaultSecretItemView {
                id: row.id,
                scope: row.scope.as_str(),
                scope_label,
                scope_hue,
                name: row.name,
                label: row.label,
                description: row.description,
                updated_label: krewos_web::vault::format_vault_timestamp_ms(row.updated_at_ms),
            }
        })
        .collect();

    krewos_web::vault::VaultConsoleModel {
        filter_scope: normalized_filter,
        secrets,
        notice,
    }
}

/// `POST /api/vault/requests/:id/decline`: decline a pending `request_secret` card.
pub async fn post_api_vault_request_decline(
    State(state): State<RuntimeApiState>,
    ApiPath(request_id): ApiPath<String>,
) -> Response {
    match decline_vault_request_core(&state, &request_id).await {
        Ok(req) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "request_id": req.id,
                "status": req.status.as_str(),
            })),
        )
            .into_response(),
        Err(resp) => resp,
    }
}
