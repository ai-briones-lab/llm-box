// SPDX-License-Identifier: GPL-3.0-or-later
//! A terminal in the project over a WebSocket: binary frames carry the bytes, text frames
//! carry `{"type":"resize","cols":N,"rows":N}`. The shell runs in tmux, so it survives a
//! closed page.

use std::{io::Read, io::Write, sync::Arc};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::Deserialize;
use tokio::sync::mpsc;

use crate::{
    App,
    accounts::{self, Person},
    permissions::Permission,
    runtime::Runtime,
};

#[derive(Deserialize)]
struct Resize {
    #[serde(rename = "type")]
    kind: String,
    cols: u16,
    rows: u16,
}

const GONE: &str =
    "\r\nThe terminal was switched off on this box (sudo llm-box permissions terminal on).\r\n";

pub fn shell_argv(runtime: &Runtime, project: &str) -> Vec<String> {
    match runtime {
        // A tmux server of its own per project, apart from the user's own tmux.
        Runtime::Local { .. } => [
            "tmux",
            "-L",
            &format!("llmbox-{project}"),
            "new-session",
            "-A",
            "-s",
            "main",
        ]
        .map(String::from)
        .to_vec(),
        Runtime::Podman(_) => ["tmux", "new-session", "-A", "-s", "main"]
            .map(String::from)
            .to_vec(),
    }
}

pub async fn serve(app: Arc<App>, who: Arc<Person>, project: String, socket: WebSocket) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    if let Err(e) = app.runtime.ensure_running(&app.store, &project).await {
        let _ = ws_tx
            .send(Message::Text(
                format!("\r\nCannot start the container: {e}\r\n").into(),
            ))
            .await;
        return;
    }
    let env = vec![("TERM".to_string(), "xterm-256color".to_string())];
    let spec = match app.runtime.exec(
        &app.store,
        &project,
        &shell_argv(&app.runtime, &project),
        &env,
        true,
    ) {
        Ok(s) => s,
        Err(e) => {
            let _ = ws_tx
                .send(Message::Text(format!("\r\n{e}\r\n").into()))
                .await;
            return;
        }
    };
    let pty = match native_pty_system().openpty(PtySize {
        rows: 24,
        cols: 80,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(p) => p,
        Err(e) => {
            let _ = ws_tx
                .send(Message::Text(format!("\r\nNo terminal: {e}\r\n").into()))
                .await;
            return;
        }
    };
    let mut cmd = CommandBuilder::new(&spec.program);
    cmd.args(&spec.args);
    for (k, v) in env.iter().chain(spec.env.iter()) {
        cmd.env(k, v);
    }
    if let Some(d) = &spec.cwd {
        cmd.cwd(d);
    }
    let mut child = match pty.slave.spawn_command(cmd) {
        Ok(c) => c,
        Err(e) => {
            let _ = ws_tx
                .send(Message::Text(
                    format!("\r\nCannot start the shell: {e}\r\n").into(),
                ))
                .await;
            return;
        }
    };
    drop(pty.slave);
    let master = pty.master;
    let mut reader = master.try_clone_reader().expect("pty reader");
    let mut writer = master.take_writer().expect("pty writer");

    // The pty is blocking: one thread reads it, one writes it.
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        while let Some(bytes) = in_rx.blocking_recv() {
            if writer
                .write_all(&bytes)
                .and_then(|_| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });

    // The permission can be taken away while a terminal is open: nothing is typed into it any
    // more, and it closes within two seconds. What runs in its tmux session goes on.
    let mut allowed = tokio::time::interval(std::time::Duration::from_secs(2));
    loop {
        if !app
            .permissions
            .read()
            .allows_to(Permission::Terminal, who.admin)
            || !accounts::still(&app, &who, Some(&project))
        {
            let _ = ws_tx.send(Message::Text(GONE.into())).await;
            break;
        }
        tokio::select! {
            _ = allowed.tick() => {}
            out = out_rx.recv() => match out {
                Some(bytes) => if ws_tx.send(Message::Binary(bytes.into())).await.is_err() { break },
                None => break,
            },
            msg = ws_rx.next() => match msg {
                Some(Ok(Message::Binary(b))) => if in_tx.send(b.to_vec()).await.is_err() { break },
                Some(Ok(Message::Text(t))) => {
                    if let Ok(r) = serde_json::from_str::<Resize>(&t) {
                        if r.kind == "resize" && r.cols > 0 && r.rows > 0 {
                            let _ = master.resize(PtySize { rows: r.rows, cols: r.cols, pixel_width: 0, pixel_height: 0 });
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
    // Ends the tmux client only: the session and what runs in it go on.
    let _ = child.kill();
    tokio::task::spawn_blocking(move || child.wait());
    let _ = ws_tx.close().await;
}
