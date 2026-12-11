//! Ultra-light streaming meeting recorder, Markdown + JSONL storage, and line-streaming search.

use crate::audio::{self, AudioMeter, StreamingWavWriter};
use crate::auth::{self, AuthCredentials, SessionPaths};
use crate::calendar;
use crate::config::{AppConfig, DictionaryConfig};
use crate::dictation;
use crate::summarizer;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingMeta {
    pub id: String,
    pub title: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    #[serde(default)]
    pub attendees: Vec<String>,
    #[serde(default)]
    pub speaker_map: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MeetingEvent {
    Meta(MeetingMeta),
    Segment {
        ts: i64,
        offset_ms: u64,
        speaker: String,
        text: String,
    },
    Note {
        ts: i64,
        kind: String, // "note" | "summary" | "action_items"
        text: String,
    },
    Rename {
        ts: i64,
        from: String,
        to: String,
    },
    End {
        ended_at: i64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingSummaryInfo {
    pub id: String,
    pub title: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub active: bool,
    pub segment_count: usize,
    pub note_count: usize,
    pub attendees: Vec<String>,
    pub md_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub meeting_id: String,
    pub title: String,
    pub speaker: Option<String>,
    pub offset_ms: Option<u64>,
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveMeetingStatus {
    pub active: bool,
    pub meeting_id: Option<String>,
    pub title: Option<String>,
    pub elapsed_secs: u64,
    pub segments_written: u64,
    pub loopback_active: bool,
    pub md_path: Option<PathBuf>,
}

pub struct ActiveMeetingController {
    pub id: String,
    pub title: String,
    pub md_path: PathBuf,
    pub started_at: Instant,
    pub stop_flag: Arc<AtomicBool>,
    pub segments_written: Arc<AtomicU64>,
    pub loopback_active: Arc<AtomicBool>,
}

impl ActiveMeetingController {
    pub fn status(&self) -> LiveMeetingStatus {
        LiveMeetingStatus {
            active: !self.stop_flag.load(Ordering::Relaxed),
            meeting_id: Some(self.id.clone()),
            title: Some(self.title.clone()),
            elapsed_secs: self.started_at.elapsed().as_secs(),
            segments_written: self.segments_written.load(Ordering::Relaxed),
            loopback_active: self.loopback_active.load(Ordering::Relaxed),
            md_path: Some(self.md_path.clone()),
        }
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn format_offset_hms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Format Unix timestamp in UTC `YYYY-MM-DD HH:MM:SS UTC` without needing `chrono`.
fn format_unix_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;

    // Howard Hinnant's `civil_from_days`
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02} UTC")
}

fn generate_meeting_id(started_at: i64) -> String {
    let stamp = format_unix_utc(started_at)
        .replace(" UTC", "")
        .replace(':', "-")
        .replace(' ', "_");
    let short = &uuid::Uuid::new_v4().simple().to_string()[..6];
    format!("{stamp}_{short}")
}

fn jsonl_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.jsonl"))
}

fn md_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.md"))
}

fn sanitize_id(id: &str) -> Result<String, String> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return Err(format!("Invalid meeting id: {id}"));
    }
    Ok(trimmed.strip_suffix(".jsonl").or_else(|| trimmed.strip_suffix(".md")).unwrap_or(trimmed).to_string())
}

fn append_jsonl_event(path: &Path, ev: &MeetingEvent) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("Failed opening {}: {e}", path.display()))?;
    let line = serde_json::to_string(ev).map_err(|e| format!("JSON serialize error: {e}"))?;
    writeln!(file, "{line}").map_err(|e| format!("Failed writing {}: {e}", path.display()))
}

fn resolve_speaker<'a>(speaker: &'a str, map: &'a HashMap<String, String>) -> &'a str {
    map.get(speaker).map(|s| s.as_str()).unwrap_or(speaker)
}

