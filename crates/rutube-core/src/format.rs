/// Formats a duration in whole seconds into `M:SS` or `H:MM:SS`.
pub fn format_duration(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Formats a floating-point playback position into `M:SS` or `H:MM:SS`.
pub fn format_timecode(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "0:00".to_owned();
    }
    format_duration(secs.floor() as u64)
}

/// Formats a numeric count into compact shorthand (e.g. `1.2M`, `84.0K`, `950`).
pub fn format_compact_count(count: u64) -> String {
    const SCALES: [(u64, f64, char); 3] = [
        (1_000_000_000, 1_000_000_000.0, 'B'),
        (1_000_000, 1_000_000.0, 'M'),
        (1_000, 1_000.0, 'K'),
    ];
    for (threshold, divisor, suffix) in SCALES {
        if count >= threshold {
            return format!("{:.1}{suffix}", count as f64 / divisor);
        }
    }
    count.to_string()
}

/// Formats a view count into human-friendly shorthand (e.g. `1.2M views`, `84.0K views`).
pub fn format_views(count: u64) -> String {
    if count == 1 {
        "1 view".to_owned()
    } else {
        format!("{} views", format_compact_count(count))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations_at_all_boundaries() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(5), "0:05");
        assert_eq!(format_duration(59), "0:59");
        assert_eq!(format_duration(60), "1:00");
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_duration(3599), "59:59");
        assert_eq!(format_duration(3600), "1:00:00");
        assert_eq!(format_duration(3661), "1:01:01");
    }

    #[test]
    fn formats_timecodes_including_non_finite_and_fractional() {
        assert_eq!(format_timecode(-5.0), "0:00");
        assert_eq!(format_timecode(-0.001), "0:00");
        assert_eq!(format_timecode(f64::NAN), "0:00");
        assert_eq!(format_timecode(f64::INFINITY), "0:00");
        assert_eq!(format_timecode(f64::NEG_INFINITY), "0:00");
        assert_eq!(format_timecode(0.0), "0:00");
        assert_eq!(format_timecode(-0.0), "0:00");
        assert_eq!(format_timecode(0.95), "0:00");
        assert_eq!(format_timecode(59.99), "0:59");
        assert_eq!(format_timecode(60.25), "1:00");
        assert_eq!(format_timecode(3661.75), "1:01:01");
    }

    #[test]
    fn formats_compact_counts_across_all_scales() {
        assert_eq!(format_compact_count(0), "0");
        assert_eq!(format_compact_count(1), "1");
        assert_eq!(format_compact_count(999), "999");
        assert_eq!(format_compact_count(1_000), "1.0K");
        assert_eq!(format_compact_count(12_400), "12.4K");
        assert_eq!(format_compact_count(1_000_000), "1.0M");
        assert_eq!(format_compact_count(3_450_000), "3.5M");
        assert_eq!(format_compact_count(1_000_000_000), "1.0B");
        assert_eq!(format_compact_count(2_500_000_000), "2.5B");
    }

    #[test]
    fn formats_views_across_all_scales() {
        assert_eq!(format_views(0), "0 views");
        assert_eq!(format_views(1), "1 view");
        assert_eq!(format_views(950), "950 views");
        assert_eq!(format_views(999), "999 views");
        assert_eq!(format_views(1_000), "1.0K views");
        assert_eq!(format_views(12_400), "12.4K views");
        assert_eq!(format_views(1_000_000), "1.0M views");
        assert_eq!(format_views(3_450_000), "3.5M views");
        assert_eq!(format_views(2_500_000_000), "2.5B views");
    }
}
