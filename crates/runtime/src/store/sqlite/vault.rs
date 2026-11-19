//! SQLite persistence for Crew Vault secrets (`vault_secrets`) and out-of-band `request_secret`
//! cards (`vault_secret_requests`).

use krewos_events::{RuntimeEvent, VaultEventStatus, VaultUpdated};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::clock::unix_millis;
use crate::vault::{
    ResolvedVaultSecret, VaultKey, VaultRequestItemSpec, VaultRequestStatus, VaultScope,
    VaultSecretRequestRow, VaultSecretRow,
};

use super::{
    OutboxEvent, SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error, next_id,
};

const VAULT_DDL: &str = "
CREATE TABLE IF NOT EXISTS vault_secrets (
    id TEXT PRIMARY KEY NOT NULL,
    scope TEXT NOT NULL,
    name TEXT NOT NULL,
    label TEXT NOT NULL,
    description TEXT,
    target_path TEXT,
    ciphertext_b64 TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (scope, name)
);

CREATE INDEX IF NOT EXISTS idx_vault_secrets_scope
    ON vault_secrets (scope, name ASC);

CREATE TABLE IF NOT EXISTS vault_secret_requests (
    id TEXT PRIMARY KEY NOT NULL,
    thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    turn_id TEXT,
    call_id TEXT NOT NULL,
    agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    prompt TEXT,
    items_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'submitted', 'declined', 'cancelled')),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_vault_secret_requests_thread
    ON vault_secret_requests (thread_id, status, created_at_ms DESC);

CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_requests_one_pending_per_agent_thread
    ON vault_secret_requests (thread_id, agent_id) WHERE status = 'pending';
";

const VAULT_SECRET_COLUMNS: &str = "id, scope, name, label, description, target_path, ciphertext_b64, created_at_ms, updated_at_ms";

const VAULT_REQUEST_COLUMNS: &str = "id, thread_id, turn_id, call_id, agent_id, prompt, items_json, status, created_at_ms, updated_at_ms";

const fn vault_event_status(status: VaultRequestStatus) -> VaultEventStatus {
    match status {
        VaultRequestStatus::Pending => VaultEventStatus::Pending,
        VaultRequestStatus::Submitted => VaultEventStatus::Submitted,
        VaultRequestStatus::Declined => VaultEventStatus::Declined,
        VaultRequestStatus::Cancelled => VaultEventStatus::Cancelled,
    }
}

fn secret_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<VaultSecretRow> {
    let scope_raw: String = row.get(1)?;
    let scope = VaultScope::parse(&scope_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            1,
            format!("invalid vault scope: {scope_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    Ok(VaultSecretRow {
        id: row.get(0)?,
        scope,
        name: row.get(2)?,
        label: row.get(3)?,
        description: row.get(4)?,
        target_path: row.get(5)?,
        ciphertext_b64: row.get(6)?,
        created_at_ms: row.get(7)?,
        updated_at_ms: row.get(8)?,
    })
}

