// SPDX-License-Identifier: GPL-3.0-or-later
//! The history of a project end to end: the server, the stand-in Pi and the real Git.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path as FsPath, PathBuf};

use super::*;

fn git_dir(e: &Env, project: &str) -> PathBuf {
    e.app.store.state_dir(project).join("history/git")
}

/// Git on the history of a project, as a person would look at it.
fn git(e: &Env, project: &str, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(git_dir(e, project))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

async fn history(e: &Env, project: &str) -> Value {
    let uri = format!("/api/projects/{project}/history");
    let (s, _, body) = call(&e.app, get(&uri, Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn titles(h: &Value) -> Vec<&str> {
    h["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"].as_str().unwrap())
        .collect()
}

async fn rewind(e: &Env, project: &str, body: Value) -> (StatusCode, String) {
    let uri = format!("/api/projects/{project}/history/rewind");
    let (s, _, body) = call(&e.app, send_json("POST", &uri, &e.key, body)).await;
    (s, body)
}

/// A page on the project's agent, once its Pi runs.
async fn page(e: &Env, addr: &str, path: &str) -> Ws {
    let mut s = ws(addr, path, &e.key).await;
    next_text(&mut s, |v| v["type"] == "hello").await;
    s
}

fn prompt(id: &str, message: &str) -> String {
    json!({"id": id, "type": "prompt", "message": message}).to_string()
}

/// One answer of the stand-in Pi: it starts on `message`, `work` changes the project's
/// folder as the agent would, and it ends. What the page is then told of the history, if a
/// commit is `expected`.
async fn answer(s: &mut Ws, message: &str, work: impl FnOnce(), expected: bool) -> Value {
    say(s, &prompt("p", message)).await;
    next_text(s, |v| v["type"] == "agent_start").await;
    work();
    say(s, r#"{"type":"abort"}"#).await;
    if !expected {
        return next_text(s, |v| v["type"] == "agent_settled").await;
    }
    next_text(s, |v| {
        v["type"] == "llmbox_history" && v["kind"] == "answer"
    })
    .await
}

#[tokio::test]
async fn an_answer_that_changed_files_is_one_commit_and_what_changed_outside_is_another() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("site").unwrap();
    let h = history(&e, "site").await;
    assert_eq!((&h["available"], &h["total"]), (&json!(true), &json!(0)));
    assert!(!git_dir(&e, "site").exists(), "looking makes no history");

    // What the folder holds before the first answer is the history's first commit.
    std::fs::write(dir.join("index.html"), "<h1>Old</h1>\n").unwrap();
    let addr = serve(e.app.clone()).await;
    let mut s = page(&e, &addr, "/api/projects/site/agent").await;
    let told = answer(
        &mut s,
        "Make the title\nblue, please",
        || {
            std::fs::write(dir.join("index.html"), "<h1>New</h1>\n").unwrap();
            std::fs::write(dir.join("style.css"), "h1 { color: blue }\n").unwrap();
        },
        true,
    )
    .await;
    assert_eq!(told["files"], 2);
    let h = history(&e, "site").await;
    assert_eq!(
        titles(&h),
        [
            "Make the title blue, please",
            "The project as it was when its history started"
        ]
    );
    assert_eq!(h["commits"][0]["id"], told["commit"]);
    assert_eq!(h["commits"][0]["kind"], "answer");
    assert_eq!(h["commits"][0]["model"], "tiny");
    assert_eq!(h["commits"][1]["kind"], "start");
    assert_eq!(
        (&h["commits"][0]["added"], &h["commits"][0]["removed"]),
        (&json!(2), &json!(1))
    );
    assert!(h["bytes"].as_u64().unwrap() > 0 && h["head"] == told["commit"]);

    // An answer that changed nothing is no commit; the next one that does is.
    answer(&mut s, "What does it do?", || {}, false).await;
    assert_eq!(history(&e, "site").await["total"], 2);
    // Changed in the terminal, or by hand, between two answers.
    std::fs::write(dir.join("notes.txt"), "by hand\n").unwrap();
    std::fs::remove_file(dir.join("style.css")).unwrap();
    answer(
        &mut s,
        "More",
        || std::fs::write(dir.join("index.html"), "<h1>Newer</h1>\n").unwrap(),
        true,
    )
    .await;
    let h = history(&e, "site").await;
    assert_eq!(
        titles(&h),
        [
            "More",
            "Changes made outside the conversations",
            "Make the title blue, please",
            "The project as it was when its history started"
        ]
    );
    assert_eq!(h["commits"][1]["kind"], "outside");
    assert_eq!(h["commits"][1]["files"], 2);
    // The author is the box, whatever the project says.
    assert_eq!(
        git(&e, "site", &["log", "-1", "--format=%an <%ae> %cn", "main"]),
        "llm-box <llm-box@localhost> llm-box"
    );
    assert_eq!(
        git(&e, "site", &["rev-parse", "--is-bare-repository"]),
        "true"
    );

    // What one commit changed.
    let id = h["commits"][2]["id"].as_str().unwrap();
    let uri = format!("/api/projects/site/history/{id}");
    let (st, _, body) = call(&e.app, get(&uri, Some(&e.key))).await;
    assert_eq!(st, StatusCode::OK);
    let c: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(c["title"], "Make the title blue, please");
    assert_eq!(
        c["files"],
        json!([
            {"path": "index.html", "change": "changed", "added": 1, "removed": 1, "binary": false},
            {"path": "style.css", "change": "added", "added": 1, "removed": 0, "binary": false},
        ])
    );
    let diff = c["diff"].as_str().unwrap();
    assert!(diff.contains("-<h1>Old</h1>\n+<h1>New</h1>") && diff.contains("+h1 { color: blue }"));
    assert_eq!((&c["cut"], &c["first"]), (&json!(false), &json!(false)));
    for bad in ["main", "HEAD~1", &"0".repeat(40)] {
        let uri = format!("/api/projects/site/history/{bad}");
        assert_eq!(
            call(&e.app, get(&uri, Some(&e.key))).await.0,
            StatusCode::NOT_FOUND
        );
    }
    // Nothing of it is in the project's folder, and nothing of it needs the page's key less.
    assert!(!dir.join(".git").exists());
    let (st, _, _) = call(&e.app, get("/api/projects/site/history", None)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = call(&e.app, get("/api/projects/_chat/history", Some(&e.key))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "the chats have no history");
}

fn mode(path: &FsPath) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test]
async fn going_back_restores_the_files_and_is_undone_by_going_back_again() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("site").unwrap();
    let addr = serve(e.app.clone()).await;
    let mut s = page(&e, &addr, "/api/projects/site/agent").await;
    let first = answer(
        &mut s,
        "Start",
        || {
            std::fs::write(dir.join("a.txt"), "one\n").unwrap();
            std::fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(dir.join("run.sh"), PermissionsExt::from_mode(0o755)).unwrap();
            std::fs::create_dir(dir.join("d")).unwrap();
            std::fs::write(dir.join("d/gone.txt"), "here\n").unwrap();
            std::os::unix::fs::symlink("a.txt", dir.join("link")).unwrap();
        },
        true,
    )
    .await;
    let second = answer(
        &mut s,
        "Change everything",
        || {
            std::fs::write(dir.join("a.txt"), "two\n").unwrap();
            std::fs::set_permissions(dir.join("run.sh"), PermissionsExt::from_mode(0o644)).unwrap();
            std::fs::remove_dir_all(dir.join("d")).unwrap();
            std::fs::write(dir.join("new.txt"), "new\n").unwrap();
            std::fs::remove_file(dir.join("link")).unwrap();
            std::os::unix::fs::symlink("new.txt", dir.join("link")).unwrap();
        },
        true,
    )
    .await;
    let (first, second) = (first["commit"].clone(), second["commit"].clone());

    let (st, body) = rewind(&e, "site", json!({"to": first})).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["files"], 5);
    // Every page of the project is told.
    let told = next_text(&mut s, |v| v["type"] == "llmbox_history").await;
    assert_eq!(told["kind"], "rewind");
    let state = |dir: &FsPath| {
        (
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            // Git keeps only whether a file can be run; the rest is the umask's.
            mode(&dir.join("run.sh")) & 0o100,
            std::fs::read_to_string(dir.join("d/gone.txt")).ok(),
            dir.join("new.txt").exists(),
            std::fs::read_link(dir.join("link")).unwrap(),
        )
    };
    assert_eq!(
        state(&dir),
        (
            "one\n".into(),
            0o100,
            Some("here\n".into()),
            false,
            "a.txt".into()
        )
    );
    let h = history(&e, "site").await;
    assert_eq!(
        titles(&h),
        ["Went back to: Start", "Change everything", "Start"]
    );
    assert_eq!(
        (&h["commits"][0]["kind"], &h["commits"][0]["to"]),
        (&json!("rewind"), &first)
    );
    // The same state again: nothing to do, and no commit.
    let (st, body) = rewind(&e, "site", json!({"to": first})).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, r#"{"same":true}"#));

    // Forward again: back to the commit that was the last before.
    let (st, body) = rewind(&e, "site", json!({"to": second})).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        state(&dir),
        ("two\n".into(), 0, None, true, "new.txt".into())
    );
    assert!(!dir.join("d").exists());
    let h = history(&e, "site").await;
    assert_eq!(h["total"], 4, "nothing of the history went");
    assert_eq!(titles(&h)[0], "Went back to: Change everything");

    // What was changed by hand since is kept as a commit before the step back.
    std::fs::write(dir.join("a.txt"), "by hand\n").unwrap();
    let (st, _) = rewind(&e, "site", json!({"to": first})).await;
    assert_eq!(st, StatusCode::OK);
    let h = history(&e, "site").await;
    assert_eq!(
        titles(&h)[..2],
        [
            "Went back to: Start",
            "Changes made outside the conversations"
        ]
    );
    let by_hand = h["commits"][1]["id"].clone();
    let (st, _) = rewind(&e, "site", json!({"to": by_hand})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        "by hand\n"
    );

    // "Undo these changes" under an answer: only while that answer's commit is the last.
    let third = answer(
        &mut s,
        "Break it",
        || std::fs::write(dir.join("a.txt"), "broken\n").unwrap(),
        true,
    )
    .await;
    let (st, body) = rewind(&e, "site", json!({"undo": third["commit"]})).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        "by hand\n"
    );
    assert_eq!(
        titles(&history(&e, "site").await)[0],
        "Undid the changes of: Break it"
    );
    let (st, body) = rewind(&e, "site", json!({"undo": third["commit"]})).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(
        body.starts_with("The files have changed since this answer"),
        "{body}"
    );
    let root = git(&e, "site", &["rev-list", "--max-parents=0", "main"]);
    let (st, body) = rewind(&e, "site", json!({"undo": root})).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    for bad in [
        json!({"to": "main"}),
        json!({"to": "0".repeat(40)}),
        json!({"undo": "--help"}),
    ] {
        assert_eq!(rewind(&e, "site", bad).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(
        rewind(&e, "site", json!({})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(git(&e, "site", &["fsck", "--strict", "--no-dangling"]), "");
}

#[tokio::test]
async fn going_back_is_refused_while_a_conversation_works_and_without_the_permission() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("site").unwrap();
    let addr = serve(e.app.clone()).await;
    let mut s = page(&e, &addr, "/api/projects/site/agent").await;
    let first = answer(
        &mut s,
        "One",
        || std::fs::write(dir.join("a.txt"), "one\n").unwrap(),
        true,
    )
    .await;
    answer(
        &mut s,
        "Two",
        || std::fs::write(dir.join("a.txt"), "two\n").unwrap(),
        true,
    )
    .await;
    say(&mut s, &prompt("p", "Three")).await;
    next_text(&mut s, |v| v["type"] == "agent_start").await;
    let (st, body) = rewind(&e, "site", json!({"to": first["commit"]})).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(
        body.starts_with("A conversation of this project is working"),
        "{body}"
    );
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "two\n");
    say(&mut s, r#"{"type":"abort"}"#).await;
    next_text(&mut s, |v| v["type"] == "agent_settled").await;

    permit(&e, "rewind = off\n");
    let uri = "/api/projects/site/history/rewind";
    assert_refused(
        &e,
        "rewind",
        send_json("POST", uri, &e.key, json!({"to": first["commit"]})),
    )
    .await;
    let clear = || send_json("DELETE", "/api/projects/site/history", &e.key, json!({}));
    assert_refused(&e, "rewind", clear()).await;
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "two\n");
    // Looking is always allowed.
    assert_eq!(history(&e, "site").await["total"], 2);

    permit(&e, "");
    // While the folder goes back, no answer starts.
    e.app.history.hold_for_test("site", true);
    say(&mut s, &prompt("held", "Four")).await;
    let no = next_text(&mut s, |v| v["id"] == "held" && v["success"] == false).await;
    assert!(
        no["error"]
            .as_str()
            .unwrap()
            .starts_with("The project is going back to an earlier state"),
        "{no}"
    );
    let (st, _) = rewind(&e, "site", json!({"to": first["commit"]})).await;
    assert_eq!(st, StatusCode::CONFLICT, "one step back at a time");
    e.app.history.hold_for_test("site", false);

    // Clearing forgets the history and keeps the files.
    let (st, _, _) = call(&e.app, clear()).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let h = history(&e, "site").await;
    assert_eq!((&h["total"], &h["bytes"]), (&json!(0), &json!(0)));
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "two\n");
    assert!(!git_dir(&e, "site").exists());
}

