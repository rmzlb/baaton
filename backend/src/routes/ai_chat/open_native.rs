//! Sovereign Qwen 4 (`open-native`) OpenAI-compatible runtime for Baaton AI Chat.
//!
//! Mirrors HelmAI's `open-native-runtime.ts` and SqareX's `SQX-631` routing:
//! - Checks `OPEN_NATIVE_ENABLED` (default `true` when `OPEN_NATIVE_URL` +
//!   `OPEN_NATIVE_AUTH_TOKEN` are set).
//! - Caches `/health` (5s OK TTL, 15s fail cooldown, 1s timeout) and respects
//!   voice load (`active_tts` / `tts_queue_depth < max_voice_load`).
//! - Converts Baaton's Gemini-shaped `contents` + `function_declarations` into
//!   OpenAI Chat Completions format, applies Qwen 4 HF thinking sampling
//!   (`temperature=1.0`, `top_p=0.95`, `top_k=20`, `chat_template_kwargs`),
//!   and translates responses back into Gemini-shaped `parts`.
//! - Any failure, non-image binary attachment, or prompt exceeding the 32K safe
//!   character budget returns `Err(FallbackReason)` so `stream.rs` seamlessly
//!   falls back to Gemini on the same turn.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

const DEFAULT_MODEL: &str = "assistant-tools";
const DEFAULT_MAX_TOKENS: u32 = 4096;
const DEFAULT_MAX_VOICE_LOAD: i64 = 6;
const HEALTH_PROBE_TIMEOUT_MS: u64 = 1_000;
const HEALTH_OK_TTL: Duration = Duration::from_secs(5);
const HEALTH_FAIL_COOLDOWN: Duration = Duration::from_secs(15);
const STEP_TIMEOUT_SECS: u64 = 45;
/// Safe character ceiling below vLLM's 32 768-token window (matches SqareX SQX-631).
const MAX_PROMPT_CHARS: usize = 40_000;

#[derive(Clone, Debug)]
struct HealthCache {
    ok: bool,
    vision_enabled: bool,
    expires_at: Instant,
}

static HEALTH_CACHE: OnceLock<Mutex<Option<HealthCache>>> = OnceLock::new();

fn cache_slot() -> &'static Mutex<Option<HealthCache>> {
    HEALTH_CACHE.get_or_init(|| Mutex::new(None))
}

#[derive(Debug, Clone)]
pub struct OpenNativeConfig {
    pub base_url: String,
    pub health_url: String,
    pub auth_token: String,
    pub model: String,
    pub max_voice_load: i64,
}

#[derive(Debug)]
pub struct OpenNativeStepResult {
    pub model: String,
    pub parts: Vec<Value>,
    pub prompt_tokens: i32,
    pub output_tokens: i32,
    pub reasoning_tokens: i32,
}

#[derive(Debug)]
pub enum FallbackReason {
    NotConfigured,
    Unhealthy(String),
    UnsupportedMedia,
    ContextTooLarge(usize),
    RequestFailed(String),
    InvalidResponse(String),
}

impl std::fmt::Display for FallbackReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured => write!(f, "open-native not configured"),
            Self::Unhealthy(r) => write!(f, "open-native unhealthy: {}", r),
            Self::UnsupportedMedia => write!(f, "non-image binary or vision disabled"),
            Self::ContextTooLarge(n) => write!(f, "prompt {} chars exceeds Qwen 32K budget", n),
            Self::RequestFailed(e) => write!(f, "open-native request failed: {}", e),
            Self::InvalidResponse(e) => write!(f, "open-native invalid response: {}", e),
        }
    }
}

pub fn load_config() -> Option<OpenNativeConfig> {
    let enabled = std::env::var("OPEN_NATIVE_ENABLED")
        .unwrap_or_else(|_| "true".to_string())
        .trim()
        .to_ascii_lowercase();
    if matches!(enabled.as_str(), "false" | "0" | "no") {
        return None;
    }
    let raw_url = std::env::var("OPEN_NATIVE_URL").ok()?;
    let auth_token = std::env::var("OPEN_NATIVE_AUTH_TOKEN").ok()?;
    let trimmed = raw_url.trim().trim_end_matches('/');
    let token = auth_token.trim();
    if trimmed.is_empty() || token.is_empty() {
        return None;
    }
    let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    let model = std::env::var("OPEN_NATIVE_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let max_voice_load = std::env::var("OPEN_NATIVE_MAX_VOICE_LOAD")
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|n| *n >= 1)
        .unwrap_or(DEFAULT_MAX_VOICE_LOAD);

    Some(OpenNativeConfig {
        base_url: format!("{}/v1", root),
        health_url: format!("{}/health", root),
        auth_token: token.to_string(),
        model,
        max_voice_load,
    })
}

