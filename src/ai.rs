//! The AI assistant beside the terminal: provider presets, requests in the OpenAI and Anthropic shapes,
//! reading the streamed reply, and turning a suggested command into keystrokes that never press Enter.

pub use crate::model::{AiFormat, AiSettings};

use serde_json::{json, Value};

pub struct Preset {
    pub name: &'static str,
    pub format: AiFormat,
    pub base_url: &'static str,
    pub needs_key: bool,
}

/// "Custom" is last and has no address of its own.
pub const PRESETS: &[Preset] = &[
    Preset { name: "Anthropic", format: AiFormat::Anthropic, base_url: "https://api.anthropic.com", needs_key: true },
    Preset { name: "OpenAI", format: AiFormat::OpenAi, base_url: "https://api.openai.com/v1", needs_key: true },
    Preset { name: "Google Gemini", format: AiFormat::OpenAi, base_url: "https://generativelanguage.googleapis.com/v1beta/openai", needs_key: true },
    Preset { name: "OpenRouter", format: AiFormat::OpenAi, base_url: "https://openrouter.ai/api/v1", needs_key: true },
    Preset { name: "DeepSeek", format: AiFormat::OpenAi, base_url: "https://api.deepseek.com", needs_key: true },
    Preset { name: "Groq", format: AiFormat::OpenAi, base_url: "https://api.groq.com/openai/v1", needs_key: true },
    Preset { name: "Ollama", format: AiFormat::OpenAi, base_url: "http://localhost:11434/v1", needs_key: false },
    Preset { name: "Custom", format: AiFormat::OpenAi, base_url: "", needs_key: true },
];

pub fn preset(name: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.name == name)
}

/// Whether this provider can be used without a key (Ollama on this computer).
pub fn needs_key(cfg: &AiSettings) -> bool {
    preset(&cfg.provider).is_none_or(|p| p.needs_key)
}

pub const SYSTEM: &str = "You help a person working in a Linux terminal over SSH. Answer briefly, in the language the person writes in. \
Put each command meant to be run in its own fenced code block, and nothing else in that block. \
You cannot run anything: never say a command was run or what it printed unless the person showed you. \
Before a command that deletes, overwrites, restarts or changes permissions, say what it will do.";

/// The base URL without a trailing slash, or why it may not be used. The key must not travel in plain
/// HTTP to another computer, so `http://` is only for this one.
pub fn check_base_url(url: &str) -> Result<String, String> {
    let url = url.trim().trim_end_matches('/');
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else if let Some(r) = url.strip_prefix("http://") {
        let host = if r.starts_with('[') { r.split(']').next().map(|h| format!("{h}]")).unwrap_or_default() } else { r.split(['/', ':']).next().unwrap_or("").to_string() };
        if !matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]") {
            return Err("Use https:// (http:// is only for a model on this computer)".into());
        }
        r
    } else {
        return Err("The address must start with https://".into());
    };
    if rest.split(['/', ':']).next().unwrap_or("").is_empty() {
        return Err("The address has no host".into());
    }
    Ok(url.to_string())
}

pub struct Msg {
    pub user: bool,
    pub text: String,
}

pub struct Req {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Value,
}

/// Anthropic's base without a pasted `/v1/messages` or `/v1`.
fn anthropic_root(base: &str) -> &str {
    let b = base.strip_suffix("/messages").unwrap_or(base);
    b.strip_suffix("/v1").unwrap_or(b)
}

fn auth(cfg: &AiSettings) -> Vec<(&'static str, String)> {
    let key = cfg.api_key.trim();
    match cfg.format {
        AiFormat::Anthropic => {
            let mut h = vec![("anthropic-version", "2026-10-21".to_string())];
            if !key.is_empty() {
                h.push(("x-api-key", key.to_string()));
            }
            h
        }
        AiFormat::OpenAi if key.is_empty() => vec![],
        AiFormat::OpenAi => vec![("authorization", format!("Bearer {key}"))],
    }
}

pub fn chat_request(cfg: &AiSettings, system: &str, msgs: &[Msg]) -> Result<Req, String> {
    let base = check_base_url(&cfg.base_url)?;
    let role = |m: &Msg| if m.user { "user" } else { "assistant" };
    let (url, body) = match cfg.format {
        AiFormat::OpenAi => {
            let mut all = vec![json!({"role": "system", "content": system})];
            all.extend(msgs.iter().map(|m| json!({"role": role(m), "content": m.text})));
            (format!("{}/chat/completions", base.strip_suffix("/chat/completions").unwrap_or(&base)), json!({"model": cfg.model.trim(), "messages": all, "stream": true}))
        }
        AiFormat::Anthropic => {
            let all: Vec<Value> = msgs.iter().map(|m| json!({"role": role(m), "content": m.text})).collect();
            (format!("{}/v1/messages", anthropic_root(&base)), json!({"model": cfg.model.trim(), "max_tokens": 16000, "system": system, "messages": all, "stream": true}))
        }
    };
    let mut headers = auth(cfg);
    headers.push(("content-type", "application/json".into()));
    Ok(Req { url, headers, body })
}

