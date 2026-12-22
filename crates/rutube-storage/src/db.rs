use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use directories::ProjectDirs;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use rutube_core::{
    AppSettings, ChannelId, CoreError, Playlist, PlaylistItem, Result, Subscription, VideoId,
    VideoSummary, WatchHistoryEntry,
};
use tracing::debug;

use crate::import::parse_subscriptions;
use crate::migrations::{
    WATCH_LATER_PLAYLIST_NAME, current_version, db_err, now_unix_millis, now_unix_secs,
    run_migrations,
};

const APP_SETTINGS_KEY: &str = "app_settings";

/// Thread-safe, cheaply cloneable SQLite storage handle for `RuTube` local state.
#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

impl fmt::Debug for Storage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Storage").finish_non_exhaustive()
    }
}

impl Storage {
    /// Opens (or creates) the default database at `<data_dir>/rutube.db`.
    pub fn open_default() -> Result<Self> {
        let project_dirs = ProjectDirs::from("dev", "rutube", "RuTube").ok_or_else(|| {
            CoreError::Storage("could not determine platform data directory".to_owned())
        })?;
        let db_path = project_dirs.data_dir().join("rutube.db");
        Self::open_path(db_path)
    }

    /// Opens (or creates) a SQLite database at `path`, creating parent directories automatically.
    pub fn open_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        create_private_db_file(path)?;
        debug!(path = %path.display(), "opening RuTube SQLite storage");
        let conn = Connection::open(path).map_err(db_err)?;
        let storage = Self::init_connection(conn)?;
        #[cfg(unix)]
        restrict_db_files(path)?;
        Ok(storage)
    }

    /// Opens an ephemeral in-memory SQLite database (intended for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        Self::init_connection(conn)
    }

    fn init_connection(mut conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -2000;",
        )
        .map_err(db_err)?;
        run_migrations(&mut conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Returns the currently applied schema version.
    pub fn schema_version(&self) -> Result<i64> {
        let conn = self.conn.lock();
        current_version(&conn)
    }

    // -------------------------------------------------------------------------
    // Subscriptions
    // -------------------------------------------------------------------------

    /// Inserts or updates a local channel subscription.
    pub fn subscribe(&self, sub: &Subscription) -> Result<()> {
        let conn = self.conn.lock();
        upsert_subscription(&conn, sub, false)
    }

    /// Inserts or updates a channel subscription synced from a signed-in `YouTube` account.
    /// Existing local subscriptions stay marked local so signing out preserves them.
    pub fn subscribe_synced(&self, sub: &Subscription) -> Result<()> {
        let conn = self.conn.lock();
        upsert_subscription(&conn, sub, true)
    }

    /// Removes all subscriptions and playlist items that were synced from a `YouTube` account,
    /// leaving locally created entries intact.
    pub fn clear_synced_youtube_data(&self) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute(
            "DELETE FROM subscriptions WHERE synced_from_youtube = 1",
            [],
        )
        .map_err(db_err)?;
        tx.execute(
            "DELETE FROM playlist_items WHERE synced_from_youtube = 1",
            [],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    /// Removes a channel subscription if present.
    pub fn unsubscribe(&self, channel_id: &ChannelId) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM subscriptions WHERE channel_id = ?1",
            params![channel_id.as_str()],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Returns `true` if the user is subscribed to `channel_id`.
    pub fn is_subscribed(&self, channel_id: &ChannelId) -> Result<bool> {
        let conn = self.conn.lock();
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM subscriptions WHERE channel_id = ?1",
                params![channel_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        Ok(exists.is_some())
    }

    /// Lists all subscriptions ordered by most recently subscribed, then channel name.
    pub fn list_subscriptions(&self) -> Result<Vec<Subscription>> {
        let conn = self.conn.lock();
        let raw_rows = query_mapped_rows(
            &conn,
            "SELECT channel_id, channel_name, avatar_url, subscribed_at
             FROM subscriptions
             ORDER BY subscribed_at DESC, channel_name COLLATE NOCASE ASC",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;

        raw_rows
            .into_iter()
            .map(|(channel_id, channel_name, avatar_url, subscribed_at): (String, String, Option<String>, i64)| {
                Ok(Subscription {
                    channel_id: ChannelId::new(channel_id)?,
                    channel_name,
                    avatar_url,
                    subscribed_at,
                })
            })
            .collect()
    }

    /// Parses subscriptions from `YouTube` Takeout CSV, `NewPipe` JSON, or OPML XML
    /// and upserts them in a single transaction, returning the number of imported entries.
    pub fn import_subscriptions_from_str(&self, content: &str) -> Result<usize> {
        let subscriptions = parse_subscriptions(content)?;
        if subscriptions.is_empty() {
            return Ok(0);
        }

        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(db_err)?;
        for sub in &subscriptions {
            upsert_subscription(&tx, sub, false)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(subscriptions.len())
    }

    // -------------------------------------------------------------------------
    // Watch History & Resume Position
    // -------------------------------------------------------------------------

    /// Inserts or updates a watch history entry.
    pub fn record_watch(&self, entry: &WatchHistoryEntry) -> Result<()> {
        let conn = self.conn.lock();
        let resume_secs = sanitize_resume_secs(entry.resume_secs);
        let duration_secs = entry.duration_secs.map(|d| d as i64);
        let channel_id = entry.channel_id.as_ref().map(ChannelId::as_str);

        conn.execute(
            "INSERT INTO watch_history (
                 video_id, title, channel_name, channel_id,
                 thumbnail_url, duration_secs, resume_secs, watched_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(video_id) DO UPDATE SET
                 title = excluded.title,
                 channel_name = excluded.channel_name,
                 channel_id = excluded.channel_id,
                 thumbnail_url = excluded.thumbnail_url,
                 duration_secs = excluded.duration_secs,
                 resume_secs = excluded.resume_secs,
                 watched_at = excluded.watched_at",
            params![
                entry.video_id.as_str(),
                entry.title,
                entry.channel_name,
                channel_id,
                entry.thumbnail_url,
                duration_secs,
                resume_secs,
                entry.watched_at,
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Updates the saved playback resume position (in seconds) for a watched video.
    pub fn update_resume_position(&self, video_id: &VideoId, resume_secs: f64) -> Result<()> {
        let conn = self.conn.lock();
        let clean_secs = sanitize_resume_secs(resume_secs);
        conn.execute(
            "UPDATE watch_history SET resume_secs = ?1 WHERE video_id = ?2",
            params![clean_secs, video_id.as_str()],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Returns the saved resume position (in seconds) for `video_id`, if present in history.
    pub fn get_resume_position(&self, video_id: &VideoId) -> Result<Option<f64>> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT resume_secs FROM watch_history WHERE video_id = ?1",
            params![video_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)
    }

    /// Lists up to `limit` watch history entries ordered by most recently watched first.
    pub fn list_watch_history(&self, limit: usize) -> Result<Vec<WatchHistoryEntry>> {
        let conn = self.conn.lock();
        let raw_rows = query_mapped_rows(
            &conn,
            "SELECT video_id, title, channel_name, channel_id,
                    thumbnail_url, duration_secs, resume_secs, watched_at
             FROM watch_history
             ORDER BY watched_at DESC, rowid DESC
             LIMIT ?1",
            params![limit as i64],
            |row| Ok((VideoMetaRow::from_row(row)?, row.get(6)?, row.get(7)?)),
        )?;

        raw_rows
            .into_iter()
            .map(|(meta, resume_secs, watched_at)| meta.into_watch_history(resume_secs, watched_at))
            .collect()
    }

    /// Deletes a single video from watch history.
    pub fn remove_from_history(&self, video_id: &VideoId) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM watch_history WHERE video_id = ?1",
            params![video_id.as_str()],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Clears all entries from watch history.
    pub fn clear_watch_history(&self) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM watch_history", [])
            .map_err(db_err)?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Playlists & Watch Later
    // -------------------------------------------------------------------------

    /// Lists all playlists with their item counts (`Watch Later` listed first).
    pub fn list_playlists(&self) -> Result<Vec<Playlist>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT p.id, p.name, p.created_at, COUNT(pi.video_id) AS item_count
                 FROM playlists p
                 LEFT JOIN playlist_items pi ON pi.playlist_id = p.id
                 GROUP BY p.id, p.name, p.created_at
                 ORDER BY CASE WHEN p.name = ?1 THEN 0 ELSE 1 END, p.created_at ASC, p.id ASC",
            )
            .map_err(db_err)?;

        let rows = stmt
            .query_map(params![WATCH_LATER_PLAYLIST_NAME], |row| {
                let count: i64 = row.get(3)?;
                Ok(Playlist {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: row.get(2)?,
                    item_count: usize::try_from(count).unwrap_or(0),
                })
            })
            .map_err(db_err)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(db_err)?;

        Ok(rows)
    }

    /// Creates a new uniquely named playlist.
    pub fn create_playlist(&self, name: &str) -> Result<Playlist> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Storage(
                "playlist name cannot be empty".to_owned(),
            ));
        }

        let created_at = now_unix_secs();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO playlists (name, created_at) VALUES (?1, ?2)",
            params![trimmed, created_at],
        )
        .map_err(db_err)?;

        let id = conn.last_insert_rowid();
        Ok(Playlist {
            id,
            name: trimmed.to_owned(),
            created_at,
            item_count: 0,
        })
    }

    /// Deletes a playlist and cascades deletion to all of its items.
    pub fn delete_playlist(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM playlists WHERE id = ?1", params![id])
            .map_err(db_err)?;
        Ok(())
    }

    /// Adds (or updates) a video in the specified playlist.
    pub fn add_to_playlist(&self, playlist_id: i64, video: &VideoSummary) -> Result<()> {
        let conn = self.conn.lock();
        insert_playlist_item(&conn, playlist_id, video, false)
    }

    /// Removes a video from the specified playlist.
    pub fn remove_from_playlist(&self, playlist_id: i64, video_id: &VideoId) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM playlist_items WHERE playlist_id = ?1 AND video_id = ?2",
            params![playlist_id, video_id.as_str()],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Lists all items in a playlist ordered by most recently added first.
    pub fn list_playlist_items(&self, playlist_id: i64) -> Result<Vec<PlaylistItem>> {
        let conn = self.conn.lock();
        let raw_rows = query_mapped_rows(
            &conn,
            "SELECT video_id, title, channel_name, channel_id,
                    thumbnail_url, duration_secs, playlist_id, added_at
             FROM playlist_items
             WHERE playlist_id = ?1
             ORDER BY added_at DESC, rowid DESC",
            params![playlist_id],
            |row| Ok((VideoMetaRow::from_row(row)?, row.get(6)?, row.get(7)?)),
        )?;

        raw_rows
            .into_iter()
            .map(|(meta, item_playlist_id, added_at)| {
                Ok(PlaylistItem {
                    playlist_id: item_playlist_id,
                    video: meta.into_video_summary()?,
                    added_at,
                })
            })
            .collect()
    }

    /// Returns the ID of the default `"Watch Later"` playlist (creating it if missing).
    pub fn watch_later_playlist_id(&self) -> Result<i64> {
        let conn = self.conn.lock();
        ensure_watch_later_id(&conn)
    }

    /// Toggles `video` membership in `"Watch Later"`, returning `true` if added or `false` if removed.
    pub fn toggle_watch_later(&self, video: &VideoSummary) -> Result<bool> {
        let conn = self.conn.lock();
        let wl_id = ensure_watch_later_id(&conn)?;
        if playlist_contains_video(&conn, wl_id, &video.id)? {
            conn.execute(
                "DELETE FROM playlist_items WHERE playlist_id = ?1 AND video_id = ?2",
                params![wl_id, video.id.as_str()],
            )
            .map_err(db_err)?;
            Ok(false)
        } else {
            insert_playlist_item(&conn, wl_id, video, false)?;
            Ok(true)
        }
    }

    /// Adds a video synced from `YouTube` `"Watch Later"` (`VLWL`), returning `true` if it was
    /// newly inserted. Existing local Watch Later entries are kept marked local.
    pub fn add_synced_watch_later(&self, video: &VideoSummary) -> Result<bool> {
        let conn = self.conn.lock();
        let wl_id = ensure_watch_later_id(&conn)?;
        let already_present = playlist_contains_video(&conn, wl_id, &video.id)?;
        insert_playlist_item(&conn, wl_id, video, true)?;
        Ok(!already_present)
    }

    /// Returns `true` if `video_id` is currently in the `"Watch Later"` playlist.
    pub fn is_in_watch_later(&self, video_id: &VideoId) -> Result<bool> {
        let conn = self.conn.lock();
        let wl_id = ensure_watch_later_id(&conn)?;
        playlist_contains_video(&conn, wl_id, video_id)
    }

    // -------------------------------------------------------------------------
    // Search History
    // -------------------------------------------------------------------------

    /// Records a search query, bumping its recency if it already exists.
    pub fn record_search(&self, query: &str) -> Result<()> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(());
        }

        let conn = self.conn.lock();
        let latest: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(searched_at), 0) FROM search_history",
                [],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        let ts = now_unix_millis().max(latest.saturating_add(1));

        conn.execute(
            "INSERT INTO search_history (query, searched_at)
             VALUES (?1, ?2)
             ON CONFLICT(query) DO UPDATE SET searched_at = excluded.searched_at",
            params![trimmed, ts],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Returns up to `limit` recent search queries ordered most-recent first.
    pub fn recent_searches(&self, limit: usize) -> Result<Vec<String>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT query FROM search_history
                 ORDER BY searched_at DESC
                 LIMIT ?1",
            )
            .map_err(db_err)?;

        let rows = stmt
            .query_map(params![limit as i64], |row| row.get(0))
            .map_err(db_err)?
            .collect::<std::result::Result<Vec<String>, _>>()
            .map_err(db_err)?;
        Ok(rows)
    }

    /// Clears all stored search history.
    pub fn clear_search_history(&self) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM search_history", [])
            .map_err(db_err)?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Settings
    // -------------------------------------------------------------------------

    /// Loads persisted [`AppSettings`], returning [`AppSettings::default()`] if none are saved yet.
    pub fn load_settings(&self) -> Result<AppSettings> {
        let conn = self.conn.lock();
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM kv_settings WHERE key = ?1",
                params![APP_SETTINGS_KEY],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;

        match raw {
            Some(json) => serde_json::from_str(&json)
                .map_err(|e| CoreError::Storage(format!("failed to parse app settings: {e}"))),
            None => Ok(AppSettings::default()),
        }
    }

    /// Persists [`AppSettings`] as JSON in `kv_settings`.
    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let json = serde_json::to_string(settings)
            .map_err(|e| CoreError::Storage(format!("failed to serialize app settings: {e}")))?;

        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO kv_settings (key, value)
             VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![APP_SETTINGS_KEY, json],
        )
        .map_err(db_err)?;
        Ok(())
    }
}

