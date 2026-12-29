// SPDX-License-Identifier: GPL-3.0-or-later
//! Speaking instead of typing, with a stand-in for the program that writes the words down.

use super::*;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Says how many bytes it heard after each read, and once more at the end.
const PROGRAM: &str = r#"#!/usr/bin/env python3
import json, os, sys
assert sys.argv[1] == "listen" and os.path.isdir(os.environ["LLM_BOX_VOICE_DIR"])
if sys.argv[2] == "xx": sys.exit(1)
say = lambda **w: print(json.dumps(w), flush=True)
say(ready=True)
n = 0
while b := os.read(0, 65536):
    n += len(b)
    say(text=f"{sys.argv[2]} {n}", more=" ...")
say(text=f"{sys.argv[2]} {n}", more="", end=True)
"#;

async fn speaking() -> (Env, String) {
    let dir = tempfile::tempdir().unwrap().keep();
    let program = dir.join("voice-program");
    std::fs::write(&program, PROGRAM).unwrap();
    std::fs::set_permissions(
        &program,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let words = [
        "--voice-program",
        program.to_str().unwrap(),
        "--voice-dir",
        dir.to_str().unwrap(),
    ];
    let e = env_with(&words).await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let router = routes(e.app.clone());
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    (e, addr)
}

async fn open(e: &Env, addr: &str, language: &str) -> Result<Socket, u16> {
    let mut req = format!("ws://{addr}/api/voice/listen?language={language}")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "authorization",
        format!("Bearer {}", e.key).parse().unwrap(),
    );
    match tokio_tungstenite::connect_async(req).await {
        Ok((s, _)) => Ok(s),
        Err(tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
        Err(other) => panic!("{other}"),
    }
}

async fn next(s: &mut Socket) -> Value {
    loop {
        let m = tokio::time::timeout(Duration::from_secs(20), s.next()).await;
        match m.expect("an answer in time") {
            Some(Ok(tungstenite::Message::Text(t))) => return serde_json::from_str(&t).unwrap(),
            Some(Ok(tungstenite::Message::Close(_))) | None => return Value::Null,
            Some(Ok(_)) => {}
            Some(Err(e)) => panic!("{e}"),
        }
    }
}

#[tokio::test]
async fn words_come_while_sound_goes_in_and_the_last_ones_after_the_end() {
    let (e, addr) = speaking().await;
    assert_eq!(
        open(&e, &addr, "de").await.err(),
        Some(404),
        "not turned on"
    );
    std::fs::write(e.app.voice.dir_for_tests().join("ready"), "").unwrap();
    let (_, _, body) = call(&e.app, get("/api/voice", Some(&e.key))).await;
    assert_eq!(body, r#"{"on":true}"#);

    let mut s = open(&e, &addr, "de").await.unwrap();
    assert_eq!(next(&mut s).await["ready"], true);
    s.send(tungstenite::Message::Binary(vec![1u8; 3200].into()))
        .await
        .unwrap();
    // The words of the first piece are here before the second is spoken.
    assert_eq!(next(&mut s).await["text"], "de 3200");
    s.send(tungstenite::Message::Binary(vec![1u8; 1000].into()))
        .await
        .unwrap();
    s.send(tungstenite::Message::Text("end".into()))
        .await
        .unwrap();
    let last = loop {
        let m = next(&mut s).await;
        assert!(!m.is_null(), "it ended without the last words");
        if m["end"] == true {
            break m;
        }
    };
    assert_eq!(last["text"], "de 4200", "every piece was heard");
    assert!(next(&mut s).await.is_null(), "then it is closed");
}

#[tokio::test]
async fn who_may_not_or_finds_no_place_is_told() {
    let (e, addr) = speaking().await;
    std::fs::write(e.app.voice.dir_for_tests().join("ready"), "").unwrap();
    let mut req = get("/api/voice/listen", None);
    req.headers_mut().remove("authorization");
    assert_eq!(call(&e.app, req).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(open(&e, &addr, "..%2Fx").await.err(), Some(400));

    let mut s = open(&e, &addr, "xx").await.unwrap();
    let said = next(&mut s).await;
    assert!(
        said["error"].as_str().unwrap().contains("stopped"),
        "{said}"
    );

    let mut all = Vec::new();
    while e.app.voice.free_places() > 0 {
        let mut s = open(&e, &addr, "fr").await.unwrap();
        assert_eq!(next(&mut s).await["ready"], true);
        all.push(s);
    }
    let mut fourth = open(&e, &addr, "fr").await.unwrap();
    let said = next(&mut fourth).await;
    assert!(said["error"].as_str().unwrap().contains("Others"), "{said}");
    // Who speaks right now and may no longer is cut off within seconds.
    let mut one = all.pop().unwrap();
    std::fs::write(e._dir.path().join("permissions"), "voice = off\n").unwrap();
    while !next(&mut one).await.is_null() {}
    std::fs::remove_file(e._dir.path().join("permissions")).unwrap();
    // They go away without a word: the places are free again.
    all.clear();
    let mut free = false;
    for _ in 0..50 {
        let mut s = open(&e, &addr, "fr").await.unwrap();
        if next(&mut s).await["ready"] == true {
            free = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(free);

    std::fs::write(e._dir.path().join("permissions"), "voice = off\n").unwrap();
    assert_eq!(open(&e, &addr, "fr").await.err(), Some(403));
}
