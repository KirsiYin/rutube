use std::collections::HashSet;

use rutube_core::SponsorSegment;

/// Tracks `SponsorBlock` segments for the currently loaded video and determines
/// when playback should automatically skip past a segment.
#[derive(Debug, Default)]
pub struct SponsorTracker {
    enabled: bool,
    segments: Vec<SponsorSegment>,
    skipped_uuids: HashSet<String>,
}

impl SponsorTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets state for a newly loaded video.
    pub fn load(&mut self, enabled: bool, segments: Vec<SponsorSegment>) {
        self.enabled = enabled;
        self.segments = sanitize_segments(segments);
        self.skipped_uuids.clear();
    }

    /// Updates `SponsorBlock` toggle and segment list mid-playback without forgetting
    /// segments that were already skipped in this video.
    pub fn update_config(&mut self, enabled: bool, segments: Vec<SponsorSegment>) {
        self.enabled = enabled;
        self.segments = sanitize_segments(segments);
        let valid_uuids: HashSet<&str> = self.segments.iter().map(|s| s.uuid.as_str()).collect();
        self.skipped_uuids
            .retain(|uuid| valid_uuids.contains(uuid.as_str()));
    }

    /// Resets skipped state for any segment starting after a manual seek target,
    /// so seeking earlier than a segment allows it to auto-skip again on replay,
    /// while seeking directly *into* an already-skipped segment lets the user watch it.
    pub fn on_manual_seek(&mut self, target_secs: f64) {
        if !target_secs.is_finite() {
            return;
        }
        let target = target_secs.max(0.0);
        for seg in &self.segments {
            if target < seg.start_secs {
                self.skipped_uuids.remove(&seg.uuid);
            }
        }
    }

    /// Checks whether `position_secs` falls inside an unskipped `SponsorBlock` segment.
    /// If so, marks that segment as skipped and returns a clone of it so the player
    /// can seek to `segment.end_secs` and notify the UI.
    pub fn check_position(&mut self, position_secs: f64) -> Option<SponsorSegment> {
        if !self.enabled || !position_secs.is_finite() {
            return None;
        }

        let matched = self
            .segments
            .iter()
            .find(|seg| !self.skipped_uuids.contains(&seg.uuid) && seg.contains(position_secs))
            .cloned();

        if let Some(ref seg) = matched {
            self.skipped_uuids.insert(seg.uuid.clone());
        }

        matched
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn segments(&self) -> &[SponsorSegment] {
        &self.segments
    }
}

fn sanitize_segments(segments: Vec<SponsorSegment>) -> Vec<SponsorSegment> {
    let mut cleaned: Vec<SponsorSegment> = segments
        .into_iter()
        .filter(|s| {
            s.start_secs.is_finite()
                && s.end_secs.is_finite()
                && s.start_secs >= 0.0
                && s.end_secs > s.start_secs
        })
        .collect();
    cleaned.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    cleaned
}

#[cfg(test)]
mod tests {
    use rutube_core::SponsorCategory;

    use super::*;

    fn seg(uuid: &str, category: SponsorCategory, start: f64, end: f64) -> SponsorSegment {
        SponsorSegment {
            uuid: uuid.to_owned(),
            category,
            start_secs: start,
            end_secs: end,
            video_duration_secs: Some(300.0),
        }
    }

    #[test]
    fn skips_once_when_entering_segment() {
        let mut tracker = SponsorTracker::new();
        tracker.load(
            true,
            vec![
                seg("s2", SponsorCategory::Outro, 250.0, 290.0),
                seg("s1", SponsorCategory::Sponsor, 30.0, 60.0),
            ],
        );

        assert!(tracker.check_position(10.0).is_none());

        let skipped = tracker.check_position(30.5);
        assert_eq!(skipped.as_ref().map(|s| s.uuid.as_str()), Some("s1"));
        assert_eq!(skipped.as_ref().map(|s| s.end_secs), Some(60.0));

        // Same segment is not skipped again while still inside or right after.
        assert!(tracker.check_position(35.0).is_none());
        assert!(tracker.check_position(60.0).is_none());

        // Second segment skips cleanly when reached.
        let skipped2 = tracker.check_position(250.0);
        assert_eq!(skipped2.as_ref().map(|s| s.uuid.as_str()), Some("s2"));
    }

    #[test]
    fn respects_disabled_flag() {
        let mut tracker = SponsorTracker::new();
        tracker.load(false, vec![seg("s1", SponsorCategory::Sponsor, 10.0, 20.0)]);
        assert!(tracker.check_position(12.0).is_none());

        tracker.update_config(true, vec![seg("s1", SponsorCategory::Sponsor, 10.0, 20.0)]);
        assert!(tracker.check_position(12.0).is_some());
    }

    #[test]
    fn manual_seek_before_segment_resets_skip_but_inside_allows_rewatch() {
        let mut tracker = SponsorTracker::new();
        tracker.load(true, vec![seg("s1", SponsorCategory::Sponsor, 30.0, 60.0)]);

        assert!(tracker.check_position(31.0).is_some());

        // Seeking inside the already-skipped segment keeps it skipped so user can rewatch.
        tracker.on_manual_seek(40.0);
        assert!(tracker.check_position(41.0).is_none());

        // Seeking before start_secs resets the skipped flag so it skips again when reached.
        tracker.on_manual_seek(15.0);
        assert!(tracker.check_position(30.2).is_some());
    }

    #[test]
    fn respects_end_boundary_margin_and_load_reset() {
        let mut tracker = SponsorTracker::new();
        tracker.load(true, vec![seg("s1", SponsorCategory::Intro, 0.0, 10.0)]);

        // Within 0.15s of end_secs, SponsorSegment::contains returns false.
        assert!(tracker.check_position(9.90).is_none());
        assert!(tracker.check_position(5.0).is_some());

        // Loading a new video resets previously skipped UUIDs.
        tracker.load(true, vec![seg("s1", SponsorCategory::Intro, 0.0, 10.0)]);
        assert!(tracker.check_position(1.0).is_some());
    }

    #[test]
    fn ignores_invalid_segments() {
        let mut tracker = SponsorTracker::new();
        tracker.load(
            true,
            vec![
                seg("bad1", SponsorCategory::Sponsor, 50.0, 50.0),
                seg("bad2", SponsorCategory::Sponsor, 60.0, 40.0),
                seg("bad3", SponsorCategory::Sponsor, f64::NAN, 10.0),
                seg("good", SponsorCategory::Sponsor, 10.0, 20.0),
            ],
        );
        assert_eq!(tracker.segments().len(), 1);
        assert_eq!(tracker.segments()[0].uuid, "good");
    }
}
