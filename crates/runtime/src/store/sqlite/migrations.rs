//! Immutable migration IDs and atomic legacy adoption, including safe parent-table rebuilds.
use super::{SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error};

pub const LATEST_SCHEMA_VERSION: u32 = 14;
const MIGRATIONS: [&str; 14] = [
    "conversation_ledger_and_legacy_adoption",
    "application_authentication_sessions",
    "durable_turns_and_idempotency",
    "transactional_event_outbox",
    "durable_tool_audit",
    "transcript_pagination_indexes",
    "drop_routine_fire_state",
    "crew_routines_and_runs",
    "vault_secrets_and_requests",
    "permissions_approvals_and_edit_journal",
    "agents_diacritic_folded_names",
    "tool_audit_result_summary_and_thread_index",
    "working_plans_and_messages_fts5",
    "tool_archives_and_verified_facts",
];

fn history_error(detail: &str) -> StoreError {
    StoreError::MigrationHistory {
        detail: detail.to_owned(),
    }
}

impl SqliteStore {
    /// Current committed schema version, stored transactionally in SQLite's header.
    pub fn schema_version(&self) -> Result<u32, StoreError> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(map_sqlite_error)?;
        u32::try_from(version).map_err(|_| history_error("invalid user_version"))
    }

    fn validate_migration_history(&self) -> Result<u32, StoreError> {
        let version = self.schema_version()?;
        if version > LATEST_SCHEMA_VERSION {
            return Err(StoreError::UnsupportedSchema {
                found: version,
                supported: LATEST_SCHEMA_VERSION,
            });
        }
        if !self.table_exists("schema_migrations")? {
            return if version == 0 {
                Ok(0)
            } else {
                Err(history_error(
                    "user_version has no matching migration journal",
                ))
            };
        }
        let mut statement = self
            .conn
            .prepare("SELECT version, name FROM schema_migrations ORDER BY version")
            .map_err(map_sqlite_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(map_sqlite_error)?;
        let mut expected = 1;
        for row in rows {
            let (recorded, name) = row.map_err(map_sqlite_error)?;
            if recorded > LATEST_SCHEMA_VERSION {
                return Err(StoreError::UnsupportedSchema {
                    found: recorded,
                    supported: LATEST_SCHEMA_VERSION,
                });
            }
            if recorded != expected
                || MIGRATIONS.get((recorded - 1) as usize).copied() != Some(name.as_str())
            {
                return Err(history_error(
                    "migration journal is not a recognized contiguous prefix",
                ));
            }
            expected += 1;
        }
        if expected - 1 != version {
            return Err(history_error("migration journal and user_version disagree"));
        }
        Ok(version)
    }

    fn check_foreign_key_integrity(&self) -> Result<(), StoreError> {
        let mut statement = self
            .conn
            .prepare("PRAGMA foreign_key_check")
            .map_err(map_sqlite_error)?;
        if statement
            .query([])
            .map_err(map_sqlite_error)?
            .next()
            .map_err(map_sqlite_error)?
            .is_some()
        {
            return Err(history_error(
                "foreign key violations prevent schema adoption",
            ));
        }
        Ok(())
    }

    pub(super) fn run_migrations(
        &self,
        #[cfg(test)] failure: Option<u32>,
    ) -> Result<(), StoreError> {
        if !self.conn.is_autocommit() {
            return Err(history_error(
                "migrations require a connection outside a transaction",
            ));
        }
        let version = {
            // Header version and journal rows must come from the same read snapshot; otherwise
            // a concurrent commit between the two reads can look like corrupted history.
            let snapshot = self
                .conn
                .unchecked_transaction()
                .map_err(map_sqlite_error)?;
            let version = self.validate_migration_history()?;
            if version == LATEST_SCHEMA_VERSION {
                self.check_foreign_key_integrity()?;
            }
            snapshot.commit().map_err(map_sqlite_error)?;
            version
        };
        if version == LATEST_SCHEMA_VERSION {
            return Ok(());
        }
        // Parent-table reconstruction must not cascade-delete existing child rows. This pragma
        // must be changed before BEGIN; integrity is checked before every migration commits.
        self.conn
            .pragma_update(None, "foreign_keys", false)
            .map_err(map_sqlite_error)?;
        let result = (|| {
            loop {
                let txn = rusqlite::Transaction::new_unchecked(
                    &self.conn,
                    rusqlite::TransactionBehavior::Immediate,
                )
                .map_err(map_sqlite_write_error)?;
                // Another connection may have completed migrations after initial discovery.
                // Re-read under the write lock before deciding which version to apply.
                let current = self.validate_migration_history()?;
                if current == LATEST_SCHEMA_VERSION {
                    self.check_foreign_key_integrity()?;
                    txn.commit().map_err(map_sqlite_write_error)?;
                    return Ok(());
                }
                let next = current + 1;
                match next {
                    1 => self.adopt_legacy_conversations()?,
                    2 => self.migrate_auth_sessions()?,
                    3 => self.migrate_durable_turns()?,
                    4 => self.migrate_event_outbox()?,
                    5 => self.migrate_tool_audit()?,
                    6 => self.migrate_transcript_pagination_indexes()?,
                    7 => self.migrate_drop_routine_fire_state()?,
                    8 => self.migrate_crew_routines()?,
                    9 => self.migrate_vault_secrets()?,
                    10 => self.migrate_permissions_and_governance()?,
                    11 => self.migrate_agents_name_normalized()?,
                    12 => self.migrate_tool_audit_result_summary()?,
                    13 => self.migrate_working_plans_and_messages_fts()?,
                    14 => self.migrate_tool_archives_and_verified_facts()?,
                    _ => return Err(history_error("unregistered migration")),
                }
                #[cfg(test)]
                if failure == Some(next) {
                    return Err(history_error("injected migration interruption"));
                }
                self.check_foreign_key_integrity()?;
                txn.execute_batch("CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY NOT NULL CHECK (version > 0), name TEXT NOT NULL UNIQUE);")
                    .map_err(map_sqlite_write_error)?;
                txn.execute(
                    "INSERT INTO schema_migrations(version, name) VALUES (?1, ?2)",
                    rusqlite::params![next, MIGRATIONS[(next - 1) as usize]],
                )
                .map_err(map_sqlite_write_error)?;
                txn.pragma_update(None, "user_version", next)
                    .map_err(map_sqlite_write_error)?;
                txn.commit().map_err(map_sqlite_write_error)?;
                if next == LATEST_SCHEMA_VERSION {
                    self.ensure_performance_indexes()?;
                    return Ok(());
                }
            }
        })();
        let restored = self.enable_foreign_keys();
        result.and(restored)
    }

    /// Create hot-path composite indexes idempotently without bumping `LATEST_SCHEMA_VERSION`.
    fn ensure_performance_indexes(&self) -> Result<(), StoreError> {
        if self.table_exists("tool_audit_log")? {
            self.conn
                .execute_batch(
                    "CREATE INDEX IF NOT EXISTS idx_tool_audit_thread_agent ON tool_audit_log (thread_id, agent_id, seq);",
                )
                .map_err(map_sqlite_write_error)?;
        }
        if self.table_exists("tool_archives")? {
            self.conn
                .execute_batch(
                    "CREATE INDEX IF NOT EXISTS idx_tool_archives_thread_agent_seq ON tool_archives (thread_id, agent_id, seq DESC);",
                )
                .map_err(map_sqlite_write_error)?;
        }
        if self.table_exists("agent_peer_inbox")? {
            self.conn
                .execute_batch(
                    "CREATE INDEX IF NOT EXISTS idx_agent_peer_inbox_to_delivered ON agent_peer_inbox (group_thread_id, to_agent_id, delivered, created_at);",
                )
                .map_err(map_sqlite_write_error)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn migrate_with_failure(&self, version: u32) -> Result<(), StoreError> {
        self.run_migrations(Some(version))
    }

    fn migrate_transcript_pagination_indexes(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(
                "
                CREATE INDEX IF NOT EXISTS idx_messages_thread_cursor
                    ON messages (thread_id, created_at DESC, id DESC);
                CREATE INDEX IF NOT EXISTS idx_agent_peer_inbox_thread_cursor
                    ON agent_peer_inbox (group_thread_id, created_at DESC, id DESC);
                CREATE INDEX IF NOT EXISTS idx_agent_peer_inbox_recipient_cursor
                    ON agent_peer_inbox (group_thread_id, to_agent_id, created_at DESC, id DESC);
                ",
            )
            .map_err(map_sqlite_write_error)
    }

    fn migrate_drop_routine_fire_state(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(
                "
                DROP TABLE IF EXISTS routine_fire_state;
                DROP TABLE IF EXISTS routines;
                DROP INDEX IF EXISTS idx_routines_agent_id;
                ",
            )
            .map_err(map_sqlite_write_error)
    }

    fn adopt_legacy_conversations(&self) -> Result<(), StoreError> {
        // Bootstrap only missing core tables. Indexes referencing newer columns are applied
        // after legacy transformations, never before the columns exist.
        self.conn.execute_batch("CREATE TABLE IF NOT EXISTS agents (
            id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, created_at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS threads (
            id TEXT PRIMARY KEY NOT NULL, agent_id TEXT REFERENCES agents(id) ON DELETE CASCADE, created_at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS messages (
            id TEXT PRIMARY KEY NOT NULL, thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
            role TEXT NOT NULL CHECK(role IN ('user', 'assistant', 'system')), body TEXT NOT NULL, created_at TEXT NOT NULL);")
            .map_err(map_sqlite_write_error)?;
        self.migrate_drop_routine_fire_state()?;
        self.migrate_threads_group_support()?;
        self.migrate_messages_agent_attribution()?;
        self.migrate_messages_turn_status()?;
        self.migrate_threads_compaction_summary()?;
        self.migrate_threads_title()?;
        self.migrate_agents_profile()?;
        self.migrate_agent_peer_inbox()?;
        self.migrate_agent_peer_compaction()?;
        self.migrate_one_agent_dm_per_agent()?;
        self.migrate_agent_memory_ledger()?;
        self.migrate_agent_dream_job()?;
        self.migrate_agent_dream_message_cursor()?;
        self.migrate_agents_name_normalized()?;
        self.migrate_agents_sandbox_uid()?;
        self.migrate_message_attachments()?;
        self.conn
            .execute_batch(super::super::schema_sql())
            .map_err(map_sqlite_write_error)
    }
}
