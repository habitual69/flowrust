//! On-demand meeting summarization, action-item extraction, and cross-meeting Q&A.
//! Uses `reqwest` only when invoked (zero background RAM).

use crate::config::AppConfig;
use crate::meetings;
use serde_json::json;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Provider {
    OpenAi,
    Anthropic,
    Gemini,
}

pub fn has_llm_key(cfg: &AppConfig) -> bool {
    resolve_llm_credentials(cfg).is_ok()
}

fn resolve_llm_credentials(cfg: &AppConfig) -> Result<(Provider, String, String, Option<String>), String> {
    let explicit_provider = cfg
        .llm
        .provider
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase());

    let api_key = cfg
        .llm
        .api_key
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("WISPR_LLM_API_KEY").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("OPENAI_API_KEY").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("GEMINI_API_KEY").ok().filter(|s| !s.is_empty()))
        .ok_or_else(|| {
            "No LLM API key configured. Set `llm.api_key` in config.json or OPENAI_API_KEY / ANTHROPIC_API_KEY / GEMINI_API_KEY (or connect Claude/Gemini via `flowrust mcp`).".to_string()
        })?;

    let provider = match explicit_provider.as_deref() {
        Some("anthropic" | "claude") => Provider::Anthropic,
        Some("gemini" | "google") => Provider::Gemini,
        Some("openai" | "openai-compatible") => Provider::OpenAi,
        _ => {
            if std::env::var("ANTHROPIC_API_KEY").is_ok_and(|s| !s.is_empty())
                && std::env::var("OPENAI_API_KEY").is_err()
            {
                Provider::Anthropic
            } else if std::env::var("GEMINI_API_KEY").is_ok_and(|s| !s.is_empty())
                && std::env::var("OPENAI_API_KEY").is_err()
            {
                Provider::Gemini
            } else {
                Provider::OpenAi
            }
        }
    };

    let model = cfg
        .llm
        .model
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| match provider {
            Provider::OpenAi => "gpt-4o-mini".to_string(),
            Provider::Anthropic => "claude-3-5-haiku-latest".to_string(),
            Provider::Gemini => "gemini-2.5-flash".to_string(),
        });

    Ok((provider, api_key, model, cfg.llm.base_url.clone()))
}

async fn call_llm(cfg: &AppConfig, system: &str, prompt: &str) -> Result<String, String> {
    let (provider, api_key, model, base_url) = resolve_llm_credentials(cfg)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    match provider {
        Provider::OpenAi => {
            let url = base_url
                .as_deref()
                .map(|b| format!("{}/chat/completions", b.trim_end_matches('/')))
                .unwrap_or_else(|| "https://api.openai.com/v1/chat/completions".to_string());
            let resp = client
                .post(&url)
                .bearer_auth(&api_key)
                .json(&json!({
                    "model": model,
                    "messages": [
                        {"role": "system", "content": system},
                        {"role": "user", "content": prompt}
                    ],
                    "temperature": 0.2
                }))
                .send()
                .await
                .map_err(|e| format!("LLM request failed: {e}"))?;
            let status = resp.status();
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("Invalid LLM JSON: {e}"))?;
            if !status.is_success() {
                return Err(format!("LLM HTTP {status}: {val}"));
            }
            val["choices"][0]["message"]["content"]
                .as_str()
                .map(|s| s.trim().to_string())
                .ok_or_else(|| "Missing choices[0].message.content in LLM response".to_string())
        }
        Provider::Anthropic => {
            let url = base_url
                .as_deref()
                .map(|b| format!("{}/v1/messages", b.trim_end_matches('/')))
                .unwrap_or_else(|| "https://api.anthropic.com/v1/messages".to_string());
            let resp = client
                .post(&url)
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": model,
                    "max_tokens": 1200,
                    "system": system,
                    "messages": [{"role": "user", "content": prompt}]
                }))
                .send()
                .await
                .map_err(|e| format!("Anthropic request failed: {e}"))?;
            let status = resp.status();
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("Invalid Anthropic JSON: {e}"))?;
            if !status.is_success() {
                return Err(format!("Anthropic HTTP {status}: {val}"));
            }
            val["content"][0]["text"]
                .as_str()
                .map(|s| s.trim().to_string())
                .ok_or_else(|| "Missing content[0].text in Anthropic response".to_string())
        }
        Provider::Gemini => {
            let url = base_url
                .as_deref()
                .map(|b| format!("{}/v1beta/models/{model}:generateContent", b.trim_end_matches('/')))
                .unwrap_or_else(|| {
                    format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
                    )
                });
            let resp = client
                .post(&url)
                .query(&[("key", api_key.as_str())])
                .json(&json!({
                    "systemInstruction": {"parts": [{"text": system}]},
                    "contents": [{"parts": [{"text": prompt}]}]
                }))
                .send()
                .await
                .map_err(|e| format!("Gemini request failed: {e}"))?;
            let status = resp.status();
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("Invalid Gemini JSON: {e}"))?;
            if !status.is_success() {
                return Err(format!("Gemini HTTP {status}: {val}"));
            }
            val["candidates"][0]["content"]["parts"][0]["text"]
                .as_str()
                .map(|s| s.trim().to_string())
                .ok_or_else(|| "Missing candidate text in Gemini response".to_string())
        }
    }
}

