use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use rutube_core::{CoreError, Result};
use tracing::debug;

/// Latest schema version applied by [`run_migrations`].
pub const SCHEMA_VERSION: i64 = 2;

/// Name of the default built-in "Watch Later" playlist seeded on initialization.
pub const WATCH_LATER_PLAYLIST_NAME: &str = "Watch Later";

const MIGRATION_V2_SQL: &str = "
ALTER TABLE subscriptions ADD COLUMN synced_from_youtube INTEGER NOT NULL DEFAULT 0;
ALTER TABLE playlist_items ADD COLUMN synced_from_youtube INTEGER NOT NULL DEFAULT 0;
";

const MIGRATION_V1_SQL: &str = "
CREATE TABLE IF NOT EXISTS subscriptions (
    channel_id TEXT PRIMARY KEY,
    channel_name TEXT NOT NULL,
    avatar_url TEXT,
    subscribed_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS watch_history (
    video_id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    channel_name TEXT NOT NULL,
    channel_id TEXT,
    thumbnail_url TEXT NOT NULL,
    duration_secs INTEGER,
    resume_secs REAL NOT NULL DEFAULT 0.0,
    watched_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS playlists (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS playlist_items (
    playlist_id INTEGER NOT NULL,
    video_id TEXT NOT NULL,
    title TEXT NOT NULL,
    channel_name TEXT NOT NULL,
    channel_id TEXT,
    thumbnail_url TEXT NOT NULL,
    duration_secs INTEGER,
    added_at INTEGER NOT NULL,
    PRIMARY KEY (playlist_id, video_id),
    FOREIGN KEY (playlist_id) REFERENCES playlists(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS search_history (
    query TEXT PRIMARY KEY,
    searched_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS kv_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_subscriptions_subscribed_at
    ON subscriptions(subscribed_at DESC);

CREATE INDEX IF NOT EXISTS idx_watch_history_watched_at
    ON watch_history(watched_at DESC);

CREATE INDEX IF NOT EXISTS idx_playlist_items_added_at
    ON playlist_items(playlist_id, added_at DESC);

CREATE INDEX IF NOT EXISTS idx_search_history_searched_at
    ON search_history(searched_at DESC);
";

/// Runs all pending schema migrations idempotently inside transactions.
pub fn run_migrations(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_version (
            version INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )
    .map_err(db_err)?;

    let current = current_version(conn)?;
    debug!(
        current_version = current,
        target_version = SCHEMA_VERSION,
        "checking SQLite schema version"
    );

    if current < 1 {
        let now = now_unix_secs();
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute_batch(MIGRATION_V1_SQL).map_err(db_err)?;
        tx.execute(
            "INSERT OR IGNORE INTO playlists (name, created_at) VALUES (?1, ?2)",
            params![WATCH_LATER_PLAYLIST_NAME, now],
        )
        .map_err(db_err)?;
        tx.execute(
            "INSERT INTO schema_version (version, applied_at) VALUES (?1, ?2)",
            params![1_i64, now],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        debug!("applied schema migration v1");
    }

    if current < 2 {
        let now = now_unix_secs();
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute_batch(MIGRATION_V2_SQL).map_err(db_err)?;
        tx.execute(
            "INSERT INTO schema_version (version, applied_at) VALUES (?1, ?2)",
            params![2_i64, now],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        debug!("applied schema migration v2");
    }

    Ok(())
}

/// Returns the highest applied migration version, or `0` if none have run yet.
pub fn current_version(conn: &Connection) -> Result<i64> {
    conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_version",
        [],
        |row| row.get(0),
    )
    .map_err(db_err)
}

pub(crate) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub(crate) fn now_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn db_err(err: rusqlite::Error) -> CoreError {
    CoreError::Storage(err.to_string())
}
