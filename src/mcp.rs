//! Headless stdio MCP (Model Context Protocol) JSON-RPC 2.0 server for Claude, Gemini, etc.
//! Zero GUI / zero idle RAM: spawned on demand by the AI client via `wispr mcp`.

use crate::calendar;
use crate::config::{self, AppConfig, DictionaryConfig};
use crate::history;
use crate::meetings;
use crate::platform::{self, IpcRequest};
use crate::summarizer;
use serde_json::{json, Value};
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader};

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_err(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn tool_text(text: String, is_error: bool) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": text,
        }],
        "isError": is_error,
    })
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_meetings",
            "description": "List recent recorded meetings with IDs, titles, timestamps, segment counts, and active status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Max meetings to return (default 20)" },
                    "query": { "type": "string", "description": "Optional filter on title, ID, or attendees" }
                }
            }
        },
        {
            "name": "get_meeting_transcript",
            "description": "Read the Markdown transcript and notes for a meeting (use 'latest' for the most recent or active meeting).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "meeting_id": { "type": "string", "description": "Meeting ID or 'latest'" },
                    "tail_lines": { "type": "integer", "description": "Optional number of trailing lines to return" }
                },
                "required": ["meeting_id"]
            }
        },
        {
            "name": "search_meetings",
            "description": "Stream-search across all meeting transcripts and notes for a keyword or phrase.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text" },
                    "limit": { "type": "integer", "description": "Max matching snippets (default 25)" }
                },
                "required": ["query"]
            }
        },
        {
            "name": "append_meeting_note",
            "description": "Append a note, summary, or action items block to a meeting.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "meeting_id": { "type": "string", "description": "Meeting ID or 'latest'" },
                    "text": { "type": "string", "description": "Note or summary Markdown text" },
                    "kind": { "type": "string", "enum": ["note", "summary", "action_items"], "description": "Section kind (default 'note')" }
                },
                "required": ["meeting_id", "text"]
            }
        },
        {
            "name": "rename_speaker",
            "description": "Rename a speaker label (e.g. 'Them' -> 'Alice') across an entire meeting transcript.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "meeting_id": { "type": "string", "description": "Meeting ID or 'latest'" },
                    "from": { "type": "string", "description": "Existing speaker label (e.g. 'Them')" },
                    "to": { "type": "string", "description": "New speaker name" }
                },
                "required": ["meeting_id", "from", "to"]
            }
        },
        {
            "name": "start_meeting",
            "description": "Start recording a live meeting in the running Wispr Flow overlay.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Optional meeting title" }
                }
            }
        },
        {
            "name": "stop_meeting",
            "description": "Stop the currently recording meeting in the running Wispr Flow overlay.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "meeting_status",
            "description": "Check whether a live meeting is currently recording in the overlay.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "get_dictionary",
            "description": "Read the user's custom personal vocabulary words and text replacements.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "update_dictionary",
            "description": "Add/remove custom vocabulary words, phrase replacements, or voice snippets for accurate transcription.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "add_word": { "type": "string" },
                    "star": { "type": "boolean" },
                    "remove_word": { "type": "string" },
                    "replace_from": { "type": "string" },
                    "replace_to": { "type": "string" },
                    "snippet_trigger": { "type": "string" },
                    "snippet_text": { "type": "string" }
                }
            }
        },
        {
            "name": "export_meeting",
            "description": "Export a meeting transcript as SRT or WebVTT subtitles.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "meeting_id": { "type": "string", "description": "Meeting ID or 'latest'" },
                    "format": { "type": "string", "enum": ["srt", "vtt"], "description": "Subtitle format" }
                },
                "required": ["meeting_id", "format"]
            }
        },
        {
            "name": "bookmark_meeting",
            "description": "Drop a timestamped highlight/bookmark into the active or latest meeting.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "meeting_id": { "type": "string" },
                    "label": { "type": "string" }
                }
            }
        },
        {
            "name": "get_dictation_history",
            "description": "Read or search recent quick push-to-talk dictations.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }
        },
        {
            "name": "get_upcoming_events",
            "description": "Read upcoming/active meetings from configured ICS calendar feeds.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hours_ahead": { "type": "integer", "description": "Lookahead window in hours (default 24)" }
                }
            }
        },
        {
            "name": "get_last_dictation",
            "description": "Read the most recent push-to-talk dictation transcript.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "summarize_meeting",
            "description": "Generate and save an AI summary & action items for a meeting using the configured LLM API (optional; MCP clients can also summarize directly via get_meeting_transcript + append_meeting_note).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "meeting_id": { "type": "string", "description": "Meeting ID or 'latest'" }
                },
                "required": ["meeting_id"]
            }
        },
        {
            "name": "ask_meetings",
            "description": "Answer a question across recorded meetings using the configured LLM API.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": { "type": "string" }
                },
                "required": ["question"]
            }
        }
    ])
}

