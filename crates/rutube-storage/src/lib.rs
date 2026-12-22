pub mod cache;
pub mod db;
pub mod import;
pub mod migrations;

pub use cache::ThumbnailCache;
pub use db::Storage;
pub use import::{parse_newpipe_json, parse_opml, parse_subscriptions, parse_takeout_csv};
pub use migrations::{SCHEMA_VERSION, WATCH_LATER_PLAYLIST_NAME};

#[cfg(test)]
mod tests {
    use rutube_core::{
        AppSettings, ChannelId, Result, SponsorCategory, StreamQuality, Subscription, VideoId,
        VideoSummary, WatchHistoryEntry,
    };

    use super::*;

    fn sample_video(id: &str, title: &str) -> Result<VideoSummary> {
        let vid = VideoId::parse(id)?;
        Ok(VideoSummary {
            thumbnail_url: vid.default_thumbnail_url(),
            id: vid,
            title: title.to_owned(),
            channel_name: "Rust Channel".to_owned(),
            channel_id: Some(ChannelId::new("UC_rust_channel_001")?),
            channel_avatar_url: None,
            duration_secs: Some(612),
            view_count: Some(42_000),
            published_text: Some("2 days ago".to_owned()),
            is_live: false,
            is_short: false,
            is_members_only: false,
        })
    }

    #[test]
    fn migrations_seed_watch_later_and_are_idempotent_on_disk() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("nested").join("rutube.db");

        {
            let storage = Storage::open_path(&db_path)?;
            assert_eq!(storage.schema_version()?, SCHEMA_VERSION);

            let playlists = storage.list_playlists()?;
            assert_eq!(playlists.len(), 1);
            assert_eq!(playlists[0].name, WATCH_LATER_PLAYLIST_NAME);
            assert_eq!(playlists[0].item_count, 0);
        }

