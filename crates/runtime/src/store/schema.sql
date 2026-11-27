PRAGMA foreign_keys = ON;

-- SQLite persistence MVP (agents / threads / messages).
-- BYOK, MCP server secrets, and grant tokens are NOT stored as plaintext columns here.
-- Server-side settings encryption is a green follow-up; this slice is conversation metadata only.

CREATE TABLE IF NOT EXISTS agents (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    persona TEXT NOT NULL DEFAULT '',
    sandbox_uid INTEGER NOT NULL DEFAULT 20001
);

CREATE TABLE IF NOT EXISTS agent_uid_sequence (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    last_uid INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS threads (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL DEFAULT 'agent' CHECK (kind IN ('agent', 'group')),
    agent_id TEXT REFERENCES agents (id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    summary TEXT NOT NULL DEFAULT '',
    summary_through_id TEXT,
    CHECK (
        (kind = 'agent' AND agent_id IS NOT NULL)
        OR (kind = 'group' AND agent_id IS NULL)
    )
);

CREATE INDEX IF NOT EXISTS idx_threads_agent_id ON threads (agent_id);

-- At most one private 1:1 (DM) thread per agent.
CREATE UNIQUE INDEX IF NOT EXISTS idx_threads_one_agent_dm ON threads (agent_id) WHERE kind = 'agent';

CREATE TABLE IF NOT EXISTS thread_members (
    thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    PRIMARY KEY (thread_id, agent_id)
);

CREATE INDEX IF NOT EXISTS idx_thread_members_agent_id ON thread_members (agent_id);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY NOT NULL,
    thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'system')),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL,
    agent_id TEXT REFERENCES agents (id) ON DELETE SET NULL,
    turn_status TEXT
);

CREATE INDEX IF NOT EXISTS idx_messages_thread_id ON messages (thread_id);
CREATE INDEX IF NOT EXISTS idx_messages_thread_cursor
    ON messages (thread_id, created_at DESC, id DESC);

-- Agent↔agent private inbox (hors canal); group_thread_id scopes delivery on canal turns.
CREATE TABLE IF NOT EXISTS agent_peer_inbox (
    id TEXT PRIMARY KEY NOT NULL,
    group_thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    from_agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    to_agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    body TEXT NOT NULL,
    priority_wake INTEGER NOT NULL CHECK (priority_wake IN (0, 1)),
    delivered INTEGER NOT NULL DEFAULT 0 CHECK (delivered IN (0, 1)),
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_peer_inbox_to_delivered
    ON agent_peer_inbox (group_thread_id, to_agent_id, delivered, created_at);
CREATE INDEX IF NOT EXISTS idx_agent_peer_inbox_thread_cursor
    ON agent_peer_inbox (group_thread_id, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_agent_peer_inbox_recipient_cursor
    ON agent_peer_inbox (group_thread_id, to_agent_id, created_at DESC, id DESC);

-- Per-recipient peer inbox compaction on a group thread (summary + watermark on peer ids).
CREATE TABLE IF NOT EXISTS agent_peer_compaction (
    group_thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    to_agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    summary TEXT NOT NULL DEFAULT '',
    summary_through_peer_id TEXT,
    PRIMARY KEY (group_thread_id, to_agent_id)
);

-- Durable turn records, FIFO queue ordering, and request idempotency.
CREATE TABLE IF NOT EXISTS turns (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('agent', 'group')),
    agent_id TEXT REFERENCES agents (id) ON DELETE CASCADE,
    user_message_id TEXT NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    user_body TEXT NOT NULL DEFAULT '',
    skill_id TEXT,
    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'completed', 'failed', 'interrupted')),
    error_code TEXT,
    assistant_message_id TEXT,
    assistant_reply TEXT,
    attempt_count INTEGER NOT NULL DEFAULT 1,
    idempotency_key TEXT,
    request_hash TEXT,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_turns_thread_fifo
    ON turns (thread_id, status, seq);

CREATE UNIQUE INDEX IF NOT EXISTS idx_turns_one_running_per_thread
    ON turns (thread_id) WHERE status = 'running';

CREATE UNIQUE INDEX IF NOT EXISTS idx_turns_idempotency_key
    ON turns (idempotency_key) WHERE idempotency_key IS NOT NULL;

-- Transactional event outbox for SSE cursor replay and gap detection.
CREATE TABLE IF NOT EXISTS event_outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type TEXT NOT NULL,
    thread_id TEXT,
    agent_id TEXT,
    payload_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_event_outbox_thread_seq
    ON event_outbox (thread_id, seq);