async fn resolve_meeting_id_arg(dir: &std::path::Path, raw: &str) -> Result<String, String> {
    if raw.trim().eq_ignore_ascii_case("latest") {
        meetings::resolve_latest_meeting_id(dir)
    } else {
        Ok(raw.trim().to_string())
    }
}

async fn handle_tool_call(
    cfg: &AppConfig,
    dict_path: &std::path::Path,
    name: &str,
    args: &Value,
) -> Value {
    let dir = cfg.effective_meetings_dir();
    match name {
        "list_meetings" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
            let query = args.get("query").and_then(|v| v.as_str());
            match meetings::list_meetings(&dir, limit, query) {
                Ok(list) => tool_text(
                    serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".to_string()),
                    false,
                ),
                Err(e) => tool_text(e, true),
            }
        }
        "get_meeting_transcript" => {
            let id = args
                .get("meeting_id")
                .and_then(|v| v.as_str())
                .unwrap_or("latest");
            let tail = args
                .get("tail_lines")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            match meetings::read_meeting_markdown(&dir, id, tail) {
                Ok(md) => tool_text(md, false),
                Err(e) => tool_text(e, true),
            }
        }
        "search_meetings" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(25) as usize;
            match meetings::search_meetings(&dir, query, limit) {
                Ok(hits) => tool_text(
                    serde_json::to_string_pretty(&hits).unwrap_or_else(|_| "[]".to_string()),
                    false,
                ),
                Err(e) => tool_text(e, true),
            }
        }
        "append_meeting_note" => {
            let raw_id = args
                .get("meeting_id")
                .and_then(|v| v.as_str())
                .unwrap_or("latest");
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("note");
            match resolve_meeting_id_arg(&dir, raw_id).await {
                Ok(id) => match meetings::append_note(&dir, &id, kind, text) {
                    Ok(path) => tool_text(format!("Updated {}", path.display()), false),
                    Err(e) => tool_text(e, true),
                },
                Err(e) => tool_text(e, true),
            }
        }
        "rename_speaker" => {
            let raw_id = args
                .get("meeting_id")
                .and_then(|v| v.as_str())
                .unwrap_or("latest");
            let from = args.get("from").and_then(|v| v.as_str()).unwrap_or("");
            let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("");
            if from.trim().is_empty() || to.trim().is_empty() {
                return tool_text("Both 'from' and 'to' speaker names are required.".to_string(), true);
            }
            match resolve_meeting_id_arg(&dir, raw_id).await {
                Ok(id) => match meetings::rename_speaker(&dir, &id, from, to) {
                    Ok(path) => tool_text(format!("Renamed '{from}' -> '{to}' in {}", path.display()), false),
                    Err(e) => tool_text(e, true),
                },
                Err(e) => tool_text(e, true),
            }
        }
        "start_meeting" => {
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            match platform::send_ipc_command(&IpcRequest::StartMeeting { title }) {
                Ok(resp) => tool_text(
                    serde_json::to_string_pretty(&resp).unwrap_or_else(|_| resp.message),
                    !resp.ok,
                ),
                Err(e) => tool_text(
                    format!("Overlay not reachable ({e}). Launch `wispr` overlay or run `wispr meeting start`."),
                    true,
                ),
            }
        }
        "stop_meeting" => match platform::send_ipc_command(&IpcRequest::StopMeeting) {
            Ok(resp) => tool_text(
                serde_json::to_string_pretty(&resp).unwrap_or_else(|_| resp.message),
                !resp.ok,
            ),
            Err(e) => tool_text(format!("Overlay not reachable ({e})."), true),
        },
        "meeting_status" => match platform::send_ipc_command(&IpcRequest::GetStatus) {
            Ok(resp) => tool_text(
                serde_json::to_string_pretty(&resp).unwrap_or_else(|_| resp.message),
                false,
            ),
            Err(_) => tool_text(
                json!({ "active": false, "overlay_running": false }).to_string(),
                false,
            ),
        },
        "get_dictionary" => {
            let dict = DictionaryConfig::load_from(dict_path);
            tool_text(
                serde_json::to_string_pretty(&dict).unwrap_or_else(|_| "{}".to_string()),
                false,
            )
        }
        "update_dictionary" => {
            let mut dict = DictionaryConfig::load_from(dict_path);
            if let Some(w) = args.get("add_word").and_then(|v| v.as_str()) {
                let star = args.get("star").and_then(|v| v.as_bool()).unwrap_or(false);
                dict.add_word(w, star);
            }
            if let Some(w) = args.get("remove_word").and_then(|v| v.as_str()) {
                dict.remove_word(w);
            }
            if let (Some(f), Some(t)) = (
                args.get("replace_from").and_then(|v| v.as_str()),
                args.get("replace_to").and_then(|v| v.as_str()),
            ) {
                dict.add_replacement(f, t);
            }
            if let (Some(tr), Some(tx)) = (
                args.get("snippet_trigger").and_then(|v| v.as_str()),
                args.get("snippet_text").and_then(|v| v.as_str()),
            ) {
                dict.add_snippet(tr, tx);
            }
            match dict.save_to(dict_path) {
                Ok(()) => tool_text(
                    serde_json::to_string_pretty(&dict).unwrap_or_else(|_| "{}".to_string()),
                    false,
                ),
                Err(e) => tool_text(e, true),
            }
        }
        "export_meeting" => {
            let id = args
                .get("meeting_id")
                .and_then(|v| v.as_str())
                .unwrap_or("latest");
            let fmt = args
                .get("format")
                .and_then(|v| v.as_str())
                .unwrap_or("srt");
            match meetings::export_subtitles(&dir, id, fmt) {
                Ok(out) => tool_text(out, false),
                Err(e) => tool_text(e, true),
            }
        }
        "bookmark_meeting" => {
            let raw_id = args
                .get("meeting_id")
                .and_then(|v| v.as_str())
                .unwrap_or("latest");
            let label = args.get("label").and_then(|v| v.as_str());
            match resolve_meeting_id_arg(&dir, raw_id).await {
                Ok(id) => {
                    let offset = platform::send_ipc_command(&IpcRequest::GetStatus)
                        .ok()
                        .and_then(|r| r.meeting)
                        .map(|m| m.elapsed_secs * 1000)
                        .unwrap_or(0);
                    match meetings::append_bookmark(&dir, &id, offset, label) {
                        Ok(p) => tool_text(format!("Bookmarked in {}", p.display()), false),
                        Err(e) => tool_text(e, true),
                    }
                }
                Err(e) => tool_text(e, true),
            }
        }
        "get_dictation_history" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
            let list = match args.get("query").and_then(|v| v.as_str()) {
                Some(q) if !q.trim().is_empty() => {
                    history::search_dictations_from(&history::history_path(), q, limit)
                }
                _ => history::recent_dictations(limit),
            };
            tool_text(
                serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".to_string()),
                false,
            )
        }
        "get_upcoming_events" => {
            let hours = args
                .get("hours_ahead")
                .and_then(|v| v.as_i64())
                .unwrap_or(24);
            match calendar::fetch_upcoming_events(cfg, hours).await {
                Ok(events) => tool_text(
                    serde_json::to_string_pretty(&events).unwrap_or_else(|_| "[]".to_string()),
                    false,
                ),
                Err(e) => tool_text(e, true),
            }
        }
        "get_last_dictation" => match config::load_last_dictation() {
            Some(text) => tool_text(text, false),
            None => tool_text("No dictation recorded yet.".to_string(), false),
        },
        "summarize_meeting" => {
            let id = args
                .get("meeting_id")
                .and_then(|v| v.as_str())
                .unwrap_or("latest");
            match summarizer::summarize_meeting(cfg, id).await {
                Ok(summary) => tool_text(summary, false),
                Err(e) => tool_text(e, true),
            }
        }
        "ask_meetings" => {
            let q = args.get("question").and_then(|v| v.as_str()).unwrap_or("");
            match summarizer::ask_meetings(cfg, q).await {
                Ok(ans) => tool_text(ans, false),
                Err(e) => tool_text(e, true),
            }
        }
        _ => tool_text(format!("Unknown tool: {name}"), true),
    }
}

