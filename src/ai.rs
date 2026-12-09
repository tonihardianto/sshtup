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

/// Switches provider. A different one starts without the old key, which belongs to another service.
pub fn choose_provider(cfg: &mut AiSettings, name: &str) {
    if cfg.provider == name {
        return;
    }
    cfg.provider = name.to_string();
    if let Some(p) = preset(name).filter(|p| p.name != "Custom") {
        cfg.format = p.format.clone();
        cfg.base_url = p.base_url.to_string();
    }
    cfg.model.clear();
    cfg.api_key.clear();
}

/// What Copy puts on the clipboard: the command as Insert would type it, so pasting it cannot carry
/// escape sequences.
pub fn copy_text(cmd: &str) -> String {
    strip_controls(cmd).trim().to_string()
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
    // the part before an @ is a user name, and the key would go to the host after it
    let authority = url.split_once("://").map(|(_, r)| r.split(['/', '?', '#']).next().unwrap_or("")).unwrap_or("");
    if authority.contains(['@', '\\']) {
        return Err("The address must not contain @".into());
    }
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

#[derive(Clone)]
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
    // a key left over from another provider must not go to one that asks for none
    let key = if needs_key(cfg) { cfg.api_key.trim() } else { "" };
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

#[derive(Debug, PartialEq)]
pub enum Seg {
    Text(String),
    /// A fenced block (```); `closed` is false while the reply is still writing it.
    Code { text: String, closed: bool },
}

/// A reply cut into prose and fenced blocks. Inline `code` stays prose: it is not a command to insert.
pub fn segments(text: &str) -> Vec<Seg> {
    let mut out = vec![];
    let (mut para, mut code): (Vec<&str>, Option<Vec<&str>>) = (vec![], None);
    let prose = |para: &mut Vec<&str>, out: &mut Vec<Seg>| {
        let t = para.join("\n").trim().to_string();
        if !t.is_empty() {
            out.push(Seg::Text(t));
        }
        para.clear();
    };
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            match code.take() {
                Some(lines) => out.push(Seg::Code { text: lines.join("\n").trim_end().to_string(), closed: true }),
                None => {
                    prose(&mut para, &mut out);
                    code = Some(vec![]);
                }
            }
        } else if let Some(lines) = &mut code {
            lines.push(line);
        } else {
            para.push(line);
        }
    }
    prose(&mut para, &mut out);
    if let Some(lines) = code {
        out.push(Seg::Code { text: lines.join("\n").trim_end().to_string(), closed: false });
    }
    out.retain(|s| !matches!(s, Seg::Code { text, .. } if text.trim().is_empty()));
    out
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

