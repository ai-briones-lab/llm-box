// SPDX-License-Identifier: GPL-3.0-or-later
//! Where a project's agent and terminal run: in its Podman container, or (for development and
//! tests, where there is no Podman) directly in the project folder.

use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use tokio::process::Command;

use crate::{
    addresses,
    limits::{Limits, Machine, Resolved},
    permissions::{Permission, Permissions},
    projects::{Settings, Store},
};

/// The router's address seen from inside a container: the container's own relay to the
/// server's Unix socket.
pub const ROUTER_IN_CONTAINER: &str = "http://127.0.0.1:9931";
pub const AGENT_DIR_IN_CONTAINER: &str = "/root/.pi/agent";
pub const WORK_DIR_IN_CONTAINER: &str = "/work";
/// The label that holds the limits a container was created with (`Limits::label`).
pub const LIMITS_LABEL: &str = "llm-box.limits";
/// On a container Podman refused to create with its limits, and that runs without them.
pub const REFUSED_LABEL: &str = "llm-box.limits-refused";
const CONTAINER_PREFIX: &str = "llmbox-";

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
    /// What the limits of the containers are sized from.
    pub machine: Machine,
    /// /sys/fs/cgroup: where the controllers handed to this user's systemd are read.
    pub cgroup_root: PathBuf,
    pub notes: Arc<Notes>,
    /// `nsenter` and `nft`: with them the server loads a project's network rules in the network
    /// namespace of its container, from outside (see `Podman::secure`).
    pub nsenter: String,
    pub nft: String,
    /// Whether projects may reach their local addresses now (`Permission::Addresses`).
    pub permissions: Arc<Permissions>,
}

/// What the server has to say once, shared by every copy of the runtime.
#[derive(Debug, Default)]
pub struct Notes {
    /// Projects whose container was made anew because its limits changed, and what to tell
    /// the person at the agent's next start.
    remade: Mutex<HashMap<String, String>>,
    /// The controllers last reported missing, so the log says it once and not at each start.
    missing: Mutex<Option<String>>,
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
    format!("{CONTAINER_PREFIX}{project}")
}

