//! Lightweight RFC 5545 `.ics` calendar parser & feed fetcher (no extra crates, zero idle RAM).

use crate::config::AppConfig;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarEvent {
    pub summary: String,
    pub start_unix: i64,
    pub end_unix: Option<i64>,
    pub attendees: Vec<String>,
    pub location: Option<String>,
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Howard Hinnant's `days_from_civil` (Gregorian calendar to Unix epoch days).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse basic ICS timestamps (`20261211T143000Z`, `20261211T143000`, `20261211`) into Unix seconds.
pub fn parse_ics_timestamp(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 8 {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: i64 = s[4..6].parse().ok()?;
    let d: i64 = s[6..8].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (hh, mm, ss) = if s.len() >= 15 && s.as_bytes()[8] == b'T' {
        let hh: i64 = s[9..11].parse().ok()?;
        let mm: i64 = s[11..13].parse().ok()?;
        let ss: i64 = s[13..15].parse().ok()?;
        (hh, mm, ss)
    } else {
        (0, 0, 0)
    };
    let days = days_from_civil(y, m, d);
    Some(days * 86_400 + hh * 3_600 + mm * 60 + ss)
}

fn unfold_ics_lines(raw: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.replace("\r\n", "\n").lines() {
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            if let Some(last) = lines.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        lines.push(line.to_string());
    }
    lines
}

fn unescape_ics_text(s: &str) -> String {
    s.replace("\\n", " ")
        .replace("\\N", " ")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
        .trim()
        .to_string()
}

fn extract_attendee_name(prop_part: &str, value_part: &str) -> Option<String> {
    for param in prop_part.split(';').skip(1) {
        if let Some(cn) = param
            .strip_prefix("CN=")
            .or_else(|| param.strip_prefix("cn="))
        {
            let clean = cn.trim_matches('"').trim();
            if !clean.is_empty() && !clean.contains('@') {
                return Some(clean.to_string());
            }
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    let mail = value_part
        .trim()
        .strip_prefix("mailto:")
        .or_else(|| value_part.trim().strip_prefix("MAILTO:"))
        .unwrap_or(value_part.trim());
    if mail.is_empty() {
        None
    } else {
        Some(mail.to_string())
    }
}

pub fn parse_ics_events(ics_text: &str) -> Vec<CalendarEvent> {
    let mut events = Vec::new();
    let mut in_event = false;
    let mut summary = String::new();
    let mut start_unix: Option<i64> = None;
    let mut end_unix: Option<i64> = None;
    let mut attendees: Vec<String> = Vec::new();
    let mut location: Option<String> = None;

    for line in unfold_ics_lines(ics_text) {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("BEGIN:VEVENT") {
            in_event = true;
            summary.clear();
            start_unix = None;
            end_unix = None;
            attendees.clear();
            location = None;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("END:VEVENT") {
            if in_event && !summary.is_empty() {
                if let Some(st) = start_unix {
                    events.push(CalendarEvent {
                        summary: summary.clone(),
                        start_unix: st,
                        end_unix,
                        attendees: attendees.clone(),
                        location: location.clone(),
                    });
                }
            }
            in_event = false;
            continue;
        }
        if !in_event {
            continue;
        }
        let Some((prop, val)) = trimmed.split_once(':') else {
            continue;
        };
        let prop_name = prop.split(';').next().unwrap_or(prop);
        if prop_name.eq_ignore_ascii_case("SUMMARY") {
            summary = unescape_ics_text(val);
        } else if prop_name.eq_ignore_ascii_case("DTSTART") {
            start_unix = parse_ics_timestamp(val);
        } else if prop_name.eq_ignore_ascii_case("DTEND") {
            end_unix = parse_ics_timestamp(val);
        } else if prop_name.eq_ignore_ascii_case("LOCATION") {
            let loc = unescape_ics_text(val);
            if !loc.is_empty() {
                location = Some(loc);
            }
        } else if prop_name.eq_ignore_ascii_case("ATTENDEE")
            || prop_name.eq_ignore_ascii_case("ORGANIZER")
        {
            if let Some(name) = extract_attendee_name(prop, val) {
                if !attendees.iter().any(|a| a.eq_ignore_ascii_case(&name)) {
                    attendees.push(name);
                }
            }
        }
    }

    events.sort_by_key(|e| e.start_unix);
    events
}

async fn load_ics_source(src: &str, client: &reqwest::Client) -> Result<String, String> {
    let trimmed = src.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let resp = client
            .get(trimmed)
            .send()
            .await
            .map_err(|e| format!("Calendar fetch failed for {trimmed}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Calendar HTTP {} for {trimmed}", resp.status()));
        }
        resp.text()
            .await
            .map_err(|e| format!("Failed reading calendar body: {e}"))
    } else {
        let path = Path::new(trimmed);
        fs::read_to_string(path)
            .map_err(|e| format!("Failed reading {}: {e}", path.display()))
    }
}

/// Fetch upcoming or currently active calendar events within `[now - 30m, now + hours*60m]`.
pub async fn fetch_upcoming_events(
    cfg: &AppConfig,
    hours_ahead: i64,
) -> Result<Vec<CalendarEvent>, String> {
    if cfg.calendar_ics_urls.is_empty() {
        return Ok(Vec::new());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let now = now_unix_secs();
    let window_start = now - 30 * 60;
    let window_end = now + hours_ahead.max(1) * 3600;
    let mut out = Vec::new();

    for src in &cfg.calendar_ics_urls {
        if let Ok(text) = load_ics_source(src, &client).await {
            for ev in parse_ics_events(&text) {
                let ev_end = ev.end_unix.unwrap_or(ev.start_unix + 3600);
                if ev_end >= window_start && ev.start_unix <= window_end {
                    out.push(ev);
                }
            }
        }
    }
    out.sort_by_key(|e| e.start_unix);
    Ok(out)
}

/// Pick the active or imminent (within 15 min) event for auto-naming a meeting.
pub async fn detect_active_meeting(cfg: &AppConfig) -> Option<CalendarEvent> {
    let events = fetch_upcoming_events(cfg, 1).await.ok()?;
    let now = now_unix_secs();
    events.into_iter().find(|ev| {
        let end = ev.end_unix.unwrap_or(ev.start_unix + 3600);
        ev.start_unix - 15 * 60 <= now && end >= now - 10 * 60
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_folded_ics_events_and_attendees() {
        let ics = concat!(
            "BEGIN:VCALENDAR\r\n",
            "BEGIN:VEVENT\r\n",
            "DTSTART:20261211T120000Z\r\n",
            "DTEND:20261211T130000Z\r\n",
            "SUMMARY:Weekly Product\r\n",
            "  Sync\\, Q4\r\n",
            "ORGANIZER;CN=\"Alice Smith\":mailto:alice@example.com\r\n",
            "ATTENDEE;CN=Bob Jones;PARTSTAT=ACCEPTED:mailto:bob@example.com\r\n",
            "LOCATION:Zoom\r\n",
            "END:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        );

        let events = parse_ics_events(ics);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].summary, "Weekly Product Sync, Q4");
        assert_eq!(events[0].location.as_deref(), Some("Zoom"));
        assert_eq!(events[0].attendees, vec!["Alice Smith", "Bob Jones"]);
        assert_eq!(
            events[0].end_unix.unwrap() - events[0].start_unix,
            3600
        );
    }
}
