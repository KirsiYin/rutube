use std::collections::HashSet;

use rutube_core::{ChannelId, CoreError, Result, Subscription};
use serde::Deserialize;

use crate::migrations::now_unix_secs;

/// Auto-detects the subscription export format (`YouTube` Takeout CSV, `NewPipe` JSON,
/// or OPML XML) and parses it into [`Subscription`] entries.
pub fn parse_subscriptions(content: &str) -> Result<Vec<Subscription>> {
    let trimmed = strip_bom(content).trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        parse_newpipe_json(trimmed)
    } else if trimmed.starts_with('<') {
        parse_opml(trimmed)
    } else {
        parse_takeout_csv(trimmed)
    }
}

/// Parses a `YouTube` Takeout `subscriptions.csv` export.
///
/// Expected columns: `Channel Id,Channel Url,Channel Title` (RFC 4180 quoting supported).
pub fn parse_takeout_csv(content: &str) -> Result<Vec<Subscription>> {
    let text = strip_bom(content);
    let rows = parse_csv_rows(text)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let now = now_unix_secs();
    let mut id_col = 0_usize;
    let mut url_col = Some(1_usize);
    let mut title_col = 2_usize;
    let mut start_row = 0_usize;

    let first_lower: Vec<String> = rows[0]
        .iter()
        .map(|cell| cell.trim().to_ascii_lowercase())
        .collect();

    if first_lower
        .iter()
        .any(|h| h == "channel id" || h == "channel url" || h == "channel title")
    {
        start_row = 1;
        if let Some(pos) = first_lower.iter().position(|h| h == "channel id") {
            id_col = pos;
        }
        url_col = first_lower.iter().position(|h| h == "channel url");
        if let Some(pos) = first_lower.iter().position(|h| h == "channel title") {
            title_col = pos;
        }
    }

    let mut seen = HashSet::new();
    let mut subs = Vec::new();

    for row in rows.iter().skip(start_row) {
        if row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }

        let raw_id = row
            .get(id_col)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                url_col
                    .and_then(|idx| row.get(idx))
                    .and_then(|u| extract_channel_id_from_url(u))
            });

        let Some(raw_id) = raw_id else {
            continue;
        };

        let Ok(channel_id) = ChannelId::new(raw_id) else {
            continue;
        };

        if !seen.insert(channel_id.clone()) {
            continue;
        }

        let channel_name = row
            .get(title_col)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map_or_else(|| channel_id.as_str().to_owned(), ToOwned::to_owned);

        subs.push(Subscription {
            channel_id,
            channel_name,
            avatar_url: None,
            subscribed_at: now,
        });
    }

    Ok(subs)
}

#[derive(Debug, Deserialize)]
struct NewPipeExport {
    subscriptions: Vec<NewPipeEntry>,
}

#[derive(Debug, Deserialize)]
struct NewPipeEntry {
    url: String,
    #[serde(default)]
    name: Option<String>,
}

/// Parses a `NewPipe` JSON subscription export (`{"subscriptions": [{"url": "...", "name": "..."}]}`).
pub fn parse_newpipe_json(content: &str) -> Result<Vec<Subscription>> {
    let text = strip_bom(content).trim();
    let entries: Vec<NewPipeEntry> = if text.starts_with('[') {
        serde_json::from_str(text)
            .map_err(|e| CoreError::Storage(format!("invalid NewPipe JSON array: {e}")))?
    } else {
        let export: NewPipeExport = serde_json::from_str(text)
            .map_err(|e| CoreError::Storage(format!("invalid NewPipe JSON export: {e}")))?;
        export.subscriptions
    };

    let now = now_unix_secs();
    let mut seen = HashSet::new();
    let mut subs = Vec::new();

    for entry in entries {
        let Some(raw_id) = extract_channel_id_from_url(&entry.url) else {
            continue;
        };
        let Ok(channel_id) = ChannelId::new(raw_id) else {
            continue;
        };
        if !seen.insert(channel_id.clone()) {
            continue;
        }

        let channel_name = entry
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| channel_id.as_str().to_owned(), ToOwned::to_owned);

        subs.push(Subscription {
            channel_id,
            channel_name,
            avatar_url: None,
            subscribed_at: now,
        });
    }

    Ok(subs)
}

/// Parses an OPML XML subscription export (e.g. YouTube/RSS OPML with `xmlUrl` and `title`/`text`).
pub fn parse_opml(content: &str) -> Result<Vec<Subscription>> {
    let text = strip_bom(content);
    let lower = text.to_ascii_lowercase();
    if !lower.contains("<opml") && !lower.contains("<outline") {
        return Err(CoreError::Storage(
            "invalid OPML document: missing <opml> or <outline> element".to_owned(),
        ));
    }

    let now = now_unix_secs();
    let mut seen = HashSet::new();
    let mut subs = Vec::new();

    for attrs in extract_outline_attributes(text) {
        let Some(xml_url) = find_attr(&attrs, "xmlurl") else {
            continue;
        };
        let Some(raw_id) = extract_channel_id_from_url(&xml_url) else {
            continue;
        };
        let Ok(channel_id) = ChannelId::new(raw_id) else {
            continue;
        };
        if !seen.insert(channel_id.clone()) {
            continue;
        }

        let channel_name = find_attr(&attrs, "title")
            .or_else(|| find_attr(&attrs, "text"))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| channel_id.as_str().to_owned());

        subs.push(Subscription {
            channel_id,
            channel_name,
            avatar_url: None,
            subscribed_at: now,
        });
    }

    Ok(subs)
}

fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

fn parse_csv_rows(input: &str) -> Result<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut current_row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => {
                    in_quotes = true;
                }
                ',' => {
                    current_row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    current_row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut current_row));
                }
                '\n' => {
                    current_row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut current_row));
                }
                other => field.push(other),
            }
        }
    }

    if in_quotes {
        return Err(CoreError::Storage(
            "invalid CSV: unterminated quoted field".to_owned(),
        ));
    }

    if !field.is_empty() || !current_row.is_empty() {
        current_row.push(field);
        rows.push(current_row);
    }

    Ok(rows)
}

fn extract_channel_id_from_url(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Query parameter `channel_id=...` (e.g. RSS feed URLs in OPML)
    if let Some((_, query)) = trimmed.split_once('?') {
        let query_without_frag = query.split('#').next().unwrap_or(query);
        for pair in query_without_frag.split('&') {
            if let Some((key, value)) = pair.split_once('=')
                && key.eq_ignore_ascii_case("channel_id")
            {
                let val = value.trim();
                if !val.is_empty() {
                    return Some(val.to_owned());
                }
            }
        }
    }

    // Strip query and fragment for path parsing.
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);

    // 2. Path containing `/channel/<id>`
    if let Some(idx) = without_query.find("/channel/") {
        let rest = &without_query[idx + "/channel/".len()..];
        let seg = rest.split('/').next().unwrap_or("").trim();
        if !seg.is_empty() {
            return Some(seg.to_owned());
        }
    }

    // 3. Handle URL like `https://www.youtube.com/@rustlang`
    if let Some(idx) = without_query.find("/@") {
        let rest = &without_query[idx + 1..]; // keep leading `@`
        let seg = rest.split('/').next().unwrap_or("").trim();
        if seg.len() > 1 {
            return Some(seg.to_owned());
        }
    }

    // 4. Direct raw UC... channel ID or @handle
    if (trimmed.starts_with("UC") && !trimmed.contains('/')) || trimmed.starts_with('@') {
        return Some(trimmed.to_owned());
    }

    None
}

fn extract_outline_attributes(xml: &str) -> Vec<Vec<(String, String)>> {
    let mut results = Vec::new();
    let bytes = xml.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let start = i + 1;
            // Check case-insensitive tag name `outline` followed by whitespace, `/`, or `>`.
            if start + 7 <= bytes.len()
                && xml[start..start + 7].eq_ignore_ascii_case("outline")
                && bytes
                    .get(start + 7)
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
            {
                let mut pos = start + 7;
                let mut in_quote: Option<u8> = None;
                while pos < bytes.len() {
                    let b = bytes[pos];
                    if let Some(q) = in_quote {
                        if b == q {
                            in_quote = None;
                        }
                    } else if b == b'"' || b == b'\'' {
                        in_quote = Some(b);
                    } else if b == b'>' {
                        break;
                    }
                    pos += 1;
                }

                if pos < bytes.len() {
                    let attr_slice = &xml[start + 7..pos];
                    results.push(parse_xml_attributes(attr_slice));
                    i = pos + 1;
                    continue;
                }
            }
        }
        i += 1;
    }

    results
}

fn parse_xml_attributes(input: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let mut chars = input.char_indices().peekable();

    while let Some(&(_, ch)) = chars.peek() {
        if ch.is_ascii_whitespace() || ch == '/' {
            chars.next();
            continue;
        }

        // Read attribute name
        let name_start = chars.peek().map_or(0, |&(idx, _)| idx);
        let mut name_end = name_start;
        while let Some(&(idx, c)) = chars.peek() {
            if c == '=' || c.is_ascii_whitespace() || c == '/' {
                break;
            }
            name_end = idx + c.len_utf8();
            chars.next();
        }
        let name = input[name_start..name_end].trim();

        // Skip whitespace before `=`
        while let Some(&(_, c)) = chars.peek() {
            if c.is_ascii_whitespace() {
                chars.next();
            } else {
                break;
            }
        }

        if chars.peek().is_none_or(|&(_, c)| c != '=') {
            continue;
        }
        chars.next(); // consume `=`

        // Skip whitespace after `=`
        while let Some(&(_, c)) = chars.peek() {
            if c.is_ascii_whitespace() {
                chars.next();
            } else {
                break;
            }
        }

        let Some(&(_, quote)) = chars.peek() else {
            break;
        };
        if quote != '"' && quote != '\'' {
            continue;
        }
        chars.next(); // consume opening quote

        let val_start = chars.peek().map_or(input.len(), |&(idx, _)| idx);
        let mut val_end = val_start;
        for (idx, c) in chars.by_ref() {
            if c == quote {
                break;
            }
            val_end = idx + c.len_utf8();
        }

        if !name.is_empty() {
            let decoded = decode_xml_entities(&input[val_start..val_end]);
            attrs.push((name.to_owned(), decoded));
        }
    }

    attrs
}

fn find_attr(attrs: &[(String, String)], key_lower: &str) -> Option<String> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key_lower))
        .map(|(_, v)| v.clone())
}

fn decode_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }

    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        if let Some(semi_idx) = after_amp.find(';') {
            let entity = &after_amp[..semi_idx];
            if let Some(decoded) = decode_single_entity(entity) {
                out.push(decoded);
                rest = &after_amp[semi_idx + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            u32::from_str_radix(&entity[2..], 16)
                .ok()
                .and_then(char::from_u32)
        }
        _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
        _ => None,
    }
}
