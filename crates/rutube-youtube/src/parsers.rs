use rutube_core::Chapter;
use serde_json::Value;

/// Extracts human-readable text from common `YouTube` JSON text representations:
/// - plain string
/// - `{ "simpleText": "..." }`
/// - `{ "content": "..." }` (used in `lockupViewModel` / `dynamicTextViewModel`)
/// - `{ "runs": [{ "text": "..." }, ...] }`
pub(crate) fn extract_text(value: &Value) -> Option<String> {
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }

    if let Some(s) = value.get("simpleText").and_then(Value::as_str) {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }

    if let Some(s) = value.get("content").and_then(Value::as_str) {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }

    if let Some(runs) = value.get("runs").and_then(Value::as_array) {
        let mut combined = String::new();
        for run in runs {
            if let Some(text) = run.get("text").and_then(Value::as_str) {
                combined.push_str(text);
            }
        }
        let trimmed = combined.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }

    None
}

/// Normalizes protocol-relative URLs (`//...`) to `https://...`.
pub(crate) fn normalize_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

/// Selects the highest-resolution thumbnail URL from a `YouTube` thumbnail container
/// (`{ "thumbnails": [...] }`, `{ "sources": [...] }`, or a raw JSON array).
pub(crate) fn best_thumbnail_url(value: &Value) -> Option<String> {
    let list = value
        .get("thumbnails")
        .and_then(Value::as_array)
        .or_else(|| value.get("sources").and_then(Value::as_array))
        .or_else(|| value.as_array())?;

    let mut best: Option<(u64, u64, &str)> = None;
    for item in list {
        let Some(url) = item.get("url").and_then(Value::as_str) else {
            continue;
        };
        if url.trim().is_empty() {
            continue;
        }
        let width = item.get("width").and_then(Value::as_u64).unwrap_or(0);
        let height = item.get("height").and_then(Value::as_u64).unwrap_or(0);
        match best {
            None => best = Some((width, height, url)),
            Some((bw, bh, _)) if (width, height) >= (bw, bh) => {
                best = Some((width, height, url));
            }
            _ => {}
        }
    }

    best.map(|(_, _, url)| normalize_url(url))
}

/// Parses `YouTube` duration strings like `"3:45"`, `"01:02:30"`, or `"1:00:00:00"` into seconds.
pub fn parse_duration_secs(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.contains(':') {
        return None;
    }

    let parts: Vec<&str> = trimmed.split(':').collect();
    if !(2..=4).contains(&parts.len()) {
        return None;
    }

    let mut total: u64 = 0;
    for (idx, part) in parts.iter().enumerate() {
        let trimmed_part = part.trim();
        if trimmed_part.is_empty() || !trimmed_part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let value: u64 = trimmed_part.parse().ok()?;
        if idx > 0 && value >= 60 {
            return None;
        }
        let multiplier = if parts.len() == 4 && idx == 0 { 24 } else { 60 };
        if idx == 0 {
            total = value;
        } else {
            total = total.checked_mul(multiplier)?.checked_add(value)?;
        }
    }

    Some(total)
}

/// Parses view counts, like counts, and abbreviated numeric strings such as:
/// - `"1,234,567 views"` -> `Some(1_234_567)`
/// - `"1.2M views"` -> `Some(1_200_000)`
/// - `"45.6K watching"` -> `Some(45_600)`
/// - `"No views"` -> `Some(0)`
/// - `"12K"` -> `Some(12_000)`
pub fn parse_count(text: &str) -> Option<u64> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("no view") {
        return Some(0);
    }

    let bytes = lower.as_bytes();
    let start = bytes.iter().position(u8::is_ascii_digit)?;

    let mut end = start;
    while end < bytes.len()
        && (bytes[end].is_ascii_digit() || bytes[end] == b',' || bytes[end] == b'.')
    {
        end += 1;
    }

    let raw_number = &lower[start..end];
    let cleaned = raw_number.replace(',', "");
    if cleaned.is_empty() {
        return None;
    }

    let suffix = bytes.get(end).copied();
    let multiplier = match suffix {
        Some(b'k') => Some(1_000.0_f64),
        Some(b'm') => Some(1_000_000.0_f64),
        Some(b'b') => Some(1_000_000_000.0_f64),
        _ => None,
    };

    if let Some(mult) = multiplier {
        // Ensure suffix isn't the beginning of an unrelated word (e.g. "12min")
        let next_is_alpha = bytes.get(end + 1).is_some_and(u8::is_ascii_alphabetic);
        if !next_is_alpha {
            let num: f64 = cleaned.parse().ok()?;
            if num.is_finite() && num >= 0.0 {
                return Some((num * mult).round() as u64);
            }
        }
    }

    if cleaned.contains('.') {
        let num: f64 = cleaned.parse().ok()?;
        (num.is_finite() && num >= 0.0).then_some(num.round() as u64)
    } else {
        cleaned.parse::<u64>().ok()
    }
}

/// Sorts, deduplicates, and converts `(start_secs, title)` pairs into contiguous [`Chapter`] items.
pub(crate) fn build_chapters(
    mut entries: Vec<(f64, String)>,
    video_duration_secs: Option<f64>,
) -> Vec<Chapter> {
    if entries.is_empty() {
        return Vec::new();
    }

    entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    entries.dedup_by(|a, b| (a.0 - b.0).abs() < 0.01);

    let mut chapters = Vec::with_capacity(entries.len());
    for i in 0..entries.len() {
        let (start_secs, ref title) = entries[i];
        let end_secs = if let Some((next_start, _)) = entries.get(i + 1) {
            Some(*next_start)
        } else {
            video_duration_secs.filter(|&dur| dur > start_secs)
        };

        chapters.push(Chapter {
            title: title.clone(),
            start_secs,
            end_secs,
        });
    }

    chapters
}