pub fn models_request(cfg: &AiSettings) -> Result<Req, String> {
    let base = check_base_url(&cfg.base_url)?;
    let url = match cfg.format {
        AiFormat::OpenAi => format!("{}/models", base.strip_suffix("/chat/completions").unwrap_or(&base)),
        AiFormat::Anthropic => format!("{}/v1/models", anthropic_root(&base)),
    };
    Ok(Req { url, headers: auth(cfg), body: Value::Null })
}

pub fn parse_models(body: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let mut ids: Vec<String> = v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect();
    ids.sort();
    ids
}

#[derive(Debug, PartialEq)]
pub enum Delta {
    Text(String),
    Done,
    Error(String),
}

/// One `data:` line of a streamed reply. Events it does not know are skipped.
pub fn parse_sse_data(format: &AiFormat, data: &str) -> Option<Delta> {
    let data = data.trim();
    if data == "[DONE]" {
        return Some(Delta::Done);
    }
    let v: Value = serde_json::from_str(data).ok()?;
    if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
        return Some(Delta::Error(e["message"].as_str().map(String::from).unwrap_or_else(|| e.to_string())));
    }
    match format {
        AiFormat::OpenAi => v["choices"][0]["delta"]["content"].as_str().filter(|t| !t.is_empty()).map(|t| Delta::Text(t.into())),
        AiFormat::Anthropic => match v["type"].as_str()? {
            "content_block_delta" if v["delta"]["type"] == "text_delta" => v["delta"]["text"].as_str().map(|t| Delta::Text(t.into())),
            "message_delta" if v["delta"]["stop_reason"] == "refusal" => Some(Delta::Error("The model declined to answer".into())),
            "message_stop" => Some(Delta::Done),
            _ => None,
        },
    }
}

/// The contents of every fenced block (```), in order. Inline `code` is not a command to insert.
pub fn code_blocks(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur: Option<Vec<&str>> = None;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            match cur.take() {
                Some(lines) => out.push(lines.join("\n").trim_end().to_string()),
                None => cur = Some(vec![]),
            }
        } else if let Some(lines) = &mut cur {
            lines.push(line);
        }
    }
    out.into_iter().filter(|b| !b.trim().is_empty()).collect()
}

