//! Shared Wispr Flow streaming gRPC (`TranscribeStream`) + HTTP (`/llm/dictation`) engine.

use crate::{audio, auth, config::DictionaryConfig, proto};
use base64::Engine;
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::transport::{Channel, ClientTlsConfig};
use uuid::Uuid;

pub const GRPC_ENDPOINT: &str = "https://inference.wisprflow.com";
pub const HTTP_ENDPOINT: &str = "https://api.wisprflow.ai/llm/dictation";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppCategory {
    Other,
    Chat,
    Email,
    Code,
}

#[derive(Debug, Clone)]
pub struct AppContextInfo {
    pub app_name: String,
    pub window_title: String,
    pub bundle_id: String,
    pub category: AppCategory,
}

impl AppContextInfo {
    pub fn from_foreground(app_name: String, window_title: String) -> Self {
        let lower_app = app_name.to_ascii_lowercase();
        let lower_title = window_title.to_ascii_lowercase();
        let category = if lower_app.contains("slack")
            || lower_app.contains("discord")
            || lower_app.contains("teams")
            || lower_app.contains("whatsapp")
            || lower_app.contains("telegram")
            || lower_title.contains("slack")
            || lower_title.contains("discord")
        {
            AppCategory::Chat
        } else if lower_app.contains("outlook")
            || lower_app.contains("thunderbird")
            || lower_app.contains("mail")
            || lower_title.contains("gmail")
            || lower_title.contains("outlook")
        {
            AppCategory::Email
        } else if lower_app.contains("code")
            || lower_app.contains("cursor")
            || lower_app.contains("windsurf")
            || lower_app.contains("zed")
            || lower_app.contains("terminal")
            || lower_app.contains("powershell")
            || lower_app.contains("cmd")
            || lower_app.contains("alacritty")
            || lower_app.contains("wezterm")
            || lower_app.contains("idea")
            || lower_app.contains("pycharm")
        {
            AppCategory::Code
        } else {
            AppCategory::Other
        };
        let bundle_id = app_name.clone();
        Self {
            app_name,
            window_title,
            bundle_id,
            category,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OutputSummary {
    pub transport: &'static str,
    pub status: String,
    pub text: String,
    pub raw_text: String,
    pub origin: Option<String>,
    pub server_total_ms: Option<u64>,
    pub client_commit_to_result_ms: u64,
}

#[derive(Debug, Clone)]
pub enum LiveUpdate {
    Partial(String),
    Committing,
}

fn duration_to_ms(d: Option<&prost_types::Duration>) -> Option<u64> {
    d.map(|dur| {
        let secs = dur.seconds.max(0) as u64;
        let nanos = dur.nanos.max(0) as u64;
        secs * 1000 + nanos / 1_000_000
    })
}

pub fn build_init_request(
    creds: &auth::AuthCredentials,
    langs: &[String],
    raw_only: bool,
    dict: Option<&DictionaryConfig>,
    extra_words: &[String],
    app_ctx: Option<&AppContextInfo>,
) -> proto::Request {
    let lang_enums: Vec<i32> = langs
        .iter()
        .map(|l| proto::language_code_to_enum(l))
        .filter(|&v| v != 0)
        .collect();

    let editing_strength = if raw_only { 1 } else { 2 }; // VERBATIM vs LIGHT

    let mut personal_words = dict
        .map(|d| d.personal_words.clone())
        .unwrap_or_default();
    for w in extra_words {
        let t = w.trim();
        if !t.is_empty() && !personal_words.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            personal_words.push(t.to_string());
        }
    }
    let starred_words = dict.map(|d| d.starred_words.clone()).unwrap_or_default();
    let replacements_personal = dict.map(|d| d.replacements.clone()).unwrap_or_default();
    let snippets_personal = dict.map(|d| d.snippets.clone()).unwrap_or_default();

    let (app_name, bundle_id, content_text, is_slack, override_style, proto_app_type) =
        if let Some(ctx) = app_ctx {
            let slack = ctx.app_name.to_ascii_lowercase().contains("slack")
                || ctx.window_title.to_ascii_lowercase().contains("slack");
            let (ovr, app_type) = match ctx.category {
                AppCategory::Chat => (2, 1),
                AppCategory::Email => (4, 2),
                AppCategory::Code => (3, 1),
                AppCategory::Other => (0, 1),
            };
            (
                ctx.app_name.clone(),
                ctx.bundle_id.clone(),
                ctx.window_title.clone(),
                slack,
                ovr,
                app_type,
            )
        } else {
            (String::new(), String::new(), String::new(), false, 0, 1)
        };

    proto::Request {
        init: Some(proto::Init {
            metadata: Some(proto::Metadata {
                user_id: creds.user_id.clone(),
                session_id: Uuid::new_v4().to_string(),
                request_id: Uuid::new_v4().to_string(),
                audio_encoding: 1, // AudioEncoding::WAV (raw 16kHz 16-bit mono PCM chunks)
                environment: 1,    // Environment::PRODUCTION
                client: Some(proto::Client {
                    name: "Wispr Flow".to_string(),
                    platform: if cfg!(target_os = "macos") { 1 } else { 2 },
                    version: Some(proto::Version {
                        major: 1,
                        minor: 6,
                        patch: 1772,
                    }),
                }),
                debug: false,
                referral_code: String::new(),
                always_wait_scribe: false,
            }),
            preferences: Some(proto::Preferences {
                user: Some(proto::User {
                    first_name: String::new(),
                    last_name: String::new(),
                    email: creds.email.clone(),
                }),
                language: lang_enums,
                vocabulary: Some(proto::StaticVocabulary {
                    dictionary_personal: personal_words,
                    dictionary_team: Vec::new(),
                    dictionary_personal_starred: starred_words,
                    dictionary_team_starred: Vec::new(),
                }),
                replacements: Some(proto::Replacements {
                    replacements_personal,
                    replacements_team: HashMap::new(),
                    snippets_personal,
                    snippets_team: HashMap::new(),
                }),
                style_config: Some(proto::StyleConfig {
                    general_style: Some(proto::GeneralWritingStyle::default()),
                    override_style,
                    tagging: Some(proto::TaggingStyle {
                        slack: Some(is_slack),
                    }),
                    signature: Some(proto::SignatureStyle {
                        flow_signature_prefix: 0,
                        flow_signature_hyperlink: None,
                        sign_emails: None,
                    }),
                    editing_strength,
                }),
            }),
            state: None,
        }),
        context: Some(proto::Context {
            app: Some(proto::App {
                name: app_name,
                bundle_id,
                url: String::new(),
                r#type: proto_app_type,
            }),
            user_identifier: String::new(),
            content_text,
            content_html: String::new(),
        }),
        payload: None,
        commit: 2, // COMMIT_FALSE
    }
}

pub fn build_audio_request(pcm_chunk: Vec<u8>) -> proto::Request {
    proto::Request {
        init: None,
        context: None,
        payload: Some(proto::Payload {
            audio: Some(proto::AudioOneof::AudioPackets(proto::AudioPackets {
                items: vec![pcm_chunk],
            })),
        }),
        commit: 2, // COMMIT_FALSE
    }
}

pub fn build_commit_request() -> proto::Request {
    proto::Request {
        init: None,
        context: None,
        payload: None,
        commit: 1, // COMMIT_TRUE
    }
}

pub async fn connect_grpc_channel() -> Result<Channel, String> {
    let tls = ClientTlsConfig::new().with_native_roots();
    Channel::from_static(GRPC_ENDPOINT)
        .tls_config(tls)
        .map_err(|e| format!("TLS config error: {e}"))?
        .connect_timeout(Duration::from_secs(6))
        .tcp_nodelay(true)
        .http2_keep_alive_interval(Duration::from_secs(10))
        .keep_alive_timeout(Duration::from_secs(4))
        .connect()
        .await
        .map_err(|e| format!("Failed to connect to {GRPC_ENDPOINT}: {e}"))
}

/// Reuse a recently warmed gRPC `Channel` (<= 300s old; HTTP/2 keepalive pings every 10s)
/// or establish a fresh TLS HTTP/2 connection.
pub async fn warm_or_connect_channel(
    cache: &tokio::sync::Mutex<Option<(Channel, Instant)>>,
) -> Result<Channel, String> {
    {
        let guard = cache.lock().await;
        if let Some((ref chan, created_at)) = *guard {
            if created_at.elapsed() < Duration::from_secs(300) {
                return Ok(chan.clone());
            }
        }
    }
    let fresh = connect_grpc_channel().await?;
    let mut guard = cache.lock().await;
    *guard = Some((fresh.clone(), Instant::now()));
    Ok(fresh)
}

/// Drop any cached warm gRPC `Channel` (e.g. after a transport/stream error).
pub async fn invalidate_warm_channel(
    cache: &tokio::sync::Mutex<Option<(Channel, Instant)>>,
) {
    let mut guard = cache.lock().await;
    *guard = None;
}

fn clean_edge_word(w: &str) -> String {
    w.trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase()
}

/// Append `piece` onto `accumulated`, trimming 1-2 duplicated boundary words caused by audio overlap.
pub fn append_dedup_words(accumulated: &mut String, piece: &str) {
    let new_words: Vec<&str> = piece.split_whitespace().collect();
    if new_words.is_empty() {
        return;
    }
    let acc_words: Vec<&str> = accumulated.split_whitespace().collect();
    let max_k = acc_words.len().min(new_words.len()).min(3);
    let mut overlap = 0usize;
    for k in (1..=max_k).rev() {
        let matches = acc_words[acc_words.len() - k..]
            .iter()
            .zip(&new_words[..k])
            .all(|(a, b)| {
                let ca = clean_edge_word(a);
                let cb = clean_edge_word(b);
                !ca.is_empty() && ca == cb
            });
        if matches {
            overlap = k;
            break;
        }
    }
    for word in &new_words[overlap..] {
        if !accumulated.is_empty() {
            accumulated.push(' ');
        }
        accumulated.push_str(word);
    }
}

pub async fn run_http_fallback(
    creds: &auth::AuthCredentials,
    wav_bytes: &[u8],
    langs: &[String],
    raw_only: bool,
) -> Result<serde_json::Value, String> {
    let pipeline = if raw_only {
        vec!["transcribe"]
    } else {
        vec!["transcribe", "align", "format"]
    };

    let payload = json!({
        "request": {
            "access_token": creds.access_token,
            "audio": base64::engine::general_purpose::STANDARD.encode(wav_bytes),
            "audio_packets": serde_json::Value::Null,
            "pipeline": pipeline,
            "context": {
                "app": {"name": "", "bundle_id": "", "type": "other", "url": ""},
                "ax_context": [],
                "ocr_context": [],
                "variable_names": [],
                "file_names": [],
                "dictionary_context": [],
                "user_first_name": "",
                "user_last_name": "",
                "textbox_contents": serde_json::Value::Null,
                "content_text": ""
            },
            "personalization_style_settings": {},
            "language": langs,
            "app": "other",
            "user": {"uuid": creds.user_id},
            "metadata": {
                "session_id": Uuid::new_v4().to_string(),
                "environment": "production",
                "client_platform": "desktop_windows",
                "client_version": "1.6.1772",
                "transcript_entity_uuid": Uuid::new_v4().to_string()
            },
            "prev_asr_text": "",
            "prev_llm_text": "",
            "prev_detected_language": serde_json::Value::Null,
            "last_nonempty_status": serde_json::Value::Null,
            "debug_mode": false,
            "test_mode": false
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let resp = client
        .post(HTTP_ENDPOINT)
        .header("Authorization", &creds.access_token)
        .header("Content-Type", "application/json")
        .header("Accept-Encoding", "identity")
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("HTTP request error: {e}"))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("Failed reading HTTP body: {e}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {text}"));
    }

    serde_json::from_str(&text).map_err(|e| format!("Invalid JSON response: {e}"))
}

pub struct DictationConfig {
    pub langs: Vec<String>,
    pub raw_only: bool,
    pub use_http: bool,
    pub wav_save_path: Option<PathBuf>,
    pub input_file: Option<PathBuf>,
    pub extra_words: Vec<String>,
    pub input_device: Option<String>,
    pub app_context: Option<AppContextInfo>,
}

/// Transcribe an in-memory 16 kHz / 16-bit mono PCM segment, optionally reusing a warm gRPC `Channel`.
pub async fn transcribe_pcm_segment(
    creds: &auth::AuthCredentials,
    pcm: Vec<u8>,
    langs: &[String],
    raw_only: bool,
    use_http: bool,
    dict: Option<&DictionaryConfig>,
    extra_words: &[String],
    warm_channel: Option<Channel>,
) -> Result<OutputSummary, String> {
    if pcm.is_empty() {
        return Ok(OutputSummary {
            transport: "none",
            status: "empty".to_string(),
            text: String::new(),
            raw_text: String::new(),
            origin: None,
            server_total_ms: None,
            client_commit_to_result_ms: 0,
        });
    }

    if !use_http {
        let (grpc_tx, grpc_rx) = mpsc::unbounded_channel::<proto::Request>();
        let _ = grpc_tx.send(build_init_request(
            creds,
            langs,
            raw_only,
            dict,
            extra_words,
            None,
        ));
        for chunk in pcm.chunks(audio::CHUNK_BYTES * 12) {
            let _ = grpc_tx.send(build_audio_request(chunk.to_vec()));
        }
        let commit_started = Instant::now();
        let _ = grpc_tx.send(build_commit_request());
        drop(grpc_tx);

        let chan = match warm_channel {
            Some(c) => Ok(c),
            None => connect_grpc_channel().await,
        };
        if let Ok(channel) = chan {
            let rx_stream = UnboundedReceiverStream::new(grpc_rx);
            if let Ok(resp) =
                proto::open_transcribe_stream(channel, rx_stream, &creds.access_token, raw_only)
                    .await
            {
                let mut stream = resp.into_inner();
                let mut latest_raw = String::new();
                let mut latest_formatted = String::new();
                while let Ok(Some(msg)) = stream.message().await {
                    for state in msg.state.into_iter().chain(msg.all_states.into_iter()) {
                        if let Some(rt) = state.raw_text {
                            if !rt.content.is_empty() {
                                latest_raw = rt.content;
                            }
                        }
                        if let Some(ft) = state.formatted_text {
                            if !ft.content.is_empty() {
                                latest_formatted = ft.content;
                            }
                        }
                    }
                    if let Some(res) = msg.result {
                        let out = res.output.unwrap_or_default();
                        let raw_text = if !latest_raw.is_empty() {
                            latest_raw
                        } else {
                            out.plaintext.clone()
                        };
                        let mut text = if raw_only {
                            raw_text.clone()
                        } else if !latest_formatted.is_empty() {
                            latest_formatted
                        } else if !out.plaintext.is_empty() {
                            out.plaintext
                        } else {
                            raw_text.clone()
                        };
                        if let Some(d) = dict {
                            text = d.apply_replacements(&text);
                        }
                        return Ok(OutputSummary {
                            transport: "grpc",
                            status: "formatted".to_string(),
                            text,
                            raw_text,
                            origin: (!res.transcript_origin.is_empty())
                                .then_some(res.transcript_origin),
                            server_total_ms: duration_to_ms(
                                res.response_time.as_ref().and_then(|rt| rt.total.as_ref()),
                            ),
                            client_commit_to_result_ms: commit_started.elapsed().as_millis() as u64,
                        });
                    }
                }
                if !latest_raw.is_empty() || !latest_formatted.is_empty() {
                    let mut text = if raw_only || latest_formatted.is_empty() {
                        latest_raw.clone()
                    } else {
                        latest_formatted
                    };
                    if let Some(d) = dict {
                        text = d.apply_replacements(&text);
                    }
                    return Ok(OutputSummary {
                        transport: "grpc_partial",
                        status: "partial".to_string(),
                        text,
                        raw_text: latest_raw,
                        origin: None,
                        server_total_ms: None,
                        client_commit_to_result_ms: commit_started.elapsed().as_millis() as u64,
                    });
                }
            }
        }
    }

    let wav_bytes = audio::build_wav_bytes(&pcm);
    let http_start = Instant::now();
    let json_resp = run_http_fallback(creds, &wav_bytes, langs, raw_only).await?;
    let raw_text = json_resp
        .get("asr_text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let llm_text = json_resp
        .get("llm_text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut text = if raw_only || llm_text.is_empty() {
        raw_text.clone()
    } else {
        llm_text
    };
    if let Some(d) = dict {
        text = d.apply_replacements(&text);
    }
    Ok(OutputSummary {
        transport: "http",
        status: json_resp
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
        text,
        raw_text,
        origin: json_resp
            .get("transcript_origin")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        server_total_ms: json_resp
            .get("total_time")
            .and_then(|v| v.as_f64())
            .map(|s| (s * 1000.0).round() as u64),
        client_commit_to_result_ms: http_start.elapsed().as_millis() as u64,
    })
}

/// Stream audio (either from `input_file` or live microphone until `stop_flag` is set)
/// to Wispr Flow gRPC (`TranscribeStream`), falling back to HTTP `/llm/dictation` if needed.
pub async fn run_dictation_session(
    creds: &auth::AuthCredentials,
    cfg: &DictationConfig,
    stop_flag: Arc<AtomicBool>,
    cancel_flag: Option<Arc<AtomicBool>>,
    meter: Option<Arc<audio::AudioMeter>>,
    live_tx: Option<mpsc::UnboundedSender<LiveUpdate>>,
    channel_task: Option<tokio::task::JoinHandle<Result<Channel, String>>>,
) -> Result<(OutputSummary, Option<serde_json::Value>), String> {
    let dict = DictionaryConfig::load();
    let (grpc_tx, grpc_rx) = mpsc::unbounded_channel::<proto::Request>();
    grpc_tx
        .send(build_init_request(
            creds,
            &cfg.langs,
            cfg.raw_only,
            Some(&dict),
            &cfg.extra_words,
            cfg.app_context.as_ref(),
        ))
        .map_err(|_| "Failed to enqueue gRPC init message".to_string())?;

    let commit_started_slot: Arc<std::sync::Mutex<Option<Instant>>> =
        Arc::new(std::sync::Mutex::new(None));
    let (chan_tx, chan_rx) = tokio::sync::watch::channel::<Option<Channel>>(None);

    let stream_handle = if !cfg.use_http {
        let token = creds.access_token.clone();
        let disable_fmt = cfg.raw_only;
        let raw_only_flag = cfg.raw_only;
        let live_tx_stream = live_tx.clone();
        let dict_clone = dict.clone();
        let commit_slot = commit_started_slot.clone();

        Some(tokio::spawn(async move {
            let channel = match channel_task {
                Some(h) => h.await.map_err(|e| format!("Channel task panic: {e}"))??,
                None => connect_grpc_channel().await?,
            };
            let _ = chan_tx.send(Some(channel.clone()));
            let rx_stream = UnboundedReceiverStream::new(grpc_rx);
            let mut stream = proto::open_transcribe_stream(channel, rx_stream, &token, disable_fmt)
                .await
                .map(|r| r.into_inner())
                .map_err(|s| format!("gRPC error ({}): {}", s.code(), s.message()))?;

            let mut latest_raw = String::new();
            let mut latest_formatted = String::new();

            while let Some(resp) = stream
                .message()
                .await
                .map_err(|s| format!("gRPC stream error ({}): {}", s.code(), s.message()))?
            {
                for state in resp.state.into_iter().chain(resp.all_states.into_iter()) {
                    if let Some(ref rt) = state.raw_text {
                        if !rt.content.is_empty() {
                            latest_raw = rt.content.clone();
                        }
                    }
                    if let Some(ref ft) = state.formatted_text {
                        if !ft.content.is_empty() {
                            latest_formatted = ft.content.clone();
                        }
                    }
                    if let Some(ref tx) = live_tx_stream {
                        let preview = if raw_only_flag || latest_formatted.is_empty() {
                            &latest_raw
                        } else {
                            &latest_formatted
                        };
                        if !preview.is_empty() {
                            let _ = tx.send(LiveUpdate::Partial(preview.clone()));
                        }
                    }
                }

                if let Some(res) = resp.result {
                    let commit_ms = commit_slot
                        .lock()
                        .ok()
                        .and_then(|g| *g)
                        .map(|t| t.elapsed().as_millis() as u64)
                        .unwrap_or(0);
                    let out = res.output.unwrap_or_default();
                    let raw_text = if !latest_raw.is_empty() {
                        latest_raw
                    } else {
                        out.plaintext.clone()
                    };
                    let mut text = if raw_only_flag {
                        raw_text.clone()
                    } else if !latest_formatted.is_empty() {
                        latest_formatted
                    } else if !out.plaintext.is_empty() {
                        out.plaintext
                    } else {
                        raw_text.clone()
                    };
                    text = dict_clone.apply_replacements(&text);

                    let status_str = match res.status {
                        1 => "formatted",
                        2 => "error",
                        3 => "raw_transcript",
                        _ => "unspecified",
                    }
                    .to_string();

                    return Ok::<Option<OutputSummary>, String>(Some(OutputSummary {
                        transport: "grpc",
                        status: status_str,
                        text,
                        raw_text,
                        origin: if res.transcript_origin.is_empty() {
                            None
                        } else {
                            Some(res.transcript_origin)
                        },
                        server_total_ms: duration_to_ms(
                            res.response_time.as_ref().and_then(|rt| rt.total.as_ref()),
                        ),
                        client_commit_to_result_ms: commit_ms,
                    }));
                }
            }

            if !latest_raw.is_empty() || !latest_formatted.is_empty() {
                let commit_ms = commit_slot
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .map(|t| t.elapsed().as_millis() as u64)
                    .unwrap_or(0);
                let mut text = if raw_only_flag || latest_formatted.is_empty() {
                    latest_raw.clone()
                } else {
                    latest_formatted
                };
                text = dict_clone.apply_replacements(&text);
                return Ok(Some(OutputSummary {
                    transport: "grpc_partial",
                    status: "partial".to_string(),
                    text,
                    raw_text: latest_raw,
                    origin: None,
                    server_total_ms: None,
                    client_commit_to_result_ms: commit_ms,
                }));
            }

            Ok(None)
        }))
    } else {
        drop(grpc_rx);
        None
    };

    let pcm_all: Vec<u8>;

    if let Some(ref file_path) = cfg.input_file {
        let (pcm, _wav) = audio::read_validated_wav(file_path)?;
        for chunk in pcm.chunks(audio::CHUNK_BYTES * 12) {
            let _ = grpc_tx.send(build_audio_request(chunk.to_vec()));
        }
        if let Ok(mut g) = commit_started_slot.lock() {
            *g = Some(Instant::now());
        }
        let _ = grpc_tx.send(build_commit_request());
        drop(grpc_tx);
        pcm_all = pcm;
    } else {
        let (pcm_tx, mut pcm_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let stop_capture = stop_flag.clone();
        let dev_name = cfg.input_device.clone();
        let capture_handle = tokio::task::spawn_blocking(move || {
            audio::capture_pcm_streaming_metered_with_device(
                stop_capture,
                pcm_tx,
                meter,
                dev_name.as_deref(),
            )
        });

        let (live_pcm_tx, mut live_pcm_rx) = if live_tx.is_some() && !cfg.use_http {
            let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };

        let preview_handle = if let (Some(mut rx), Some(ltx)) = (live_pcm_rx.take(), live_tx.clone())
        {
            let p_creds = creds.clone();
            let p_langs = cfg.langs.clone();
            let p_dict = dict.clone();
            let p_extra = cfg.extra_words.clone();
            let p_use_http = cfg.use_http;
            let p_stop = stop_flag.clone();
            let mut p_chan_rx = chan_rx.clone();
            Some(tokio::spawn(async move {
                struct AbortOnDrop(tokio::task::JoinHandle<()>);
                impl Drop for AbortOnDrop {
                    fn drop(&mut self) {
                        self.0.abort();
                    }
                }

                // Responsive chunking for live word streaming:
                // - Lower speech threshold + 100ms pre-roll preserves soft initial consonants.
                // - Shorter 400ms first chunk gets the first word on screen fast.
                // - Concurrent in-flight preview RPCs (up to 3) prevent RTT head-of-line stalls.
                const SPEECH_RMS_THRESHOLD: f32 = 0.0035;
                const PRE_ROLL_CHUNKS: usize = 2; // 100ms
                const FIRST_CHUNK_MAX_BYTES: usize = audio::CHUNK_BYTES * 8; // ~0.40s
                const MIN_BYTES_ON_PAUSE: usize = audio::CHUNK_BYTES * 5; // ~0.25s
                const MAX_BYTES_FOR_CHUNK: usize = audio::CHUNK_BYTES * 11; // ~0.55s
                const OVERLAP_BYTES: usize = audio::CHUNK_BYTES * 2; // 100ms rolling context
                const SILENCE_CHUNKS: usize = 2; // ~100ms micro-pause
                const MAX_IN_FLIGHT_PREVIEWS: usize = 3;
                const PREVIEW_RPC_TIMEOUT: Duration = Duration::from_millis(2400);

                let (seg_tx, mut seg_rx) = mpsc::channel::<(usize, Vec<u8>)>(8);
                let w_stop = p_stop.clone();
                let mut worker = AbortOnDrop(tokio::spawn(async move {
                    let chan_opt = if p_use_http {
                        None
                    } else {
                        loop {
                            if w_stop.load(Ordering::Relaxed) {
                                return;
                            }
                            if let Some(ch) = p_chan_rx.borrow().clone() {
                                break Some(ch);
                            }
                            match tokio::time::timeout(
                                Duration::from_millis(2500),
                                p_chan_rx.changed(),
                            )
                            .await
                            {
                                Ok(Ok(())) => continue,
                                _ => break p_chan_rx.borrow().clone(),
                            }
                        }
                    };

                    if !p_use_http && chan_opt.is_none() {
                        return;
                    }

                    let sem = Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT_PREVIEWS));
                    let (res_tx, mut res_rx) =
                        mpsc::unbounded_channel::<(usize, Option<String>)>();
                    let mut in_flight = 0usize;
                    let mut pending = std::collections::BTreeMap::<usize, Option<String>>::new();
                    let mut next_seq = 0usize;
                    let mut accumulated = String::new();
                    let mut seg_closed = false;

                    let drain_ready = |pending: &mut std::collections::BTreeMap<usize, Option<String>>,
                                       next_seq: &mut usize,
                                       accumulated: &mut String| {
                        let mut changed = false;
                        while let Some(piece_opt) = pending.remove(next_seq) {
                            *next_seq += 1;
                            if let Some(piece) = piece_opt {
                                let trimmed = piece.trim();
                                if !trimmed.is_empty() {
                                    append_dedup_words(accumulated, trimmed);
                                    changed = true;
                                }
                            }
                        }
                        if changed && !w_stop.load(Ordering::Relaxed) {
                            let _ = ltx.send(LiveUpdate::Partial(accumulated.clone()));
                        }
                    };

                    loop {
                        if w_stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if seg_closed && in_flight == 0 {
                            break;
                        }
                        tokio::select! {
                            biased;
                            Some((seq, piece_opt)) = res_rx.recv(), if in_flight > 0 => {
                                in_flight -= 1;
                                pending.insert(seq, piece_opt);
                                drain_ready(&mut pending, &mut next_seq, &mut accumulated);
                            }
                            maybe_seg = seg_rx.recv(), if !seg_closed => {
                                match maybe_seg {
                                    Some((seq, pcm)) => {
                                        let Ok(permit) = sem.clone().acquire_owned().await else {
                                            break;
                                        };
                                        if w_stop.load(Ordering::Relaxed) {
                                            break;
                                        }
                                        in_flight += 1;
                                        let creds_c = p_creds.clone();
                                        let langs_c = p_langs.clone();
                                        let dict_c = p_dict.clone();
                                        let extra_c = p_extra.clone();
                                        let chan_c = chan_opt.clone();
                                        let rtx = res_tx.clone();
                                        let stop_c = w_stop.clone();
                                        tokio::spawn(async move {
                                            let _permit = permit;
                                            if stop_c.load(Ordering::Relaxed) {
                                                let _ = rtx.send((seq, None));
                                                return;
                                            }
                                            let res = tokio::time::timeout(
                                                PREVIEW_RPC_TIMEOUT,
                                                transcribe_pcm_segment(
                                                    &creds_c,
                                                    pcm,
                                                    &langs_c,
                                                    true, // raw ASR for fast live preview
                                                    p_use_http,
                                                    Some(&dict_c),
                                                    &extra_c,
                                                    chan_c,
                                                ),
                                            )
                                            .await;
                                            let text = match res {
                                                Ok(Ok(sum)) if !stop_c.load(Ordering::Relaxed) => {
                                                    Some(sum.text)
                                                }
                                                _ => None,
                                            };
                                            let _ = rtx.send((seq, text));
                                        });
                                    }
                                    None => {
                                        seg_closed = true;
                                    }
                                }
                            }
                        }
                    }
                }));

                let mut seg_buf = Vec::<u8>::with_capacity(MAX_BYTES_FOR_CHUNK + OVERLAP_BYTES);
                let mut overlap_tail = Vec::<u8>::with_capacity(OVERLAP_BYTES);
                let mut pre_roll =
                    std::collections::VecDeque::<Vec<u8>>::with_capacity(PRE_ROLL_CHUNKS);
                let mut has_speech = false;
                let mut trailing_silence = 0usize;
                let mut seq_counter = 0usize;

                while let Some(chunk) = rx.recv().await {
                    if p_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let speech = audio::pcm_has_speech(&chunk, SPEECH_RMS_THRESHOLD);
                    if seg_buf.is_empty() {
                        if !speech {
                            if pre_roll.len() == PRE_ROLL_CHUNKS {
                                pre_roll.pop_front();
                            }
                            pre_roll.push_back(chunk);
                            continue;
                        }
                        if !overlap_tail.is_empty() {
                            seg_buf.extend_from_slice(&overlap_tail);
                            pre_roll.clear();
                        } else {
                            while let Some(pr) = pre_roll.pop_front() {
                                seg_buf.extend_from_slice(&pr);
                            }
                        }
                        has_speech = true;
                        trailing_silence = 0;
                        seg_buf.extend_from_slice(&chunk);
                    } else {
                        seg_buf.extend_from_slice(&chunk);
                        if speech {
                            has_speech = true;
                            trailing_silence = 0;
                        } else {
                            trailing_silence += 1;
                        }
                    }

                    let max_bytes = if seq_counter == 0 {
                        FIRST_CHUNK_MAX_BYTES
                    } else {
                        MAX_BYTES_FOR_CHUNK
                    };
                    let ready = seg_buf.len() >= max_bytes
                        || (has_speech
                            && seg_buf.len() >= MIN_BYTES_ON_PAUSE
                            && trailing_silence >= SILENCE_CHUNKS);
                    if ready {
                        overlap_tail.clear();
                        if seg_buf.len() > OVERLAP_BYTES {
                            overlap_tail
                                .extend_from_slice(&seg_buf[seg_buf.len() - OVERLAP_BYTES..]);
                        }
                        let pcm = std::mem::take(&mut seg_buf);
                        has_speech = false;
                        trailing_silence = 0;
                        let seq = seq_counter;
                        seq_counter += 1;
                        let _ = seg_tx.try_send((seq, pcm));
                    }
                }
                drop(seg_tx);
                let _ = (&mut worker.0).await;
            }))
        } else {
            None
        };

        let forward_tx = grpc_tx.clone();
        let forward_handle = tokio::spawn(async move {
            while let Some(chunk) = pcm_rx.recv().await {
                if let Some(ref lp) = live_pcm_tx {
                    let _ = lp.send(chunk.clone());
                }
                let _ = forward_tx.send(build_audio_request(chunk));
            }
        });

        // Wait until capture ends (when stop_flag becomes true).
        pcm_all = capture_handle
            .await
            .map_err(|e| format!("Audio capture thread panic: {e}"))??;
        let _ = forward_handle.await;
        if let Some(ph) = preview_handle {
            ph.abort();
        }

        if cancel_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed))
        {
            drop(grpc_tx);
            if let Some(h) = stream_handle {
                h.abort();
            }
            return Err("Dictation cancelled.".to_string());
        }

        if let Some(ref tx) = live_tx {
            let _ = tx.send(LiveUpdate::Committing);
        }
        if let Ok(mut g) = commit_started_slot.lock() {
            *g = Some(Instant::now());
        }
        let _ = grpc_tx.send(build_commit_request());
        drop(grpc_tx);

        if let Some(ref save_path) = cfg.wav_save_path {
            if let Err(e) = audio::save_wav(save_path, &pcm_all) {
                eprintln!("Warning: could not save WAV: {e}");
            }
        }
    }