        // Re-opening the same database should keep schema_version and not duplicate Watch Later.
        let reopened = Storage::open_path(&db_path)?;
        assert_eq!(reopened.schema_version()?, SCHEMA_VERSION);
        let playlists = reopened.list_playlists()?;
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].name, WATCH_LATER_PLAYLIST_NAME);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn open_path_restricts_sqlite_file_permissions_to_owner_only() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("private.db");

        {
            let _storage = Storage::open_path(&db_path)?;
            let mode = std::fs::metadata(&db_path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "new DB file should be 0600, got {mode:o}");
        }

        // Simulate an existing world-readable DB file and ensure re-opening hardens it to 0600.
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644))?;
        let _reopened = Storage::open_path(&db_path)?;
        let mode = std::fs::metadata(&db_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "reopened DB file should be 0600, got {mode:o}");
        Ok(())
    }

    #[test]
    fn subscriptions_crud_and_upsert() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ch1 = ChannelId::new("UC1111111111111111111111")?;
        let ch2 = ChannelId::new("UC2222222222222222222222")?;

        assert!(!storage.is_subscribed(&ch1)?);

        storage.subscribe(&Subscription {
            channel_id: ch1.clone(),
            channel_name: "Alpha".to_owned(),
            avatar_url: Some("https://example.com/a.jpg".to_owned()),
            subscribed_at: 100,
        })?;
        storage.subscribe(&Subscription {
            channel_id: ch2.clone(),
            channel_name: "Beta".to_owned(),
            avatar_url: None,
            subscribed_at: 200,
        })?;

        assert!(storage.is_subscribed(&ch1)?);
        let list = storage.list_subscriptions()?;
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].channel_id, ch2);
        assert_eq!(list[1].channel_id, ch1);

        // Re-subscribing with avatar_url = None preserves existing avatar_url.
        storage.subscribe(&Subscription {
            channel_id: ch1.clone(),
            channel_name: "Alpha Updated".to_owned(),
            avatar_url: None,
            subscribed_at: 300,
        })?;
        let updated = storage.list_subscriptions()?;
        assert_eq!(updated[0].channel_id, ch1);
        assert_eq!(updated[0].channel_name, "Alpha Updated");
        assert_eq!(
            updated[0].avatar_url.as_deref(),
            Some("https://example.com/a.jpg")
        );

        storage.unsubscribe(&ch1)?;
        assert!(!storage.is_subscribed(&ch1)?);
        assert_eq!(storage.list_subscriptions()?.len(), 1);
        Ok(())
    }

    #[test]
    fn watch_history_and_resume_positions() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let v1 = VideoId::parse("dQw4w9WgXcQ")?;
        let v2 = VideoId::parse("9bZkp7q19f0")?;

        assert_eq!(storage.get_resume_position(&v1)?, None);

        storage.record_watch(&WatchHistoryEntry {
            video_id: v1.clone(),
            title: "First Video".to_owned(),
            channel_name: "Chan A".to_owned(),
            channel_id: Some(ChannelId::new("UC_A")?),
            thumbnail_url: v1.default_thumbnail_url(),
            duration_secs: Some(212),
            resume_secs: 15.5,
            watched_at: 1_000,
        })?;
        storage.record_watch(&WatchHistoryEntry {
            video_id: v2.clone(),
            title: "Second Video".to_owned(),
            channel_name: "Chan B".to_owned(),
            channel_id: None,
            thumbnail_url: v2.default_thumbnail_url(),
            duration_secs: Some(253),
            resume_secs: 0.0,
            watched_at: 2_000,
        })?;

        let history = storage.list_watch_history(10)?;
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].video_id, v2);
        assert_eq!(history[1].video_id, v1);

        let limited = storage.list_watch_history(1)?;
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].video_id, v2);

        storage.update_resume_position(&v1, 123.75)?;
        assert_eq!(storage.get_resume_position(&v1)?, Some(123.75));

        // Negative or non-finite resume values clamp to 0.0.
        storage.update_resume_position(&v1, -10.0)?;
        assert_eq!(storage.get_resume_position(&v1)?, Some(0.0));
        storage.update_resume_position(&v1, f64::NAN)?;
        assert_eq!(storage.get_resume_position(&v1)?, Some(0.0));

        storage.remove_from_history(&v2)?;
        assert_eq!(storage.list_watch_history(10)?.len(), 1);

        storage.clear_watch_history()?;
        assert_eq!(storage.list_watch_history(10)?, Vec::new());
        Ok(())
    }

    #[test]
    fn watch_history_tolerates_blank_channel_id_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("blank_channel.db");
        let storage = Storage::open_path(&db_path)?;

        let conn = rusqlite::Connection::open(&db_path)
            .map_err(|e| rutube_core::CoreError::Storage(e.to_string()))?;
        conn.execute(
            "INSERT INTO watch_history (
                video_id, title, channel_name, channel_id,
                thumbnail_url, duration_secs, resume_secs, watched_at
             ) VALUES ('dQw4w9WgXcQ', 'Test Track', 'Music', '', 'https://img/1.jpg', 212, 42.0, 1700000000)",
            [],
        )
        .map_err(|e| rutube_core::CoreError::Storage(e.to_string()))?;
        drop(conn);

        let rows = storage.list_watch_history(10)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].video_id.as_str(), "dQw4w9WgXcQ");
        assert!(rows[0].channel_id.is_none());
        Ok(())
    }

    #[test]
    fn playlists_watch_later_and_cascade_delete() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let v1 = sample_video("dQw4w9WgXcQ", "Rust Async Deep Dive")?;
        let v2 = sample_video("jNQXAC9IVRw", "Me at the Zoo")?;

        let wl_id = storage.watch_later_playlist_id()?;
        assert!(!storage.is_in_watch_later(&v1.id)?);

        // Toggle Watch Later on -> true, then off -> false.
        assert!(storage.toggle_watch_later(&v1)?);
        assert!(storage.is_in_watch_later(&v1.id)?);
        assert_eq!(storage.list_playlist_items(wl_id)?.len(), 1);

        assert!(!storage.toggle_watch_later(&v1)?);
        assert!(!storage.is_in_watch_later(&v1.id)?);
        assert_eq!(storage.list_playlist_items(wl_id)?, Vec::new());

        // Custom playlist operations.
        assert!(storage.create_playlist("   ").is_err());
        let favs = storage.create_playlist("Favorites")?;
        assert!(storage.create_playlist("Favorites").is_err());

        storage.add_to_playlist(favs.id, &v1)?;
        storage.add_to_playlist(favs.id, &v2)?;

        let items = storage.list_playlist_items(favs.id)?;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].video.id, v2.id);
        assert_eq!(items[1].video.id, v1.id);

        let playlists = storage.list_playlists()?;
        assert_eq!(playlists.len(), 2);
        assert_eq!(playlists[0].name, WATCH_LATER_PLAYLIST_NAME);
        assert_eq!(playlists[1].name, "Favorites");
        assert_eq!(playlists[1].item_count, 2);

        storage.remove_from_playlist(favs.id, &v1.id)?;
        assert_eq!(storage.list_playlist_items(favs.id)?.len(), 1);

        // Deleting playlist cascades to playlist_items.
        storage.delete_playlist(favs.id)?;
        assert_eq!(storage.list_playlist_items(favs.id)?, Vec::new());
        assert_eq!(storage.list_playlists()?.len(), 1);
        Ok(())
    }

    #[test]
    fn search_history_ordering_dedup_and_clear() -> Result<()> {
        let storage = Storage::open_in_memory()?;

        storage.record_search("   ")?;
        assert_eq!(storage.recent_searches(10)?, Vec::<String>::new());

        storage.record_search("rust gpui")?;
        storage.record_search("sqlite wal")?;
        storage.record_search("tokio runtime")?;
        assert_eq!(
            storage.recent_searches(10)?,
            vec!["tokio runtime", "sqlite wal", "rust gpui"]
        );

        // Re-searching an earlier query bumps it to the top.
        storage.record_search("rust gpui")?;
        assert_eq!(
            storage.recent_searches(2)?,
            vec!["rust gpui", "tokio runtime"]
        );

        storage.clear_search_history()?;
        assert_eq!(storage.recent_searches(10)?, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn settings_default_and_persistence() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        assert_eq!(storage.load_settings()?, AppSettings::default());

        let custom = AppSettings {
            default_quality: StreamQuality::P2160,
            default_volume: 0.65,
            default_speed: 1.5,
            sponsorblock_enabled: false,
            sponsorblock_categories: vec![SponsorCategory::Sponsor, SponsorCategory::Outro],
            auto_play_next: false,
            save_watch_history: false,
            subtitles_enabled: true,
            preferred_subtitle_lang: "ja".to_owned(),
            dark_theme: false,
            yt_dlp_path: Some("/opt/homebrew/bin/yt-dlp".to_owned()),
            ..AppSettings::default()
        };

        storage.save_settings(&custom)?;
        assert_eq!(storage.load_settings()?, custom);
        Ok(())
    }

    #[test]
    fn import_takeout_csv_with_quotes_and_commas() -> Result<()> {
        let csv = "\u{feff}Channel Id,Channel Url,Channel Title\r\n\
                   UC_x5XG1OV2P6uZZ5FSM9Ttw,http://www.youtube.com/channel/UC_x5XG1OV2P6uZZ5FSM9Ttw,\"Google, Inc. \"\"Developers\"\"\"\r\n\
                   UCXuqSBlHAE6Xw-yeJA0Tunw,http://www.youtube.com/channel/UCXuqSBlHAE6Xw-yeJA0Tunw,Linus Tech Tips\r\n\
                   UCXuqSBlHAE6Xw-yeJA0Tunw,http://www.youtube.com/channel/UCXuqSBlHAE6Xw-yeJA0Tunw,Duplicate Row\r\n";

        let parsed = parse_takeout_csv(csv)?;
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].channel_id.as_str(), "UC_x5XG1OV2P6uZZ5FSM9Ttw");
        assert_eq!(parsed[0].channel_name, "Google, Inc. \"Developers\"");
        assert_eq!(parsed[1].channel_id.as_str(), "UCXuqSBlHAE6Xw-yeJA0Tunw");
        assert_eq!(parsed[1].channel_name, "Linus Tech Tips");

        let storage = Storage::open_in_memory()?;
        let imported = storage.import_subscriptions_from_str(csv)?;
        assert_eq!(imported, 2);
        assert!(storage.is_subscribed(&ChannelId::new("UC_x5XG1OV2P6uZZ5FSM9Ttw")?)?);
        Ok(())
    }

    #[test]
    fn import_newpipe_json() -> Result<()> {
        let json = r#"{
            "app_version": "0.27.0",
            "app_version_int": 998,
            "subscriptions": [
                {
                    "service_id": 0,
                    "url": "https://www.youtube.com/channel/UC_x5XG1OV2P6uZZ5FSM9Ttw",
                    "name": "Google for Developers"
                },
                {
                    "service_id": 0,
                    "url": "https://www.youtube.com/@NoBoilerplate",
                    "name": "No Boilerplate"
                }
            ]
        }"#;

        let parsed = parse_newpipe_json(json)?;
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].channel_id.as_str(), "UC_x5XG1OV2P6uZZ5FSM9Ttw");
        assert_eq!(parsed[0].channel_name, "Google for Developers");
        assert_eq!(parsed[1].channel_id.as_str(), "@NoBoilerplate");
        assert_eq!(parsed[1].channel_name, "No Boilerplate");

        let storage = Storage::open_in_memory()?;
        let count = storage.import_subscriptions_from_str(json)?;
        assert_eq!(count, 2);
        assert_eq!(storage.list_subscriptions()?.len(), 2);
        Ok(())
    }

    #[test]
    fn import_opml_xml_with_entities() -> Result<()> {
        let opml = r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="1.1">
  <body>
    <outline text="YouTube Subscriptions" title="YouTube Subscriptions">
      <outline text="Ben &amp; Jerry&#39;s" title="Ben &amp; Jerry&#39;s" type="rss"
               xmlUrl="https://www.youtube.com/feeds/videos.xml?channel_id=UC_ben_jerry_123" />
      <outline text="Jon Gjengset" type="rss"
               xmlUrl='https://www.youtube.com/feeds/videos.xml?channel_id=UC_iD0x9B_2_0_test' />
    </outline>
  </body>
</opml>"#;

        let parsed = parse_opml(opml)?;
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].channel_id.as_str(), "UC_ben_jerry_123");
        assert_eq!(parsed[0].channel_name, "Ben & Jerry's");
        assert_eq!(parsed[1].channel_id.as_str(), "UC_iD0x9B_2_0_test");
        assert_eq!(parsed[1].channel_name, "Jon Gjengset");

        let storage = Storage::open_in_memory()?;
        let count = storage.import_subscriptions_from_str(opml)?;
        assert_eq!(count, 2);
        assert!(storage.is_subscribed(&ChannelId::new("UC_ben_jerry_123")?)?);
        Ok(())
    }

    #[test]
    fn thumbnail_cache_put_get_clear_and_case_sensitivity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = ThumbnailCache::new(dir.path().join("thumbnails"))?;

        let key_a = "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg";
        let key_b = "https://i.ytimg.com/vi/dqw4w9wgxcq/hqdefault.jpg";
        let weird_key = "../../etc/passwd?foo=bar&baz=1";

        assert_eq!(cache.get(key_a), None);

        cache.put(key_a, b"jpeg-bytes-A")?;
        cache.put(key_b, b"jpeg-bytes-B")?;
        cache.put(weird_key, b"safe-bytes")?;

        assert_eq!(cache.get(key_a).as_deref(), Some(b"jpeg-bytes-A".as_slice()));
        assert_eq!(cache.get(key_b).as_deref(), Some(b"jpeg-bytes-B".as_slice()));
        assert_eq!(
            cache.get(weird_key).as_deref(),
            Some(b"safe-bytes".as_slice())
        );

        // Path traversal keys stay safely inside the cache directory.
        assert_eq!(cache.path_for(weird_key).parent(), Some(cache.dir()));

        cache.clear()?;
        assert_eq!(cache.get(key_a), None);
        assert_eq!(cache.get(key_b), None);
        assert_eq!(cache.get(weird_key), None);
        assert!(cache.dir().exists());
        Ok(())
    }

    #[test]
    fn storage_is_clone_send_and_sync() -> Result<()> {
        fn assert_send_sync<T: Send + Sync + Clone>() {}
        assert_send_sync::<Storage>();

        let storage = Storage::open_in_memory()?;
        let clone = storage.clone();
        clone.record_search("concurrent test")?;
        assert_eq!(storage.recent_searches(5)?, vec!["concurrent test"]);
        Ok(())
    }

    #[test]
    fn duplicate_playlist_name_and_safe_nonexistent_removals() -> Result<()> {
        let storage = Storage::open_in_memory()?;

        let pl = storage.create_playlist("  Coding Talks  ")?;
        assert_eq!(pl.name, "Coding Talks");

        // Duplicate name (even with surrounding whitespace) returns CoreError::Storage.
        let dup_err = storage.create_playlist("Coding Talks");
        assert!(matches!(dup_err, Err(rutube_core::CoreError::Storage(_))));
        let dup_trimmed_err = storage.create_playlist("  Coding Talks ");
        assert!(matches!(
            dup_trimmed_err,
            Err(rutube_core::CoreError::Storage(_))
        ));

        // Removing non-existent playlist, playlist item, watch history entry, or subscription is a clean no-op.
        let missing_vid = VideoId::parse("dQw4w9WgXcQ")?;
        let missing_ch = ChannelId::new("UC_does_not_exist_12345")?;

        storage.delete_playlist(999_999)?;
        storage.remove_from_playlist(999_999, &missing_vid)?;
        storage.remove_from_playlist(pl.id, &missing_vid)?;
        storage.remove_from_history(&missing_vid)?;
        storage.unsubscribe(&missing_ch)?;

        // Existing playlist remains intact.
        let playlists = storage.list_playlists()?;
        assert_eq!(playlists.len(), 2);
        assert!(playlists.iter().any(|p| p.id == pl.id));
        Ok(())
    }

    #[test]
    fn resume_position_on_unrecorded_vs_recorded_video() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let unrecorded = VideoId::parse("jNQXAC9IVRw")?;
        let recorded = VideoId::parse("dQw4w9WgXcQ")?;

        // Updating resume position for an unrecorded video succeeds cleanly without inserting a row.
        storage.update_resume_position(&unrecorded, 42.5)?;
        assert_eq!(storage.get_resume_position(&unrecorded)?, None);
        assert_eq!(storage.list_watch_history(10)?, Vec::new());

        // Recording the video then updating resume position persists and clamps invalid values.
        storage.record_watch(&WatchHistoryEntry {
            video_id: recorded.clone(),
            title: "Recorded Video".to_owned(),
            channel_name: "Channel".to_owned(),
            channel_id: None,
            thumbnail_url: recorded.default_thumbnail_url(),
            duration_secs: Some(300),
            resume_secs: 10.0,
            watched_at: 500,
        })?;
        assert_eq!(storage.get_resume_position(&recorded)?, Some(10.0));

        storage.update_resume_position(&recorded, 95.25)?;
        assert_eq!(storage.get_resume_position(&recorded)?, Some(95.25));

        storage.update_resume_position(&recorded, f64::INFINITY)?;
        assert_eq!(storage.get_resume_position(&recorded)?, Some(0.0));

        // Unrecorded video is still absent.
        assert_eq!(storage.get_resume_position(&unrecorded)?, None);
        Ok(())
    }

    #[test]
    fn multithreaded_concurrent_storage_access() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let playlist = storage.create_playlist("Shared Concurrent")?;
        let thread_count = 6_usize;
        let mut handles = Vec::with_capacity(thread_count);

        for idx in 0..thread_count {
            let store = storage.clone();
            let playlist_id = playlist.id;
            handles.push(std::thread::spawn(move || -> Result<()> {
                let ch_id = ChannelId::new(format!("UC_thread_{idx:02}_0000000000"))?;
                store.subscribe(&Subscription {
                    channel_id: ch_id.clone(),
                    channel_name: format!("Channel {idx}"),
                    avatar_url: None,
                    subscribed_at: 1_000 + idx as i64,
                })?;

                let raw_vid = format!("vidThr{idx:02}AbC");
                let video = sample_video(&raw_vid, &format!("Video {idx}"))?;
                store.record_watch(&WatchHistoryEntry {
                    video_id: video.id.clone(),
                    title: video.title.clone(),
                    channel_name: video.channel_name.clone(),
                    channel_id: Some(ch_id),
                    thumbnail_url: video.thumbnail_url.clone(),
                    duration_secs: video.duration_secs,
                    resume_secs: (idx as f64) * 5.0,
                    watched_at: 2_000 + idx as i64,
                })?;
                store.update_resume_position(&video.id, (idx as f64) * 10.0 + 1.5)?;
                store.add_to_playlist(playlist_id, &video)?;
                store.record_search(&format!("query-{idx}"))?;
                let _ = store.load_settings()?;
                Ok(())
            }));
        }

        for handle in handles {
            let res = handle
                .join()
                .unwrap_or_else(|_| panic!("worker thread panicked"));
            res?;
        }

        assert_eq!(storage.list_subscriptions()?.len(), thread_count);
        assert_eq!(storage.list_watch_history(20)?.len(), thread_count);
        assert_eq!(storage.list_playlist_items(playlist.id)?.len(), thread_count);
        assert_eq!(storage.recent_searches(20)?.len(), thread_count);
        Ok(())
    }

    #[test]
    fn malformed_and_empty_imports_return_clean_results_without_panicking() -> Result<()> {
        let storage = Storage::open_in_memory()?;

        // Empty / whitespace-only content returns 0 without error.
        assert_eq!(parse_subscriptions("")?, Vec::new());
        assert_eq!(parse_subscriptions("   \r\n\t  ")?, Vec::new());
        assert_eq!(storage.import_subscriptions_from_str("")?, 0);
        assert_eq!(storage.import_subscriptions_from_str("   \n")?, 0);

        // Empty / header-only CSV returns 0.
        assert_eq!(parse_takeout_csv("")?, Vec::new());
        assert_eq!(
            parse_takeout_csv("Channel Id,Channel Url,Channel Title\n\n")?,
            Vec::new()
        );
        assert_eq!(
            storage.import_subscriptions_from_str("Channel Id,Channel Url,Channel Title\n")?,
            0
        );

        // Unterminated quote in CSV returns clean Storage error.
        let bad_csv = "Channel Id,Channel Url,Channel Title\nUC123,https://youtube.com/channel/UC123,\"unterminated";
        assert!(matches!(
            parse_takeout_csv(bad_csv),
            Err(rutube_core::CoreError::Storage(_))
        ));
        assert!(matches!(
            storage.import_subscriptions_from_str(bad_csv),
            Err(rutube_core::CoreError::Storage(_))
        ));

        // Empty & malformed NewPipe JSON.
        assert_eq!(
            parse_newpipe_json(r#"{"subscriptions": []}"#)?,
            Vec::new()
        );
        assert_eq!(parse_newpipe_json("[]")?, Vec::new());
        assert!(matches!(
            parse_newpipe_json("{not valid json"),
            Err(rutube_core::CoreError::Storage(_))
        ));
        assert!(matches!(
            parse_newpipe_json("[invalid"),
            Err(rutube_core::CoreError::Storage(_))
        ));
        assert!(matches!(
            storage.import_subscriptions_from_str("{broken"),
            Err(rutube_core::CoreError::Storage(_))
        ));

        // Invalid OPML & empty-outline OPML.
        assert!(matches!(
            parse_opml("<html><body>Not OPML</body></html>"),
            Err(rutube_core::CoreError::Storage(_))
        ));
        assert!(matches!(
            storage.import_subscriptions_from_str("<not-opml />"),
            Err(rutube_core::CoreError::Storage(_))
        ));
        let empty_opml = r#"<opml version="1.1"><body><outline text="FolderOnly"/></body></opml>"#;
        assert_eq!(parse_opml(empty_opml)?, Vec::new());
        assert_eq!(storage.import_subscriptions_from_str(empty_opml)?, 0);

        assert_eq!(storage.list_subscriptions()?, Vec::new());
        Ok(())
    }

    #[test]
    fn thumbnail_cache_missing_overwrite_and_idempotent_clear() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = ThumbnailCache::new(dir.path().join("thumbs"))?;

        let key = "https://i.ytimg.com/vi/jNQXAC9IVRw/hqdefault.jpg";
        assert_eq!(cache.get("nonexistent-key"), None);
        assert_eq!(cache.get(key), None);

        // Clearing an already-empty cache succeeds cleanly.
        cache.clear()?;
        assert!(cache.dir().exists());

        // Put and overwrite updates stored bytes.
        cache.put(key, b"first-version")?;
        assert_eq!(cache.get(key).as_deref(), Some(b"first-version".as_slice()));

        cache.put(key, b"second-version-longer-payload")?;
        assert_eq!(
            cache.get(key).as_deref(),
            Some(b"second-version-longer-payload".as_slice())
        );

        // Clear removes all entries and keeps cache dir usable.
        cache.clear()?;
        assert_eq!(cache.get(key), None);
        assert!(cache.dir().exists());
        cache.put(key, b"after-clear")?;
        assert_eq!(cache.get(key).as_deref(), Some(b"after-clear".as_slice()));
        Ok(())
    }

    #[test]
    fn clear_synced_youtube_data_removes_synced_entries_and_preserves_local_ones() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let local_ch = ChannelId::new("UC_local_only_channel_01")?;
        let synced_ch = ChannelId::new("UC_synced_from_yt_00001")?;
        let overlap_ch = ChannelId::new("UC_local_then_synced_01")?;

        storage.subscribe(&Subscription {
            channel_id: local_ch.clone(),
            channel_name: "Local Only".to_owned(),
            avatar_url: None,
            subscribed_at: 100,
        })?;
        storage.subscribe(&Subscription {
            channel_id: overlap_ch.clone(),
            channel_name: "Local First".to_owned(),
            avatar_url: None,
            subscribed_at: 110,
        })?;
        // Syncing a channel that was already subscribed locally must keep it marked local.
        storage.subscribe_synced(&Subscription {
            channel_id: overlap_ch.clone(),
            channel_name: "Local First (Updated)".to_owned(),
            avatar_url: None,
            subscribed_at: 120,
        })?;
        storage.subscribe_synced(&Subscription {
            channel_id: synced_ch.clone(),
            channel_name: "Synced From YouTube".to_owned(),
            avatar_url: None,
            subscribed_at: 130,
        })?;

        let local_vid = sample_video("dQw4w9WgXcQ", "Local Watch Later")?;
        let synced_vid = sample_video("jNQXAC9IVRw", "Synced Watch Later")?;
        assert!(storage.toggle_watch_later(&local_vid)?);
        // Re-syncing a local Watch Later video returns false and keeps it marked local.
        assert!(!storage.add_synced_watch_later(&local_vid)?);
        assert!(storage.add_synced_watch_later(&synced_vid)?);

        storage.clear_synced_youtube_data()?;

        assert!(storage.is_subscribed(&local_ch)?);
        assert!(storage.is_subscribed(&overlap_ch)?);
        assert!(!storage.is_subscribed(&synced_ch)?);
        assert!(storage.is_in_watch_later(&local_vid.id)?);
        assert!(!storage.is_in_watch_later(&synced_vid.id)?);
        Ok(())
    }
}