/// Removes escape sequences and control characters except newlines.
fn strip_controls(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            match it.next() {
                // CSI: parameters up to a final byte in @..~
                Some('[') => {
                    for d in it.by_ref() {
                        if ('@'..='~').contains(&d) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \
                Some(']') => {
                    while let Some(d) = it.next() {
                        if d == '\x07' || (d == '\x1b' && it.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c == '\n' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// What to type into the terminal for a suggested command, without Enter. A command over several lines
/// is sent as one bracketed paste, so the shell waits for Enter; without bracketed paste it is not sent.
pub fn insert_bytes(cmd: &str, bracketed: bool) -> Option<Vec<u8>> {
    let clean = strip_controls(cmd);
    let clean = clean.trim_end().trim_start_matches('\n');
    if clean.trim().is_empty() {
        return None;
    }
    if !clean.contains('\n') {
        return Some(clean.as_bytes().to_vec());
    }
    if !bracketed {
        return None;
    }
    Some([b"\x1b[200~".as_slice(), clean.replace('\n', "\r").as_bytes(), b"\x1b[201~"].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(format: AiFormat, base: &str) -> AiSettings {
        AiSettings { provider: "x".into(), format, base_url: base.into(), api_key: "k".into(), model: "m".into() }
    }

    #[test]
    fn base_url_rules() {
        assert!(check_base_url("https://api.openai.com/v1").is_ok());
        assert!(check_base_url("http://localhost:11434/v1").is_ok());
        assert!(check_base_url("http://127.0.0.1:8080").is_ok());
        assert!(check_base_url("http://[::1]:8080").is_ok());
        assert!(check_base_url("http://example.com/v1").is_err());
        assert!(check_base_url("http://localhost.evil.com/v1").is_err());
        assert!(check_base_url("ftp://x").is_err() && check_base_url("").is_err());
    }

    #[test]
    fn base_url_is_normalised() {
        assert_eq!(chat_request(&cfg(AiFormat::OpenAi, "https://h/v1/"), "s", &[]).unwrap().url, "https://h/v1/chat/completions");
        assert_eq!(chat_request(&cfg(AiFormat::OpenAi, "https://h/v1/chat/completions"), "s", &[]).unwrap().url, "https://h/v1/chat/completions");
        assert_eq!(chat_request(&cfg(AiFormat::Anthropic, "https://api.anthropic.com/"), "s", &[]).unwrap().url, "https://api.anthropic.com/v1/messages");
        assert_eq!(chat_request(&cfg(AiFormat::Anthropic, "https://gw/v1"), "s", &[]).unwrap().url, "https://gw/v1/messages");
        assert_eq!(chat_request(&cfg(AiFormat::Anthropic, "https://gw/v1/messages"), "s", &[]).unwrap().url, "https://gw/v1/messages");
        assert_eq!(models_request(&cfg(AiFormat::OpenAi, "https://h/v1/")).unwrap().url, "https://h/v1/models");
        assert_eq!(models_request(&cfg(AiFormat::Anthropic, "https://h")).unwrap().url, "https://h/v1/models");
    }

    #[test]
    fn request_shapes() {
        let m = [Msg { user: true, text: "hi".into() }];
        let o = chat_request(&cfg(AiFormat::OpenAi, "https://h/v1"), "sys", &m).unwrap();
        assert_eq!(o.body["messages"][0]["role"], "system");
        assert_eq!(o.body["messages"][1]["content"], "hi");
        assert_eq!(o.body["stream"], true);
        assert!(o.headers.contains(&("authorization", "Bearer k".into())));
        let a = chat_request(&cfg(AiFormat::Anthropic, "https://h"), "sys", &m).unwrap();
        assert_eq!((a.body["system"].as_str(), a.body["messages"][0]["role"].as_str()), (Some("sys"), Some("user")));
        assert!(a.body["max_tokens"].as_u64().unwrap() > 0);
        assert!(a.headers.contains(&("x-api-key", "k".into())) && a.headers.iter().any(|h| h.0 == "anthropic-version"));
        let mut local = cfg(AiFormat::OpenAi, "http://localhost:11434/v1");
        local.api_key.clear();
        assert!(chat_request(&local, "s", &m).unwrap().headers.iter().all(|h| h.0 != "authorization"));
        assert!(chat_request(&cfg(AiFormat::OpenAi, "http://example.com"), "s", &m).is_err());
    }

    #[test]
    fn stream_lines() {
        let o = AiFormat::OpenAi;
        assert_eq!(parse_sse_data(&o, r#"{"choices":[{"delta":{"content":"df"}}]}"#), Some(Delta::Text("df".into())));
        assert_eq!(parse_sse_data(&o, "[DONE]"), Some(Delta::Done));
        assert_eq!(parse_sse_data(&o, r#"{"error":{"message":"bad key"}}"#), Some(Delta::Error("bad key".into())));
        let a = AiFormat::Anthropic;
        assert_eq!(parse_sse_data(&a, r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"ok"}}"#), Some(Delta::Text("ok".into())));
        assert_eq!(parse_sse_data(&a, r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"x"}}"#), None);
        assert_eq!(parse_sse_data(&a, r#"{"type":"message_stop"}"#), Some(Delta::Done));
        assert_eq!(parse_sse_data(&a, r#"{"type":"error","error":{"message":"overloaded"}}"#), Some(Delta::Error("overloaded".into())));
        assert!(matches!(parse_sse_data(&a, r#"{"type":"message_delta","delta":{"stop_reason":"refusal"}}"#), Some(Delta::Error(_))));
    }

    #[test]
    fn models_list() {
        assert_eq!(parse_models(r#"{"data":[{"id":"b"},{"id":"a"}]}"#), ["a", "b"]);
        assert!(parse_models("not json").is_empty());
    }

    #[test]
    fn fenced_blocks() {
        let t = "Try:\n```bash\ndf -h\n```\nor\n```\ndu -sh /var/*\nls\n```\nand `inline` no.";
        assert_eq!(code_blocks(t), ["df -h", "du -sh /var/*\nls"]);
    }

    #[test]
    fn insert_strips_control_and_never_enters() {
        assert_eq!(insert_bytes("df -h\n", false).unwrap(), b"df -h");
        assert_eq!(insert_bytes("ls\x03\r\x1b[31m -l", false).unwrap(), b"ls -l");
        assert_eq!(insert_bytes("a\x1b]0;title\x07b", false).unwrap(), b"ab");
        assert!(insert_bytes("a\nb", false).is_none());
        assert!(insert_bytes("\n \x03", false).is_none());
        let b = insert_bytes("a\nb\x1b[201~\r", true).unwrap();
        assert_eq!(b, b"\x1b[200~a\rb\x1b[201~");
    }
}
