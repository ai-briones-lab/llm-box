// SPDX-License-Identifier: GPL-3.0-or-later
//! Code completion for the editors of those who can sign in, and for nobody else.

use super::people::{accounts, ask, id, sign_in};
use super::*;

/// Three people, and a stand-in for the model for code: it answers all the same, and logs.
async fn with_model() -> (Env, FakeRouter) {
    let (url, model) = fake_router().await;
    let dir = tempfile::tempdir().unwrap().keep();
    let e = env_with(&[
        "--complete-dir",
        dir.to_str().unwrap(),
        "--complete-url",
        &url,
    ])
    .await;
    std::fs::write(dir.join("model.gguf"), "").unwrap();
    accounts(&e);
    (e, model)
}

fn turn_off(e: &Env) {
    std::fs::remove_file(e.app.complete.dir_for_tests().join("model.gguf")).unwrap();
}

async fn make_key(e: &Env, cookie: &str) -> String {
    let (s, v) = ask(e, cookie, "POST", "/api/complete/key", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v["key"].as_str().unwrap().to_string()
}

async fn suggest(e: &Env, key: &str) -> StatusCode {
    let body = json!({"prompt": "def add(", "max_tokens": 8});
    call(
        &e.app,
        send_json("POST", "/complete/v1/completions", key, body),
    )
    .await
    .0
}

#[tokio::test]
async fn whoever_can_sign_in_gets_a_key_that_brings_suggestions() {
    let (e, model) = with_model().await;
    let ben = sign_in(&e, "Ben", "ben-password").await.unwrap();
    let (_, v) = ask(&e, &ben, "GET", "/api/complete", json!({})).await;
    assert_eq!(v, json!({"on": true, "key": false, "private": false}));
    let key = make_key(&e, &ben).await;
    let (_, v) = ask(&e, &ben, "GET", "/api/complete", json!({})).await;
    assert_eq!(v["key"], true);
    // The box does not keep the key itself.
    let file = e.app.store.state.join("complete").join(id(&e, "Ben"));
    assert!(!std::fs::read_to_string(&file).unwrap().contains(&key));
    let mode = std::os::unix::fs::PermissionsExt::mode(&file.metadata().unwrap().permissions());
    assert_eq!(mode & 0o777, 0o600);

    let body = json!({"prompt": "def add(", "max_tokens": 9999, "stream": true, "grammar": "x"});
    let (s, h, body) = call(
        &e.app,
        send_json("POST", "/complete/v1/completions", &key, body),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["content-type"], "text/event-stream");
    assert_eq!(body, "data: {\"success\":true}\n\ndata: [DONE]\n\n");
    let fill = json!({"input_prefix": "a", "input_suffix": "b", "n_predict": 5});
    let (s, h, body) = call(&e.app, send_json("POST", "/complete/infill", &key, fill)).await;
    assert_eq!((s, body.as_str()), (StatusCode::OK, "{\"success\":true}"));
    assert_eq!(h["content-type"], "application/json");
    let asked = model.log.lock().unwrap().clone();
    assert!(asked[0].starts_with("POST /v1/completions "), "{asked:?}");
    assert!(asked[0].contains("\"max_tokens\":128") && asked[0].contains("\"stream\":false"));
    assert!(!asked[0].contains("grammar"));
    assert!(asked[1].starts_with("POST /infill "), "{asked:?}");
    assert!(asked[1].contains("\"n_predict\":5"));
}

#[tokio::test]
async fn nobody_else_gets_suggestions() {
    let (e, model) = with_model().await;
    let ben = sign_in(&e, "Ben", "ben-password").await.unwrap();
    let body = json!({"prompt": "x"});
    for key in ["", "none", e.key.as_str()] {
        assert_eq!(suggest(&e, key).await, StatusCode::UNAUTHORIZED, "{key}");
    }
    // Signed in, but in a browser: another page could make it ask.
    let (s, _) = ask(&e, &ben, "POST", "/complete/infill", body.clone()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let key = make_key(&e, &ben).await;
    let mut other_site = send_json("POST", "/complete/infill", &key, body);
    let h = other_site.headers_mut();
    h.insert("host", "box.lan".parse().unwrap());
    h.insert("origin", "http://evil.example".parse().unwrap());
    let (s, _, _) = call(&e.app, other_site).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Making a key takes a sign-in: not the box's key, not an editor's.
    for (key, want) in [
        (e.key.as_str(), StatusCode::FORBIDDEN),
        (key.as_str(), StatusCode::UNAUTHORIZED),
    ] {
        let r = send_json("POST", "/api/complete/key", key, json!({}));
        assert_eq!(call(&e.app, r).await.0, want);
    }
    assert!(model.log.lock().unwrap().is_empty(), "the model was asked");
}

#[tokio::test]
async fn an_editor_s_key_opens_nothing_else() {
    let (e, _) = with_model().await;
    let ann = sign_in(&e, "Ann", "ann-password").await.unwrap();
    let key = make_key(&e, &ann).await;
    for uri in [
        "/api/me",
        "/api/projects",
        "/api/chat/sessions",
        "/api/complete",
    ] {
        let (s, _, _) = call(&e.app, get(uri, Some(&key))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
async fn a_key_ends_with_a_new_one_a_withdrawal_a_new_password_and_the_account() {
    let (e, _) = with_model().await;
    let ann = sign_in(&e, "Ann", "ann-password").await.unwrap();
    let ben = sign_in(&e, "Ben", "ben-password").await.unwrap();
    let hers = make_key(&e, &ann).await;
    let first = make_key(&e, &ben).await;
    let second = make_key(&e, &ben).await;
    assert_eq!(suggest(&e, &first).await, StatusCode::UNAUTHORIZED);
    assert_eq!(suggest(&e, &second).await, StatusCode::OK);

    let (s, _) = ask(&e, &ben, "DELETE", "/api/complete/key", json!({})).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(suggest(&e, &second).await, StatusCode::UNAUTHORIZED);

    let third = make_key(&e, &ben).await;
    let new = "Ben\nben-password-2\n".as_bytes();
    on_accounts(&Command::AccountPassword, &e.app.store.state, new, 1000).unwrap();
    assert_eq!(suggest(&e, &third).await, StatusCode::UNAUTHORIZED);
    let ben = sign_in(&e, "Ben", "ben-password-2").await.unwrap();
    let (_, v) = ask(&e, &ben, "GET", "/api/complete", json!({})).await;
    assert_eq!(v["key"], false);

    let fourth = make_key(&e, &ben).await;
    assert_eq!(suggest(&e, &fourth).await, StatusCode::OK);
    let file = e.app.store.state.join("complete").join(id(&e, "Ben"));
    let gone = Command::RemoveAccount { name: "Ben".into() };
    on_accounts(&gone, &e.app.store.state, io::empty(), 1000).unwrap();
    assert_eq!(suggest(&e, &fourth).await, StatusCode::UNAUTHORIZED);
    assert!(!file.exists());
    assert_eq!(suggest(&e, &hers).await, StatusCode::OK, "Ann's stays");
}

#[tokio::test]
async fn the_box_decides_whether_there_are_suggestions() {
    let (e, _) = with_model().await;
    let ann = sign_in(&e, "Ann", "ann-password").await.unwrap();
    let ben = sign_in(&e, "Ben", "ben-password").await.unwrap();
    let (hers, his) = (make_key(&e, &ann).await, make_key(&e, &ben).await);
    // At the next request, for those with a key too.
    permit(&e, "complete = admins\n");
    assert_eq!(suggest(&e, &hers).await, StatusCode::OK);
    assert_eq!(suggest(&e, &his).await, StatusCode::FORBIDDEN);
    let (s, _) = ask(&e, &ben, "POST", "/api/complete/key", json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    permit(&e, "complete = off\n");
    let r = send_json("POST", "/complete/infill", &hers, json!({}));
    assert_refused(&e, "complete", r).await;
    permit(&e, "");
    turn_off(&e);
    assert_eq!(suggest(&e, &hers).await, StatusCode::NOT_FOUND);
    let (_, v) = ask(&e, &ann, "GET", "/api/complete", json!({})).await;
    assert_eq!(v["on"], false);
}

#[tokio::test]
async fn too_much_or_something_else_is_refused() {
    let (e, model) = with_model().await;
    let ann = sign_in(&e, "Ann", "ann-password").await.unwrap();
    let key = make_key(&e, &ann).await;
    for (body, want) in [
        (
            json!({"prompt": "x".repeat(300_000)}),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        (json!({"prompt": ["a", "b"]}), StatusCode::BAD_REQUEST),
        (json!("text"), StatusCode::BAD_REQUEST),
    ] {
        let r = send_json("POST", "/complete/v1/completions", &key, body);
        assert_eq!(call(&e.app, r).await.0, want);
    }
    assert!(model.log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn one_person_does_not_take_all_places_and_a_silent_model_is_said() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("model.gguf"), "").unwrap();
    let words = [
        "--complete-dir",
        dir.path().to_str().unwrap(),
        "--complete-url",
        &url,
    ];
    let e = env_with(&words).await;
    accounts(&e);
    let ann = sign_in(&e, "Ann", "ann-password").await.unwrap();
    let ben = sign_in(&e, "Ben", "ben-password").await.unwrap();
    let (hers, his) = (make_key(&e, &ann).await, make_key(&e, &ben).await);
    {
        // The model takes the requests and says nothing.
        let (one, two) = (suggest(&e, &hers), suggest(&e, &hers));
        tokio::pin!(one, two);
        let third = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            suggest(&e, &hers).await
        };
        tokio::select! {
            _ = &mut one => panic!("answered"),
            _ = &mut two => panic!("answered"),
            s = third => assert_eq!(s, StatusCode::TOO_MANY_REQUESTS),
        }
    }
    // Her editor gave up on them: the places are free. Nobody listens any more.
    drop(l);
    assert_eq!(suggest(&e, &hers).await, StatusCode::BAD_GATEWAY);
    assert_eq!(suggest(&e, &his).await, StatusCode::BAD_GATEWAY);
}