pub fn is_configured() -> bool {
    load_config().is_some()
}

pub fn mark_failed() {
    if let Ok(mut guard) = cache_slot().lock() {
        *guard = Some(HealthCache {
            ok: false,
            vision_enabled: false,
            expires_at: Instant::now() + HEALTH_FAIL_COOLDOWN,
        });
    }
}

async fn check_ready(client: &reqwest::Client, cfg: &OpenNativeConfig) -> Result<bool, FallbackReason> {
    let now = Instant::now();
    if let Ok(guard) = cache_slot().lock() {
        if let Some(entry) = guard.as_ref() {
            if now < entry.expires_at {
                return if entry.ok {
                    Ok(entry.vision_enabled)
                } else {
                    Err(FallbackReason::Unhealthy("cached cooldown".into()))
                };
            }
        }
    }

    let resp = client
        .get(&cfg.health_url)
        .bearer_auth(&cfg.auth_token)
        .timeout(Duration::from_millis(HEALTH_PROBE_TIMEOUT_MS))
        .send()
        .await;

    let (ok, vision_enabled, reason) = match resp {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(data) => {
                let ready = data.get("ready").and_then(|v| v.as_bool()).unwrap_or(false);
                let active_tts = data.get("active_tts").and_then(|v| v.as_i64()).unwrap_or(0);
                let queue_depth = data
                    .get("tts_queue_depth")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let vision = data
                    .get("vision_enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let healthy = ready
                    && active_tts < cfg.max_voice_load
                    && queue_depth < cfg.max_voice_load;
                let msg = format!(
                    "ready={} active_tts={} queue_depth={} max={}",
                    ready, active_tts, queue_depth, cfg.max_voice_load
                );
                (healthy, vision, msg)
            }
            Err(e) => (false, false, format!("health JSON parse error: {}", e)),
        },
        Ok(r) => (false, false, format!("health HTTP {}", r.status().as_u16())),
        Err(e) => (false, false, format!("health probe error: {}", e)),
    };

    if let Ok(mut guard) = cache_slot().lock() {
        *guard = Some(HealthCache {
            ok,
            vision_enabled,
            expires_at: Instant::now() + if ok { HEALTH_OK_TTL } else { HEALTH_FAIL_COOLDOWN },
        });
    }

    if ok {
        Ok(vision_enabled)
    } else {
        Err(FallbackReason::Unhealthy(reason))
    }
}

/// Recursively convert Gemini uppercase JSON Schema types (`OBJECT`, `STRING`,
/// `ARRAY`, `NUMBER`, `INTEGER`, `BOOLEAN`) to standard lowercase JSON Schema
/// expected by OpenAI-compatible / vLLM tool parsers.
pub fn gemini_schema_to_openai(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if k == "type" {
                    if let Some(s) = v.as_str() {
                        out.insert(k.clone(), Value::String(s.to_ascii_lowercase()));
                        continue;
                    }
                }
                out.insert(k.clone(), gemini_schema_to_openai(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(gemini_schema_to_openai).collect()),
        other => other.clone(),
    }
}

pub fn gemini_tools_to_openai(function_declarations: &[Value]) -> Vec<Value> {
    function_declarations
        .iter()
        .map(|decl| {
            let name = decl.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let description = decl
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let params = decl
                .get("parameters")
                .map(gemini_schema_to_openai)
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": description,
                    "parameters": params
                }
            })
        })
        .collect()
}

fn is_supported_vision_mime(mime: &str) -> bool {
    matches!(
        mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/webp"
    )
}