/// Rebuild `<id>.md` cleanly from `<id>.jsonl` using line streaming.
pub fn render_markdown_from_jsonl(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let id = sanitize_id(id)?;
    let jp = jsonl_path(dir, &id);
    let mp = md_path(dir, &id);
    let file = File::open(&jp).map_err(|e| format!("Failed to open {}: {e}", jp.display()))?;
    let reader = BufReader::new(file);

    let mut meta: Option<MeetingMeta> = None;
    let mut speaker_map: HashMap<String, String> = HashMap::new();
    let mut segments: Vec<(u64, String, String)> = Vec::new();
    let mut notes: Vec<(String, String)> = Vec::new();

    for line in reader.lines() {
        let Ok(line) = line else { continue };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(ev) = serde_json::from_str::<MeetingEvent>(trimmed) {
            match ev {
                MeetingEvent::Meta(m) => {
                    speaker_map.extend(m.speaker_map.clone());
                    meta = Some(m);
                }
                MeetingEvent::Segment {
                    offset_ms,
                    speaker,
                    text,
                    ..
                } => {
                    segments.push((offset_ms, speaker, text));
                }
                MeetingEvent::Note { kind, text, .. } => {
                    notes.push((kind, text));
                }
                MeetingEvent::Rename { from, to, .. } => {
                    speaker_map.insert(from, to);
                }
                MeetingEvent::End { ended_at } => {
                    if let Some(ref mut m) = meta {
                        m.ended_at = Some(ended_at);
                    }
                }
            }
        }
    }

    let m = meta.ok_or_else(|| format!("Missing metadata in {}", jp.display()))?;
    let mut out = String::new();
    if AppConfig::load().obsidian_frontmatter {
        let date_str: String = format_unix_utc(m.started_at).chars().take(10).collect();
        out.push_str("---\n");
        out.push_str(&format!("title: \"{}\"\n", m.title.replace('"', "\\\"")));
        out.push_str(&format!("id: \"{}\"\n", m.id));
        out.push_str(&format!("date: {date_str}\n"));
        out.push_str(&format!("started_at: \"{}\"\n", format_unix_utc(m.started_at)));
        if let Some(end) = m.ended_at {
            out.push_str(&format!("ended_at: \"{}\"\n", format_unix_utc(end)));
        }
        if !m.attendees.is_empty() {
            let escaped: Vec<String> = m
                .attendees
                .iter()
                .map(|a| format!("\"{}\"", a.replace('"', "\\\"")))
                .collect();
            out.push_str(&format!("attendees: [{}]\n", escaped.join(", ")));
        }
        out.push_str("tags: [meeting, wispr]\n");
        out.push_str("---\n\n");
    }

    out.push_str(&format!("# {}\n\n", m.title));
    out.push_str(&format!("- **ID:** `{}`\n", m.id));
    out.push_str(&format!("- **Started:** {}\n", format_unix_utc(m.started_at)));
    if let Some(end) = m.ended_at {
        out.push_str(&format!("- **Ended:** {}\n", format_unix_utc(end)));
    }
    if !m.attendees.is_empty() {
        out.push_str(&format!("- **Attendees:** {}\n", m.attendees.join(", ")));
    }
    out.push('\n');

    let summaries: Vec<&(String, String)> = notes
        .iter()
        .filter(|(k, _)| k == "summary" || k == "action_items")
        .collect();
    if !summaries.is_empty() {
        out.push_str("## Summary & Action Items\n\n");
        for (_, text) in summaries {
            out.push_str(text.trim());
            out.push_str("\n\n");
        }
    }

    let bookmarks: Vec<&(String, String)> = notes
        .iter()
        .filter(|(k, _)| k == "bookmark")
        .collect();
    if !bookmarks.is_empty() {
        out.push_str("## Highlights & Bookmarks\n\n");
        for (_, text) in bookmarks {
            out.push_str(&format!("- ★ {}\n", text.trim()));
        }
        out.push('\n');
    }

    let user_notes: Vec<&(String, String)> =
        notes.iter().filter(|(k, _)| k == "note").collect();
    if !user_notes.is_empty() {
        out.push_str("## Notes\n\n");
        for (_, text) in user_notes {
            out.push_str(&format!("- {}\n", text.trim()));
        }
        out.push('\n');
    }

    out.push_str("## Transcript\n\n");
    for (offset_ms, speaker, text) in &segments {
        let label = resolve_speaker(speaker, &speaker_map);
        out.push_str(&format!(
            "- `[{}]` **{}:** {}\n",
            format_offset_hms(*offset_ms),
            label,
            text.trim()
        ));
    }

    fs::write(&mp, out).map_err(|e| format!("Failed writing {}: {e}", mp.display()))?;
    Ok(mp)
}