    // Ensure stop_flag is marked so any caller waiting sees completion.
    stop_flag.store(true, Ordering::Relaxed);

    if let Some(handle) = stream_handle {
        match handle.await.map_err(|e| format!("gRPC task panic: {e}"))? {
            Ok(Some(summary)) => return Ok((summary, None)),
            Ok(None) => {
                eprintln!("gRPC stream ended without result; falling back to HTTP...");
            }
            Err(err) => {
                eprintln!("gRPC failed ({err}); falling back to HTTP...");
            }
        }
    }

    let wav_bytes = audio::build_wav_bytes(&pcm_all);
    let http_start = Instant::now();
    let json_resp = run_http_fallback(creds, &wav_bytes, &cfg.langs, cfg.raw_only).await?;
    let elapsed_ms = http_start.elapsed().as_millis() as u64;

    let status = json_resp
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let raw_text = json_resp
        .get("asr_text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let llm_text = json_resp
        .get("llm_text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut text = if cfg.raw_only || llm_text.is_empty() {
        raw_text.clone()
    } else {
        llm_text
    };
    text = dict.apply_replacements(&text);
    let server_total_ms = json_resp
        .get("total_time")
        .and_then(|v| v.as_f64())
        .map(|s| (s * 1000.0).round() as u64);

    Ok((
        OutputSummary {
            transport: "http",
            status,
            text,
            raw_text,
            origin: json_resp
                .get("transcript_origin")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            server_total_ms,
            client_commit_to_result_ms: elapsed_ms,
        },
        Some(json_resp),
    ))
}

#[cfg(test)]
mod tests {
    use super::append_dedup_words;

    #[test]
    fn dedups_overlapping_boundary_words() {
        let mut acc = "Hello world,".to_string();
        append_dedup_words(&mut acc, "world how are you");
        assert_eq!(acc, "Hello world, how are you");

        append_dedup_words(&mut acc, "are you doing today");
        assert_eq!(acc, "Hello world, how are you doing today");

        append_dedup_words(&mut acc, "now");
        assert_eq!(acc, "Hello world, how are you doing today now");
    }
}
