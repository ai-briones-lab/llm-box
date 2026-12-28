// SPDX-License-Identifier: GPL-3.0-or-later
//! The llama.cpp router: its model list and Pi's settings for it.

use std::{io, path::Path};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

pub const PROVIDER: &str = "llm-box";
const DEFAULT_CONTEXT: u64 = 32768;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Model {
    pub id: String,
    pub loaded: bool,
    /// The router's word: loaded, loading, unloaded, failed…
    pub status: String,
    pub context: u64,
    /// How many answers it writes at a time (`parallel` in models.ini).
    #[serde(skip)]
    pub places: usize,
    /// Context tokens above which Pi summarises the older messages.
    pub compact_at: u64,
    /// Cannot work with files or commands: the page says so.
    pub chat_only: bool,
}

/// Models that only chat, by a part of their name (a section of models.ini or a Hugging Face
/// repository): their chat template leaves the tools out, and they failed at tools with a
/// corrected one. The same models say "chat only" in `llm-box list` (bin/model).
const CHAT_ONLY: [&str; 3] = ["smollm3-3b", "apertus-4b", "apertus-v1.1-4b"];

pub fn chat_only(id: &str) -> bool {
    let id = id.to_lowercase();
    CHAT_ONLY.iter().any(|m| id.contains(m))
}

/// Pi summarises the conversation when fewer than `reserveTokens` are free, and keeps the last
/// `keepRecentTokens` as they are; its defaults (16384, 20000) suit a 200k cloud model, not a
/// home model of 8k to 32k, where it would summarise at once or keep everything. A quarter each.
pub fn compaction(context: u64) -> (u64, u64) {
    (context / 4, context / 4)
}

/// The longest answer asked of a model: half of its context, at most Pi's own default. Pi takes an
/// answer cut below this limit for one that lacked room, summarises the conversation and tries
/// again, once: with a limit the context cannot hold, a small model that never stops by itself
/// ends in "Truncated response recovery failed".
pub fn max_answer(context: u64) -> u64 {
    (context / 2).min(16384)
}

/// host:port of an http:// URL (the router is plain HTTP on this machine).
pub fn host_port(url: &str) -> io::Result<String> {
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the router URL must start with http://",
        )
    })?;
    let hp = rest.split('/').next().unwrap_or(rest);
    Ok(if hp.contains(':') {
        hp.to_string()
    } else {
        format!("{hp}:80")
    })
}

/// A plain HTTP/1.0 GET: enough for the router on the loopback, without an HTTP client crate.
pub async fn get_json(router: &str, path: &str) -> io::Result<Value> {
    request(router, "GET", path, None).await
}

pub async fn post_json(router: &str, path: &str, body: &Value) -> io::Result<Value> {
    request(router, "POST", path, Some(body)).await
}

async fn request(
    router: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> io::Result<Value> {
    let hp = host_port(router)?;
    let mut s = tokio::time::timeout(std::time::Duration::from_secs(5), TcpStream::connect(&hp))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "router did not answer"))??;
    let body = body.map(Value::to_string).unwrap_or_default();
    let content = if method == "GET" {
        String::new()
    } else {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )
    };
    s.write_all(
        format!(
            "{method} {path} HTTP/1.0\r\nHost: {hp}\r\nAccept: application/json\r\n{content}\r\n{body}"
        )
        .as_bytes(),
    )
    .await?;
    let mut buf = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(10), s.read_to_end(&mut buf))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "router answer too slow"))??;
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "bad HTTP answer from the router",
        )
    })?;
    if !head.lines().next().unwrap_or("").contains(" 200") {
        return Err(io::Error::other(format!(
            "router: {}",
            head.lines().next().unwrap_or("")
        )));
    }
    serde_json::from_str(body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn parse_models(v: &Value) -> Vec<Model> {
    let Some(items) = v.get("data").and_then(Value::as_array) else {
        return vec![];
    };
    items
        .iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_string();
            let status = m.get("status");
            let state = status
                .and_then(|s| s.get("value"))
                .and_then(Value::as_str)
                .unwrap_or("unloaded")
                .to_string();
            let args: Vec<&str> = status
                .and_then(|s| s.get("args"))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let context = args
                .windows(2)
                .find(|w| w[0] == "--ctx-size" || w[0] == "-c")
                .and_then(|w| w[1].parse::<u64>().ok())
                .filter(|c| *c > 0)
                .unwrap_or(DEFAULT_CONTEXT);
            let places = args
                .windows(2)
                .find(|w| w[0] == "--parallel" || w[0] == "-np")
                .and_then(|w| w[1].parse::<usize>().ok())
                .filter(|n| *n > 0)
                .unwrap_or(1);
            Some(Model {
                places,
                chat_only: chat_only(&id),
                id,
                loaded: state == "loaded",
                status: state,
                context,
                compact_at: context - compaction(context).0,
            })
        })
        .collect()
}