pub fn append_bookmark(
    dir: &Path,
    id: &str,
    offset_ms: u64,
    label: Option<&str>,
) -> Result<PathBuf, String> {
    let note = match label.map(str::trim).filter(|s| !s.is_empty()) {
        Some(l) => format!("[{}] {}", format_offset_hms(offset_ms), l),
        None => format!("[{}] Key moment bookmarked", format_offset_hms(offset_ms)),
    };
    append_note(dir, id, "bookmark", &note)
}

fn format_sub_time(ms: u64, comma_sep: bool) -> String {
    let h = ms / 3_600_000;
    let m = (ms % 3_600_000) / 60_000;
    let s = (ms % 60_000) / 1000;
    let rem = ms % 1000;
    let sep = if comma_sep { ',' } else { '.' };
    format!("{h:02}:{m:02}:{s:02}{sep}{rem:03}")
}

/// Export a meeting transcript to `.srt` or `.vtt` subtitle format.
pub fn export_subtitles(dir: &Path, id: &str, format: &str) -> Result<String, String> {
    let id = if id.eq_ignore_ascii_case("latest") {
        resolve_latest_meeting_id(dir)?
    } else {
        sanitize_id(id)?
    };
    let jp = jsonl_path(dir, &id);
    let file = File::open(&jp).map_err(|e| format!("Failed to open {}: {e}", jp.display()))?;
    let reader = BufReader::new(file);

    let mut speaker_map: HashMap<String, String> = HashMap::new();
    let mut segments: Vec<(u64, String, String)> = Vec::new();
    for line in reader.lines().map_while(Result::ok) {
        if let Ok(ev) = serde_json::from_str::<MeetingEvent>(line.trim()) {
            match ev {
                MeetingEvent::Meta(m) => speaker_map.extend(m.speaker_map),
                MeetingEvent::Rename { from, to, .. } => {
                    speaker_map.insert(from, to);
                }
                MeetingEvent::Segment {
                    offset_ms,
                    speaker,
                    text,
                    ..
                } => segments.push((offset_ms, speaker, text)),
                _ => {}
            }
        }
    }

    let is_vtt = format.eq_ignore_ascii_case("vtt") || format.eq_ignore_ascii_case("webvtt");
    let mut out = String::new();
    if is_vtt {
        out.push_str("WEBVTT\n\n");
    }

    for i in 0..segments.len() {
        let (start_ms, ref speaker, ref text) = segments[i];
        let end_ms = segments
            .get(i + 1)
            .map(|(next_ms, _, _)| (*next_ms).max(start_ms + 800).min(start_ms + 8000))
            .unwrap_or(start_ms + 4000);
        let label = resolve_speaker(speaker, &speaker_map);
        if !is_vtt {
            out.push_str(&format!("{}\n", i + 1));
        }
        out.push_str(&format!(
            "{} --> {}\n{}: {}\n\n",
            format_sub_time(start_ms, !is_vtt),
            format_sub_time(end_ms, !is_vtt),
            label,
            text.trim()
        ));
    }
    Ok(out)
}