/// Convert Gemini `contents` into OpenAI Chat Completions `messages`.
/// Tracks generated `tool_call_id`s by tool name order so every Gemini
/// `functionResponse` maps cleanly to its preceding `tool_call_id`.
pub fn gemini_contents_to_openai_messages(
    system_prompt: &str,
    contents: &[Value],
    vision_enabled: bool,
) -> Result<Vec<Value>, FallbackReason> {
    let mut messages = vec![json!({
        "role": "system",
        "content": system_prompt,
    })];
    let mut pending_call_ids: Vec<(String, String)> = Vec::new();
    let mut call_seq: usize = 0;

    for turn in contents {
        let role = turn.get("role").and_then(|v| v.as_str()).unwrap_or("user");
        let parts = turn
            .get("parts")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if parts.is_empty() {
            continue;
        }

        if role == "model" {
            let mut text_chunks: Vec<String> = Vec::new();
            let mut tool_calls: Vec<Value> = Vec::new();

            for part in &parts {
                if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        text_chunks.push(text.to_string());
                    }
                } else if let Some(fc) = part.get("functionCall") {
                    call_seq += 1;
                    let name = fc.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let args_str = serde_json::to_string(
                        fc.get("args").unwrap_or(&json!({})),
                    )
                    .unwrap_or_else(|_| "{}".to_string());
                    let id = format!("call_qn_{}", call_seq);
                    pending_call_ids.push((name.clone(), id.clone()));
                    tool_calls.push(json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": args_str
                        }
                    }));
                }
            }

            if !tool_calls.is_empty() {
                let content_val = if text_chunks.is_empty() {
                    Value::Null
                } else {
                    Value::String(text_chunks.join("\n"))
                };
                messages.push(json!({
                    "role": "assistant",
                    "content": content_val,
                    "tool_calls": tool_calls
                }));
            } else if !text_chunks.is_empty() {
                messages.push(json!({
                    "role": "assistant",
                    "content": text_chunks.join("\n")
                }));
            }
        } else {
            let mut content_parts: Vec<Value> = Vec::new();
            let mut has_image = false;

            for part in &parts {
                if let Some(fr) = part.get("functionResponse") {
                    let name = fr.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let response_str = serde_json::to_string(
                        fr.get("response").unwrap_or(&json!({})),
                    )
                    .unwrap_or_else(|_| "{}".to_string());
                    let call_id = if let Some(pos) = pending_call_ids.iter().position(|(n, _)| n == name) {
                        pending_call_ids.remove(pos).1
                    } else {
                        call_seq += 1;
                        format!("call_qn_orphan_{}", call_seq)
                    };
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": response_str
                    }));
                } else if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        content_parts.push(json!({ "type": "text", "text": text }));
                    }
                } else if let Some(inline) = part.get("inlineData") {
                    let mime = inline
                        .get("mimeType")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let data = inline.get("data").and_then(|v| v.as_str()).unwrap_or("");
                    if !vision_enabled || !is_supported_vision_mime(mime) || data.is_empty() {
                        return Err(FallbackReason::UnsupportedMedia);
                    }
                    has_image = true;
                    content_parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{};base64,{}", mime, data) }
                    }));
                }
            }

            if !content_parts.is_empty() {
                if !has_image {
                    let joined: String = content_parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n");
                    messages.push(json!({ "role": "user", "content": joined }));
                } else {
                    messages.push(json!({ "role": "user", "content": content_parts }));
                }
            }
        }
    }

    Ok(messages)
}