pub struct Job {
    pub rx: std::sync::mpsc::Receiver<Delta>,
    pub stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

fn agent(total: Option<std::time::Duration>) -> ureq::Agent {
    let c = ureq::Agent::config_builder()
        .http_status_as_error(false)
        // a redirect could carry the key somewhere the address check never saw
        .max_redirects(0)
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .timeout_global(total)
        .build();
    ureq::Agent::new_with_config(c)
}

/// "HTTP 401: invalid key" from an error answer, JSON or not.
fn http_error(code: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let msg = v["error"]["message"].as_str().or(v["message"].as_str()).or(v["error"].as_str()).map(String::from).unwrap_or_else(|| body.trim().chars().take(300).collect());
    if msg.is_empty() { format!("HTTP {code}") } else { format!("HTTP {code}: {msg}") }
}

/// Sends the conversation and streams the reply: `Text` pieces, then `Done` or one `Error`.
pub fn start_chat(cfg: &AiSettings, msgs: Vec<Msg>, ctx: Option<eframe::egui::Context>, system: &str) -> Job {
    use std::sync::atomic::Ordering;
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let req = chat_request(cfg, system, &msgs);
    let format = cfg.format.clone();
    let (itx, irx) = std::sync::mpsc::channel::<Delta>();
    // the reader blocks on the network, so Stop is answered here instead
    // shortcut: after Stop the reader lingers until the server sends its next line or closes
    std::thread::spawn(move || {
        let req = match req {
            Ok(r) => r,
            Err(e) => {
                let _ = itx.send(Delta::Error(e));
                return;
            }
        };
        let mut b = agent(None).post(&req.url);
        for (k, v) in &req.headers {
            b = b.header(*k, v);
        }
        let resp = match b.send(req.body.to_string()) {
            Ok(r) => r,
            Err(e) => {
                let _ = itx.send(Delta::Error(format!("Could not reach the provider: {e}")));
                return;
            }
        };
        let code = resp.status().as_u16();
        let mut body = resp.into_body();
        if !(200..300).contains(&code) {
            let text = body.with_config().limit(64 * 1024).read_to_string().unwrap_or_default();
            let _ = itx.send(Delta::Error(http_error(code, &text)));
            return;
        }
        let mut got = false;
        for line in std::io::BufRead::lines(std::io::BufReader::new(body.into_reader())) {
            let Ok(line) = line else { break };
            let Some(d) = line.strip_prefix("data:").and_then(|data| parse_sse_data(&format, data)) else { continue };
            let end = !matches!(d, Delta::Text(_));
            got |= !end;
            if itx.send(d).is_err() || end {
                return;
            }
        }
        let _ = itx.send(if got { Delta::Done } else { Delta::Error("No answer".into()) });
    });
    let stop2 = stop.clone();
    std::thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            match irx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(d) => {
                    let end = !matches!(d, Delta::Text(_));
                    let sent = tx.send(d).is_ok();
                    if let Some(c) = &ctx {
                        c.request_repaint();
                    }
                    if !sent || end {
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
        }
    });
    Job { rx, stop }
}