pub async fn rewrite_text(
    cfg: &AppConfig,
    selected_text: &str,
    instruction: &str,
) -> Result<String, String> {
    let system = "You are a precise writing assistant. Rewrite the provided text according to the user's spoken instruction. Return ONLY the rewritten text with no quotes, markdown fences, or preamble.";
    let prompt = format!(
        "Instruction: {instruction}\n\nOriginal text:\n{selected_text}"
    );
    call_llm(cfg, system, &prompt).await
}

pub async fn summarize_meeting(cfg: &AppConfig, meeting_id: &str) -> Result<String, String> {
    let dir = cfg.effective_meetings_dir();
    let id = if meeting_id.eq_ignore_ascii_case("latest") {
        meetings::resolve_latest_meeting_id(&dir)?
    } else {
        meeting_id.to_string()
    };
    let md = meetings::read_meeting_markdown(&dir, &id, None)?;
    if md.trim().is_empty() {
        return Err("Meeting transcript is empty.".to_string());
    }
    let truncated: String = md.chars().take(28_000).collect();

    let system = "You are a concise, accurate meeting assistant. Extract key topics, decisions made, and concrete action items with owners if mentioned. Output clean Markdown bullets.";
    let prompt = format!("Summarize this meeting transcript and extract decisions and action items:\n\n{truncated}");
    let summary = call_llm(cfg, system, &prompt).await?;
    meetings::append_note(&dir, &id, "summary", &summary)?;
    Ok(summary)
}

pub async fn ask_meetings(cfg: &AppConfig, question: &str) -> Result<String, String> {
    let dir = cfg.effective_meetings_dir();
    let mut context = String::new();

    // Collect keyword hits across meetings first, then latest meeting context within a strict budget.
    for word in question
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 4)
        .take(5)
    {
        if let Ok(hits) = meetings::search_meetings(&dir, word, 8) {
            for h in hits {
                let line = format!(
                    "[{} | {}] {}: {}\n",
                    h.meeting_id,
                    h.title,
                    h.speaker.as_deref().unwrap_or(&h.kind),
                    h.text
                );
                if context.len() + line.len() > 14_000 {
                    break;
                }
                if !context.contains(&line) {
                    context.push_str(&line);
                }
            }
        }
    }

    if context.len() < 4000 {
        if let Ok(recent) = meetings::list_meetings(&dir, 3, None) {
            for m in recent {
                if let Ok(tail) = meetings::read_meeting_markdown(&dir, &m.id, Some(40)) {
                    let block = format!("\n--- {} ({}) ---\n{}\n", m.title, m.id, tail);
                    if context.len() + block.len() > 18_000 {
                        break;
                    }
                    context.push_str(&block);
                }
            }
        }
    }

    if context.trim().is_empty() {
        return Err("No meeting transcripts found to answer from.".to_string());
    }

    let system = "Answer the user's question using ONLY the provided meeting transcripts and notes. Cite the meeting title or ID when relevant.";
    let prompt = format!("Question: {question}\n\nMeeting excerpts:\n{context}");
    call_llm(cfg, system, &prompt).await
}