-- Durable tool audit: one row per tool decision, committed before execution.
CREATE TABLE IF NOT EXISTS tool_audit_log (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    turn_id TEXT,
    thread_id TEXT,
    agent_id TEXT NOT NULL,
    call_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    audit_token TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('allowed', 'refused', 'asked')),
    rule_id TEXT,
    refuse_reason TEXT,
    outcome_status TEXT NOT NULL CHECK (outcome_status IN
        ('pending', 'awaiting_approval', 'refused', 'rejected_by_user', 'executed', 'failed', 'timed_out', 'interrupted')),
    ok INTEGER,
    arguments_json TEXT NOT NULL,
    result_summary TEXT,
    created_at TEXT NOT NULL,
    finished_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_tool_audit_turn ON tool_audit_log (turn_id, seq);
CREATE INDEX IF NOT EXISTS idx_tool_audit_agent ON tool_audit_log (agent_id, seq);
CREATE INDEX IF NOT EXISTS idx_tool_audit_thread_agent ON tool_audit_log (thread_id, agent_id, seq);

CREATE TABLE IF NOT EXISTS crew_routines (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('agent', 'circle')),
    target_id TEXT NOT NULL,
    schedule_kind TEXT NOT NULL CHECK (schedule_kind IN ('interval', 'daily', 'weekly', 'cron', 'once')),
    schedule_expr TEXT NOT NULL,
    prompt TEXT NOT NULL,
    skill_id TEXT,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused', 'parked', 'completed')),
    running INTEGER NOT NULL DEFAULT 0 CHECK (running IN (0, 1)),
    next_run_at_ms INTEGER,
    last_run_at_ms INTEGER,
    last_run_status TEXT CHECK (last_run_status IS NULL OR last_run_status IN ('running', 'completed', 'silent', 'failed')),
    last_run_summary TEXT,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_crew_routines_due
    ON crew_routines (status, running, next_run_at_ms);

CREATE TABLE IF NOT EXISTS crew_routine_runs (
    id TEXT PRIMARY KEY NOT NULL,
    routine_id TEXT NOT NULL REFERENCES crew_routines (id) ON DELETE CASCADE,
    trigger_kind TEXT NOT NULL CHECK (trigger_kind IN ('schedule', 'manual', 'agent')),
    status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'silent', 'failed')),
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    turn_id TEXT,
    summary TEXT,
    error_code TEXT
);

CREATE INDEX IF NOT EXISTS idx_crew_routine_runs_routine_started
    ON crew_routine_runs (routine_id, started_at_ms DESC, id DESC);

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