/// Convert an OpenAI Chat Completions response into Gemini-compatible `parts`.
pub fn openai_response_to_gemini_parts(resp: &Value) -> Result<OpenNativeStepResult, FallbackReason> {
    let message = resp
        .pointer("/choices/0/message")
        .ok_or_else(|| FallbackReason::InvalidResponse("missing choices[0].message".into()))?;

    let mut parts: Vec<Value> = Vec::new();

    if let Some(tool_calls) = message.get("tool_calls").and_then(|v| v.as_array()) {
        for tc in tool_calls {
            let name = tc
                .pointer("/function/name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if name.is_empty() {
                continue;
            }
            let raw_args = tc.pointer("/function/arguments");
            let args: Value = match raw_args {
                Some(Value::String(s)) => serde_json::from_str::<Value>(s).map_err(|e| {
                    FallbackReason::InvalidResponse(format!(
                        "unparsable tool args for {}: {}",
                        name, e
                    ))
                })?,
                Some(Value::Object(_)) => raw_args.cloned().unwrap_or_else(|| json!({})),
                _ => json!({}),
            };
            parts.push(json!({
                "functionCall": {
                    "name": name,
                    "args": args
                }
            }));
        }
    }

    if parts.is_empty() {
        let content = message
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !content.is_empty() {
            parts.push(json!({ "text": content }));
        }
    }

    if parts.is_empty() {
        return Err(FallbackReason::InvalidResponse(
            "empty content and no tool_calls".into(),
        ));
    }

    let prompt_tokens = resp
        .pointer("/usage/prompt_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32;
    let output_tokens = resp
        .pointer("/usage/completion_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32;
    let reasoning_tokens = resp
        .pointer("/usage/completion_tokens_details/reasoning_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32;
    let model = resp
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(DEFAULT_MODEL)
        .to_string();

    Ok(OpenNativeStepResult {
        model,
        parts,
        prompt_tokens,
        output_tokens,
        reasoning_tokens,
    })
}

/// Execute one agent-loop step against sovereign Qwen 4 (`open-native`).
pub async fn call_step(
    client: &reqwest::Client,
    system_prompt: &str,
    contents: &[Value],
    function_declarations: &[Value],
) -> Result<OpenNativeStepResult, FallbackReason> {
    let cfg = load_config().ok_or(FallbackReason::NotConfigured)?;
    let vision_enabled = check_ready(client, &cfg).await?;

    let messages = gemini_contents_to_openai_messages(system_prompt, contents, vision_enabled)?;
    let tools = gemini_tools_to_openai(function_declarations);

    let est_chars = serde_json::to_string(&messages)
        .map(|s| s.len())
        .unwrap_or(0)
        + serde_json::to_string(&tools).map(|s| s.len()).unwrap_or(0);
    if est_chars > MAX_PROMPT_CHARS {
        return Err(FallbackReason::ContextTooLarge(est_chars));
    }

    let body = json!({
        "model": cfg.model,
        "messages": messages,
        "tools": tools,
        "tool_choice": "auto",
        "temperature": 1.0,
        "top_p": 0.95,
        "top_k": 20,
        "min_p": 0.0,
        "presence_penalty": 0.0,
        "repetition_penalty": 1.0,
        "max_tokens": DEFAULT_MAX_TOKENS,
        "chat_template_kwargs": {
            "enable_thinking": true,
            "reasoning_effort": "low",
            "preserve_thinking": true
        }
    });

    let url = format!("{}/chat/completions", cfg.base_url);
    let resp = client
        .post(&url)
        .bearer_auth(&cfg.auth_token)
        .timeout(Duration::from_secs(STEP_TIMEOUT_SECS))
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            mark_failed();
            FallbackReason::RequestFailed(e.to_string())
        })?;

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let err_text = resp.text().await.unwrap_or_default();
        if code >= 500 || code == 429 {
            mark_failed();
        }
        return Err(FallbackReason::RequestFailed(format!(
            "HTTP {}: {}",
            code,
            err_text.chars().take(200).collect::<String>()
        )));
    }

    let raw: Value = resp.json().await.map_err(|e| {
        FallbackReason::InvalidResponse(format!("JSON decode error: {}", e))
    })?;

    let mut out = openai_response_to_gemini_parts(&raw)?;
    out.model = cfg.model;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_gemini_schema_types_to_lowercase() {
        let g = json!({
            "type": "OBJECT",
            "properties": {
                "title": { "type": "STRING" },
                "tags": { "type": "ARRAY", "items": { "type": "STRING" } },
                "limit": { "type": "NUMBER" }
            },
            "required": ["title"]
        });
        let o = gemini_schema_to_openai(&g);
        assert_eq!(o["type"], "object");
        assert_eq!(o["properties"]["title"]["type"], "string");
        assert_eq!(o["properties"]["tags"]["type"], "array");
        assert_eq!(o["properties"]["tags"]["items"]["type"], "string");
        assert_eq!(o["properties"]["limit"]["type"], "number");
    }

    #[test]
    fn converts_multi_turn_tool_history_and_rejects_pdf_binary() {
        let contents = vec![
            json!({ "role": "user", "parts": [{ "text": "Crée un bug" }] }),
            json!({
                "role": "model",
                "parts": [{ "functionCall": { "name": "search_issues", "args": { "query": "devis" } } }]
            }),
            json!({
                "role": "user",
                "parts": [{ "functionResponse": { "name": "search_issues", "response": { "result": "0 issues" } } }]
            }),
        ];
        let msgs = gemini_contents_to_openai_messages("sys", &contents, true).expect("ok");
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[2]["role"], "assistant");
        let cid = msgs[2]["tool_calls"][0]["id"].as_str().unwrap();
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], cid);

        // Non-image binary triggers fallback to Gemini
        let pdf_contents = vec![json!({
            "role": "user",
            "parts": [{ "inlineData": { "mimeType": "application/pdf", "data": "JVBERi0=" } }]
        })];
        assert!(matches!(
            gemini_contents_to_openai_messages("sys", &pdf_contents, true),
            Err(FallbackReason::UnsupportedMedia)
        ));
    }

    #[test]
    fn parses_openai_tool_call_back_to_gemini_parts() {
        let resp = json!({
            "model": "assistant-tools",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "propose_issue",
                            "arguments": "{\"project_id\":\"HLM\",\"title\":\"Test\",\"type\":\"bug\"}"
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 45 }
        });
        let out = openai_response_to_gemini_parts(&resp).expect("parsed");
        assert_eq!(out.parts.len(), 1);
        assert_eq!(out.parts[0]["functionCall"]["name"], "propose_issue");
        assert_eq!(out.parts[0]["functionCall"]["args"]["project_id"], "HLM");
        assert_eq!(out.prompt_tokens, 120);
        assert_eq!(out.output_tokens, 45);
    }
}