pub async fn models(router: &str) -> io::Result<Vec<Model>> {
    Ok(parse_models(&get_json(router, "/models").await?))
}

/// Pi's built-in llama.cpp provider finds no model in RPC mode, so Pi gets the router as an
/// OpenAI-compatible provider of its own, rewritten at every start with the router's models.
/// Every model is marked as reasoning so Pi's thinking level reaches llama.cpp as the chat
/// template's `enable_thinking` on each request: templates without that variable ignore it, and
/// it wins over a preset's `reasoning = off`. The level's token budget (Pi's `thinkingBudgets`:
/// low 2048, medium 8192, high 16384) goes as llama.cpp's per-request `thinking_budget_tokens`.
/// Pi keeps 4096 tokens of the context free when it works out the limit it sends: with a context
/// of 8192 it would ask for answers (and summaries) of one token once the conversation passes
/// 4096. `samplingParams` go in the request last, so the limit is always `max_answer`;
/// llama.cpp itself stops at the end of the context.
pub fn models_json(router_for_agent: &str, models: &[Model]) -> Value {
    let list: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "contextWindow": m.context,
                "maxTokens": max_answer(m.context),
                "samplingParams": {"max_completion_tokens": max_answer(m.context)},
                "reasoning": true,
                "compat": {
                    "thinkingFormat": "qwen-chat-template",
                    "thinkingTokenBudgetField": "thinking_budget_tokens"
                }
            })
        })
        .collect();
    json!({"providers": {PROVIDER: {
        "baseUrl": format!("{}/v1", router_for_agent.trim_end_matches('/')),
        "api": "openai-completions",
        "apiKey": "none",
        "models": list
    }}})
}

/// The model Pi starts with: the one asked for, else one already loaded, else the first.
pub fn default_model<'a>(models: &'a [Model], wanted: Option<&str>) -> Option<&'a str> {
    wanted
        .and_then(|w| models.iter().find(|m| m.id == w))
        .or_else(|| models.iter().find(|m| m.loaded))
        .or_else(|| models.first())
        .map(|m| m.id.as_str())
}