impl Podman {
    /// `podman run` arguments for a project's container. `limits` are written on it as a label,
    /// and enforced unless `enforce` is off (the second try, when Podman refused them).
    pub fn run_args(
        &self,
        store: &Store,
        project: &str,
        settings: &Settings,
        limits: &Limits,
        enforce: bool,
    ) -> io::Result<Vec<String>> {
        let work = store.project_dir(project)?;
        let agent = store.agent_dir(project);
        // A network (pasta) for the Internet or for the project's local addresses; what it
        // reaches through it is decided by the rules `secure` loads after the start.
        let network = if settings.has_network() {
            "pasta"
        } else {
            "none"
        };
        let mut a: Vec<String> = vec!["run".into(), "-d".into()];
        a.extend(["--name".into(), container_name(project)]);
        a.extend(["--hostname".into(), project.to_string()]);
        a.extend(["--network".into(), network.into()]);
        a.extend(["--label".into(), "llm-box=agent".into()]);
        a.extend([
            "--label".into(),
            format!("{LIMITS_LABEL}={}", limits.label()),
        ]);
        if enforce {
            a.extend(limits.run_args());
        } else {
            a.extend(["--label".into(), format!("{REFUSED_LABEL}=yes")]);
        }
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

    /// Whether the project's container runs, and where its cgroup is as Podman tells it
    /// (`/user.slice/.../libpod-ID.scope/container` under /sys/fs/cgroup); none when Podman
    /// made it without one.
    pub async fn where_it_runs(&self, project: &str) -> (bool, Option<PathBuf>) {
        let out = self
            .podman(&[
                "container",
                "inspect",
                "-f",
                "{{.State.Running}} {{.State.CgroupPath}}",
                &container_name(project),
            ])
            .await;
        let Ok(out) = out else { return (false, None) };
        if !out.status.success() {
            return (false, None);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut words = text.split_whitespace();
        let running = words.next() == Some("true");
        let cgroup = words
            .next()
            .map(|p| p.trim_start_matches('/'))
            .filter(|p| !p.is_empty() && !p.split('/').any(|part| part == ".."))
            .map(|p| self.cgroup_root.join(p));
        (running, cgroup)
    }

    /// The cgroup controllers that can limit this user's containers: a limit whose controller
    /// is missing would make `podman run` fail. Rootless Podman has the user's own systemd
    /// make each container's cgroup, so what counts is what that systemd was handed; `podman
    /// info` looks at the cgroup of the server instead (its system service), and is asked only
    /// where there is no user manager. None when neither says.
    async fn controllers(&self) -> Option<Vec<String>> {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata("/proc/self").ok()?.uid();
        if let Some(c) = crate::limits::user_manager_controllers(&self.cgroup_root, uid) {
            return Some(c);
        }
        let out = self
            .podman(&["info", "--format", "{{json .Host.CgroupControllers}}"])
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        serde_json::from_slice::<Option<Vec<String>>>(&out.stdout)
            .ok()
            .map(Option::unwrap_or_default)
    }

    /// The limits a container of this project gets on this machine now: the project's or the
    /// machine's, less those Podman cannot enforce here (said once in the log). None when
    /// Podman does not say what it can enforce.
    async fn enforced(&self, settings: &Settings) -> Option<Limits> {
        let controllers = self.controllers().await?;
        let limits = self
            .machine
            .resolve(&settings.limits)
            .enforced_with(&controllers);
        let missing = [
            (limits.memory_mb.is_none(), "memory"),
            (limits.cpus.is_none(), "cpu"),
            (limits.pids.is_none(), "pids"),
        ]
        .iter()
        .filter(|(absent, _)| *absent)
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join(", ");
        let mut said = self.notes.missing.lock().unwrap();
        if said.as_deref() != Some(missing.as_str()) {
            if !missing.is_empty() {
                eprintln!(
                    "llm-box-web: no cgroup controller for {missing} is delegated to this user: the projects' containers run without that limit (sudo ./web.sh sets the delegation up)"
                );
            } else if said.is_some() {
                eprintln!("llm-box-web: memory, cpu and pids can be limited again");
            }
            *said = Some(missing);
        }
        Some(limits)
    }

    /// The limits written on an existing container; empty on one from before there were any.
    async fn limits_label(&self, name: &str) -> Option<String> {
        let format = format!("{{{{index .Config.Labels \"{LIMITS_LABEL}\"}}}}");
        let out = self
            .podman(&["container", "inspect", "-f", &format, name])
            .await
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Removes the project's container when it was created with other limits than it gets
    /// now, and keeps a note for the person: what was installed in it is lost. The next start
    /// creates it. Left alone when Podman does not answer: better old limits than a lost container.
    async fn remove_if_limits_changed(&self, store: &Store, project: &str) -> bool {
        let name = container_name(project);
        let (Some(now), Some(had)) = (
            self.enforced(&store.settings(project)).await,
            self.limits_label(&name).await,
        ) else {
            return false;
        };
        if had == now.label() {
            return false;
        }
        if let Err(e) = self
            .checked(&["rm", "-f", "-t", "3", &name].map(String::from))
            .await
        {
            eprintln!("[{project}] {e}");
            return false;
        }
        let what = match (had.is_empty(), now.is_empty()) {
            (_, true) => "without limits".to_string(),
            (true, false) => format!("now with limits ({})", now.describe()),
            (false, false) => format!("with new limits ({})", now.describe()),
        };
        eprintln!("[{project}] container removed, to be created again {what}: it had '{had}'");
        self.notes.remade.lock().unwrap().insert(
            project.to_string(),
            format!(
                "The container of this project was made anew, {what}. What was installed in it outside the project folder is gone; the project's files and conversations are kept."
            ),
        );
        true
    }

    /// Creates and starts the project's container, with its limits. If Podman refuses them
    /// (a kernel or a Podman that differs from what this was tried on), the container is
    /// created without: a project that does not start is worse than one without limits.
    async fn create(&self, store: &Store, project: &str) -> io::Result<()> {
        let settings = store.settings(project);
        let limits = match self.enforced(&settings).await {
            Some(l) => l,
            None => self
                .machine
                .resolve(&settings.limits)
                .enforced_with(&["memory", "cpu", "pids"].map(String::from)),
        };
        std::fs::create_dir_all(store.agent_dir(project))?;
        let first = self
            .checked(&self.run_args(store, project, &settings, &limits, true)?)
            .await;
        let Err(e) = first else { return Ok(()) };
        if limits.is_empty() {
            return Err(e);
        }
        eprintln!(
            "[{project}] {e}; creating the container again without its limits ({})",
            limits.label()
        );
        let _ = self
            .podman(&["rm", "-f", "-t", "3", &container_name(project)])
            .await;
        self.checked(&self.run_args(store, project, &settings, &limits, false)?)
            .await
    }

    /// The process id of a running container and its network mode (`none` or `pasta`).
    async fn pid_and_network(&self, name: &str) -> io::Result<(u32, String)> {
        let out = self
            .podman(&[
                "container",
                "inspect",
                "-f",
                "{{.State.Pid}} {{.HostConfig.NetworkMode}}",
                name,
            ])
            .await?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut words = text.split_whitespace();
        let pid = words.next().and_then(|p| p.parse::<u32>().ok());
        match (out.status.success(), pid, words.next()) {
            (true, Some(pid), Some(mode)) if pid > 0 => Ok((pid, mode.to_string())),
            _ => Err(io::Error::other(format!(
                "podman does not say where the container runs: {} {}",
                text.trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    }

    /// Loads the rules of `addresses::rules` in the network namespace of the project's running
    /// container: `nsenter -U -n -t PID nft -f -`, as the owner of the container's user
    /// namespace, without root. Nothing to load in a container without network.
    async fn load_rules(&self, project: &str, settings: &Settings) -> io::Result<()> {
        use tokio::io::AsyncWriteExt;
        let name = container_name(project);
        let (pid, mode) = self.pid_and_network(&name).await?;
        if mode == "none" {
            return Ok(());
        }
        let entries: &[String] = if self.permissions.allows(Permission::Addresses) {
            &settings.addresses
        } else {
            &[]
        };
        let rules = addresses::rules(entries, settings.internet).map_err(io::Error::other)?;
        let mut child = Command::new(&self.nsenter)
            .args(["-U", "-n", "-t", &pid.to_string(), &self.nft, "-f", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", self.nsenter)))?;
        let mut stdin = child.stdin.take().expect("piped");
        let fed = async {
            stdin.write_all(rules.as_bytes()).await?;
            drop(stdin);
            child.wait_with_output().await
        };
        let out = tokio::time::timeout(std::time::Duration::from_secs(20), fed)
            .await
            .map_err(|_| io::Error::other("nft did not answer in 20 seconds"))??;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "{} ({}): {}",
                self.nft,
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        // The rules went where the process `pid` was: it must still be this container.
        match self.pid_and_network(&name).await {
            Ok((now, _)) if now == pid => Ok(()),
            _ => Err(io::Error::other("the container went away meanwhile")),
        }
    }

    /// Puts the project's running container behind its network rules, at each start and when
    /// its addresses change (the rules are gone when a container stops; loading replaces them
    /// in one step). A container whose rules cannot be loaded is stopped: it must not run
    /// with a network and without them.
    pub async fn secure(&self, store: &Store, project: &str) -> io::Result<()> {
        let Err(e) = self.load_rules(project, &store.settings(project)).await else {
            return Ok(());
        };
        let name = container_name(project);
        let stopped = match self.podman(&["stop", "-t", "3", &name]).await {
            Ok(o) if o.status.success() => "its container was stopped".to_string(),
            Ok(o) => format!(
                "and its container could not be stopped ({})",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            Err(e) => format!("and its container could not be stopped ({e})"),
        };
        eprintln!("[{project}] network rules not loaded: {e}; {stopped}");
        Err(io::Error::other(format!(
            "The network rules of this project could not be loaded, so {stopped}: {e}"
        )))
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

    /// Starts the project's container if needed, creating it the first time, and again when
    /// it was created with other limits than the project has now. A running container is left
    /// as it is: someone may be working in it. Then its network rules are loaded, in a
    /// running one too (one started before the server, or by hand, has none): nothing is run
    /// in a container before this returns.
    pub async fn ensure_running(&self, store: &Store, project: &str) -> io::Result<()> {
        let Runtime::Podman(p) = self else {
            return Ok(());
        };
        if !self.is_running(project).await {
            let name = container_name(project);
            let exists = p
                .podman(&["container", "exists", &name])
                .await?
                .status
                .success();
            if exists && !p.remove_if_limits_changed(store, project).await {
                p.checked(&["start".into(), name]).await?
            } else {
                p.create(store, project).await?
            }
        }
        p.secure(store, project).await
    }

    /// Loads the project's network rules again when its container runs: its addresses changed.
    pub async fn reload_rules(&self, store: &Store, project: &str) -> io::Result<()> {
        match self {
            Runtime::Podman(p) if self.is_running(project).await => p.secure(store, project).await,
            _ => Ok(()),
        }
    }

    /// When the server starts: every running container gets the rules of this version (one
    /// from before there were rules has none), and is stopped when they do not load.
    pub async fn secure_running_containers(&self, store: &Store) {
        let Runtime::Podman(p) = self else {
            return;
        };
        let out = p
            .podman(&[
                "ps",
                "--filter",
                "label=llm-box=agent",
                "--format",
                "{{.Names}}",
            ])
            .await;
        let Ok(out) = out else { return };
        for name in String::from_utf8_lossy(&out.stdout).lines() {
            let Some(project) = name.trim().strip_prefix(CONTAINER_PREFIX) else {
                continue;
            };
            if store.project_dir(project).is_ok() {
                let _ = p.secure(store, project).await;
            }
        }
    }

    /// When the server starts, nobody is at work in a container yet (agents and terminals
    /// are the server's own children): the moment to remove every container created with
    /// other limits than its project has now, running or not. Each is created again at its
    /// project's next start.
    pub async fn remove_containers_with_other_limits(&self, store: &Store) {
        let Runtime::Podman(p) = self else {
            return;
        };
        let out = p
            .podman(&[
                "ps",
                "-a",
                "--filter",
                "label=llm-box=agent",
                "--format",
                "{{.Names}}",
            ])
            .await;
        let names = match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            Ok(o) => {
                let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
                eprintln!("llm-box-web: the containers' limits were not checked: {e}");
                return;
            }
            Err(e) => {
                eprintln!("llm-box-web: the containers' limits were not checked: {e}");
                return;
            }
        };
        for name in names.lines() {
            let Some(project) = name.trim().strip_prefix(CONTAINER_PREFIX) else {
                continue;
            };
            if store.project_dir(project).is_ok() {
                p.remove_if_limits_changed(store, project).await;
            }
        }
    }

    /// Whether the project's container is running, and whether it is one Podman refused to
    /// create with its limits (it runs without any, see `Podman::create`).
    pub async fn state(&self, project: &str) -> (bool, bool) {
        let Runtime::Podman(p) = self else {
            return (true, false);
        };
        let format =
            format!("{{{{.State.Running}}}} {{{{index .Config.Labels \"{REFUSED_LABEL}\"}}}}");
        let out = p
            .podman(&[
                "container",
                "inspect",
                "-f",
                &format,
                &container_name(project),
            ])
            .await;
        let Ok(out) = out else { return (false, false) };
        if !out.status.success() {
            return (false, false);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut words = text.split_whitespace();
        (words.next() == Some("true"), words.next() == Some("yes"))
    }

    /// Those of the project's limits that Podman can enforce on this machine (each needs its
    /// cgroup controller); all of them when Podman does not say, as `Podman::create` then
    /// tries them all. None without containers.
    pub async fn enforceable(&self, settings: &Settings) -> Option<Limits> {
        let Runtime::Podman(p) = self else {
            return None;
        };
        Some(match p.enforced(settings).await {
            Some(l) => l,
            None => p
                .machine
                .resolve(&settings.limits)
                .enforced_with(&["memory", "cpu", "pids"].map(String::from)),
        })
    }

    /// What to tell the person once when the project's container was made anew for its limits.
    pub fn remade_note(&self, project: &str) -> Option<String> {
        let Runtime::Podman(p) = self else {
            return None;
        };
        p.notes.remade.lock().unwrap().remove(project)
    }

    /// The limits of a project's container; none without containers.
    pub fn limits(&self, settings: &Settings) -> Option<Resolved> {
        match self {
            Runtime::Local { .. } => None,
            Runtime::Podman(p) => Some(p.machine.resolve(&settings.limits)),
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
        // Asked for by the person (a setting changed, a new name): nothing more to tell them.
        p.notes.remade.lock().unwrap().remove(project);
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

    /// A command that reads or writes a folder the containers wrote in, for the same reason
    /// run by `podman unshare`: there it is root over the user's own id and its subordinate
    /// ids, and nothing more.
    pub fn as_owner(&self, program: &str, args: &[String]) -> Command {
        match self {
            Runtime::Local { .. } => {
                let mut c = Command::new(program);
                c.args(args);
                c
            }
            Runtime::Podman(p) => {
                let mut c = Command::new(&p.program);
                c.arg("unshare").arg(program).args(args);
                c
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
            machine: Machine {
                memory_mb: 15921,
                cpus: 16,
            },
            // No user manager there: the stand-in Podman is asked.
            cgroup_root: t.path().join("cgroup"),
            notes: Default::default(),
            nsenter: "nsenter".into(),
            nft: "nft".into(),
            permissions: Arc::new(Permissions::new(t.path().join("permissions"))),
        };
        (t, store, podman)
    }

    /// Writes a script to run. Another process writes it: were the file open for writing in
    /// this one, a test that starts a program at that moment would hand the open file to it,
    /// and running the script would fail meanwhile ("Text file busy").
    fn write_script(path: &std::path::Path, text: String) {
        use std::io::Write;
        let mut sh = std::process::Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        sh.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        assert!(sh.wait().unwrap().success());
    }

    /// What the machine of `setup` gives a project by default, every controller delegated.
    fn limits() -> Limits {
        Limits {
            memory_mb: Some(4096),
            cpus: Some(8),
            pids: Some(512),
        }
    }

    /// A stand-in Podman: writes each call in `log`, answers `info` with the controllers in
    /// the file `controllers` (fails without it), `inspect -f {{index .Config.Labels ...}}`
    /// with the file `label`, `ps` with `llmbox-demo`, says the container exists when `label`
    /// does and is running when the file `running` does, and refuses `run` with `--memory`
    /// when the file `refuse` exists.
    fn fake_podman(t: &tempfile::TempDir, podman: &mut Podman) -> PathBuf {
        let d = t.path().display();
        let fake = t.path().join("podman.sh");
        write_script(
            &fake,
            format!(
                r#"#!/bin/sh
echo "$*" >> {d}/log
case "$1 $2" in
  info*) cat {d}/controllers 2>/dev/null || exit 1 ;;
  "container exists") [ -e {d}/label ] ;;
  "container inspect") case "$4" in *State.Pid*) n=none; case "$(cat {d}/runargs 2>/dev/null)" in *"--network pasta"*) n=pasta ;; esac; echo "4242 $n" ;; *Running*) r=false; [ ! -e {d}/running ] || r=true; f=; [ ! -e {d}/refused ] || f=yes; echo "$r $f" ;; *) cat {d}/label ;; esac ;;
  ps*) echo llmbox-demo; echo llmbox-gone; echo other ;;
  rm*) rm -f {d}/label {d}/running {d}/refused {d}/runargs ;;
  stop*) rm -f {d}/running ;;
  run*) case "$*" in *--memory*) [ ! -e {d}/refuse ] || {{ echo 'crun: no memory controller' >&2; exit 126; }} ;; esac
        case "$*" in *limits-refused=yes*) touch {d}/refused ;; esac
        echo "$*" > {d}/runargs; echo made > {d}/label; touch {d}/running ;;
  start*) touch {d}/running ;;
esac
"#
            ),
        );
        podman.program = fake.display().to_string();
        t.path().join("log")
    }