/// Parses chapter timestamps from a video description (e.g., `0:00 Intro`, `01:23 - Topic`,
/// `(1:02:15) Finale`). Requires at least 2 valid chapter entries.
pub fn parse_chapters_from_description(
    description: &str,
    video_duration_secs: Option<f64>,
) -> Vec<Chapter> {
    let mut parsed: Vec<(f64, String)> = Vec::new();

    for line in description.lines() {
        if let Some((secs, title)) = parse_chapter_line(line) {
            parsed.push((secs, title));
        }
    }

    if parsed.len() < 2 {
        return Vec::new();
    }

    let chapters = build_chapters(parsed, video_duration_secs);
    if chapters.len() < 2 {
        return Vec::new();
    }
    chapters
}

fn parse_chapter_line(line: &str) -> Option<(f64, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Check timestamp at the start of the line, optionally wrapped in () or []
    let (candidate, rest) = split_leading_timestamp(trimmed)
        .or_else(|| split_trailing_timestamp(trimmed))?;

    let secs = parse_duration_secs(candidate)?;
    let title = clean_chapter_title(rest);
    if title.is_empty() {
        return None;
    }

    Some((secs as f64, title))
}

fn split_leading_timestamp(line: &str) -> Option<(&str, &str)> {
    let stripped = line
        .strip_prefix('(')
        .or_else(|| line.strip_prefix('['))
        .unwrap_or(line);

    let bytes = stripped.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && (bytes[idx].is_ascii_digit() || bytes[idx] == b':') {
        idx += 1;
    }

    let token = &stripped[..idx];
    if !token.contains(':') {
        return None;
    }

    let after = &stripped[idx..];
    // Reject if token immediately continues with alphanumeric characters (like "10:00am")
    if after.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric) {
        return None;
    }

    let rest = after
        .strip_prefix(')')
        .or_else(|| after.strip_prefix(']'))
        .unwrap_or(after);

    Some((token, rest))
}

fn split_trailing_timestamp(line: &str) -> Option<(&str, &str)> {
    let trimmed = line
        .strip_suffix(')')
        .or_else(|| line.strip_suffix(']'))
        .unwrap_or(line)
        .trim_end();

    let bytes = trimmed.as_bytes();
    let mut start = bytes.len();
    while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b':') {
        start -= 1;
    }

    if start == 0 || start == bytes.len() {
        return None;
    }

    let token = &trimmed[start..];
    if !token.contains(':') {
        return None;
    }

    let before = trimmed[..start]
        .trim_end()
        .strip_suffix('(')
        .or_else(|| trimmed[..start].trim_end().strip_suffix('['))
        .unwrap_or(&trimmed[..start]);

    // Require whitespace or punctuation separation before the trailing timestamp
    if before.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric) {
        return None;
    }

    Some((token, before))
}

fn clean_chapter_title(raw: &str) -> String {
    raw.trim()
        .trim_start_matches(['-', '–', '—', ':', '|', '•', '·', ' '])
        .trim_end_matches(['-', '–', '—', ':', '|', '•', '·', ' '])
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration_secs("0:05"), Some(5));
        assert_eq!(parse_duration_secs("3:45"), Some(225));
        assert_eq!(parse_duration_secs("12:04"), Some(724));
        assert_eq!(parse_duration_secs("1:02:03"), Some(3723));
        assert_eq!(parse_duration_secs("10:00:00"), Some(36_000));
        assert_eq!(parse_duration_secs("LIVE"), None);
        assert_eq!(parse_duration_secs("SHORTS"), None);
        assert_eq!(parse_duration_secs("1:75"), None);
        assert_eq!(parse_duration_secs(""), None);
    }

    #[test]
    fn parses_view_and_like_counts() {
        assert_eq!(parse_count("1,234,567 views"), Some(1_234_567));
        assert_eq!(parse_count("1.2M views"), Some(1_200_000));
        assert_eq!(parse_count("45.6K watching"), Some(45_600));
        assert_eq!(parse_count("2B views"), Some(2_000_000_000));
        assert_eq!(parse_count("No views"), Some(0));
        assert_eq!(parse_count("1 view"), Some(1));
        assert_eq!(parse_count("12K"), Some(12_000));
        assert_eq!(parse_count("987 likes"), Some(987));
        assert_eq!(parse_count("no numbers here"), None);
    }

    #[test]
    fn parses_chapters_from_description_text() {
        let desc = "\
Check out this video!
0:00 Intro
01:30 - Deep Dive
[5:10] Benchmarks
Conclusion - 10:00
";
        let chapters = parse_chapters_from_description(desc, Some(720.0));
        assert_eq!(chapters.len(), 4);
        assert_eq!(chapters[0].title, "Intro");
        assert!((chapters[0].start_secs - 0.0).abs() < f64::EPSILON);
        assert_eq!(chapters[0].end_secs, Some(90.0));
        assert_eq!(chapters[1].title, "Deep Dive");
        assert!((chapters[1].start_secs - 90.0).abs() < f64::EPSILON);
        assert_eq!(chapters[1].end_secs, Some(310.0));
        assert_eq!(chapters[2].title, "Benchmarks");
        assert_eq!(chapters[3].title, "Conclusion");
        assert_eq!(chapters[3].end_secs, Some(720.0));
    }

    #[test]
    fn ignores_single_timestamp_in_description() {
        let desc = "Skip to 1:23 for the best part!";
        assert_eq!(parse_chapters_from_description(desc, Some(300.0)).len(), 0);
    }
}