pub fn create_meeting_files(
    dir: &Path,
    title: Option<&str>,
    attendees: Vec<String>,
) -> Result<MeetingMeta, String> {
    fs::create_dir_all(dir).map_err(|e| format!("Failed creating {}: {e}", dir.display()))?;
    let started_at = now_unix_secs();
    let id = generate_meeting_id(started_at);
    let clean_title = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("Meeting {}", format_unix_utc(started_at)));

    let mut speaker_map = HashMap::new();
    speaker_map.insert("You".to_string(), "You".to_string());
    speaker_map.insert("Them".to_string(), "Them".to_string());

    let meta = MeetingMeta {
        id: id.clone(),
        title: clean_title,
        started_at,
        ended_at: None,
        attendees,
        speaker_map,
    };

    let jp = jsonl_path(dir, &id);
    append_jsonl_event(&jp, &MeetingEvent::Meta(meta.clone()))?;
    render_markdown_from_jsonl(dir, &id)?;
    Ok(meta)
}

/// Append a transcript segment to `.jsonl` and `.md` incrementally without re-reading the file.
pub fn append_segment_incremental(
    dir: &Path,
    id: &str,
    offset_ms: u64,
    speaker: &str,
    text: &str,
    speaker_map: &HashMap<String, String>,
) -> Result<(), String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let jp = jsonl_path(dir, id);
    append_jsonl_event(
        &jp,
        &MeetingEvent::Segment {
            ts: now_unix_secs(),
            offset_ms,
            speaker: speaker.to_string(),
            text: trimmed.to_string(),
        },
    )?;

    let mp = md_path(dir, id);
    let mut md_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&mp)
        .map_err(|e| format!("Failed opening {}: {e}", mp.display()))?;
    let label = resolve_speaker(speaker, speaker_map);
    writeln!(
        md_file,
        "- `[{}]` **{}:** {}",
        format_offset_hms(offset_ms),
        label,
        trimmed
    )
    .map_err(|e| format!("Failed appending {}: {e}", mp.display()))?;
    Ok(())
}

pub fn append_note(dir: &Path, id: &str, kind: &str, text: &str) -> Result<PathBuf, String> {
    let id = sanitize_id(id)?;
    let jp = jsonl_path(dir, &id);
    if !jp.exists() {
        return Err(format!("Meeting '{id}' not found."));
    }
    append_jsonl_event(
        &jp,
        &MeetingEvent::Note {
            ts: now_unix_secs(),
            kind: kind.to_string(),
            text: text.trim().to_string(),
        },
    )?;
    render_markdown_from_jsonl(dir, &id)
}

pub fn rename_speaker(dir: &Path, id: &str, from: &str, to: &str) -> Result<PathBuf, String> {
    let id = sanitize_id(id)?;
    let jp = jsonl_path(dir, &id);
    if !jp.exists() {
        return Err(format!("Meeting '{id}' not found."));
    }
    append_jsonl_event(
        &jp,
        &MeetingEvent::Rename {
            ts: now_unix_secs(),
            from: from.trim().to_string(),
            to: to.trim().to_string(),
        },
    )?;
    render_markdown_from_jsonl(dir, &id)
}

pub fn finalize_meeting(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let id = sanitize_id(id)?;
    let jp = jsonl_path(dir, &id);
    if !jp.exists() {
        return Err(format!("Meeting '{id}' not found."));
    }
    append_jsonl_event(
        &jp,
        &MeetingEvent::End {
            ended_at: now_unix_secs(),
        },
    )?;
    render_markdown_from_jsonl(dir, &id)
}