fn upsert_subscription(
    conn: &Connection,
    sub: &Subscription,
    synced_from_youtube: bool,
) -> Result<()> {
    conn.execute(
        "INSERT INTO subscriptions (
             channel_id, channel_name, avatar_url, subscribed_at, synced_from_youtube
         )
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(channel_id) DO UPDATE SET
             channel_name = excluded.channel_name,
             avatar_url = COALESCE(excluded.avatar_url, subscriptions.avatar_url),
             subscribed_at = excluded.subscribed_at,
             synced_from_youtube = MIN(
                 subscriptions.synced_from_youtube,
                 excluded.synced_from_youtube
             )",
        params![
            sub.channel_id.as_str(),
            sub.channel_name,
            sub.avatar_url,
            sub.subscribed_at,
            i64::from(synced_from_youtube),
        ],
    )
    .map_err(db_err)?;
    Ok(())
}

fn playlist_contains_video(
    conn: &Connection,
    playlist_id: i64,
    video_id: &VideoId,
) -> Result<bool> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM playlist_items WHERE playlist_id = ?1 AND video_id = ?2",
            params![playlist_id, video_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)?;
    Ok(exists.is_some())
}

fn ensure_watch_later_id(conn: &Connection) -> Result<i64> {
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM playlists WHERE name = ?1",
            params![WATCH_LATER_PLAYLIST_NAME],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)?
    {
        return Ok(id);
    }

    let now = now_unix_secs();
    conn.execute(
        "INSERT INTO playlists (name, created_at) VALUES (?1, ?2)",
        params![WATCH_LATER_PLAYLIST_NAME, now],
    )
    .map_err(db_err)?;
    Ok(conn.last_insert_rowid())
}

