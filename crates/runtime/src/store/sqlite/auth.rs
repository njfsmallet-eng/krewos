//! Session tokens are stored only as SHA-256 digests, scoped to the configured credentials.
use super::{SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error};
use rusqlite::{OptionalExtension, params};

impl SqliteStore {
    pub(crate) fn migrate_auth_sessions(&self) -> Result<(), StoreError> {
        self.conn.execute_batch("CREATE TABLE IF NOT EXISTS auth_sessions (
            token_hash BLOB PRIMARY KEY NOT NULL, scope BLOB NOT NULL, created_at_ms INTEGER NOT NULL,
            expires_at_ms INTEGER NOT NULL CHECK (expires_at_ms > created_at_ms));
            CREATE INDEX IF NOT EXISTS idx_auth_session_expiry ON auth_sessions(expires_at_ms);")
            .map_err(map_sqlite_write_error)
    }

    pub(crate) fn insert_auth_session(
        &self,
        digest: &[u8; 32],
        scope: &[u8; 32],
        now: i64,
        expiry: i64,
    ) -> Result<(), StoreError> {
        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;
        txn.execute(
            "DELETE FROM auth_sessions WHERE expires_at_ms <= ?1 OR scope != ?2",
            params![now, scope.as_slice()],
        )
        .map_err(map_sqlite_write_error)?;
        txn.execute("DELETE FROM auth_sessions WHERE token_hash IN (SELECT token_hash FROM auth_sessions ORDER BY created_at_ms DESC LIMIT -1 OFFSET 63)", []).map_err(map_sqlite_write_error)?;
        txn.execute("INSERT INTO auth_sessions(token_hash, scope, created_at_ms, expires_at_ms) VALUES (?1, ?2, ?3, ?4)", params![digest.as_slice(), scope.as_slice(), now, expiry]).map_err(map_sqlite_write_error)?;
        txn.commit().map_err(map_sqlite_write_error)
    }

    pub(crate) fn auth_session_valid(
        &self,
        digest: &[u8; 32],
        scope: &[u8; 32],
        now: i64,
    ) -> Result<bool, StoreError> {
        Ok(self.conn.query_row("SELECT 1 FROM auth_sessions WHERE token_hash = ?1 AND scope = ?2 AND expires_at_ms > ?3", params![digest.as_slice(), scope.as_slice(), now], |_| Ok(())).optional().map_err(map_sqlite_error)?.is_some())
    }

    pub(crate) fn delete_auth_session(&self, digest: &[u8; 32]) -> Result<(), StoreError> {
        self.conn
            .execute(
                "DELETE FROM auth_sessions WHERE token_hash = ?1",
                [digest.as_slice()],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(())
    }
}