/// List recent meetings using lightweight streaming line scans (never buffers all transcripts in RAM).
pub fn list_meetings(
    dir: &Path,
    limit: usize,
    query: Option<&str>,
) -> Result<Vec<MeetingSummaryInfo>, String> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("Failed reading {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
        .collect();

    // Filenames begin with sortable UTC timestamp `YYYY-MM-DD_HH-MM-SS_...`
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));

    let q_lower = query.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let mut results = Vec::new();

    for path in files {
        let Ok(file) = File::open(&path) else { continue };
        let reader = BufReader::new(file);
        let mut meta: Option<MeetingMeta> = None;
        let mut ended_at: Option<i64> = None;
        let mut segment_count = 0usize;
        let mut note_count = 0usize;

        for line in reader.lines() {
            let Ok(line) = line else { continue };
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            if let Ok(ev) = serde_json::from_str::<MeetingEvent>(t) {
                match ev {
                    MeetingEvent::Meta(m) => {
                        ended_at = m.ended_at;
                        meta = Some(m);
                    }
                    MeetingEvent::Segment { .. } => segment_count += 1,
                    MeetingEvent::Note { .. } => note_count += 1,
                    MeetingEvent::End { ended_at: end } => ended_at = Some(end),
                    MeetingEvent::Rename { .. } => {}
                }
            }
        }

        let Some(m) = meta else { continue };
        if let Some(ref ql) = q_lower {
            let hay = format!("{} {} {}", m.id, m.title, m.attendees.join(" ")).to_ascii_lowercase();
            if !hay.contains(ql) {
                continue;
            }
        }
        results.push(MeetingSummaryInfo {
            md_path: md_path(dir, &m.id),
            id: m.id,
            title: m.title,
            started_at: m.started_at,
            ended_at,
            active: ended_at.is_none(),
            segment_count,
            note_count,
            attendees: m.attendees,
        });
        if results.len() >= limit.max(1) {
            break;
        }
    }
    Ok(results)
}

pub fn resolve_latest_meeting_id(dir: &Path) -> Result<String, String> {
    let list = list_meetings(dir, 1, None)?;
    list.into_iter()
        .next()
        .map(|m| m.id)
        .ok_or_else(|| "No meetings recorded yet.".to_string())
}

pub fn read_meeting_markdown(
    dir: &Path,
    id: &str,
    tail_lines: Option<usize>,
) -> Result<String, String> {
    let id = if id.eq_ignore_ascii_case("latest") {
        resolve_latest_meeting_id(dir)?
    } else {
        sanitize_id(id)?
    };
    let mp = md_path(dir, &id);
    if !mp.exists() && jsonl_path(dir, &id).exists() {
        render_markdown_from_jsonl(dir, &id)?;
    }
    let file = File::open(&mp).map_err(|e| format!("Failed opening {}: {e}", mp.display()))?;
    let reader = BufReader::new(file);

    if let Some(n) = tail_lines {
        let mut ring: std::collections::VecDeque<String> = std::collections::VecDeque::with_capacity(n + 1);
        for line in reader.lines().map_while(Result::ok) {
            if ring.len() == n {
                ring.pop_front();
            }
            ring.push_back(line);
        }
        return Ok(ring.into_iter().collect::<Vec<_>>().join("\n"));
    }

    let mut content = String::new();
    for line in reader.lines().map_while(Result::ok) {
        content.push_str(&line);
        content.push('\n');
    }
    Ok(content)
}