fn insert_playlist_item(
    conn: &Connection,
    playlist_id: i64,
    video: &VideoSummary,
    synced_from_youtube: bool,
) -> Result<()> {
    let added_at = now_unix_secs();
    let duration_secs = video.duration_secs.map(|d| d as i64);
    let channel_id = video.channel_id.as_ref().map(ChannelId::as_str);

    conn.execute(
        "INSERT INTO playlist_items (
             playlist_id, video_id, title, channel_name, channel_id,
             thumbnail_url, duration_secs, added_at, synced_from_youtube
         )
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(playlist_id, video_id) DO UPDATE SET
             title = excluded.title,
             channel_name = excluded.channel_name,
             channel_id = excluded.channel_id,
             thumbnail_url = excluded.thumbnail_url,
             duration_secs = excluded.duration_secs,
             added_at = excluded.added_at,
             synced_from_youtube = MIN(
                 playlist_items.synced_from_youtube,
                 excluded.synced_from_youtube
             )",
        params![
            playlist_id,
            video.id.as_str(),
            video.title,
            video.channel_name,
            channel_id,
            video.thumbnail_url,
            duration_secs,
            added_at,
            i64::from(synced_from_youtube),
        ],
    )
    .map_err(db_err)?;
    Ok(())
}

fn sanitize_resume_secs(secs: f64) -> f64 {
    if secs.is_finite() {
        secs.max(0.0)
    } else {
        0.0
    }
}

