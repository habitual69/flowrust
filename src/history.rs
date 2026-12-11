//! Capped on-disk dictation history (`history.jsonl`) with zero background RAM footprint.

use crate::auth;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_HISTORY_ENTRIES: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub ts: i64,
    pub text: String,
    #[serde(default)]
    pub app: Option<String>,
}

pub fn history_path() -> PathBuf {
    auth::app_data_dir().join("history.jsonl")
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn append_dictation_to(path: &Path, text: &str, app: Option<&str>) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let entry = HistoryEntry {
        ts: now_unix_secs(),
        text: trimmed.to_string(),
        app: app.map(|s| s.to_string()),
    };
    if let Ok(line) = serde_json::to_string(&entry) {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }

    // Compact if file grows beyond 2x cap.
    if let Ok(file) = File::open(path) {
        let reader = BufReader::new(file);
        let mut ring: VecDeque<String> = VecDeque::with_capacity(MAX_HISTORY_ENTRIES + 1);
        let mut total = 0usize;
        for line in reader.lines().map_while(Result::ok) {
            if !line.trim().is_empty() {
                total += 1;
                if ring.len() == MAX_HISTORY_ENTRIES {
                    ring.pop_front();
                }
                ring.push_back(line);
            }
        }
        if total > MAX_HISTORY_ENTRIES * 2 {
            let content = ring.into_iter().collect::<Vec<_>>().join("\n") + "\n";
            let _ = fs::write(path, content);
        }
    }
}

pub fn append_dictation(text: &str, app: Option<&str>) {
    append_dictation_to(&history_path(), text, app);
}

pub fn recent_dictations_from(path: &Path, limit: usize) -> Vec<HistoryEntry> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let cap = limit.clamp(1, MAX_HISTORY_ENTRIES);
    let reader = BufReader::new(file);
    let mut ring: VecDeque<HistoryEntry> = VecDeque::with_capacity(cap + 1);
    for line in reader.lines().map_while(Result::ok) {
        if let Ok(entry) = serde_json::from_str::<HistoryEntry>(line.trim()) {
            if ring.len() == cap {
                ring.pop_front();
            }
            ring.push_back(entry);
        }
    }
    ring.into_iter().rev().collect()
}

pub fn recent_dictations(limit: usize) -> Vec<HistoryEntry> {
    recent_dictations_from(&history_path(), limit)
}

pub fn search_dictations_from(path: &Path, query: &str, limit: usize) -> Vec<HistoryEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return recent_dictations_from(path, limit);
    }
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut matches = Vec::new();
    for line in reader.lines().map_while(Result::ok) {
        if let Ok(entry) = serde_json::from_str::<HistoryEntry>(line.trim()) {
            if entry.text.to_ascii_lowercase().contains(&q)
                || entry
                    .app
                    .as_deref()
                    .is_some_and(|a| a.to_ascii_lowercase().contains(&q))
            {
                matches.push(entry);
            }
        }
    }
    matches.reverse();
    matches.truncate(limit.max(1));
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_caps_and_searches_history() {
        let tmp = std::env::temp_dir().join("wispr_cli_history_test.jsonl");
        let _ = fs::remove_file(&tmp);

        append_dictation_to(&tmp, "First note about Rust", Some("Code.exe"));
        append_dictation_to(&tmp, "Second note about deployment", Some("Slack.exe"));

        let recent = recent_dictations_from(&tmp, 10);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].text, "Second note about deployment");

        let hits = search_dictations_from(&tmp, "rust", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].app.as_deref(), Some("Code.exe"));

        let _ = fs::remove_file(&tmp);
    }
}