/// Stream-search all meetings line-by-line without loading full transcripts into RAM.
pub fn search_meetings(dir: &Path, query: &str, limit: usize) -> Result<Vec<SearchHit>, String> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() || !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("Failed reading {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
        .collect();
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));

    let mut hits = Vec::new();
    for path in files {
        let Ok(file) = File::open(&path) else { continue };
        let reader = BufReader::new(file);
        let mut meeting_id = String::new();
        let mut title = String::new();
        let mut speaker_map: HashMap<String, String> = HashMap::new();

        for line in reader.lines().map_while(Result::ok) {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            if let Ok(ev) = serde_json::from_str::<MeetingEvent>(t) {
                match ev {
                    MeetingEvent::Meta(m) => {
                        meeting_id = m.id;
                        title = m.title;
                        speaker_map = m.speaker_map;
                    }
                    MeetingEvent::Rename { from, to, .. } => {
                        speaker_map.insert(from, to);
                    }
                    MeetingEvent::Segment {
                        offset_ms,
                        speaker,
                        text,
                        ..
                    } => {
                        if text.to_ascii_lowercase().contains(&q) {
                            let resolved = resolve_speaker(&speaker, &speaker_map).to_string();
                            hits.push(SearchHit {
                                meeting_id: meeting_id.clone(),
                                title: title.clone(),
                                speaker: Some(resolved),
                                offset_ms: Some(offset_ms),
                                kind: "segment".to_string(),
                                text,
                            });
                        }
                    }
                    MeetingEvent::Note { kind, text, .. } => {
                        if text.to_ascii_lowercase().contains(&q) {
                            hits.push(SearchHit {
                                meeting_id: meeting_id.clone(),
                                title: title.clone(),
                                speaker: None,
                                offset_ms: None,
                                kind,
                                text,
                            });
                        }
                    }
                    MeetingEvent::End { .. } => {}
                }
            }
            if hits.len() >= limit.max(1) {
                return Ok(hits);
            }
        }
    }
    Ok(hits)
}

#[derive(Debug)]
struct ReadySegment {
    speaker: &'static str,
    offset_ms: u64,
    pcm: Vec<u8>,
}

/// VAD-driven segmenter: holds ONLY one short active utterance in RAM at a time.
fn run_vad_segmenter(
    speaker: &'static str,
    mut pcm_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    seg_tx: mpsc::UnboundedSender<ReadySegment>,
    started_at: Instant,
    silence_ms: u64,
    max_segment_secs: u64,
    wav_path: Option<PathBuf>,
) {
    const SPEECH_RMS_THRESHOLD: f32 = 0.008;
    let max_bytes = (audio::AVG_BYTES_PER_SEC as usize) * (max_segment_secs.clamp(5, 45) as usize);
    let silence_chunks_limit = (silence_ms.max(300) / audio::CHUNK_MS as u64).max(4) as usize;

    let mut wav_writer = wav_path.and_then(|p| StreamingWavWriter::create(&p).ok());
    let mut seg_buf = Vec::<u8>::with_capacity(audio::CHUNK_BYTES * 40);
    let mut seg_offset_ms = 0u64;
    let mut has_speech = false;
    let mut trailing_silence_chunks = 0usize;

    while let Some(chunk) = pcm_rx.blocking_recv() {
        if let Some(ref mut w) = wav_writer {
            let _ = w.write_pcm(&chunk);
        }

        let is_speech = audio::pcm_has_speech(&chunk, SPEECH_RMS_THRESHOLD);
        if seg_buf.is_empty() {
            if !is_speech {
                continue;
            }
            seg_offset_ms = started_at.elapsed().as_millis() as u64;
            has_speech = true;
            trailing_silence_chunks = 0;
            seg_buf.extend_from_slice(&chunk);
        } else {
            seg_buf.extend_from_slice(&chunk);
            if is_speech {
                has_speech = true;
                trailing_silence_chunks = 0;
            } else {
                trailing_silence_chunks += 1;
            }

            if seg_buf.len() >= max_bytes || (has_speech && trailing_silence_chunks >= silence_chunks_limit)
            {
                let pcm = std::mem::replace(
                    &mut seg_buf,
                    Vec::with_capacity(audio::CHUNK_BYTES * 40),
                );
                let _ = seg_tx.send(ReadySegment {
                    speaker,
                    offset_ms: seg_offset_ms,
                    pcm,
                });
                has_speech = false;
                trailing_silence_chunks = 0;
            }
        }
    }

    if has_speech && !seg_buf.is_empty() {
        let _ = seg_tx.send(ReadySegment {
            speaker,
            offset_ms: seg_offset_ms,
            pcm: seg_buf,
        });
    }
    if let Some(w) = wav_writer {
        let _ = w.finish();
    }
}

