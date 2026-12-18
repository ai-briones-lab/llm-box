// SPDX-License-Identifier: GPL-3.0-or-later
//! Where a project's agent and terminal run: in its Podman container, or (for development and
//! tests, where there is no Podman) directly in the project folder.

use std::{io, path::PathBuf};

use tokio::process::Command;

use crate::projects::{Settings, Store};

/// The router's address seen from inside a container: the container's own relay to the
/// server's Unix socket.
pub const ROUTER_IN_CONTAINER: &str = "http://127.0.0.1:9931";
pub const AGENT_DIR_IN_CONTAINER: &str = "/root/.pi/agent";
pub const WORK_DIR_IN_CONTAINER: &str = "/work";

#[derive(Clone, Debug)]
pub enum Runtime {
    Local { router: String },
    Podman(Podman),
}

#[derive(Clone, Debug)]
pub struct Podman {
    pub program: String,
    pub image: String,
    /// Holds `router.sock`, mounted read-only in every container at /run/llm-box.
    pub socket_dir: PathBuf,
}

/// A command to run for a project, before choosing pipes or a terminal.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
}

impl Spec {
    pub fn command(&self) -> Command {
        let mut c = Command::new(&self.program);
        c.args(&self.args);
        for (k, v) in &self.env {
            c.env(k, v);
        }
        if let Some(d) = &self.cwd {
            c.current_dir(d);
        }
        c
    }
}

pub fn container_name(project: &str) -> String {
    format!("llmbox-{project}")
}

impl Podman {
    /// `podman run` arguments for a project's container.
    pub fn run_args(
        &self,
        store: &Store,
        project: &str,
        settings: Settings,
    ) -> io::Result<Vec<String>> {
        let work = store.project_dir(project)?;
        let agent = store.agent_dir(project);
        let network = if settings.internet { "pasta" } else { "none" };
        let mut a: Vec<String> = vec!["run".into(), "-d".into()];
        a.extend(["--name".into(), container_name(project)]);
        a.extend(["--hostname".into(), project.to_string()]);
        a.extend(["--network".into(), network.into()]);
        a.extend(["--label".into(), "llm-box=agent".into()]);
        a.extend([
            "-v".into(),
            format!("{}:{WORK_DIR_IN_CONTAINER}:Z", work.display()),
        ]);
        a.extend([
            "-v".into(),
            format!("{}:{AGENT_DIR_IN_CONTAINER}:Z", agent.display()),
        ]);
        a.extend([
            "-v".into(),
            format!("{}:/run/llm-box:ro", self.socket_dir.display()),
        ]);
        a.extend([
            "-w".into(),
            WORK_DIR_IN_CONTAINER.into(),
            self.image.clone(),
        ]);
        // The container's main process is the relay that gives Pi the router on 127.0.0.1:9931.
        a.extend(
            [
                "socat",
                "TCP-LISTEN:9931,bind=127.0.0.1,fork,reuseaddr",
                "UNIX-CONNECT:/run/llm-box/router.sock",
            ]
            .map(String::from),
        );
        Ok(a)
    }

    async fn podman(&self, args: &[&str]) -> io::Result<std::process::Output> {
        Command::new(&self.program)
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
    }

    async fn checked(&self, args: &[String]) -> io::Result<()> {
        let out = Command::new(&self.program).args(args).output().await?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "podman {} failed: {}",
                args.first().map(String::as_str).unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }
}

impl Runtime {
    pub fn router_for_agent(&self) -> String {
        match self {
            Runtime::Local { router } => router.clone(),
            Runtime::Podman(_) => ROUTER_IN_CONTAINER.into(),
        }
    }

    pub async fn is_running(&self, project: &str) -> bool {
        match self {
            Runtime::Local { .. } => true,
            Runtime::Podman(p) => p
                .podman(&[
                    "container",
                    "inspect",
                    "-f",
                    "{{.State.Running}}",
                    &container_name(project),
                ])
                .await
                .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
                .unwrap_or(false),
        }
    }

    /// Starts the project's container if needed (creating it the first time).
    pub async fn ensure_running(&self, store: &Store, project: &str) -> io::Result<()> {
        let Runtime::Podman(p) = self else {
            return Ok(());
        };
        if self.is_running(project).await {
            return Ok(());
        }
        let name = container_name(project);
        let exists = p
            .podman(&["container", "exists", &name])
            .await?
            .status
            .success();
        if exists {
            p.checked(&["start".into(), name]).await
        } else {
            std::fs::create_dir_all(store.agent_dir(project))?;
            p.checked(&p.run_args(store, project, store.settings(project))?)
                .await
        }
    }

