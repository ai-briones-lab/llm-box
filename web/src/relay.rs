// SPDX-License-Identifier: GPL-3.0-or-later
//! The Unix socket through which project containers (no network) reach the llama.cpp router.
//! Only answers from the box's model and the model list pass: loading, unloading or asking
//! another model would change the model of every project, and that is the page's choice.

use std::{io, path::Path, sync::Arc};

use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

use crate::{
    boxmodel::BoxModel,
    copies::{self, Copies},
};

const RELAYED: &[(&str, &str)] = &[
    ("POST", "/v1/chat/completions"),
    ("GET", "/v1/models"),
    ("GET", "/models"),
    ("GET", "/health"),
];
const MAX_HEAD: usize = 64 * 1024;
/// A long conversation is a few megabytes of JSON.
const MAX_BODY: usize = 64 * 1024 * 1024;

pub async fn serve(socket: &Path, copies: Arc<Copies>, model: Arc<BoxModel>) -> io::Result<()> {
    let _ = std::fs::remove_file(socket);
    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let listener = UnixListener::bind(socket)?;
    tokio::spawn(async move {
        loop {
            let Ok((client, _)) = listener.accept().await else {
                continue;
            };
            let copies = copies.clone();
            let model = model.clone();
            tokio::spawn(async move {
                let _ = one(client, &copies, &model).await;
            });
        }
    });
    Ok(())
}