/// Resolve calendar context and create meeting files before spawning the background recorder.
pub async fn prepare_meeting(
    cfg: &AppConfig,
    title_override: Option<String>,
) -> Result<(MeetingMeta, PathBuf), String> {
    let meetings_dir = cfg.effective_meetings_dir();
    let active_event = calendar::detect_active_meeting(cfg).await;
    let title = title_override
        .filter(|s| !s.trim().is_empty())
        .or_else(|| active_event.as_ref().map(|e| e.summary.clone()));
    let attendees = active_event
        .as_ref()
        .map(|e| e.attendees.clone())
        .unwrap_or_default();

    let meta = create_meeting_files(&meetings_dir, title.as_deref(), attendees)?;
    let out_md = md_path(&meetings_dir, &meta.id);
    Ok((meta, out_md))
}

/// Run a live low-RAM meeting recording session until `controller.stop_flag` is set.
#[allow(clippy::too_many_arguments)]
pub async fn run_meeting_session(
    session_paths: SessionPaths,
    initial_creds: AuthCredentials,
    cfg: AppConfig,
    meta: MeetingMeta,
    langs: Vec<String>,
    raw_only: bool,
    use_http: bool,
    meter: Option<Arc<AudioMeter>>,
    controller: Arc<ActiveMeetingController>,
    on_segment: Option<mpsc::UnboundedSender<(String, String)>>,
) -> Result<PathBuf, String> {
    let meetings_dir = cfg.effective_meetings_dir();
    let meeting_id = meta.id.clone();
    let attendees = meta.attendees.clone();
    let out_md = md_path(&meetings_dir, &meeting_id);

    let (mic_tx, mic_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (lb_tx, lb_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (seg_tx, mut seg_rx) = mpsc::unbounded_channel::<ReadySegment>();

    let mic_wav = cfg
        .save_meeting_audio
        .then(|| meetings_dir.join(format!("{meeting_id}_mic.wav")));
    let lb_wav = cfg
        .save_meeting_audio
        .then(|| meetings_dir.join(format!("{meeting_id}_loopback.wav")));

    let stop_mic = controller.stop_flag.clone();
    let preferred_mic = cfg.input_device.clone();
    let mic_capture = tokio::task::spawn_blocking(move || {
        audio::capture_mic_stream_unlimited_with_device(
            stop_mic,
            mic_tx,
            meter,
            preferred_mic.as_deref(),
        )
    });

    let started_at = controller.started_at;
    let silence_ms = cfg.vad_silence_ms;
    let max_seg_secs = cfg.max_segment_secs;
    let seg_tx_mic = seg_tx.clone();
    let mic_seg_task = tokio::task::spawn_blocking(move || {
        run_vad_segmenter(
            "You",
            mic_rx,
            seg_tx_mic,
            started_at,
            silence_ms,
            max_seg_secs,
            mic_wav,
        );
    });

    let mut lb_capture = None;
    let mut lb_seg_task = None;
    if cfg.capture_loopback {
        let stop_lb = controller.stop_flag.clone();
        let lb_flag = controller.loopback_active.clone();
        let preferred_lb = cfg.loopback_device.clone();
        lb_flag.store(true, Ordering::Relaxed);
        lb_capture = Some(tokio::task::spawn_blocking(move || {
            let res = audio::capture_loopback_stream_unlimited_with_device(
                stop_lb,
                lb_tx,
                preferred_lb.as_deref(),
            );
            if res.is_err() {
                lb_flag.store(false, Ordering::Relaxed);
            }
            res
        }));
        let seg_tx_lb = seg_tx.clone();
        lb_seg_task = Some(tokio::task::spawn_blocking(move || {
            run_vad_segmenter(
                "Them",
                lb_rx,
                seg_tx_lb,
                started_at,
                silence_ms,
                max_seg_secs,
                lb_wav,
            );
        }));
    }
    drop(seg_tx);

    let dict = DictionaryConfig::load();
    let mut creds = initial_creds;
    let mut warm_channel = if !use_http {
        dictation::connect_grpc_channel().await.ok()
    } else {
        None
    };

    let mut segment_queue: BTreeMap<u64, ReadySegment> = BTreeMap::new();

    while let Some(seg) = seg_rx.recv().await {
        segment_queue.insert(seg.offset_ms, seg);
        while let Some((_, item)) = segment_queue.pop_first() {
            if let Ok(updated) = auth::ensure_fresh_auth(&session_paths.primary, &creds).await {
                if updated.access_token != creds.access_token {
                    auth::sync_mirrors(&session_paths);
                }
                creds = updated;
            }
            if !use_http && warm_channel.is_none() {
                warm_channel = dictation::connect_grpc_channel().await.ok();
            }

            let res = dictation::transcribe_pcm_segment(
                &creds,
                item.pcm,
                &langs,
                raw_only,
                use_http,
                Some(&dict),
                &attendees,
                warm_channel.clone(),
            )
            .await;

            match res {
                Ok(summary) => {
                    let clean = summary.text.trim();
                    if !clean.is_empty() {
                        let _ = append_segment_incremental(
                            &meetings_dir,
                            &meeting_id,
                            item.offset_ms,
                            item.speaker,
                            clean,
                            &meta.speaker_map,
                        );
                        controller.segments_written.fetch_add(1, Ordering::Relaxed);
                        if let Some(ref tx) = on_segment {
                            let _ = tx.send((item.speaker.to_string(), clean.to_string()));
                        }
                    }
                }
                Err(err) => {
                    eprintln!("Meeting segment transcription warning: {err}");
                    warm_channel = None;
                }
            }
        }
    }

    let _ = mic_capture.await;
    let _ = mic_seg_task.await;
    if let Some(h) = lb_capture {
        if let Ok(Err(e)) = h.await {
            eprintln!("Loopback note: {e}");
        }
    }
    if let Some(h) = lb_seg_task {
        let _ = h.await;
    }

    finalize_meeting(&meetings_dir, &meeting_id)?;
    if cfg.auto_summarize && summarizer::has_llm_key(&cfg) {
        if let Err(e) = summarizer::summarize_meeting(&cfg, &meeting_id).await {
            eprintln!("Auto-summarize note: {e}");
        }
    }
    Ok(out_md)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeting_lifecycle_append_rename_and_search() {
        let dir = std::env::temp_dir().join("wispr_cli_meetings_test");
        let _ = fs::remove_dir_all(&dir);

        let meta = create_meeting_files(&dir, Some("Architecture Sync"), vec!["Alice".into()]).unwrap();
        append_segment_incremental(&dir, &meta.id, 1500, "You", "Let's ship MCP.", &meta.speaker_map)
            .unwrap();
        append_segment_incremental(
            &dir,
            &meta.id,
            5000,
            "Them",
            "Sounds good to me.",
            &meta.speaker_map,
        )
        .unwrap();
        append_note(&dir, &meta.id, "note", "Action: deploy Friday").unwrap();
        append_bookmark(&dir, &meta.id, 3000, Some("Key decision")).unwrap();
        rename_speaker(&dir, &meta.id, "Them", "Alice").unwrap();
        finalize_meeting(&dir, &meta.id).unwrap();

        let md = read_meeting_markdown(&dir, &meta.id, None).unwrap();
        assert!(md.contains("# Architecture Sync"));
        assert!(md.contains("**Alice:** Sounds good to me."));
        assert!(md.contains("- Action: deploy Friday"));
        assert!(md.contains("★ [00:03] Key decision"));

        let srt = export_subtitles(&dir, &meta.id, "srt").unwrap();
        assert!(srt.contains("00:00:01,500 -->"));
        assert!(srt.contains("Alice: Sounds good to me."));

        let hits = search_meetings(&dir, "MCP", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].speaker.as_deref(), Some("You"));

        let list = list_meetings(&dir, 5, None).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].segment_count, 2);
        assert!(!list[0].active);

        let _ = fs::remove_dir_all(&dir);
    }
}