/// The models the provider lists, sorted. Blocks for up to 20 s.
pub fn fetch_models(cfg: &AiSettings) -> Result<Vec<String>, String> {
    let req = models_request(cfg)?;
    let mut b = agent(Some(std::time::Duration::from_secs(20))).get(&req.url);
    for (k, v) in &req.headers {
        b = b.header(*k, v);
    }
    let resp = b.call().map_err(|e| format!("Could not reach the provider: {e}"))?;
    let code = resp.status().as_u16();
    let text = resp.into_body().with_config().limit(4 * 1024 * 1024).read_to_string().unwrap_or_default();
    if !(200..300).contains(&code) {
        return Err(http_error(code, &text));
    }
    let ids = parse_models(&text);
    if ids.is_empty() { Err("The provider listed no models; type the model name instead".into()) } else { Ok(ids) }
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
    fn base_url_cannot_hide_the_real_host() {
        // everything before the @ is a user name; the key would go to what follows it
        for u in ["http://localhost:80@evil.com/v1", "http://127.0.0.1:1@evil.com", "http://[::1]@evil.com", "https://good.com@evil.com/v1", "https://evil.com\\@localhost"] {
            assert!(check_base_url(u).is_err(), "{u}");
        }
        assert!(check_base_url("https://api.openai.com/v1?x=1@y").is_ok());
    }

    #[test]
    fn a_new_provider_does_not_get_the_old_key() {
        let mut c = cfg(AiFormat::OpenAi, "https://api.openai.com/v1");
        c.provider = "OpenAI".into();
        choose_provider(&mut c, "OpenRouter");
        assert_eq!((c.provider.as_str(), c.base_url.as_str(), c.api_key.as_str(), c.model.as_str()), ("OpenRouter", "https://openrouter.ai/api/v1", "", ""));
        c.api_key = "k2".into();
        choose_provider(&mut c, "OpenRouter"); // picking the same one again changes nothing
        assert_eq!(c.api_key, "k2");
        choose_provider(&mut c, "Anthropic");
        assert_eq!((c.format.clone(), c.api_key.as_str()), (AiFormat::Anthropic, ""));
    }

    #[test]
    fn no_key_is_sent_where_none_is_needed() {
        let mut c = cfg(AiFormat::OpenAi, "http://localhost:11434/v1");
        c.provider = "Ollama".into();
        c.api_key = "left-over".into();
        assert!(chat_request(&c, "s", &[]).unwrap().headers.iter().all(|h| h.0 != "authorization"));
    }

    #[test]
    fn copy_gives_what_insert_would_type() {
        assert_eq!(copy_text("ls\x1b[201~\r\nid \x03"), "ls\nid");
        assert!(!copy_text("a\x1b[20\x1b[201~1~b").contains('\x1b')); // whatever is left has no escape in it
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
        let t = "Try:\n```bash\ndf -h\n```\nor\n```\ndu -sh /var/*\nls\n```\nand `inline` no.\n```\nhalf";
        let code = |t: &str, closed| Seg::Code { text: t.into(), closed };
        assert_eq!(segments(t), [Seg::Text("Try:".into()), code("df -h", true), Seg::Text("or".into()), code("du -sh /var/*\nls", true), Seg::Text("and `inline` no.".into()), code("half", false)]);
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

    /// Answers one request with `reply` and hands back the request line; `hold` keeps the connection open after it.
    fn serve(reply: &'static str, hold: bool) -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}/v1", l.local_addr().unwrap().port());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut first = String::new();
            r.read_line(&mut first).unwrap();
            let _ = tx.send(first.trim().to_string());
            s.write_all(reply.as_bytes()).unwrap();
            s.flush().unwrap();
            if hold {
                std::thread::sleep(std::time::Duration::from_secs(10));
            }
        });
        (base, rx)
    }

    fn collect(job: &Job) -> Vec<Delta> {
        let mut out = vec![];
        while let Ok(d) = job.rx.recv_timeout(std::time::Duration::from_secs(5)) {
            out.push(d);
        }
        out
    }

    const SSE: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\ndata: [DONE]\n\n";

    #[test]
    fn streams_text_then_done() {
        let (base, req) = serve(SSE, false);
        let job = start_chat(&cfg(AiFormat::OpenAi, &base), vec![Msg { user: true, text: "hi".into() }], None, SYSTEM);
        assert_eq!(collect(&job), [Delta::Text("a".into()), Delta::Text("b".into()), Delta::Done]);
        assert!(req.recv().unwrap().starts_with("POST /v1/chat/completions "));
    }

    #[test]
    fn http_error_is_shown() {
        let (base, _r) = serve("HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: 36\r\n\r\n{\"error\":{\"message\":\"invalid key\"}}\n", false);
        let got = collect(&start_chat(&cfg(AiFormat::OpenAi, &base), vec![], None, SYSTEM));
        assert!(matches!(&got[..], [Delta::Error(e)] if e.contains("401") && e.contains("invalid key")), "{got:?}");
        let (base, _r) = serve("HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 4\r\n\r\nnope", false);
        let got = collect(&start_chat(&cfg(AiFormat::OpenAi, &base), vec![], None, SYSTEM));
        assert!(matches!(&got[..], [Delta::Error(e)] if e.contains("404") && e.contains("nope")), "{got:?}");
    }

    #[test]
    fn redirect_is_not_followed() {
        let (base, _r) = serve("HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/\r\nconnection: close\r\ncontent-length: 0\r\n\r\n", false);
        let got = collect(&start_chat(&cfg(AiFormat::OpenAi, &base), vec![], None, SYSTEM));
        assert!(matches!(&got[..], [Delta::Error(e)] if e.contains("302")), "{got:?}");
    }

    #[test]
    fn stop_flag_ends_the_stream() {
        let (base, _r) = serve("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n", true);
        let job = start_chat(&cfg(AiFormat::OpenAi, &base), vec![], None, SYSTEM);
        assert_eq!(job.rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), Delta::Text("a".into()));
        job.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let t = std::time::Instant::now();
        while job.rx.recv_timeout(std::time::Duration::from_secs(3)).is_ok() {}
        assert!(t.elapsed() < std::time::Duration::from_secs(3)); // gone, not still waiting on the server
    }

    #[test]
    fn models_from_server() {
        let (base, _r) = serve("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: 22\r\n\r\n{\"data\":[{\"id\":\"m1\"}]}", false);
        assert_eq!(fetch_models(&cfg(AiFormat::OpenAi, &base)).unwrap(), ["m1"]);
    }
}