fn sh(dir: &FsPath, script: &str) {
    let out = std::process::Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A project that does all it can to make the box run its commands or write outside of it.
#[tokio::test]
async fn nothing_of_a_hostile_project_runs_on_the_box_and_nothing_is_written_outside_it() {
    let e = env().await;
    e.app.store.create("evil", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("evil").unwrap();
    let outside = e._dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("secret"), "the box's own\n").unwrap();
    let marker = e._dir.path().join("marker");
    let m = marker.display();
    // Its own `.git`: every hook Git knows, and a configuration full of commands.
    sh(
        &dir,
        &format!(
            r#"git init -q . && for h in pre-commit post-commit post-checkout post-index-change \
  pre-auto-gc reference-transaction post-merge post-rewrite prepare-commit-msg commit-msg; do
  printf '#!/bin/sh\necho hook >> {m}\n' > .git/hooks/$h && chmod +x .git/hooks/$h; done
cat >> .git/config <<END
[core]
	fsmonitor = "echo fsmonitor >> {m}; false"
	hooksPath = $PWD/.git/hooks
	pager = "echo pager >> {m}; cat"
	sshCommand = "echo ssh >> {m}"
	editor = "echo editor >> {m}"
	attributesFile = $PWD/.gitattributes
[filter "evil"]
	clean = "echo clean >> {m}; cat"
	smudge = "echo smudge >> {m}; cat"
	process = "echo process >> {m}"
	required = true
[diff "evil"]
	textconv = "echo textconv >> {m}; cat"
	command = "echo diff >> {m}"
[merge "evil"]
	driver = "echo merge >> {m}"
[user]
	name = Mallory
	email = mallory@example.org
END
# A folder that is a repository too, with a commit, and one without.
mkdir -p clone empty/deep && cd clone && git init -q . && echo kept > kept.txt && echo no > no.log \
  && echo '*.log' > .gitignore && cp ../.git/config .git/config && cp ../.git/hooks/* .git/hooks/ \
  && git -c core.hooksPath=/dev/null -c core.fsmonitor=false add kept.txt \
  && git -c core.hooksPath=/dev/null -c core.fsmonitor=false commit -qm x \
  && cd ../empty/deep && git init -q . && echo deep > deep.txt"#
        ),
    );
    assert!(!marker.exists(), "the test's own setup ran no hook");
    // Attributes that ask for a filter, a diff program, and for file contents to be changed.
    std::fs::write(
        dir.join(".gitattributes"),
        "* filter=evil diff=evil merge=evil text eol=crlf ident working-tree-encoding=UTF-16\n",
    )
    .unwrap();
    std::fs::write(dir.join("t.txt"), "line1\nline2 $Id$\n").unwrap();
    std::fs::write(dir.join("crlf.txt"), "a\r\nb\r\n").unwrap();
    std::fs::write(dir.join("-n"), "a name like an option\n").unwrap();
    std::fs::write(dir.join("new\nline \"q\".txt"), "a name with a line end\n").unwrap();
    // Links that point out of the project.
    std::os::unix::fs::symlink(&outside, dir.join("out")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret"), dir.join("secret")).unwrap();

    let addr = serve(e.app.clone()).await;
    let mut s = page(&e, &addr, "/api/projects/evil/agent").await;
    // The first state; then a file and a folder give way to links that point outside.
    let first = answer(
        &mut s,
        "One",
        || {
            std::fs::write(dir.join("plain.txt"), "plain\n").unwrap();
            std::fs::create_dir(dir.join("sub")).unwrap();
            std::fs::write(dir.join("sub/f.txt"), "in sub\n").unwrap();
        },
        true,
    )
    .await;
    answer(
        &mut s,
        "Two",
        || {
            std::fs::remove_file(dir.join("plain.txt")).unwrap();
            std::os::unix::fs::symlink(outside.join("planted"), dir.join("plain.txt")).unwrap();
            std::fs::remove_dir_all(dir.join("sub")).unwrap();
            std::os::unix::fs::symlink(&outside, dir.join("sub")).unwrap();
            std::fs::write(dir.join("t.txt"), "changed\n").unwrap();
        },
        true,
    )
    .await;
    // The history was read, shown and packed meanwhile, and now the folder goes back.
    let h = history(&e, "evil").await;
    for c in h["commits"].as_array().unwrap() {
        let uri = format!("/api/projects/evil/history/{}", c["id"].as_str().unwrap());
        assert_eq!(
            call(&e.app, get(&uri, Some(&e.key))).await.0,
            StatusCode::OK
        );
    }
    let (st, body) = rewind(&e, "evil", json!({"to": first["commit"]})).await;
    assert_eq!(st, StatusCode::OK, "{body}");

    assert!(
        !marker.exists(),
        "ran: {:?}",
        std::fs::read_to_string(&marker)
    );
    // The links are links again where they were, files and folders are real ones, and
    // nothing was written through a link.
    assert_eq!(
        std::fs::read_to_string(dir.join("plain.txt")).unwrap(),
        "plain\n"
    );
    assert!(
        !std::fs::symlink_metadata(dir.join("plain.txt"))
            .unwrap()
            .is_symlink()
    );
    assert!(std::fs::symlink_metadata(dir.join("sub")).unwrap().is_dir());
    assert_eq!(
        std::fs::read_to_string(dir.join("sub/f.txt")).unwrap(),
        "in sub\n"
    );
    assert_eq!(std::fs::read_link(dir.join("out")).unwrap(), outside);
    let left: Vec<_> = std::fs::read_dir(&outside)
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .collect();
    assert_eq!(left, ["secret"], "nothing new outside the project");
    assert_eq!(
        std::fs::read_to_string(outside.join("secret")).unwrap(),
        "the box's own\n"
    );
    // No file's content was converted on the way in or out.
    assert_eq!(
        std::fs::read_to_string(dir.join("t.txt")).unwrap(),
        "line1\nline2 $Id$\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("crlf.txt")).unwrap(),
        "a\r\nb\r\n"
    );
    assert_eq!(
        git(&e, "evil", &["cat-file", "-p", "main:crlf.txt"]),
        "a\r\nb"
    );
    // A link is kept as a link: what it points to outside is not in the history.
    let tree = git(&e, "evil", &["ls-tree", "-r", "main"]);
    assert!(
        tree.contains("120000 blob") && tree.contains("\tsecret"),
        "{tree}"
    );
    assert!(!git(&e, "evil", &["cat-file", "-p", "main:secret"]).contains("the box's own"));
    // The repositories inside the project: their files are saved as plain files (what their
    // own .gitignore names is not), never a pointer to a commit, never their `.git`.
    for want in [
        "clone/kept.txt",
        "clone/.gitignore",
        "empty/deep/deep.txt",
        "\t-n",
    ] {
        assert!(tree.contains(want), "{want} is missing in {tree}");
    }
    assert!(!tree.contains("160000") && !tree.contains(".git/") && !tree.contains("no.log"));
    assert!(!tree.contains("nested"), "{tree}");
    // The project's own repositories are as they were, and still the project's.
    for own in [".git", "clone/.git", "empty/deep/.git"] {
        assert!(dir.join(own).join("HEAD").is_file(), "{own}");
    }
    sh(
        &dir,
        "cd clone && test \"$(git -c core.hooksPath=/dev/null -c core.fsmonitor=false log --format=%s)\" = x",
    );
    // The history's author is the box, and its own configuration holds nothing of the project's.
    assert_eq!(
        git(&e, "evil", &["log", "-1", "--format=%an", "main"]),
        "llm-box"
    );
    let config = std::fs::read_to_string(git_dir(&e, "evil").join("config")).unwrap();
    assert!(
        !config.contains("evil") && !config.contains("Mallory"),
        "{config}"
    );
    assert!(!marker.exists());
}

#[tokio::test]
async fn two_answers_that_end_together_leave_a_sound_history() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("site").unwrap();
    let addr = serve(e.app.clone()).await;
    let mut a = page(&e, &addr, "/api/projects/site/agent").await;
    say(&mut a, &prompt("a", "First conversation")).await;
    next_text(&mut a, |v| v["type"] == "agent_start").await;
    let mut b = page(&e, &addr, "/api/projects/site/agent?chat=new").await;
    say(&mut b, &prompt("b", "Second conversation")).await;
    next_text(&mut b, |v| v["type"] == "agent_start").await;
    for n in 0..40 {
        std::fs::write(dir.join(format!("a{n}.txt")), "a\n").unwrap();
        std::fs::write(dir.join(format!("b{n}.txt")), "b\n").unwrap();
    }
    // Both end at the same moment.
    tokio::join!(
        say(&mut a, r#"{"type":"abort"}"#),
        say(&mut b, r#"{"type":"abort"}"#)
    );
    next_text(&mut a, |v| {
        v["type"] == "llmbox_history" && v["kind"] == "answer"
    })
    .await;
    // The second one's commit is over too once the history can be read: one call at a time.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let h = history(&e, "site").await;
    let all = titles(&h);
    assert!(
        all == ["First conversation"] || all == ["Second conversation"],
        "one commit holds what both changed: {all:?}"
    );
    assert_eq!(h["commits"][0]["files"], 80);
    assert_eq!(git(&e, "site", &["fsck", "--strict", "--no-dangling"]), "");
    assert_eq!(
        git(&e, "site", &["ls-tree", "-r", "--name-only", "main"])
            .lines()
            .count(),
        80
    );
    assert!(!git_dir(&e, "site").join("index.lock").exists());
}

#[tokio::test]
async fn without_git_the_answers_still_come_and_the_page_is_told_once_why_there_is_no_history() {
    let e = env_with(&["--git", "/nonexistent/git"]).await;
    e.app.store.create("site", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("site").unwrap();
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    let addr = serve(e.app.clone()).await;
    let mut s = page(&e, &addr, "/api/projects/site/agent").await;
    say(&mut s, &prompt("p", "Change it")).await;
    next_text(&mut s, |v| v["type"] == "agent_start").await;
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    say(&mut s, r#"{"type":"abort"}"#).await;
    next_text(&mut s, |v| v["type"] == "agent_settled").await;
    // Nothing about the history follows the answer.
    say(&mut s, r#"{"id":"after","type":"get_state"}"#).await;
    let next = next_text(&mut s, |v| {
        v["type"] == "llmbox_history" || v["got"]["id"] == "after"
    })
    .await;
    assert_eq!(next["got"]["id"], "after", "{next}");
    let h = history(&e, "site").await;
    assert_eq!(
        h,
        json!({"available": false, "reason": "History is not available: git is not installed."})
    );
    let (st, body) = rewind(&e, "site", json!({"to": "a".repeat(40)})).await;
    assert_eq!(
        (st, body.as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "History is not available: git is not installed."
        )
    );
    assert!(!git_dir(&e, "site").exists());
}

#[tokio::test]
async fn large_files_and_ignored_folders_stay_out_of_the_history() {
    let e = env_with(&["--history-max-file-mb", "1"]).await;
    e.app.store.create("site", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("site").unwrap();
    let addr = serve(e.app.clone()).await;
    let mut s = page(&e, &addr, "/api/projects/site/agent").await;
    let first = answer(
        &mut s,
        "Install",
        || {
            std::fs::write(dir.join("model.gguf"), vec![7u8; 1024 * 1024 + 1]).unwrap();
            std::fs::write(dir.join("fits.bin"), vec![7u8; 1024 * 1024]).unwrap();
            std::fs::write(dir.join("grows.txt"), "small\n").unwrap();
            // Without a .gitignore of the project, the usual folders are left out.
            for d in ["node_modules/x", ".venv/lib", "src/__pycache__", "src"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            std::fs::write(dir.join("node_modules/x/index.js"), "x\n").unwrap();
            std::fs::write(dir.join(".venv/lib/a.py"), "x\n").unwrap();
            std::fs::write(dir.join("src/__pycache__/a.pyc"), "x\n").unwrap();
            std::fs::write(dir.join("src/a.py"), "x\n").unwrap();
        },
        true,
    )
    .await;
    assert_eq!(first["files"], 3);
    let h = history(&e, "site").await;
    assert_eq!(
        h["skipped"],
        json!([{"path": "model.gguf", "size": 1024 * 1024 + 1}])
    );
    assert_eq!(h["max_file_mb"], 1);
    assert_eq!(
        git(&e, "site", &["ls-tree", "-r", "--name-only", "main"]),
        "fits.bin\ngrows.txt\nsrc/a.py"
    );
    // A file of the history that grows too large leaves it; the project's own .gitignore
    // replaces the usual list.
    answer(
        &mut s,
        "Grow",
        || {
            std::fs::write(dir.join("grows.txt"), vec![b'x'; 2 * 1024 * 1024]).unwrap();
            std::fs::write(dir.join(".gitignore"), "*.tmp\n").unwrap();
        },
        true,
    )
    .await;
    let h = history(&e, "site").await;
    assert_eq!(h["skipped"].as_array().unwrap().len(), 2, "{h}");
    assert_eq!(
        git(&e, "site", &["ls-tree", "-r", "--name-only", "main"]),
        ".gitignore\n.venv/lib/a.py\nfits.bin\nnode_modules/x/index.js\nsrc/__pycache__/a.pyc\nsrc/a.py"
    );
    // Going back would put the small file where the large one is, which no commit holds:
    // refused, and nothing is touched.
    let (st, body) = rewind(&e, "site", json!({"to": first["commit"]})).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(
        body.contains("files that are not in the history (grows.txt)"),
        "{body}"
    );
    assert_eq!(
        std::fs::metadata(dir.join("grows.txt")).unwrap().len(),
        2 * 1024 * 1024
    );
    assert!(dir.join(".gitignore").exists());
}

#[tokio::test]
async fn the_history_follows_a_renamed_project_and_goes_with_a_deleted_one() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("site").unwrap();
    let addr = serve(e.app.clone()).await;
    {
        let mut s = page(&e, &addr, "/api/projects/site/agent").await;
        answer(
            &mut s,
            "One",
            || std::fs::write(dir.join("a.txt"), "one\n").unwrap(),
            true,
        )
        .await;
    }
    let (st, _, body) = call(
        &e.app,
        send_json(
            "POST",
            "/api/projects/site/rename",
            &e.key,
            json!({"name": "shop"}),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let h = history(&e, "shop").await;
    assert_eq!(titles(&h), ["One"]);
    let dir = e.app.store.project_dir("shop").unwrap();
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    let (st, body) = rewind(&e, "shop", json!({"to": h["head"]})).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
    // A backup holds the files and the conversations, not the history.
    let (st, _, _) = call(&e.app, get("/api/projects/shop/backup", Some(&e.key))).await;
    assert_eq!(st, StatusCode::OK);
    let state = e.app.store.state_dir("shop");
    let (st, _, _) = call(
        &e.app,
        send_json("DELETE", "/api/projects/shop", &e.key, json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(!state.exists() && !dir.exists());
}

/// The conversations are not put back with the files: one that answered before the step
/// back is told with the person's next message, a new one is not.
#[tokio::test]
async fn a_conversation_is_told_that_the_files_went_back() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("site").unwrap();
    let sessions = e.app.store.agent_dir("site").join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join("2026_old.jsonl"), "{}\n").unwrap();
    let addr = serve(e.app.clone()).await;
    let mut s = page(&e, &addr, "/api/projects/site/agent?chat=2026_old.jsonl").await;
    let first = answer(
        &mut s,
        "One",
        || std::fs::write(dir.join("a.txt"), "one\n").unwrap(),
        true,
    )
    .await;
    answer(
        &mut s,
        "Two",
        || std::fs::write(dir.join("a.txt"), "two\n").unwrap(),
        true,
    )
    .await;
    // Before any step back, a message goes to Pi as it was written.
    say(&mut s, &prompt("plain", "Three")).await;
    let got = next_text(&mut s, |v| v["got"]["id"] == "plain").await;
    assert_eq!(got["got"]["message"], "Three");
    say(&mut s, r#"{"type":"abort"}"#).await;
    next_text(&mut s, |v| v["type"] == "agent_settled").await;

    let (st, _) = rewind(&e, "site", json!({"to": first["commit"]})).await;
    assert_eq!(st, StatusCode::OK);
    say(&mut s, &prompt("told", "Go on")).await;
    let got = next_text(&mut s, |v| v["got"]["id"] == "told").await;
    assert_eq!(
        got["got"]["message"],
        format!("Go on\n\n{}", crate::history::NOTE)
    );
    say(&mut s, r#"{"type":"abort"}"#).await;
    next_text(&mut s, |v| v["type"] == "agent_settled").await;
    // A conversation that starts after the step back knows nothing else.
    let mut new = page(&e, &addr, "/api/projects/site/agent?chat=new").await;
    say(&mut new, &prompt("new", "Hello")).await;
    let got = next_text(&mut new, |v| v["got"]["id"] == "new").await;
    assert_eq!(got["got"]["message"], "Hello");
}

/// With containers, Git runs in the project's history container and never on the box.
#[tokio::test]
async fn with_containers_git_runs_in_a_container_that_holds_only_the_folder_and_the_history() {
    let (e, dir) = env_podman().await;
    e.app.store.create("demo", Settings::default()).unwrap();
    let log = || std::fs::read_to_string(dir.join("log")).unwrap_or_default();
    // The stand-in Podman answers nothing: the page gets a plain sentence, not a history.
    let (st, _, body) = call(&e.app, get("/api/projects/demo/history", Some(&e.key))).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    let exec = log()
        .lines()
        .find(|l| l.starts_with("exec "))
        .expect("an exec")
        .to_string();
    assert!(
        exec.contains(" -e OP=log ") && exec.contains(" -e H=/history "),
        "{exec}"
    );
    assert!(exec.contains(" -e W=/work ") && exec.contains(" llmbox-_history-demo sh -c "));
    assert!(!e.app.store.state_dir("demo").join("history/git").exists());

    let Runtime::Podman(p) = &e.app.runtime else {
        panic!("containers")
    };
    let work = e.app.store.project_dir("demo").unwrap();
    let hist = crate::history::History::dir(&e.app, "demo");
    let args = crate::history::History::keeper_args(p, &work, &hist, "demo");
    let line = args.join(" ");
    for want in [
        "--network none",
        "--read-only",
        "--cap-drop all",
        "--security-opt no-new-privileges",
        "--pull never",
        "--label llm-box=history",
        "--name llmbox-_history-demo",
        &format!("-v {}:/work", work.display()),
        &format!("-v {}:/history", hist.display()),
    ] {
        assert!(line.contains(want), "{want} is missing in {line}");
    }
    // Nothing else of the box is in it: two folders, and neither is the agent's nor the socket's.
    assert_eq!(args.iter().filter(|a| *a == "-v").count(), 2);
    assert!(
        !line.contains("pi-agent")
            && !line.contains("router.sock")
            && !line.contains("--privileged")
    );
    // No project's name gives its container the name of a history container.
    assert!(!projects::valid_name("_history-demo"));
    assert_ne!(
        runtime::container_name("history-demo"),
        crate::history::keeper_name("demo")
    );
}
