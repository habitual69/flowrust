//! Lightweight persistent application configuration, hotkeys, and custom dictionary/snippets.

use crate::auth;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}

fn default_vad_silence_ms() -> u64 {
    700
}

fn default_max_segment_secs() -> u64 {
    25
}

fn default_langs() -> Vec<String> {
    vec!["en".to_string()]
}

fn default_dictation_hotkey() -> String {
    "Ctrl+Shift+Space".to_string()
}

fn default_rewrite_hotkey() -> String {
    "Ctrl+Shift+E".to_string()
}

fn default_meeting_hotkey() -> String {
    "Ctrl+Shift+M".to_string()
}

fn default_bookmark_hotkey() -> String {
    "Ctrl+Shift+B".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyKey {
    Space,
    Enter,
    Tab,
    Letter(u8), // b'A'..=b'Z'
    Digit(u8),  // b'0'..=b'9'
    Fn(u8),     // 1..=12
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: HotkeyKey,
}

impl HotkeySpec {
    pub fn parse(raw: &str) -> Option<Self> {
        let mut ctrl = false;
        let mut shift = false;
        let mut alt = false;
        let mut key: Option<HotkeyKey> = None;

        for part in raw.split('+').map(|p| p.trim()).filter(|p| !p.is_empty()) {
            let lower = part.to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" => ctrl = true,
                "shift" => shift = true,
                "alt" | "option" => alt = true,
                "space" => key = Some(HotkeyKey::Space),
                "enter" | "return" => key = Some(HotkeyKey::Enter),
                "tab" => key = Some(HotkeyKey::Tab),
                s if s.len() == 1 => {
                    let b = s.as_bytes()[0].to_ascii_uppercase();
                    if b.is_ascii_uppercase() {
                        key = Some(HotkeyKey::Letter(b));
                    } else if b.is_ascii_digit() {
                        key = Some(HotkeyKey::Digit(b));
                    } else {
                        return None;
                    }
                }
                s if s.starts_with('f') => {
                    if let Ok(n) = s[1..].parse::<u8>() {
                        if (1..=12).contains(&n) {
                            key = Some(HotkeyKey::Fn(n));
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        key.map(|k| Self {
            ctrl,
            shift,
            alt,
            key: k,
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    /// "openai" (or OpenAI-compatible), "anthropic", or "gemini"
    pub provider: Option<String>,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Override meeting storage folder (e.g. a OneDrive/Dropbox/iCloud synced path).
    pub meetings_dir: Option<PathBuf>,
    /// HTTP(S) `.ics` feed URLs or local `.ics` file paths for calendar context.
    pub calendar_ics_urls: Vec<String>,
    /// Default dictation/meeting language codes.
    #[serde(default = "default_langs")]
    pub langs: Vec<String>,
    /// Optional preferred microphone device name substring.
    pub input_device: Option<String>,
    /// Optional preferred loopback device name substring.
    pub loopback_device: Option<String>,
    /// Capture system loopback audio alongside mic during meetings (`[Them]` vs `[You]`).
    #[serde(default = "default_true")]
    pub capture_loopback: bool,
    /// Write meeting audio tracks to WAV on disk while recording (disabled by default for minimal I/O).
    pub save_meeting_audio: bool,
    /// Silence gap in milliseconds that triggers flushing a live meeting utterance.
    #[serde(default = "default_vad_silence_ms")]
    pub vad_silence_ms: u64,
    /// Maximum seconds per meeting transcription segment to cap RAM usage.
    #[serde(default = "default_max_segment_secs")]
    pub max_segment_secs: u64,
    /// Push-to-talk dictation hotkey.
    #[serde(default = "default_dictation_hotkey")]
    pub dictation_hotkey: String,
    /// Push-to-talk rewrite-selected-text hotkey.
    #[serde(default = "default_rewrite_hotkey")]
    pub rewrite_hotkey: String,
    /// Global hotkey to start/stop meeting recording.
    #[serde(default = "default_meeting_hotkey")]
    pub meeting_hotkey: String,
    /// Global hotkey to drop a bookmark during an active meeting.
    #[serde(default = "default_bookmark_hotkey")]
    pub bookmark_hotkey: String,
    /// Play subtle start/stop audio chimes.
    #[serde(default = "default_true")]
    pub sound_feedback: bool,
    /// Show compact live partial preview above the floating pill.
    #[serde(default = "default_true")]
    pub show_live_preview: bool,
    /// Gently notify on the pill when a Zoom/Teams/Meet/Discord call window is detected.
    #[serde(default = "default_true")]
    pub call_detection: bool,
    /// Automatically generate summary & action items when a meeting ends (if LLM key configured).
    #[serde(default = "default_true")]
    pub auto_summarize: bool,
    /// Simulate direct Unicode keystroke typing instead of `Ctrl+V` when auto-pasting
    /// (bypasses websites/apps that block clipboard paste or keyboard shortcuts).
    pub type_to_paste: bool,
    /// Include Obsidian-compatible YAML frontmatter at the top of meeting `.md` files.
    #[serde(default = "default_true")]
    pub obsidian_frontmatter: bool,
    /// Launch automatically when signing into the desktop (`None` = auto-enable on first run).
    pub autostart: Option<bool>,
    /// Optional on-demand LLM configuration for `summarize`, `ask`, and `rewrite`.
    pub llm: LlmConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            meetings_dir: None,
            calendar_ics_urls: Vec::new(),
            langs: default_langs(),
            input_device: None,
            loopback_device: None,
            capture_loopback: true,
            save_meeting_audio: false,
            vad_silence_ms: default_vad_silence_ms(),
            max_segment_secs: default_max_segment_secs(),
            dictation_hotkey: default_dictation_hotkey(),
            rewrite_hotkey: default_rewrite_hotkey(),
            meeting_hotkey: default_meeting_hotkey(),
            bookmark_hotkey: default_bookmark_hotkey(),
            sound_feedback: true,
            show_live_preview: true,
            call_detection: true,
            auto_summarize: true,
            type_to_paste: false,
            obsidian_frontmatter: true,
            autostart: None,
            llm: LlmConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn path() -> PathBuf {
        auth::app_data_dir().join("config.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
            }
        }
        let formatted = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize config: {e}"))?;
        fs::write(path, formatted).map_err(|e| format!("Failed to write {}: {e}", path.display()))
    }

    pub fn effective_meetings_dir(&self) -> PathBuf {
        self.meetings_dir
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| auth::app_data_dir().join("meetings"))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DictionaryConfig {
    pub personal_words: Vec<String>,
    pub starred_words: Vec<String>,
    pub replacements: HashMap<String, String>,
    pub snippets: HashMap<String, String>,
}

impl DictionaryConfig {
    pub fn path() -> PathBuf {
        auth::app_data_dir().join("dictionary.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
            }
        }
        let formatted = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize dictionary: {e}"))?;
        fs::write(path, formatted).map_err(|e| format!("Failed to write {}: {e}", path.display()))
    }

    pub fn add_word(&mut self, word: &str, starred: bool) {
        let w = word.trim();
        if w.is_empty() {
            return;
        }
        if !self.personal_words.iter().any(|x| x.eq_ignore_ascii_case(w)) {
            self.personal_words.push(w.to_string());
        }
        if starred && !self.starred_words.iter().any(|x| x.eq_ignore_ascii_case(w)) {
            self.starred_words.push(w.to_string());
        }
    }

    pub fn remove_word(&mut self, word: &str) -> bool {
        let w = word.trim();
        let before = self.personal_words.len()
            + self.starred_words.len()
            + self.replacements.len()
            + self.snippets.len();
        self.personal_words.retain(|x| !x.eq_ignore_ascii_case(w));
        self.starred_words.retain(|x| !x.eq_ignore_ascii_case(w));
        let keys: Vec<String> = self
            .replacements
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(w))
            .cloned()
            .collect();
        for k in keys {
            self.replacements.remove(&k);
        }
        let skeys: Vec<String> = self
            .snippets
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(w))
            .cloned()
            .collect();
        for k in skeys {
            self.snippets.remove(&k);
        }
        let after = self.personal_words.len()
            + self.starred_words.len()
            + self.replacements.len()
            + self.snippets.len();
        after < before
    }

    pub fn add_replacement(&mut self, from: &str, to: &str) {
        let f = from.trim();
        let t = to.trim();
        if !f.is_empty() && !t.is_empty() {
            self.replacements.insert(f.to_string(), t.to_string());
        }
    }

    pub fn add_snippet(&mut self, trigger: &str, expansion: &str) {
        let f = trigger.trim();
        let t = expansion.trim();
        if !f.is_empty() && !t.is_empty() {
            self.snippets.insert(f.to_string(), t.to_string());
        }
    }

    /// Apply configured voice snippets (exact trigger or phrase) and replacements at word boundaries.
    pub fn apply_replacements(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let trimmed = text.trim();
        let trimmed_no_punct = trimmed.trim_end_matches(['.', '!', '?']);
        for (trigger, expansion) in &self.snippets {
            if trimmed.eq_ignore_ascii_case(trigger)
                || trimmed_no_punct.eq_ignore_ascii_case(trigger)
            {
                return expansion.clone();
            }
        }

        let mut out = text.to_string();
        if !self.snippets.is_empty() {
            let mut spairs: Vec<(&String, &String)> = self.snippets.iter().collect();
            spairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
            for (from, to) in spairs {
                if !from.is_empty() {
                    out = replace_whole_phrase_ci(&out, from, to);
                }
            }
        }
        if !self.replacements.is_empty() {
            let mut pairs: Vec<(&String, &String)> = self.replacements.iter().collect();
            pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
            for (from, to) in pairs {
                if !from.is_empty() {
                    out = replace_whole_phrase_ci(&out, from, to);
                }
            }
        }
        out
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn replace_whole_phrase_ci(haystack: &str, needle: &str, replacement: &str) -> String {
    let lower_h = haystack.to_ascii_lowercase();
    let lower_n = needle.to_ascii_lowercase();
    if lower_h.len() != haystack.len() || lower_n.len() != needle.len() {
        return haystack.replace(needle, replacement);
    }
    let hb = haystack.as_bytes();
    let mut result = String::with_capacity(haystack.len());
    let mut idx = 0usize;
    while let Some(rel) = lower_h[idx..].find(&lower_n) {
        let start = idx + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_word_byte(hb[start - 1]);
        let right_ok = end == hb.len() || !is_word_byte(hb[end]);
        if left_ok && right_ok {
            result.push_str(&haystack[idx..start]);
            result.push_str(replacement);
        } else {
            result.push_str(&haystack[idx..end]);
        }
        idx = end;
    }
    result.push_str(&haystack[idx..]);
    result
}

pub fn last_dictation_path() -> PathBuf {
    auth::app_data_dir().join("last_dictation.txt")
}

pub fn save_last_dictation(text: &str) {
    let path = last_dictation_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, text);
}

pub fn load_last_dictation() -> Option<String> {
    fs::read_to_string(last_dictation_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_dictionary_snippets_and_hotkey_parsing() {
        let dir = std::env::temp_dir().join("wispr_cli_cfg_test2");
        let _ = fs::remove_dir_all(&dir);
        let cfg_path = dir.join("config.json");
        let dict_path = dir.join("dictionary.json");

        let mut cfg = AppConfig::default();
        cfg.calendar_ics_urls
            .push("https://example.com/cal.ics".to_string());
        cfg.save_to(&cfg_path).unwrap();
        let loaded_cfg = AppConfig::load_from(&cfg_path);
        assert_eq!(loaded_cfg.calendar_ics_urls.len(), 1);
        assert_eq!(loaded_cfg.dictation_hotkey, "Ctrl+Shift+Space");

        let mut dict = DictionaryConfig::default();
        dict.add_word("WisprFlow", true);
        dict.add_replacement("kube ctl", "kubectl");
        dict.add_snippet("my booking link", "https://cal.com/example");
        dict.save_to(&dict_path).unwrap();

        let loaded_dict = DictionaryConfig::load_from(&dict_path);
        assert_eq!(loaded_dict.personal_words, vec!["WisprFlow"]);
        assert_eq!(loaded_dict.starred_words, vec!["WisprFlow"]);
        assert_eq!(
            loaded_dict.apply_replacements("Run Kube Ctl apply today"),
            "Run kubectl apply today"
        );
        assert_eq!(
            loaded_dict.apply_replacements("My booking link."),
            "https://cal.com/example"
        );

        let hk = HotkeySpec::parse("Ctrl+Shift+E").unwrap();
        assert!(hk.ctrl && hk.shift && !hk.alt);
        assert_eq!(hk.key, HotkeyKey::Letter(b'E'));
        assert_eq!(
            HotkeySpec::parse("Alt+F9").unwrap().key,
            HotkeyKey::Fn(9)
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