CREATE TABLE IF NOT EXISTS permission_rules (
    id TEXT PRIMARY KEY NOT NULL,
    scope TEXT NOT NULL,
    vector TEXT NOT NULL CHECK (vector IN ('workspace', 'shell', 'browser', 'mcp', 'routine')),
    matcher TEXT NOT NULL,
    effect TEXT NOT NULL CHECK (effect IN ('allow', 'ask', 'deny')),
    thread_id TEXT REFERENCES threads (id) ON DELETE CASCADE,
    expires_at_ms INTEGER,
    source TEXT NOT NULL DEFAULT 'ui',
    description TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_permission_rules_unique_key
    ON permission_rules (scope, vector, matcher, COALESCE(thread_id, ''));

CREATE INDEX IF NOT EXISTS idx_permission_rules_scope_vector
    ON permission_rules (scope, vector, updated_at_ms DESC);

CREATE TABLE IF NOT EXISTS tool_approval_requests (
    id TEXT PRIMARY KEY NOT NULL,
    thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    turn_id TEXT,
    routine_id TEXT,
    routine_title TEXT,
    call_id TEXT NOT NULL,
    audit_seq INTEGER,
    agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    origin_agent_id TEXT,
    tool_name TEXT NOT NULL,
    vector TEXT NOT NULL CHECK (vector IN ('workspace', 'shell', 'browser', 'mcp', 'routine')),
    risk_tier TEXT NOT NULL CHECK (risk_tier IN ('tier0_read', 'tier1_local_write', 'tier2_external_write', 'tier3_destructive')),
    rule_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    suggested_matcher TEXT,
    arguments_json TEXT NOT NULL,
    edited_arguments_json TEXT,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'edited', 'rejected', 'superseded')),
    steer_note TEXT,
    checkpoint_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tool_approval_requests_status
    ON tool_approval_requests (status, created_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_tool_approval_requests_thread
    ON tool_approval_requests (thread_id, status, created_at_ms DESC);

CREATE UNIQUE INDEX IF NOT EXISTS idx_tool_approvals_one_pending_per_agent_thread
    ON tool_approval_requests (thread_id, agent_id) WHERE status = 'pending';

CREATE TABLE IF NOT EXISTS workspace_edit_journal (
    id TEXT PRIMARY KEY NOT NULL,
    turn_id TEXT,
    thread_id TEXT,
    call_id TEXT NOT NULL,
    agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    tool_name TEXT NOT NULL,
    path TEXT NOT NULL,
    existed_before INTEGER NOT NULL CHECK (existed_before IN (0, 1)),
    before_content TEXT,
    after_content TEXT,
    added_lines INTEGER NOT NULL DEFAULT 0,
    removed_lines INTEGER NOT NULL DEFAULT 0,
    after_rev TEXT NOT NULL,
    reversible INTEGER NOT NULL DEFAULT 1 CHECK (reversible IN (0, 1)),
    reverted_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_workspace_edit_journal_agent
    ON workspace_edit_journal (agent_id, created_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_workspace_edit_journal_thread
    ON workspace_edit_journal (thread_id, created_at_ms DESC);

-- Persistent per-(thread, agent) structured working plan (`update_plan` built-in tool).
CREATE TABLE IF NOT EXISTS agent_working_plans (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    objective TEXT NOT NULL DEFAULT '',
    constraints_json TEXT NOT NULL DEFAULT '[]',
    steps_json TEXT NOT NULL DEFAULT '[]',
    notes TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL,
    PRIMARY KEY (thread_id, agent_id)
);

CREATE INDEX IF NOT EXISTS idx_agent_working_plans_agent
    ON agent_working_plans (agent_id, updated_at DESC);

-- Full-text search index over archived non-system messages (`search_thread_history` built-in tool).
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    message_id UNINDEXED,
    thread_id UNINDEXED,
    role UNINDEXED,
    body,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TRIGGER IF NOT EXISTS trg_messages_fts_insert
AFTER INSERT ON messages
WHEN NEW.role != 'system' AND length(trim(NEW.body)) > 0
BEGIN
    INSERT INTO messages_fts(rowid, message_id, thread_id, role, body)
    VALUES (NEW.rowid, NEW.id, NEW.thread_id, NEW.role, NEW.body);
END;

CREATE TRIGGER IF NOT EXISTS trg_messages_fts_delete
AFTER DELETE ON messages
WHEN OLD.role != 'system'
BEGIN
    DELETE FROM messages_fts WHERE rowid = OLD.rowid;
END;

CREATE TRIGGER IF NOT EXISTS trg_messages_fts_update
AFTER UPDATE OF body, role ON messages
BEGIN
    DELETE FROM messages_fts WHERE rowid = OLD.rowid;
    INSERT INTO messages_fts(rowid, message_id, thread_id, role, body)
    SELECT NEW.rowid, NEW.id, NEW.thread_id, NEW.role, NEW.body
    WHERE NEW.role != 'system' AND length(trim(NEW.body)) > 0;
END;

-- Out-of-context full tool output archive (bounded ring buffer per (thread_id, agent_id)).
CREATE TABLE IF NOT EXISTS tool_archives (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    call_id TEXT NOT NULL,
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    turn_id TEXT,
    audit_seq INTEGER,
    tool_name TEXT NOT NULL,
    cmd_digest TEXT,
    is_mutating INTEGER NOT NULL DEFAULT 0 CHECK (is_mutating IN (0, 1)),
    ok INTEGER NOT NULL CHECK (ok IN (0, 1)),
    exit_code INTEGER,
    timed_out INTEGER NOT NULL DEFAULT 0 CHECK (timed_out IN (0, 1)),
    raw_output TEXT NOT NULL,
    char_len INTEGER NOT NULL,
    line_count INTEGER NOT NULL,
    truncated INTEGER NOT NULL DEFAULT 0 CHECK (truncated IN (0, 1)),
    created_at TEXT NOT NULL,
    UNIQUE (thread_id, agent_id, call_id)
);

CREATE INDEX IF NOT EXISTS idx_tool_archives_thread_agent_seq
    ON tool_archives (thread_id, agent_id, seq DESC);

CREATE INDEX IF NOT EXISTS idx_tool_archives_cmd_digest
    ON tool_archives (thread_id, agent_id, cmd_digest, seq DESC)
    WHERE cmd_digest IS NOT NULL;

-- Runtime-attested verified facts scoped to (thread_id, agent_id).
CREATE TABLE IF NOT EXISTS agent_verified_facts (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    fact_key TEXT NOT NULL,
    fact_value TEXT NOT NULL,
    step_id TEXT,
    source_call_id TEXT NOT NULL,
    source_seq INTEGER,
    source_tool_name TEXT NOT NULL,
    source_ok INTEGER NOT NULL CHECK (source_ok IN (0, 1)),
    source_exit_code INTEGER,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (thread_id, agent_id, fact_key)
);

CREATE INDEX IF NOT EXISTS idx_agent_verified_facts_thread_agent
    ON agent_verified_facts (thread_id, agent_id, updated_at ASC);