pub async fn handle_rpc_request(
    cfg: &AppConfig,
    dict_path: &std::path::Path,
    req: &Value,
) -> Option<Value> {
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let id = req.get("id").cloned();

    // Notifications (no `id`) receive no response.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap();

    let resp = match method {
        "initialize" => jsonrpc_ok(
            id,
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "wispr-flow-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        ),
        "ping" => jsonrpc_ok(id, json!({})),
        "tools/list" => jsonrpc_ok(id, json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let params = req.get("params").unwrap_or(&Value::Null);
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);
            let result = handle_tool_call(cfg, dict_path, name, args).await;
            jsonrpc_ok(id, result)
        }
        "resources/list" => {
            let dir = cfg.effective_meetings_dir();
            let mut resources = vec![json!({
                "uri": "meeting://latest",
                "name": "Latest Meeting Transcript",
                "mimeType": "text/markdown"
            })];
            if let Ok(list) = meetings::list_meetings(&dir, 15, None) {
                for m in list {
                    resources.push(json!({
                        "uri": format!("meeting://{}", m.id),
                        "name": m.title,
                        "mimeType": "text/markdown"
                    }));
                }
            }
            jsonrpc_ok(id, json!({ "resources": resources }))
        }
        "resources/read" => {
            let uri = req
                .get("params")
                .and_then(|p| p.get("uri"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let id_str = uri.strip_prefix("meeting://").unwrap_or(uri);
            let dir = cfg.effective_meetings_dir();
            match meetings::read_meeting_markdown(&dir, id_str, None) {
                Ok(text) => jsonrpc_ok(
                    id,
                    json!({
                        "contents": [{
                            "uri": uri,
                            "mimeType": "text/markdown",
                            "text": text
                        }]
                    }),
                ),
                Err(e) => jsonrpc_err(id, -32602, &e),
            }
        }
        _ => jsonrpc_err(id, -32601, &format!("Method not found: {method}")),
    };

    Some(resp)
}

/// Run the stdio MCP loop until EOF.
pub async fn run_stdio_server() -> Result<(), String> {
    let stdin = BufReader::new(io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = io::stdout();

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("MCP stdin read error: {e}"))?
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cfg = AppConfig::load();
        let dict_path = DictionaryConfig::path();

        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => handle_rpc_request(&cfg, &dict_path, &req).await,
            Err(e) => Some(jsonrpc_err(Value::Null, -32700, &format!("Parse error: {e}"))),
        };

        if let Some(resp) = response {
            let serialized = serde_json::to_string(&resp)
                .map_err(|e| format!("MCP JSON serialize error: {e}"))?;
            stdout
                .write_all(serialized.as_bytes())
                .await
                .map_err(|e| format!("MCP stdout write error: {e}"))?;
            stdout
                .write_all(b"\n")
                .await
                .map_err(|e| format!("MCP stdout write error: {e}"))?;
            stdout
                .flush()
                .await
                .map_err(|e| format!("MCP stdout flush error: {e}"))?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn mcp_initialize_tools_and_meeting_roundtrip() {
        let dir = std::env::temp_dir().join("wispr_cli_mcp_test");
        let _ = fs::remove_dir_all(&dir);
        let meetings_dir = dir.join("meetings");
        let dict_path = dir.join("dictionary.json");

        let meta = meetings::create_meeting_files(&meetings_dir, Some("MCP Test"), vec![]).unwrap();
        meetings::append_segment_incremental(
            &meetings_dir,
            &meta.id,
            1000,
            "You",
            "Testing MCP integration.",
            &meta.speaker_map,
        )
        .unwrap();

        let mut cfg = AppConfig::default();
        cfg.meetings_dir = Some(meetings_dir.clone());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let init = handle_rpc_request(
                &cfg,
                &dict_path,
                &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            )
            .await
            .unwrap();
            assert_eq!(init["result"]["serverInfo"]["name"], "wispr-flow-mcp");

            let tools = handle_rpc_request(
                &cfg,
                &dict_path,
                &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            )
            .await
            .unwrap();
            assert!(tools["result"]["tools"].as_array().unwrap().len() >= 10);

            let res = handle_rpc_request(
                &cfg,
                &dict_path,
                &json!({
                    "jsonrpc":"2.0",
                    "id":3,
                    "method":"tools/call",
                    "params":{"name":"get_meeting_transcript","arguments":{"meeting_id":"latest"}}
                }),
            )
            .await
            .unwrap();
            let txt = res["result"]["content"][0]["text"].as_str().unwrap();
            assert!(txt.contains("Testing MCP integration."));

            let dict_res = handle_rpc_request(
                &cfg,
                &dict_path,
                &json!({
                    "jsonrpc":"2.0",
                    "id":4,
                    "method":"tools/call",
                    "params":{"name":"update_dictionary","arguments":{"add_word":"Rustacean","star":true}}
                }),
            )
            .await
            .unwrap();
            assert!(dict_res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Rustacean"));
        });

        let _ = fs::remove_dir_all(&dir);
    }
}
