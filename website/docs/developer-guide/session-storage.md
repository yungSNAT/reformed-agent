# Session Storage

Hermes Agent uses a SQLite database (`~/.reformed-agent/sessions.db`) to keep session
metadata, message history and model configuration across CLI and gateway
sessions.

Source files:

- `crates/hermes-agent/src/session_persistence.rs`: schema, search index, pruning and repair
- `crates/hermes-agent/src/session_persistence/session_io.rs`: saving, loading, titles and rewind
- `crates/hermes-tools/src/backends/session_search.rs`: full-text search


## Architecture Overview

```
~/.reformed-agent/sessions.db (SQLite)
├── sessions        One row for each session
├── messages        Message history of each session
├── messages_fts    FTS5 index of message content
├── request_usage   Token counts of each model request
└── state_meta      Key/value table (for example, the time of the last automatic prune)
```

Key design decisions:
- **FTS5 virtual table** for fast text search across all session messages
- **Session lineage** through `parent_session_id` (for example, after compression)
- **Platform tagging** (`cli`, `telegram`, `discord` and so on) for filtering


## SQLite Schema

The core tables are in `CORE_SCHEMA_SQL` in `session_persistence.rs`.

### Sessions Table

```sql
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    model TEXT,
    platform TEXT DEFAULT 'cli',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    title TEXT,
    message_count INTEGER DEFAULT 0,
    system_prompt TEXT,
    parent_session_id TEXT,
    model_config TEXT,
    end_reason TEXT,
    ended_at TEXT,
    rewind_count INTEGER NOT NULL DEFAULT 0,
    spent_usd REAL NOT NULL DEFAULT 0,
    budget_pending INTEGER NOT NULL DEFAULT 0
);
```

### Messages Table

```sql
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT,
    tool_call_id TEXT,
    name TEXT,
    tool_calls TEXT,
    reasoning_content TEXT,
    created_at TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1,
    FOREIGN KEY (session_id) REFERENCES sessions(id)
);

CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id);
CREATE INDEX IF NOT EXISTS idx_messages_session_active
    ON messages(session_id, active, id);
```

Notes:
- `tool_calls` holds a JSON string
- Times are RFC 3339 text

### Request Usage Table

```sql
CREATE TABLE IF NOT EXISTS request_usage (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    provider TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    prompt_tokens INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
```

### FTS5 Full-Text Search

```sql
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    content,
    session_id UNINDEXED,
    role UNINDEXED,
    content='messages',
    content_rowid='id'
);
```

The index keeps no copy of the text. 3 triggers (`messages_ai`, `messages_ad`
and `messages_au`) update it when a message is added, deleted or changed. If the
SQLite library has no FTS5, sessions are still saved, without the index.


## Schema Changes

There is no schema version number. Each time Hermes prepares the database, it
checks that the tables, indexes and columns are there. If anything is missing,
it does this in one transaction:

1. It runs `CORE_SCHEMA_SQL`, which creates only the tables and indexes that do not exist.
2. It adds each missing newer column with `ALTER TABLE ... ADD COLUMN`.

It then restores the search index's triggers if they are missing. If the insert
trigger was missing, it also rebuilds the index from `messages`.

To add a column, put it in `CORE_SCHEMA_SQL` for new databases, and in
`base_schema_ready` and `init_schema_in_tx` for existing ones.


## Write Contention Handling

Several Hermes processes can share one `sessions.db`:

- A connection waits up to 30 seconds for another process's lock before it fails (`BUSY_TIMEOUT`).
- Schema changes use `BEGIN IMMEDIATE` transactions, so lock contention shows at the start.
- Pruning deletes about 200 sessions in each transaction, so other writers get the lock in between (`PRUNE_BATCH`).


## Common Operations

From the terminal:

```bash
reformed sessions list                       # List saved snapshot files
reformed sessions export <session-id>        # Export a saved snapshot file
reformed sessions delete <session-id>        # Delete a session and its messages
reformed sessions prune 30                   # Delete snapshot files older than 30 days
reformed sessions stats                      # Show snapshot directory statistics
```

`list` and `export` read JSON snapshot files in `sessions/`, not `sessions.db`. Gateway conversations that exist only in `sessions.db` do not appear in `list`, and `export` reports them as not found. `prune` also removes eligible snapshot files only, leaving rows in `sessions.db` intact; use automatic database pruning (`sessions.auto_prune`) to remove old database history.

From Rust, open the store with the Hermes home folder:

```rust
use hermes_agent::session_persistence::SessionPersistence;

let store = SessionPersistence::new(hermes_config::hermes_home());
let messages = store.load_session("sess_abc123")?;
let title = store.get_session_title("sess_abc123")?;
```


## Full-Text Search

The `session_search` tool searches `messages_fts` and ranks matches with
`bm25`. Its parameters are:

| Parameter | Meaning |
|-----------|---------|
| `query` | The words to find. Leave it out to list recent sessions |
| `role_filter` | Comma-separated roles to include, such as `user,assistant` |
| `limit` | The number of sessions to return (default 3, maximum 5) |
| `current_session_id` | Leaves the current session's own lineage out of the results |


## Session Lineage

Sessions can form chains through `parent_session_id`.

### Query: Find Session Lineage

```sql
-- Find all ancestors of a session
WITH RECURSIVE lineage AS (
    SELECT * FROM sessions WHERE id = ?
    UNION ALL
    SELECT s.* FROM sessions s
    JOIN lineage l ON s.id = l.parent_session_id
)
SELECT id, title, created_at, parent_session_id FROM lineage;
```

### Query: Token Usage Statistics

```sql
SELECT
    model,
    COUNT(DISTINCT session_id) AS session_count,
    SUM(prompt_tokens) AS total_prompt,
    SUM(completion_tokens) AS total_completion
FROM request_usage
GROUP BY model
ORDER BY total_prompt DESC;
```


## Cleanup

Automatic pruning at start-up is off by default. Turn it on in `config.yaml`:

```yaml
sessions:
  auto_prune: true
  retention_days: 90          # keep sessions updated in the last 90 days
  vacuum_after_prune: true    # shrink the file when sessions were deleted
```


## Database Location

Default path: `~/.reformed-agent/sessions.db`

The database is in the Hermes home folder, which the `HERMES_HOME` environment
variable can change.