fn query_mapped_rows<T, P, F>(
    conn: &Connection,
    sql: &str,
    params: P,
    mut map_row: F,
) -> Result<Vec<T>>
where
    P: rusqlite::Params,
    F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
{
    let mut stmt = conn.prepare(sql).map_err(db_err)?;
    let rows = stmt
        .query_map(params, |row| map_row(row))
        .map_err(db_err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(db_err)?;
    Ok(rows)
}

#[cfg(unix)]
fn create_private_db_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    if !path.exists() {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn restrict_file_mode(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if path.exists() {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(unix)]
fn restrict_db_files(path: &Path) -> Result<()> {
    restrict_file_mode(path)?;
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        restrict_file_mode(Path::new(&sidecar))?;
    }
    Ok(())
}

struct VideoMetaRow {
    video_id: String,
    title: String,
    channel_name: String,
    channel_id: Option<String>,
    thumbnail_url: String,
    duration_secs: Option<i64>,
}

struct ParsedVideoMeta {
    video_id: VideoId,
    title: String,
    channel_name: String,
    channel_id: Option<ChannelId>,
    thumbnail_url: String,
    duration_secs: Option<u64>,
}

impl VideoMetaRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            video_id: row.get(0)?,
            title: row.get(1)?,
            channel_name: row.get(2)?,
            channel_id: row.get(3)?,
            thumbnail_url: row.get(4)?,
            duration_secs: row.get(5)?,
        })
    }

    fn into_parsed(self) -> Result<ParsedVideoMeta> {
        let channel_id = self
            .channel_id
            .filter(|raw| !raw.trim().is_empty())
            .map(ChannelId::new)
            .transpose()?;
        Ok(ParsedVideoMeta {
            video_id: VideoId::parse(&self.video_id)?,
            title: self.title,
            channel_name: self.channel_name,
            channel_id,
            thumbnail_url: self.thumbnail_url,
            duration_secs: self.duration_secs.and_then(|d| u64::try_from(d).ok()),
        })
    }

    fn into_watch_history(self, resume_secs: f64, watched_at: i64) -> Result<WatchHistoryEntry> {
        let parsed = self.into_parsed()?;
        Ok(WatchHistoryEntry {
            video_id: parsed.video_id,
            title: parsed.title,
            channel_name: parsed.channel_name,
            channel_id: parsed.channel_id,
            thumbnail_url: parsed.thumbnail_url,
            duration_secs: parsed.duration_secs,
            resume_secs,
            watched_at,
        })
    }

    fn into_video_summary(self) -> Result<VideoSummary> {
        let parsed = self.into_parsed()?;
        Ok(VideoSummary {
            id: parsed.video_id,
            title: parsed.title,
            channel_name: parsed.channel_name,
            channel_id: parsed.channel_id,
            channel_avatar_url: None,
            thumbnail_url: parsed.thumbnail_url,
            duration_secs: parsed.duration_secs,
            view_count: None,
            published_text: None,
            is_live: false,
            is_short: false,
            is_members_only: false,
        })
    }
}