/// Writes a file of Pi's folder only when its content changes, and then all at once (a new file
/// put in its place): the project's other Pi, which read these files while they run (and write
/// settings.json under a lock of their own), never find one half written.
fn put(path: &Path, content: &[u8]) -> io::Result<()> {
    if std::fs::read(path).is_ok_and(|now| now == content) {
        return Ok(());
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

/// Pi's own lock on its settings.json, held while this server reads and writes the file: the
/// folder `settings.json.lock`, as the package Pi uses (proper-lockfile) makes it. A Pi that
/// finds it tries again for a moment; one older than ten seconds was left by a Pi that died.
struct PiLock(std::path::PathBuf);

impl PiLock {
    fn take(file: &Path) -> Option<PiLock> {
        let mut dir = file.as_os_str().to_owned();
        dir.push(".lock");
        let dir = std::path::PathBuf::from(dir);
        for _ in 0..25 {
            match std::fs::create_dir(&dir) {
                Ok(()) => return Some(PiLock(dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&dir)
                        .and_then(|m| m.modified())
                        .is_ok_and(|t| t.elapsed().is_ok_and(|d| d.as_secs() > 10));
                    if stale {
                        let _ = std::fs::remove_dir(&dir);
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for PiLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// Writes models.json each time. settings.json is written whole only the first time (Pi keeps the
/// user's model and thinking choices there); after that only its compaction settings for the
/// router's models are set, plus the thinking level when missing; the rest is kept.
pub fn write_agent_config(
    dir: &Path,
    router_for_agent: &str,
    models: &[Model],
    wanted: Option<&str>,
) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    put(
        &dir.join("models.json"),
        &serde_json::to_vec_pretty(&models_json(router_for_agent, models))?,
    )?;
    let settings = dir.join("settings.json");
    // Without the lock (a Pi holds it for long, or the folder refuses it) as before there were
    // several Pi: a file read half written is left alone, see below.
    let _lock = PiLock::take(&settings);
    let mut before = None;
    let mut s = if settings.exists() {
        match serde_json::from_slice::<Value>(&std::fs::read(&settings)?) {
            Ok(v) if v.is_object() => {
                before = Some(v.clone());
                v
            }
            // Hand-edited into something else: leave it to the user.
            _ => return Ok(()),
        }
    } else {
        let mut s = json!({"defaultProvider": PROVIDER});
        if let Some(m) = default_model(models, wanted) {
            s["defaultModel"] = json!(m);
        }
        s
    };
    // Pi would start at "medium". Projects made before the switch did not think (their models
    // were not reasoning ones), so they stay off too.
    if s.get("defaultThinkingLevel").is_none() {
        s["defaultThinkingLevel"] = json!("off");
    }
    // Qwen 4 is the exception: as an agent it got 46 of 54 simple tasks right without thinking
    // and 52 with a little (tests/model). A level set by hand in the file stays.
    if models.iter().any(|m| m.id == "qwen4") {
        if !s["modelThinkingLevels"].is_object() {
            s["modelThinkingLevels"] = json!({});
        }
        let level = &mut s["modelThinkingLevels"][format!("{PROVIDER}/qwen4")];
        if level.is_null() {
            *level = json!("low");
        }
    }
    if !s["compaction"].is_object() {
        s["compaction"] = json!({});
    }
    if !s["compaction"]["modelOverrides"].is_object() {
        s["compaction"]["modelOverrides"] = json!({});
    }
    for m in models {
        let (reserve, keep) = compaction(m.context);
        s["compaction"]["modelOverrides"][format!("{PROVIDER}/{}", m.id)] =
            json!({"reserveTokens": reserve, "keepRecentTokens": keep});
    }
    // Pi writes the same settings in another order of keys: nothing to say, nothing written.
    if before.as_ref() == Some(&s) {
        return Ok(());
    }
    put(&settings, &serde_json::to_vec_pretty(&s)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({"data": [
            {"id": "tiny", "status": {"value": "loaded", "args": ["llama", "--ctx-size", "16384"]}},
            {"id": "big", "status": {"value": "unloaded", "args": ["llama"]}},
            {"no-id": true}
        ]})
    }

    #[test]
    fn knows_the_models_that_only_chat() {
        assert!(chat_only("apertus-4b"));
        assert!(chat_only("jondale/Apertus-v1.1-4B-Instruct-GGUF:Q4_K_M"));
        assert!(chat_only("ggml-org/SmolLM3-3B-GGUF:Q4_K_M"));
        for id in ["qwen3.5-4b", "qwen4", "apertus-8b", "olmo3-7b"] {
            assert!(!chat_only(id), "{id}");
        }
    }

    #[test]
    fn reads_the_router_list() {
        let m = parse_models(&sample());
        assert_eq!(
            m,
            vec![
                Model {
                    places: 1,
                    id: "tiny".into(),
                    loaded: true,
                    status: "loaded".into(),
                    context: 16384,
                    compact_at: 12288,
                    chat_only: false
                },
                Model {
                    places: 1,
                    id: "big".into(),
                    loaded: false,
                    status: "unloaded".into(),
                    context: DEFAULT_CONTEXT,
                    compact_at: 24576,
                    chat_only: false
                },
            ]
        );
        assert!(parse_models(&json!({})).is_empty());
    }

    #[test]
    fn default_model_prefers_the_wanted_then_the_loaded() {
        let m = parse_models(&sample());
        assert_eq!(default_model(&m, Some("big")), Some("big"));
        assert_eq!(default_model(&m, Some("gone")), Some("tiny"));
        assert_eq!(default_model(&m, None), Some("tiny"));
        assert_eq!(default_model(&[], None), None);
    }

    #[test]
    fn agent_config_keeps_the_user_choice() {
        let t = tempfile::tempdir().unwrap();
        let m = parse_models(&sample());
        write_agent_config(t.path(), "http://127.0.0.1:9931/", &m, None).unwrap();
        let mj: Value =
            serde_json::from_slice(&std::fs::read(t.path().join("models.json")).unwrap()).unwrap();
        assert_eq!(
            mj["providers"][PROVIDER]["baseUrl"],
            "http://127.0.0.1:9931/v1"
        );
        let first = &mj["providers"][PROVIDER]["models"][0];
        assert_eq!(first["contextWindow"], 16384);
        assert_eq!(first["maxTokens"], 8192);
        assert_eq!(first["samplingParams"]["max_completion_tokens"], 8192);
        assert_eq!(first["reasoning"], true);
        assert_eq!(first["compat"]["thinkingFormat"], "qwen-chat-template");
        assert_eq!(
            first["compat"]["thinkingTokenBudgetField"],
            "thinking_budget_tokens"
        );
        let s: Value =
            serde_json::from_slice(&std::fs::read(t.path().join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(s["defaultThinkingLevel"], "off");
        std::fs::write(
            t.path().join("settings.json"),
            r#"{"defaultProvider":"llm-box","defaultModel":"big","theme":"dark",
                "compaction":{"modelOverrides":{"other/x":{"reserveTokens":5}}}}"#,
        )
        .unwrap();
        write_agent_config(t.path(), "http://x:1", &m[..1], None).unwrap();
        let s: Value =
            serde_json::from_slice(&std::fs::read(t.path().join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(s["defaultModel"], "big", "the user's choice is kept");
        assert_eq!(s["theme"], "dark");
        assert_eq!(s["defaultThinkingLevel"], "off", "added to older settings");
        let o = &s["compaction"]["modelOverrides"];
        assert_eq!(o["other/x"]["reserveTokens"], 5);
        assert_eq!(o["llm-box/tiny"]["reserveTokens"], 4096);
        assert_eq!(o["llm-box/tiny"]["keepRecentTokens"], 4096);
    }

    #[test]
    fn agent_config_keeps_the_chosen_thinking_level() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(
            t.path().join("settings.json"),
            r#"{"defaultProvider":"llm-box","defaultThinkingLevel":"medium"}"#,
        )
        .unwrap();
        write_agent_config(t.path(), "http://x:1", &parse_models(&sample()), None).unwrap();
        let s: Value =
            serde_json::from_slice(&std::fs::read(t.path().join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(s["defaultThinkingLevel"], "medium");
    }

    #[test]
    fn qwen4_thinks_a_little_unless_told_otherwise() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("settings.json");
        let levels = |ids: &str| {
            let models = parse_models(&serde_json::from_str(ids).unwrap());
            write_agent_config(t.path(), "http://x:1", &models, None).unwrap();
            let s: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            assert_eq!(s["defaultThinkingLevel"], "off", "the other models");
            s["modelThinkingLevels"].clone()
        };
        assert_eq!(levels(r#"{"data": [{"id": "qwen3.5-4b"}]}"#), Value::Null);
        // Also in a project made before.
        let both = r#"{"data": [{"id": "qwen3.5-4b"}, {"id": "qwen4"}]}"#;
        assert_eq!(levels(both), json!({"llm-box/qwen4": "low"}));
        std::fs::write(
            &file,
            r#"{"defaultThinkingLevel":"off","modelThinkingLevels":{"llm-box/qwen4":"off"}}"#,
        )
        .unwrap();
        assert_eq!(levels(both), json!({"llm-box/qwen4": "off"}));
    }

    #[test]
    fn agent_config_leaves_a_settings_file_it_cannot_read() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("settings.json"), "not json").unwrap();
        write_agent_config(t.path(), "http://x:1", &parse_models(&sample()), None).unwrap();
        assert_eq!(
            std::fs::read_to_string(t.path().join("settings.json")).unwrap(),
            "not json"
        );
    }

    #[test]
    fn an_answer_fits_in_the_context() {
        assert_eq!(max_answer(8192), 4096);
        assert_eq!(max_answer(32768), 16384);
        assert_eq!(max_answer(131072), 16384);
    }

    #[test]
    fn router_url_parts() {
        assert_eq!(
            host_port("http://127.0.0.1:9931").unwrap(),
            "127.0.0.1:9931"
        );
        assert_eq!(host_port("http://box/v1").unwrap(), "box:80");
        assert!(host_port("https://x").is_err());
    }

    #[tokio::test]
    async fn get_json_reads_the_router() {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = tcp.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let body = sample().to_string();
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        let router = format!("http://{addr}");
        assert_eq!(models(&router).await.unwrap().len(), 2);
    }
}
