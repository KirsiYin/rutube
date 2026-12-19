use rutube_core::{
    SponsorBlockProvider, SponsorCategory, StreamQuality, StreamResolver, VideoId, YouTubeCatalog,
};
use rutube_youtube::YouTubeServices;

#[tokio::test]
async fn live_end_to_end_youtube_pipeline() {
    if std::env::var_os("RUTUBE_LIVE_TESTS").is_none() {
        return;
    }

    let services = YouTubeServices::default();

    // 1. Live InnerTube trending / home feed
    let trending = services
        .catalog
        .trending()
        .await
        .unwrap_or_else(|e| panic!("trending failed: {e}"));
    assert!(
        !trending.is_empty(),
        "expected non-empty trending/home feed"
    );
    println!(
        "[LIVE] Home feed returned {} videos (first: {:?})",
        trending.len(),
        trending[0].title
    );

    // 2. Live InnerTube search
    let search = services
        .catalog
        .search("rust programming language", None)
        .await
        .unwrap_or_else(|e| panic!("search failed: {e}"));
    assert!(
        !search.items.is_empty(),
        "expected non-empty search results"
    );
    println!(
        "[LIVE] Search returned {} videos (first: {:?} by {:?})",
        search.items.len(),
        search.items[0].title,
        search.items[0].channel_name
    );

    // 3. Live InnerTube video details + related videos
    let sample_id = VideoId::parse("jNQXAC9IVRw").unwrap_or_else(|e| panic!("{e}"));
    let details = services
        .catalog
        .video_details(&sample_id)
        .await
        .unwrap_or_else(|e| panic!("video_details failed: {e}"));
    assert_ne!(details.summary.title, "");
    println!(
        "[LIVE] Video details: {:?}, related={}",
        details.summary.title,
        details.related.len()
    );

    // 4. Live yt-dlp direct ad-free stream resolution (including HLS audio + clean subtitles)
    let resolved = services
        .resolver
        .resolve(&sample_id)
        .await
        .unwrap_or_else(|e| panic!("yt-dlp resolve failed: {e}"));
    let (v, a) = resolved
        .select_streams(StreamQuality::P1080)
        .unwrap_or_else(|| panic!("expected at least one playable stream"));
    assert!(v.is_some(), "expected video stream");
    assert!(
        a.is_some(),
        "expected external HLS audio stream for adaptive YouTube video"
    );
    let a_stream = a.unwrap_or_else(|| panic!("expected audio stream"));
    assert!(
        a_stream.url.contains(".m3u8") || a_stream.url.contains("/manifest/hls_"),
        "expected HLS audio stream (234/233) to avoid HTTP 403, got format_id={}",
        a_stream.format_id
    );
    println!(
        "[LIVE] yt-dlp resolved {} video streams, {} audio streams, {} subtitles (selected video={:?}, audio={:?})",
        resolved.video_streams.len(),
        resolved.audio_streams.len(),
        resolved.subtitles.len(),
        v.map(|s| &s.format_id),
        Some(&a_stream.format_id)
    );

    // 5. Live SponsorBlock API lookup (privacy SHA-256 prefix)
    let segments = services
        .sponsorblock
        .fetch_segments(&sample_id, &SponsorCategory::default_enabled())
        .await
        .unwrap_or_else(|e| panic!("sponsorblock failed: {e}"));
    println!(
        "[LIVE] SponsorBlock returned {} segment(s) for {}",
        segments.len(),
        sample_id
    );
}