    pub async fn stop(&self, project: &str) -> io::Result<()> {
        let Runtime::Podman(p) = self else {
            return Ok(());
        };
        let out = p
            .podman(&["stop", "-t", "3", &container_name(project)])
            .await?;
        if out.status.success()
            || !p
                .podman(&["container", "exists", &container_name(project)])
                .await?
                .status
                .success()
        {
            Ok(())
        } else {
            Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ))
        }
    }

    /// Removes the container so the next start creates it with new settings. What the agent
    /// installed outside /work is lost; the project folder stays.
    pub async fn recreate_on_next_start(&self, project: &str) -> io::Result<()> {
        let Runtime::Podman(p) = self else {
            return Ok(());
        };
        p.podman(&["rm", "-f", "-t", "3", &container_name(project)])
            .await
            .map(|_| ())
    }

    /// Deletes a folder the containers wrote in. Files a container's other users made belong
    /// to the user's subordinate ids: only `podman unshare` (root of that id range) removes them.
    pub async fn remove_tree(&self, path: &std::path::Path) -> io::Result<()> {
        if !path.exists() {
            return Ok(());
        }
        match self {
            Runtime::Local { .. } => std::fs::remove_dir_all(path),
            Runtime::Podman(p) => {
                p.checked(&[
                    "unshare".into(),
                    "rm".into(),
                    "-rf".into(),
                    "--".into(),
                    path.display().to_string(),
                ])
                .await
            }
        }
    }

    pub fn agent_dir(&self, store: &Store, project: &str) -> String {
        match self {
            Runtime::Local { .. } => store.agent_dir(project).display().to_string(),
            Runtime::Podman(_) => AGENT_DIR_IN_CONTAINER.into(),
        }
    }

    /// The project's folder as Pi sees it, which Pi records in each session file.
    pub fn work_dir(&self, store: &Store, project: &str) -> io::Result<String> {
        match self {
            Runtime::Local { .. } => Ok(store.project_dir(project)?.display().to_string()),
            Runtime::Podman(_) => Ok(WORK_DIR_IN_CONTAINER.into()),
        }
    }

    /// A command run in the project: in its container, or in its folder.
    pub fn exec(
        &self,
        store: &Store,
        project: &str,
        argv: &[String],
        env: &[(String, String)],
        tty: bool,
    ) -> io::Result<Spec> {
        match self {
            Runtime::Local { .. } => Ok(Spec {
                program: argv[0].clone(),
                args: argv[1..].to_vec(),
                env: env.to_vec(),
                cwd: Some(store.project_dir(project)?),
            }),
            Runtime::Podman(p) => {
                let mut args: Vec<String> = vec!["exec".into(), "-i".into()];
                if tty {
                    args.push("-t".into());
                }
                for (k, v) in env {
                    args.extend(["-e".into(), format!("{k}={v}")]);
                }
                args.extend([
                    "-w".into(),
                    WORK_DIR_IN_CONTAINER.into(),
                    container_name(project),
                ]);
                args.extend(argv.iter().cloned());
                Ok(Spec {
                    program: p.program.clone(),
                    args,
                    env: vec![],
                    cwd: None,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Store, Podman) {
        let t = tempfile::tempdir().unwrap();
        let store = Store {
            root: t.path().join("p"),
            state: t.path().join("s"),
        };
        std::fs::create_dir_all(&store.root).unwrap();
        store.create("demo", Settings::default()).unwrap();
        let podman = Podman {
            program: "podman".into(),
            image: "llm-box-agent".into(),
            socket_dir: t.path().join("run"),
        };
        (t, store, podman)
    }

    fn after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].as_str())
            .collect()
    }

    #[test]
    fn container_without_internet_has_no_network() {
        let (_t, store, podman) = setup();
        let args = podman
            .run_args(&store, "demo", Settings { internet: false })
            .unwrap();
        assert_eq!(after(&args, "--network"), vec!["none"]);
        assert_eq!(after(&args, "--name"), vec!["llmbox-demo"]);
        let mounts = after(&args, "-v");
        assert!(mounts[0].ends_with("/p/demo:/work:Z"), "{mounts:?}");
        assert!(mounts[1].ends_with("/s/projects/demo/pi-agent:/root/.pi/agent:Z"));
        assert!(mounts[2].ends_with("/run:/run/llm-box:ro"));
        assert!(
            args.iter()
                .any(|a| a == "UNIX-CONNECT:/run/llm-box/router.sock")
        );
        assert!(!args.iter().any(|a| a == "--privileged"));
    }

    #[test]
    fn container_with_internet_uses_pasta() {
        let (_t, store, podman) = setup();
        let args = podman
            .run_args(&store, "demo", Settings { internet: true })
            .unwrap();
        assert_eq!(after(&args, "--network"), vec!["pasta"]);
    }

    #[test]
    fn unknown_project_has_no_container() {
        let (_t, store, podman) = setup();
        assert!(
            podman
                .run_args(&store, "other", Settings::default())
                .is_err()
        );
    }

    #[test]
    fn exec_goes_through_podman_with_a_terminal_when_asked() {
        let (_t, store, podman) = setup();
        let rt = Runtime::Podman(podman);
        let argv = vec!["bash".to_string()];
        let spec = rt
            .exec(
                &store,
                "demo",
                &argv,
                &[("TERM".into(), "xterm".into())],
                true,
            )
            .unwrap();
        assert_eq!(spec.program, "podman");
        assert_eq!(
            spec.args,
            [
                "exec",
                "-i",
                "-t",
                "-e",
                "TERM=xterm",
                "-w",
                "/work",
                "llmbox-demo",
                "bash"
            ]
        );
        let local = Runtime::Local {
            router: "http://r".into(),
        };
        let spec = local.exec(&store, "demo", &argv, &[], false).unwrap();
        assert_eq!(spec.program, "bash");
        assert!(spec.cwd.unwrap().ends_with("p/demo"));
    }

    #[tokio::test]
    async fn folders_are_removed_through_podman_unshare() {
        let (t, store, mut podman) = setup();
        let log = t.path().join("log");
        let fake = t.path().join("podman.sh");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\necho \"$*\" >> {}\n", log.display()),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        podman.program = fake.display().to_string();
        let dir = store.project_dir("demo").unwrap();
        Runtime::Podman(podman.clone())
            .remove_tree(&dir)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().trim(),
            format!("unshare rm -rf -- {}", dir.display())
        );
        Runtime::Podman(podman)
            .remove_tree(&t.path().join("gone"))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().lines().count(),
            1,
            "nothing to remove: podman not called"
        );
    }
}