/// One request per connection: the router is asked to close after its answer, so the answer
/// (a stream of tokens included) is copied back as it comes, without reading it.
async fn one(mut client: UnixStream, copies: &Arc<Copies>, model: &BoxModel) -> io::Result<()> {
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_HEAD {
            return refuse(&mut client, 431, "request head too large").await;
        }
        let mut chunk = [0u8; 8192];
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = match parse_head(&String::from_utf8_lossy(&buf[..head_end])) {
        Ok(h) => h,
        Err(e) => return refuse(&mut client, 400, &e).await,
    };
    if head.length > MAX_BODY {
        return refuse(&mut client, 413, "request too large").await;
    }
    let mut body = buf.split_off(head_end);
    while body.len() < head.length {
        let mut chunk = vec![0u8; 64 * 1024];
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(head.length);
    let asked = match allowed(&head, &body, model.current().as_deref()) {
        Ok(asked) => asked,
        Err(e) => return refuse(&mut client, 403, &e).await,
    };
    let name = asked.as_ref().and_then(|a| a["model"].as_str());
    let whose = asked.as_ref().map(copies::conversation).zip(name);
    // The place is given back when the answer is copied to its end, or nobody reads it.
    let (mut up, _place) = copies.connect(whose).await?;
    up.write_all(head.rewritten.as_bytes()).await?;
    up.write_all(&body).await?;
    tokio::io::copy(&mut up, &mut client).await?;
    Ok(())
}

async fn refuse(client: &mut UnixStream, code: u16, why: &str) -> io::Result<()> {
    let body = format!("llm-box: {why}\n");
    let reply = format!(
        "HTTP/1.1 {code} Refused\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    client.write_all(reply.as_bytes()).await
}

#[derive(Debug, PartialEq)]
struct Head {
    method: String,
    path: String,
    length: usize,
    /// The head sent to the router: the same, asking it to close the connection after.
    rewritten: String,
}

fn parse_head(head: &str) -> Result<Head, String> {
    let mut lines = head.split("\r\n");
    let request = lines.next().unwrap_or("");
    let mut parts = request.split(' ');
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err("bad request line".into());
    };
    if !version.starts_with("HTTP/1.") {
        return Err("only HTTP/1".into());
    }
    let mut length = 0;
    let mut rewritten = format!("{request}\r\n");
    for line in lines.filter(|l| !l.is_empty()) {
        let Some((name, value)) = line.split_once(':') else {
            return Err("bad header".into());
        };
        let name_lc = name.trim().to_ascii_lowercase();
        match name_lc.as_str() {
            "content-length" => {
                length = value.trim().parse().map_err(|_| "bad content-length")?;
            }
            // A body of unknown length could not be read before deciding.
            "transfer-encoding" => return Err("send the body with a content-length".into()),
            "connection" | "keep-alive" | "upgrade" => continue,
            _ => {}
        }
        rewritten.push_str(line);
        rewritten.push_str("\r\n");
    }
    rewritten.push_str("Connection: close\r\n\r\n");
    Ok(Head {
        method: method.to_string(),
        path: target.split('?').next().unwrap_or("").to_string(),
        length,
        rewritten,
    })
}

fn allowed(head: &Head, body: &[u8], current: Option<&str>) -> Result<Option<Value>, String> {
    if !RELAYED
        .iter()
        .any(|(m, p)| *m == head.method && *p == head.path)
    {
        return Err(format!(
            "{} {} is not open to projects (the model is chosen on the page)",
            head.method, head.path
        ));
    }
    if head.method != "POST" {
        return Ok(None);
    }
    let json: Value = serde_json::from_slice(body).map_err(|_| "the body is not JSON")?;
    let asked = json["model"].as_str().unwrap_or("");
    match current {
        Some(m) if m == asked => Ok(Some(json)),
        Some(m) => Err(format!(
            "the box's model is {m}, not '{asked}': change it on the page"
        )),
        None => Err("no model chosen yet: choose one on the page".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(method: &str, path: &str) -> Head {
        parse_head(&format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\n"
        ))
        .unwrap()
    }

    #[test]
    fn heads_are_read_and_closed_after() {
        let h = head("POST", "/v1/chat/completions?x=1");
        assert_eq!((h.path.as_str(), h.length), ("/v1/chat/completions", 2));
        assert_eq!(
            h.rewritten,
            "POST /v1/chat/completions?x=1 HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\nConnection: close\r\n\r\n"
        );
        assert!(
            parse_head("POST /v1/chat/completions HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n")
                .is_err()
        );
        assert!(parse_head("nonsense\r\n\r\n").is_err());
    }

    #[test]
    fn only_answers_from_the_box_model_pass() {
        let chat = head("POST", "/v1/chat/completions");
        let body = br#"{"model":"qwen4","messages":[]}"#;
        assert!(allowed(&chat, body, Some("qwen4")).is_ok());
        assert!(
            allowed(&chat, body, Some("other"))
                .unwrap_err()
                .contains("other")
        );
        assert!(allowed(&chat, body, None).is_err());
        assert!(allowed(&chat, b"not json", Some("qwen4")).is_err());
        assert!(allowed(&head("GET", "/v1/models"), b"", None).is_ok());
        for (m, p) in [
            ("POST", "/models/load"),
            ("POST", "/models/unload"),
            ("GET", "/slots"),
            ("POST", "/v1/models"),
        ] {
            assert!(
                allowed(&head(m, p), b"{}", Some("qwen4")).is_err(),
                "{m} {p}"
            );
        }
    }

    #[tokio::test]
    async fn the_socket_relays_allowed_requests_only() {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = tcp.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await;
            }
        });
        let t = tempfile::tempdir().unwrap();
        let model = Arc::new(BoxModel::load(t.path().join("model")));
        model.set("qwen4").unwrap();
        let sock = t.path().join("run/router.sock");
        serve(
            &sock,
            Copies::new(&format!("http://{addr}"), &[]).unwrap(),
            model,
        )
        .await
        .unwrap();
        let ask = |req: &'static str| {
            let sock = sock.clone();
            async move {
                let mut c = UnixStream::connect(&sock).await.unwrap();
                c.write_all(req.as_bytes()).await.unwrap();
                let mut out = String::new();
                c.read_to_string(&mut out).await.unwrap();
                out
            }
        };
        assert!(ask("GET /models HTTP/1.0\r\n\r\n").await.ends_with("ok"));
        let out =
            ask("POST /models/load HTTP/1.1\r\nContent-Length: 17\r\n\r\n{\"model\":\"other\"}")
                .await;
        assert!(out.starts_with("HTTP/1.1 403"), "{out}");
        let out = ask(
            "POST /v1/chat/completions HTTP/1.1\r\nContent-Length: 17\r\n\r\n{\"model\":\"qwen4\"}",
        )
        .await;
        assert!(out.ends_with("ok"), "{out}");
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            2,
            "the refused request never reached the router"
        );
        assert!(seen[1].contains("Connection: close\r\n\r\n{\"model\":\"qwen4\"}"));
    }
}