    /// The calls that change something: the first word of each, with the limits of a `run`.
    fn changes(log: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|l| ["run ", "rm ", "start "].iter().any(|p| l.starts_with(p)))
            .map(|l| {
                let words: Vec<&str> = l.split(' ').collect();
                let mut out = vec![words[0]];
                if words[0] == "run" {
                    out.extend(
                        words
                            .iter()
                            .filter(|w| {
                                ["--memory", "--cpus", "--pids-limit"].contains(w)
                                    || w.starts_with(LIMITS_LABEL)
                            })
                            .copied(),
                    );
                }
                out.join(" ")
            })
            .collect()
    }

    const ALL: &str = r#"["cpuset","cpu","io","memory","pids"]"#;
    const LABEL: &str = "memory=4096m,cpus=8,pids=512";

    #[test]
    fn container_gets_its_limits_and_a_label_that_tells_them() {
        let (_t, store, podman) = setup();
        let args = podman
            .run_args(&store, "demo", &Settings::default(), &limits(), true)
            .unwrap();
        assert_eq!(after(&args, "--memory"), vec!["4096m"]);
        assert_eq!(after(&args, "--memory-swap"), vec!["4096m"]);
        assert_eq!(after(&args, "--cpus"), vec!["8"]);
        assert_eq!(after(&args, "--pids-limit"), vec!["512"]);
        assert_eq!(
            after(&args, "--label"),
            vec![
                "llm-box=agent",
                "llm-box.limits=memory=4096m,cpus=8,pids=512"
            ]
        );
        let image = args.iter().position(|a| a == "llm-box-agent").unwrap();
        let cpus = args.iter().position(|a| a == "--cpus").unwrap();
        assert!(cpus < image, "options come before the image");

        // The cpu controller is not delegated: no --cpus, and the label says so.
        let no_cpu = Limits {
            cpus: None,
            ..limits()
        };
        let args = podman
            .run_args(&store, "demo", &Settings::default(), &no_cpu, true)
            .unwrap();
        assert!(after(&args, "--cpus").is_empty());
        assert_eq!(after(&args, "--memory"), vec!["4096m"]);
        assert_eq!(
            after(&args, "--label")[1],
            "llm-box.limits=memory=4096m,pids=512"
        );

        // The second try after Podman refused the limits: none, the label stays.
        let args = podman
            .run_args(&store, "demo", &Settings::default(), &limits(), false)
            .unwrap();
        assert!(!args.iter().any(|a| {
            ["--memory", "--memory-swap", "--cpus", "--pids-limit"].contains(&a.as_str())
        }));
        assert_eq!(
            after(&args, "--label")[1..],
            [
                "llm-box.limits=memory=4096m,cpus=8,pids=512",
                "llm-box.limits-refused=yes"
            ],
            "and one more says that it runs without them"
        );
    }

    #[tokio::test]
    async fn a_new_container_is_created_with_the_machine_s_limits() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [format!(
                "run {LIMITS_LABEL}={LABEL} --memory --cpus --pids-limit"
            )]
        );
        assert_eq!(rt.remade_note("demo"), None, "nothing was lost");
        // Running: left alone.
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log).len(), 1);
    }

    #[tokio::test]
    async fn a_container_from_before_the_limits_is_made_anew_once() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("label"), "\n").unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [
                "rm".to_string(),
                format!("run {LIMITS_LABEL}={LABEL} --memory --cpus --pids-limit")
            ]
        );
        let note = rt.remade_note("demo").unwrap();
        assert!(
            note.contains("now with limits (4 GB of memory, 8 cores, 512 processes)")
                && note.contains("installed in it outside the project folder is gone"),
            "{note}"
        );
        assert_eq!(rt.remade_note("demo"), None, "said once");

        // Stopped, with the limits it should have: started as it is.
        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        std::fs::remove_file(t.path().join("running")).unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log)[2..], ["start"]);
        assert_eq!(rt.remade_note("demo"), None);
    }

    #[tokio::test]
    async fn a_project_s_own_limits_make_its_container_anew() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        let own = Limits {
            memory_mb: Some(1024),
            ..Default::default()
        };
        store
            .save_settings(
                "demo",
                Settings {
                    limits: own,
                    ..Default::default()
                },
            )
            .unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [
                "rm".to_string(),
                format!(
                    "run {LIMITS_LABEL}=memory=1024m,cpus=8,pids=512 --memory --cpus --pids-limit"
                )
            ]
        );
        assert!(
            rt.remade_note("demo")
                .unwrap()
                .contains("with new limits (1 GB of memory")
        );
    }

    #[tokio::test]
    async fn without_the_cpu_controller_the_container_starts_without_a_core_limit() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), r#"["memory","pids"]"#).unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [format!(
                "run {LIMITS_LABEL}=memory=4096m,pids=512 --memory --pids-limit"
            )]
        );
        // The user's own systemd says what it was handed: that counts, not what Podman says.
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        let dir = t.path().join(format!(
            "cgroup/user.slice/user-{uid}.slice/user@{uid}.service"
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cgroup.controllers"), "cpu pids\n").unwrap();
        std::fs::remove_file(t.path().join("label")).unwrap();
        std::fs::remove_file(t.path().join("running")).unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log)[1],
            format!("run {LIMITS_LABEL}=cpus=8,pids=512 --cpus --pids-limit")
        );
        std::fs::remove_dir_all(t.path().join("cgroup")).unwrap();
        // No controller at all (Podman prints null for an empty list): no limit, it still starts.
        std::fs::remove_file(t.path().join("label")).unwrap();
        std::fs::remove_file(t.path().join("running")).unwrap();
        std::fs::write(t.path().join("controllers"), "null\n").unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log)[2], format!("run {LIMITS_LABEL}="));
    }

    #[tokio::test]
    async fn refused_limits_do_not_keep_a_project_from_starting() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("refuse"), "").unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [
                format!("run {LIMITS_LABEL}={LABEL} --memory --cpus --pids-limit"),
                "rm".to_string(),
                format!("run {LIMITS_LABEL}={LABEL} {REFUSED_LABEL}=yes"),
            ],
            "tried with the limits, then without; the label keeps the next start from trying again"
        );
        assert_eq!(
            rt.state("demo").await,
            (true, true),
            "running, and known to run without its limits"
        );
        // What could be enforced is still all three: only this container has none.
        assert_eq!(rt.enforceable(&Settings::default()).await, Some(limits()));
    }

    #[tokio::test]
    async fn what_is_in_force_follows_the_controllers() {
        let (t, store, mut podman) = setup();
        fake_podman(&t, &mut podman);
        let rt = Runtime::Podman(podman);
        assert_eq!(rt.state("demo").await, (false, false), "no container yet");
        // Podman does not say: the next start tries all three.
        assert_eq!(rt.enforceable(&Settings::default()).await, Some(limits()));
        std::fs::write(t.path().join("controllers"), r#"["memory","pids"]"#).unwrap();
        let own = Settings {
            limits: Limits {
                memory_mb: Some(1024),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            rt.enforceable(&own).await,
            Some(Limits {
                memory_mb: Some(1024),
                cpus: None,
                pids: Some(512)
            })
        );
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(rt.state("demo").await, (true, false));
        let local = Runtime::Local {
            router: "http://r".into(),
        };
        assert_eq!(local.enforceable(&own).await, None);
        assert_eq!(local.state("demo").await, (true, false));
    }

    #[tokio::test]
    async fn a_podman_that_does_not_answer_loses_no_container() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        // No controllers file: `podman info` fails. An old container is started as it is.
        std::fs::write(t.path().join("label"), "\n").unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log), ["start"]);
        rt.remove_containers_with_other_limits(&store).await;
        assert_eq!(changes(&log), ["start"]);
    }

    #[tokio::test]
    async fn at_the_server_s_start_containers_with_other_limits_go_even_running() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("label"), "\n").unwrap();
        std::fs::write(t.path().join("running"), "").unwrap();
        let rt = Runtime::Podman(podman);
        rt.remove_containers_with_other_limits(&store).await;
        // llmbox-gone has no project and "other" is not ours: only llmbox-demo is looked at.
        assert_eq!(changes(&log), ["rm"]);
        assert!(rt.remade_note("demo").is_some());

        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        rt.remove_containers_with_other_limits(&store).await;
        assert_eq!(changes(&log), ["rm"], "the right limits: kept");

        let local = Runtime::Local {
            router: "http://r".into(),
        };
        local.remove_containers_with_other_limits(&store).await;
        assert_eq!(local.limits(&Settings::default()), None);
        assert_eq!(local.remade_note("demo"), None);
        assert_eq!(rt.limits(&Settings::default()).unwrap().memory_mb, 4096);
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
            .run_args(&store, "demo", &Settings::default(), &limits(), true)
            .unwrap();
        assert_eq!(after(&args, "--network"), vec!["none"]);
        assert_eq!(after(&args, "--name"), vec!["llmbox-demo"]);
        let mounts = after(&args, "-v");
        assert!(mounts[0].ends_with("/p/demo:/work:Z"), "{mounts:?}");
        assert!(mounts[1].ends_with("/s/projects/demo/pi-agent:/root/.pi/agent:Z"));
        assert!(mounts[2].ends_with("/run:/run/llm-box:ro"));
        // Nothing else of the machine: the agent cannot see /etc/llm-box (the permissions).
        assert_eq!(mounts.len(), 3, "{mounts:?}");
        assert!(!args.iter().any(|a| a.contains("/etc")), "{args:?}");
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
            .run_args(
                &store,
                "demo",
                &Settings {
                    internet: true,
                    ..Default::default()
                },
                &limits(),
                true,
            )
            .unwrap();
        assert_eq!(after(&args, "--network"), vec!["pasta"]);
        // Without Internet but with a local address to reach: a network too, which the rules
        // loaded after the start close to everything else.
        let args = podman
            .run_args(
                &store,
                "demo",
                &Settings {
                    addresses: vec!["192.168.1.40:631".into()],
                    ..Default::default()
                },
                &limits(),
                true,
            )
            .unwrap();
        assert_eq!(after(&args, "--network"), vec!["pasta"]);
        assert!(
            !args
                .iter()
                .any(|a| a.contains("NET_ADMIN") || a == "--privileged" || a == "--cap-add"),
            "root in the container must not be able to change its rules"
        );
    }

    /// A stand-in `nsenter`: writes its arguments and what it is fed in `rules`, and fails
    /// when the file `nft-fails` exists.
    fn fake_nsenter(t: &tempfile::TempDir, podman: &mut Podman) -> PathBuf {
        let d = t.path().display();
        let fake = t.path().join("nsenter.sh");
        write_script(
            &fake,
            format!(
                "#!/bin/sh\n{{ echo \"nsenter $*\"; cat; }} >> {d}/rules\n[ ! -e {d}/nft-fails ] || {{ echo 'Operation not permitted' >&2; exit 1; }}\n"
            ),
        );
        podman.nsenter = fake.display().to_string();
        t.path().join("rules")
    }

    fn with_addresses(store: &Store, internet: bool, list: &[&str]) {
        let settings = Settings {
            internet,
            addresses: list.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        store.save_settings("demo", settings).unwrap();
    }

    #[tokio::test]
    async fn a_container_without_network_gets_no_rules() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        let rules = fake_nsenter(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert!(!rules.exists());
        assert_eq!(changes(&log).len(), 1);
    }

    #[tokio::test]
    async fn the_rules_are_loaded_at_each_start_and_in_a_running_container() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        let rules = fake_nsenter(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        with_addresses(&store, true, &["192.168.1.40:631"]);
        let rt = Runtime::Podman(podman);
        // Created: the rules follow the run, in the container's network namespace.
        rt.ensure_running(&store, "demo").await.unwrap();
        let text = std::fs::read_to_string(&rules).unwrap();
        assert!(
            text.starts_with("nsenter -U -n -t 4242 nft -f -\ntable inet llm_box_project\n"),
            "{text}"
        );
        assert!(text.contains("elements = { 192.168.1.40 . 631 }"), "{text}");
        assert!(text.contains("169.254.0.0/16"), "{text}");
        let loads = || {
            std::fs::read_to_string(&rules)
                .unwrap()
                .matches("nsenter ")
                .count()
        };
        // Running already (started before the server, or by hand): loaded again all the same.
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(loads(), 2);
        // Stopped and started: its rules went with the stop.
        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        std::fs::remove_file(t.path().join("running")).unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log)[1..], ["start"]);
        assert_eq!(loads(), 3);
        // The server starts while it runs.
        rt.secure_running_containers(&store).await;
        assert_eq!(loads(), 4);
        // Its addresses change: loaded again without a restart.
        with_addresses(&store, true, &["10.1.2.3:22"]);
        rt.reload_rules(&store, "demo").await.unwrap();
        assert_eq!(loads(), 5);
        let text = std::fs::read_to_string(&rules).unwrap();
        assert!(text.ends_with("}\n") && text.contains("elements = { 10.1.2.3 . 22 }"));
        assert_eq!(changes(&log).len(), 2, "nothing restarted");
        // The box no longer lets projects reach local addresses: the rules hold none.
        std::fs::write(t.path().join("permissions"), "addresses = off\n").unwrap();
        std::fs::remove_file(&rules).unwrap();
        rt.reload_rules(&store, "demo").await.unwrap();
        let text = std::fs::read_to_string(&rules).unwrap();
        assert!(!text.contains("elements"), "{text}");
        // Not running: nothing to reload.
        std::fs::remove_file(t.path().join("running")).unwrap();
        rt.reload_rules(&store, "demo").await.unwrap();
        assert_eq!(loads(), 1);
    }

    #[tokio::test]
    async fn without_internet_the_rules_refuse_all_but_the_addresses() {
        let (t, store, mut podman) = setup();
        fake_podman(&t, &mut podman);
        let rules = fake_nsenter(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        with_addresses(&store, false, &["192.168.1.40:631"]);
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        let text = std::fs::read_to_string(&rules).unwrap();
        assert!(
            text.contains("@allowed accept\n    reject with icmpx admin-prohibited\n  }"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_container_whose_rules_do_not_load_is_stopped() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        fake_nsenter(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("nft-fails"), "").unwrap();
        with_addresses(&store, true, &[]);
        let rt = Runtime::Podman(podman.clone());
        let e = rt.ensure_running(&store, "demo").await.unwrap_err();
        assert!(
            e.to_string().contains("its container was stopped")
                && e.to_string().contains("Operation not permitted"),
            "{e}"
        );
        assert_eq!(changes(&log).len(), 1);
        assert!(!rt.is_running("demo").await);
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .contains("stop -t 3 llmbox-demo")
        );
        // The same when the program is not there at all.
        std::fs::remove_file(t.path().join("nft-fails")).unwrap();
        podman.nsenter = t.path().join("none").display().to_string();
        let rt = Runtime::Podman(podman);
        assert!(rt.ensure_running(&store, "demo").await.is_err());
        assert!(!rt.is_running("demo").await);
        // And when what is saved is not an address the rules can hold.
        with_addresses(&store, true, &["10.0.0.1:22 }; flush ruleset"]);
        assert!(rt.ensure_running(&store, "demo").await.is_err());
        assert!(!rt.is_running("demo").await);
    }

    #[test]
    fn unknown_project_has_no_container() {
        let (_t, store, podman) = setup();
        assert!(
            podman
                .run_args(&store, "other", &Settings::default(), &limits(), true)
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
        write_script(
            &fake,
            format!("#!/bin/sh\necho \"$*\" >> {}\n", log.display()),
        );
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