fn request_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<VaultSecretRequestRow> {
    let items_json: String = row.get(6)?;
    let items: Vec<VaultRequestItemSpec> = serde_json::from_str(&items_json).map_err(|err| {
        rusqlite::Error::InvalidColumnType(
            6,
            format!("invalid items_json: {err}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let status_raw: String = row.get(7)?;
    let status = VaultRequestStatus::parse(&status_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            7,
            format!("invalid vault request status: {status_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    Ok(VaultSecretRequestRow {
        id: row.get(0)?,
        thread_id: row.get(1)?,
        turn_id: row.get(2)?,
        call_id: row.get(3)?,
        agent_id: row.get(4)?,
        prompt: row.get(5)?,
        items,
        status,
        created_at_ms: row.get(8)?,
        updated_at_ms: row.get(9)?,
    })
}

impl SqliteStore {
    pub(crate) fn migrate_vault_secrets(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(VAULT_DDL)
            .map_err(map_sqlite_write_error)
    }

    /// Insert or update a Vault secret by `(scope, name)` and record `vault.updated` in `event_outbox`.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_vault_secret(
        &self,
        scope: &VaultScope,
        name: &str,
        label: &str,
        description: Option<&str>,
        target_path: Option<&str>,
        ciphertext_b64: &str,
        thread_id: Option<&str>,
    ) -> Result<(VaultSecretRow, OutboxEvent), StoreError> {
        let (row, _old_target_path, outbox) = self.save_vault_secret(
            None,
            scope,
            name,
            label,
            description,
            target_path,
            ciphertext_b64,
            thread_id,
        )?;
        Ok((row, outbox))
    }

    /// Save a Vault secret, either updating `existing_id` in-place (allowing variable rename) or
    /// upserting by `(scope, name)`. Returns `(row, previous_target_path_if_changed, outbox)`.
    #[allow(clippy::too_many_arguments)]
    pub fn save_vault_secret(
        &self,
        existing_id: Option<&str>,
        scope: &VaultScope,
        name: &str,
        label: &str,
        description: Option<&str>,
        target_path: Option<&str>,
        ciphertext_b64: &str,
        thread_id: Option<&str>,
    ) -> Result<(VaultSecretRow, Option<String>, OutboxEvent), StoreError> {
        let now_ms = unix_millis(std::time::SystemTime::now());
        let scope_str = scope.as_str();
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;

        let (id, replaced_target_path) = if let Some(edit_id) =
            existing_id.map(str::trim).filter(|s| !s.is_empty())
        {
            let current = txn
                .query_row(
                    &format!("SELECT {VAULT_SECRET_COLUMNS} FROM vault_secrets WHERE id = ?1"),
                    params![edit_id],
                    secret_from_row,
                )
                .optional()
                .map_err(map_sqlite_error)?
                .ok_or_else(|| StoreError::NotFound {
                    entity: format!("vault_secret:{edit_id}"),
                })?;
            if &current.scope != scope {
                return Err(StoreError::BadRequest {
                    detail: "secret scope cannot be changed".into(),
                });
            }
            if current.name != name {
                let conflict: Option<String> = txn
                    .query_row(
                        "SELECT id FROM vault_secrets WHERE scope = ?1 AND name = ?2 AND id != ?3",
                        params![scope_str, name, edit_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sqlite_error)?;
                if conflict.is_some() {
                    return Err(StoreError::BadRequest {
                        detail: format!("secret `{name}` already exists in this vault"),
                    });
                }
            }
            txn.execute(
                    "UPDATE vault_secrets
                     SET name = ?1, label = ?2, description = ?3, target_path = ?4, ciphertext_b64 = ?5, updated_at_ms = ?6
                     WHERE id = ?7",
                    params![
                        name,
                        label,
                        description,
                        target_path,
                        ciphertext_b64,
                        now_ms,
                        edit_id
                    ],
                )
                .map_err(map_sqlite_write_error)?;
            let old_path = current
                .target_path
                .filter(|old| Some(old.as_str()) != target_path);
            (edit_id.to_string(), old_path)
        } else {
            let existing: Option<(String, Option<String>)> = txn
                .query_row(
                    "SELECT id, target_path FROM vault_secrets WHERE scope = ?1 AND name = ?2",
                    params![scope_str, name],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(map_sqlite_error)?;

            match existing {
                Some((id, prev_path)) => {
                    txn.execute(
                            "UPDATE vault_secrets
                             SET label = ?1, description = ?2, target_path = ?3, ciphertext_b64 = ?4, updated_at_ms = ?5
                             WHERE id = ?6",
                            params![label, description, target_path, ciphertext_b64, now_ms, id],
                        )
                        .map_err(map_sqlite_write_error)?;
                    let old_path = prev_path.filter(|old| Some(old.as_str()) != target_path);
                    (id, old_path)
                }
                None => {
                    let id = next_id("vault-secret");
                    txn.execute(
                            "INSERT INTO vault_secrets (id, scope, name, label, description, target_path, ciphertext_b64, created_at_ms, updated_at_ms)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                            params![
                                id,
                                scope_str,
                                name,
                                label,
                                description,
                                target_path,
                                ciphertext_b64,
                                now_ms,
                                now_ms
                            ],
                        )
                        .map_err(map_sqlite_write_error)?;
                    (id, None)
                }
            }
        };

        let row = txn
            .query_row(
                &format!("SELECT {VAULT_SECRET_COLUMNS} FROM vault_secrets WHERE id = ?1"),
                params![id],
                secret_from_row,
            )
            .map_err(map_sqlite_error)?;

        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::VaultUpdated(VaultUpdated {
                scope: scope_str,
                status: VaultEventStatus::Stored,
                thread_id: thread_id.map(str::to_string),
            }),
        )?;

        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((row, replaced_target_path, outbox))
    }

    pub fn get_vault_secret(&self, id: &str) -> Result<Option<VaultSecretRow>, StoreError> {
        self.conn
            .query_row(
                &format!("SELECT {VAULT_SECRET_COLUMNS} FROM vault_secrets WHERE id = ?1"),
                params![id],
                secret_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    /// List all Vault secrets, optionally filtered by exact agent scope (`agent:<id>`).
    pub fn list_vault_secrets(
        &self,
        scope_filter: Option<&VaultScope>,
    ) -> Result<Vec<VaultSecretRow>, StoreError> {
        let mut out = Vec::new();
        if let Some(scope) = scope_filter {
            let mut stmt = self
                .conn
                .prepare(&format!(
                    "SELECT {VAULT_SECRET_COLUMNS} FROM vault_secrets WHERE scope = ?1 ORDER BY name ASC, id ASC"
                ))
                .map_err(map_sqlite_error)?;
            let rows = stmt
                .query_map(params![scope.as_str()], secret_from_row)
                .map_err(map_sqlite_error)?;
            for row in rows {
                out.push(row.map_err(map_sqlite_error)?);
            }
        } else {
            let mut stmt = self
                .conn
                .prepare(&format!(
                    "SELECT {VAULT_SECRET_COLUMNS} FROM vault_secrets
                     WHERE scope LIKE 'agent:%'
                     ORDER BY scope ASC, name ASC, id ASC"
                ))
                .map_err(map_sqlite_error)?;
            let rows = stmt
                .query_map([], secret_from_row)
                .map_err(map_sqlite_error)?;
            for row in rows {
                out.push(row.map_err(map_sqlite_error)?);
            }
        }
        Ok(out)
    }

    /// List Vault secrets strictly scoped to `agent_id` (`agent:<agent_id>`).
    pub fn list_vault_secrets_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<VaultSecretRow>, StoreError> {
        let agent_scope = VaultScope::Agent(agent_id.to_string());
        self.list_vault_secrets(Some(&agent_scope))
    }

    /// Decrypt all Vault secrets strictly scoped to `agent_id`.
    pub fn resolve_vault_secrets_for_agent(
        &self,
        agent_id: &str,
        key: &VaultKey,
    ) -> Result<Vec<ResolvedVaultSecret>, StoreError> {
        let rows = self.list_vault_secrets_for_agent(agent_id)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            match key.decrypt(&row.scope, &row.name, &row.ciphertext_b64) {
                Ok(value) => out.push(ResolvedVaultSecret {
                    scope: row.scope,
                    name: row.name,
                    label: row.label,
                    target_path: row.target_path,
                    value,
                }),
                Err(err) => {
                    tracing::warn!(
                        secret_id = %row.id,
                        scope = %row.scope.as_str(),
                        secret_name = %row.name,
                        error = %err,
                        "vault secret decryption failed; failing closed"
                    );
                    return Err(StoreError::FailClosed {
                        detail: format!(
                            "failed to decrypt vault secret `{}` in scope `{}`",
                            row.name,
                            row.scope.as_str()
                        ),
                    });
                }
            }
        }
        Ok(out)
    }

    /// Decrypt all Vault secrets across the entire database (for global explorer/dream redaction).
    pub fn resolve_all_vault_secrets(
        &self,
        key: &VaultKey,
    ) -> Result<Vec<ResolvedVaultSecret>, StoreError> {
        let rows = self.list_vault_secrets(None)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            match key.decrypt(&row.scope, &row.name, &row.ciphertext_b64) {
                Ok(value) => out.push(ResolvedVaultSecret {
                    scope: row.scope,
                    name: row.name,
                    label: row.label,
                    target_path: row.target_path,
                    value,
                }),
                Err(err) => {
                    tracing::warn!(
                        secret_id = %row.id,
                        scope = %row.scope.as_str(),
                        secret_name = %row.name,
                        error = %err,
                        "vault secret decryption failed during global resolution; failing closed"
                    );
                    return Err(StoreError::FailClosed {
                        detail: format!(
                            "failed to decrypt vault secret `{}` in scope `{}`",
                            row.name,
                            row.scope.as_str()
                        ),
                    });
                }
            }
        }
        Ok(out)
    }

    /// Delete a Vault secret by `id` and emit `vault.updated` (`status = "deleted"`).
    pub fn delete_vault_secret(
        &self,
        id: &str,
    ) -> Result<(VaultSecretRow, OutboxEvent), StoreError> {
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let existing = txn
            .query_row(
                &format!("SELECT {VAULT_SECRET_COLUMNS} FROM vault_secrets WHERE id = ?1"),
                params![id],
                secret_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("vault_secret:{id}"),
            })?;

        txn.execute("DELETE FROM vault_secrets WHERE id = ?1", params![id])
            .map_err(map_sqlite_write_error)?;

        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::VaultUpdated(VaultUpdated {
                scope: existing.scope.as_str(),
                status: VaultEventStatus::Deleted,
                thread_id: None,
            }),
        )?;

        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((existing, outbox))
    }

    /// Create a new pending `request_secret` row, cancelling any older pending request for `(thread_id, agent_id)`.
    pub fn create_vault_secret_request(
        &self,
        thread_id: &str,
        turn_id: Option<&str>,
        call_id: &str,
        agent_id: &str,
        prompt: Option<&str>,
        items: &[VaultRequestItemSpec],
    ) -> Result<(VaultSecretRequestRow, OutboxEvent), StoreError> {
        let now_ms = unix_millis(std::time::SystemTime::now());
        let items_json = serde_json::to_string(items).map_err(|err| StoreError::Internal {
            detail: format!("serialize vault request items: {err}"),
        })?;
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;

        txn.execute(
            "UPDATE vault_secret_requests
             SET status = 'cancelled', updated_at_ms = ?1
             WHERE thread_id = ?2 AND agent_id = ?3 AND status = 'pending'",
            params![now_ms, thread_id, agent_id],
        )
        .map_err(map_sqlite_write_error)?;

        let id = next_id("vault-req");
        txn.execute(
            "INSERT INTO vault_secret_requests
             (id, thread_id, turn_id, call_id, agent_id, prompt, items_json, status, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9)",
            params![
                id,
                thread_id,
                turn_id,
                call_id,
                agent_id,
                prompt,
                items_json,
                now_ms,
                now_ms
            ],
        )
        .map_err(map_sqlite_write_error)?;

        let row = txn
            .query_row(
                &format!("SELECT {VAULT_REQUEST_COLUMNS} FROM vault_secret_requests WHERE id = ?1"),
                params![id],
                request_from_row,
            )
            .map_err(map_sqlite_error)?;

        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::VaultUpdated(VaultUpdated {
                scope: VaultScope::Agent(agent_id.to_string()).as_str(),
                status: VaultEventStatus::Requested,
                thread_id: Some(thread_id.to_string()),
            }),
        )?;

        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((row, outbox))
    }

    pub fn get_vault_secret_request(
        &self,
        id: &str,
    ) -> Result<Option<VaultSecretRequestRow>, StoreError> {
        self.conn
            .query_row(
                &format!("SELECT {VAULT_REQUEST_COLUMNS} FROM vault_secret_requests WHERE id = ?1"),
                params![id],
                request_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    pub fn list_pending_vault_secret_requests(
        &self,
        thread_id: Option<&str>,
    ) -> Result<Vec<VaultSecretRequestRow>, StoreError> {
        let mut out = Vec::new();
        if let Some(tid) = thread_id {
            let mut stmt = self
                .conn
                .prepare(&format!(
                    "SELECT {VAULT_REQUEST_COLUMNS} FROM vault_secret_requests
                     WHERE thread_id = ?1 AND status = 'pending'
                     ORDER BY created_at_ms DESC, id DESC"
                ))
                .map_err(map_sqlite_error)?;
            let rows = stmt
                .query_map(params![tid], request_from_row)
                .map_err(map_sqlite_error)?;
            for row in rows {
                out.push(row.map_err(map_sqlite_error)?);
            }
        } else {
            let mut stmt = self
                .conn
                .prepare(&format!(
                    "SELECT {VAULT_REQUEST_COLUMNS} FROM vault_secret_requests
                     WHERE status = 'pending'
                     ORDER BY created_at_ms DESC, id DESC"
                ))
                .map_err(map_sqlite_error)?;
            let rows = stmt
                .query_map([], request_from_row)
                .map_err(map_sqlite_error)?;
            for row in rows {
                out.push(row.map_err(map_sqlite_error)?);
            }
        }
        Ok(out)
    }

    pub fn resolve_vault_secret_request(
        &self,
        id: &str,
        status: VaultRequestStatus,
    ) -> Result<(VaultSecretRequestRow, OutboxEvent), StoreError> {
        let now_ms = unix_millis(std::time::SystemTime::now());
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;

        let existing = txn
            .query_row(
                &format!("SELECT {VAULT_REQUEST_COLUMNS} FROM vault_secret_requests WHERE id = ?1"),
                params![id],
                request_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("vault_secret_request:{id}"),
            })?;

        if existing.status != VaultRequestStatus::Pending {
            return Err(StoreError::BadRequest {
                detail: format!(
                    "secret request `{id}` is already {}",
                    existing.status.as_str()
                ),
            });
        }

        txn.execute(
            "UPDATE vault_secret_requests SET status = ?1, updated_at_ms = ?2 WHERE id = ?3",
            params![status.as_str(), now_ms, id],
        )
        .map_err(map_sqlite_write_error)?;

        let updated = txn
            .query_row(
                &format!("SELECT {VAULT_REQUEST_COLUMNS} FROM vault_secret_requests WHERE id = ?1"),
                params![id],
                request_from_row,
            )
            .map_err(map_sqlite_error)?;

        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::VaultUpdated(VaultUpdated {
                scope: VaultScope::Agent(updated.agent_id.clone()).as_str(),
                status: vault_event_status(status),
                thread_id: Some(updated.thread_id.clone()),
            }),
        )?;

        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((updated, outbox))
    }

    /// Cancel any pending `request_secret` cards in `thread_id` (e.g. when the user sends a normal message).
    pub fn cancel_pending_vault_requests_for_thread(
        &self,
        thread_id: &str,
    ) -> Result<Option<OutboxEvent>, StoreError> {
        let now_ms = unix_millis(std::time::SystemTime::now());
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let pending_agent_id: Option<String> = txn
            .query_row(
                "SELECT agent_id FROM vault_secret_requests
                 WHERE thread_id = ?1 AND status = 'pending'
                 ORDER BY created_at_ms DESC, id DESC LIMIT 1",
                params![thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        let Some(agent_id) = pending_agent_id else {
            txn.commit().map_err(map_sqlite_write_error)?;
            return Ok(None);
        };
        txn.execute(
            "UPDATE vault_secret_requests
             SET status = 'cancelled', updated_at_ms = ?1
             WHERE thread_id = ?2 AND status = 'pending'",
            params![now_ms, thread_id],
        )
        .map_err(map_sqlite_write_error)?;
        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::VaultUpdated(VaultUpdated {
                scope: VaultScope::Agent(agent_id).as_str(),
                status: VaultEventStatus::Cancelled,
                thread_id: Some(thread_id.to_string()),
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(Some(outbox))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::store::NewAgentProfile;

    fn store() -> (tempfile::TempDir, SqliteStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = SqliteStore::open(dir.path().join("vault.sqlite")).expect("open");
        s.migrate().expect("migrate");
        (dir, s)
    }

    #[test]
    fn vault_secrets_crud_and_strict_agent_segmentation() {
        let (_dir, s) = store();
        let helios = s
            .create_agent_with_profile("Helios", NewAgentProfile::default())
            .expect("helios");
        let nyx = s
            .create_agent_with_profile("Nyx", NewAgentProfile::default())
            .expect("nyx");
        let key = VaultKey::from_ikm(b"test-vault-key");

        let helios_scope = VaultScope::Agent(helios.id.clone());
        let nyx_scope = VaultScope::Agent(nyx.id.clone());

        let ct_helios = key
            .encrypt(&helios_scope, "STRIPE_API_KEY", "helios-stripe-secret")
            .expect("enc");
        let ct_nyx = key
            .encrypt(&nyx_scope, "GIT_PAT", "nyx-git-pat")
            .expect("enc");

        s.upsert_vault_secret(
            &helios_scope,
            "STRIPE_API_KEY",
            "Stripe Key",
            None,
            Some(".config/stripe/key"),
            &ct_helios,
            None,
        )
        .expect("insert helios");
        s.upsert_vault_secret(&nyx_scope, "GIT_PAT", "Git PAT", None, None, &ct_nyx, None)
            .expect("insert nyx");

        let resolved_helios = s
            .resolve_vault_secrets_for_agent(&helios.id, &key)
            .expect("resolve helios");
        assert_eq!(resolved_helios.len(), 1);
        let by_name: BTreeMap<_, _> = resolved_helios
            .into_iter()
            .map(|r| (r.name.clone(), r))
            .collect();
        assert_eq!(by_name["STRIPE_API_KEY"].value, "helios-stripe-secret");
        assert_eq!(
            by_name["STRIPE_API_KEY"].target_path.as_deref(),
            Some(".config/stripe/key")
        );
        assert!(
            !by_name.contains_key("GIT_PAT"),
            "Helios must never see Nyx's secrets"
        );

        let resolved_nyx = s
            .resolve_vault_secrets_for_agent(&nyx.id, &key)
            .expect("resolve nyx");
        assert_eq!(resolved_nyx.len(), 1);
        assert_eq!(resolved_nyx[0].name, "GIT_PAT");
        assert_eq!(resolved_nyx[0].value, "nyx-git-pat");
    }

    #[test]
    fn vault_secret_requests_supersede_prior_pending_and_resolve() {
        let (_dir, s) = store();
        let agent = s
            .create_agent_with_profile("Helios", NewAgentProfile::default())
            .expect("agent");
        let thread = s.create_thread(&agent.id).expect("dm");

        let items = vec![VaultRequestItemSpec {
            name: "STRIPE_API_KEY".into(),
            label: "Stripe Key".into(),
            description: None,
            target_path: None,
            required: true,
        }];
        let (req1, _) = s
            .create_vault_secret_request(&thread.id, Some("t1"), "c1", &agent.id, None, &items)
            .expect("req1");
        let (req2, _) = s
            .create_vault_secret_request(&thread.id, Some("t2"), "c2", &agent.id, None, &items)
            .expect("req2");

        let req1_reloaded = s
            .get_vault_secret_request(&req1.id)
            .expect("get")
            .expect("exists");
        assert_eq!(req1_reloaded.status, VaultRequestStatus::Cancelled);

        let pending = s
            .list_pending_vault_secret_requests(Some(&thread.id))
            .expect("pending");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, req2.id);

        let (resolved, _) = s
            .resolve_vault_secret_request(&req2.id, VaultRequestStatus::Submitted)
            .expect("resolve");
        assert_eq!(resolved.status, VaultRequestStatus::Submitted);
    }

    #[test]
    fn save_vault_secret_updates_existing_id_and_reports_replaced_target_path() {
        let (_dir, s) = store();
        let helios = s
            .create_agent_with_profile("Helios", NewAgentProfile::default())
            .expect("helios");
        let scope = VaultScope::Agent(helios.id.clone());
        let key = VaultKey::from_ikm(b"test-vault-key");

        let ct1 = key
            .encrypt(&scope, "GITLAB_TOKEN", "glpat-initial")
            .expect("enc");
        let (created, old_path, _) = s
            .save_vault_secret(
                None,
                &scope,
                "GITLAB_TOKEN",
                "GITLAB_TOKEN",
                Some("Initial token"),
                Some(".config/gitlab/token"),
                &ct1,
                None,
            )
            .expect("save initial");
        assert!(old_path.is_none());

        let ct2 = key
            .encrypt(&scope, "GITLAB_PAT", "glpat-rotated")
            .expect("enc");
        let (updated, replaced_path, _) = s
            .save_vault_secret(
                Some(&created.id),
                &scope,
                "GITLAB_PAT",
                "GITLAB_PAT",
                Some("Renamed token"),
                Some(".config/gitlab/pat"),
                &ct2,
                None,
            )
            .expect("rename in place");
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.name, "GITLAB_PAT");
        assert_eq!(replaced_path.as_deref(), Some(".config/gitlab/token"));

        let all = s.list_vault_secrets_for_agent(&helios.id).expect("list");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "GITLAB_PAT");
    }

    #[test]
    fn resolve_vault_secrets_fails_closed_when_ciphertext_is_corrupted() {
        let (_dir, s) = store();
        let helios = s
            .create_agent_with_profile("Helios", NewAgentProfile::default())
            .expect("helios");
        let scope = VaultScope::Agent(helios.id.clone());
        let key = VaultKey::from_ikm(b"correct-vault-key");
        let wrong_key = VaultKey::from_ikm(b"wrong-vault-key");

        let ct = key
            .encrypt(&scope, "API_KEY", "sk-secret-value")
            .expect("enc");
        s.upsert_vault_secret(&scope, "API_KEY", "API_KEY", None, None, &ct, None)
            .expect("upsert");

        let err = s
            .resolve_vault_secrets_for_agent(&helios.id, &wrong_key)
            .expect_err("decryption failure must fail closed rather than returning empty secrets");
        assert!(matches!(err, StoreError::FailClosed { .. }), "got {err:?}");
        let err_all = s
            .resolve_all_vault_secrets(&wrong_key)
            .expect_err("resolve_all_vault_secrets must also fail closed");
        assert!(
            matches!(err_all, StoreError::FailClosed { .. }),
            "got {err_all:?}"
        );
    }
}
