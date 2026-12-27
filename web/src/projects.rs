// SPDX-License-Identifier: GPL-3.0-or-later
//! Projects: one folder each under the projects root, and settings kept in the server's state
//! folder, out of the agent's reach (it could otherwise turn its own internet access on).

use std::{
    io,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::limits::Limits;

#[derive(Clone)]
pub struct Store {
    pub root: PathBuf,
    pub state: PathBuf,
    /// What the chat space's container may use: a few Pi and nothing else run in it.
    pub chat_limits: Limits,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub internet: bool,
    /// The project's own limits; what is absent follows the machine (`limits::Machine`).
    #[serde(default, skip_serializing_if = "Limits::is_empty")]
    pub limits: Limits,
    /// The local addresses the project may reach, each `ADDRESS:PORT` (see `addresses`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    /// The account it belongs to, by its id (see `accounts`); empty: the box's first one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    /// The ids of the accounts it is shared with, or `accounts::EVERYONE`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared: Vec<String>,
}

impl Settings {
    pub fn owner_is_there(&self, accounts: &Path) -> bool {
        crate::accounts::read(accounts)
            .iter()
            .any(|a| a.id == self.owner)
    }

    /// Whether the project's container gets a network at all: for the Internet, or for its
    /// local addresses only (then the rules loaded in it refuse everything else).
    pub fn has_network(&self) -> bool {
        self.internet || !self.addresses.is_empty()
    }
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

/// The chat space: plain conversations with the model, beside the projects and none of them.
/// `valid_name` refuses this name, so no project can be created with it, renamed to it or
/// restored as it, the list of projects never holds it, and every address of a project
/// (`/api/projects/NAME/...`) answers "no such project" for it. The chat space has its own
/// addresses (`/api/chat/...`), a folder of its own under the server's state, and a container
/// that never has a network (`Store::settings`).
pub const CHAT: &str = "_chat";

/// Every person has a chat space of their own: `CHAT` is the first account's, `CHAT.ID` that of
/// the account ID. What is said above holds for all of them.
pub fn is_chat(space: &str) -> bool {
    space.strip_prefix(CHAT).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .strip_prefix('.')
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
    })
}

pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn not_found() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "no such project or file")
}

impl Store {
    pub fn project_dir(&self, name: &str) -> io::Result<PathBuf> {
        if !valid_name(name) {
            return Err(not_found());
        }
        let dir = self.root.join(name);
        if dir.is_dir() {
            Ok(dir)
        } else {
            Err(not_found())
        }
    }

    /// The folder the agents of a space work in: a project's folder, or the chat space's own
    /// (empty: its agent has no tools to read or write files with), made when it is not there.
    /// Only for what runs an agent; what a page asks of a project goes by `project_dir`.
    pub fn space_dir(&self, name: &str) -> io::Result<PathBuf> {
        if !is_chat(name) {
            return self.project_dir(name);
        }
        let dir = self.state_dir(name).join("work");
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// The server's own folder for a project: settings and Pi's agent folder.
    pub fn state_dir(&self, name: &str) -> PathBuf {
        self.state.join("projects").join(name)
    }

    pub fn agent_dir(&self, name: &str) -> PathBuf {
        self.state_dir(name).join("pi-agent")
    }

    pub fn list(&self) -> io::Result<Vec<String>> {
        let mut names: Vec<String> = std::fs::read_dir(&self.root)?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| valid_name(n))
            .collect();
        names.sort();
        Ok(names)
    }

    /// A name a new or renamed project may take.
    pub fn free_name(&self, name: &str) -> io::Result<()> {
        if !valid_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a project name is 1 to 40 lowercase letters, digits or '-', not starting with '-'",
            ));
        }
        if self.root.join(name).exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "this project exists already",
            ));
        }
        Ok(())
    }

    pub fn create(&self, name: &str, settings: Settings) -> io::Result<()> {
        self.free_name(name)?;
        let dir = self.root.join(name);
        std::fs::create_dir_all(&dir)?;
        std::fs::create_dir_all(self.agent_dir(name))?;
        self.save_settings(name, settings)
    }

    /// Whether `from` can become `to`; its folder.
    pub fn check_rename(&self, from: &str, to: &str) -> io::Result<PathBuf> {
        let dir = self.project_dir(from)?;
        self.free_name(to)?;
        if self.state_dir(to).exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("the server still holds settings of an earlier project '{to}'"),
            ));
        }
        Ok(dir)
    }

    /// Moves the project's folder and its server folder (settings, conversations) to a new
    /// name. Its container must be gone first: it mounts the old folders.
    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let dir = self.check_rename(from, to)?;
        std::fs::rename(&dir, self.root.join(to))?;
        let state = self.state_dir(from);
        if state.exists() {
            if let Err(e) = std::fs::rename(&state, self.state_dir(to)) {
                let _ = std::fs::rename(self.root.join(to), &dir);
                return Err(e);
            }
        }
        Ok(())
    }

    /// The chat space has no settings to change: never a network, limits of its own.
    pub fn settings(&self, name: &str) -> Settings {
        if is_chat(name) {
            return Settings {
                internet: false,
                limits: self.chat_limits,
                ..Settings::default()
            };
        }
        std::fs::read_to_string(self.state_dir(name).join("settings.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save_settings(&self, name: &str, settings: Settings) -> io::Result<()> {
        if is_chat(name) {
            return Err(not_found());
        }
        let dir = self.state_dir(name);
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join("settings.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&settings)?)?;
        std::fs::rename(tmp, dir.join("settings.json"))
    }

    /// A path inside the project, with symlinks resolved: the agent can create a link to
    /// anywhere, and the server must not follow it out of the project.
    pub fn resolve(&self, name: &str, rel: &str) -> io::Result<PathBuf> {
        let root = self.project_dir(name)?.canonicalize()?;
        let rel = Path::new(rel.trim_start_matches('/'));
        if rel
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err(not_found());
        }
        let full = root.join(rel).canonicalize()?;
        if full.starts_with(&root) {
            Ok(full)
        } else {
            Err(not_found())
        }
    }

    pub fn list_dir(&self, name: &str, rel: &str) -> io::Result<Vec<Entry>> {
        let dir = self.resolve(name, rel)?;
        let mut entries: Vec<Entry> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok())
            .take(5000)
            .filter_map(|e| {
                // metadata() follows symlinks, so a link to a folder shows as a folder.
                let meta = std::fs::metadata(e.path()).ok()?;
                Some(Entry {
                    name: e.file_name().into_string().ok()?,
                    dir: meta.is_dir(),
                    size: if meta.is_dir() { 0 } else { meta.len() },
                })
            })
            .collect();
        entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let t = tempfile::tempdir().unwrap();
        let s = Store {
            root: t.path().join("projects"),
            state: t.path().join("state"),
            chat_limits: Limits {
                memory_mb: Some(2048),
                cpus: Some(2),
                pids: Some(256),
            },
        };
        std::fs::create_dir_all(&s.root).unwrap();
        (t, s)
    }

    #[test]
    fn names() {
        assert!(valid_name("a"));
        assert!(valid_name("my-site-2"));
        for bad in [
            "",
            "-a",
            "A",
            "a b",
            "a/b",
            "..",
            "a.b",
            &"x".repeat(41),
            CHAT,
        ] {
            assert!(!valid_name(bad), "{bad:?} should be refused");
        }
    }

    #[test]
    fn the_chat_space_is_no_project_and_its_settings_are_fixed() {
        let (_t, s) = store();
        s.create("web", Settings::default()).unwrap();
        assert!(s.create(CHAT, Settings::default()).is_err());
        assert!(s.free_name(CHAT).is_err());
        assert!(s.check_rename("web", CHAT).is_err());
        let work = s.space_dir(CHAT).unwrap();
        assert!(work.is_dir() && work.starts_with(&s.state) && !work.starts_with(&s.root));
        assert_eq!(s.space_dir("web").unwrap(), s.root.join("web"));
        assert!(s.space_dir("nope").is_err());
        // Its folder is there now, and it is still no project.
        assert!(s.project_dir(CHAT).is_err());
        assert!(s.resolve(CHAT, "").is_err() && s.list_dir(CHAT, "").is_err());
        assert_eq!(s.list().unwrap(), vec!["web"]);
        let open = Settings {
            internet: true,
            limits: Limits::default(),
            addresses: vec!["192.168.1.40:631".into()],
            ..Default::default()
        };
        assert!(s.save_settings(CHAT, open.clone()).is_err());
        // Even a settings file put there by hand gives it no network.
        std::fs::write(
            s.state_dir(CHAT).join("settings.json"),
            serde_json::to_vec(&open).unwrap(),
        )
        .unwrap();
        let fixed = s.settings(CHAT);
        assert!(!fixed.has_network());
        assert_eq!(fixed.limits, s.chat_limits);
    }

    #[test]
    fn create_list_and_settings_outside_the_project() {
        let (_t, s) = store();
        s.create(
            "web",
            Settings {
                internet: true,
                ..Default::default()
            },
        )
        .unwrap();
        s.create("api", Settings::default()).unwrap();
        assert!(s.create("web", Settings::default()).is_err());
        assert!(s.create("Bad", Settings::default()).is_err());
        assert_eq!(s.list().unwrap(), vec!["api", "web"]);
        assert!(s.settings("web").internet);
        assert!(!s.settings("api").internet);
        assert!(!s.root.join("web/settings.json").exists());
        s.save_settings(
            "api",
            Settings {
                internet: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(s.settings("api").internet);
    }

    #[test]
    fn a_project_keeps_its_own_limits_and_old_settings_have_none() {
        let (_t, s) = store();
        s.create("web", Settings::default()).unwrap();
        let file = s.state_dir("web").join("settings.json");
        // As written before there were limits.
        std::fs::write(&file, r#"{"internet": true}"#).unwrap();
        assert!(s.settings("web").internet);
        assert!(s.settings("web").limits.is_empty());
        let own = Limits {
            memory_mb: Some(3072),
            cpus: None,
            pids: Some(256),
        };
        let set = Settings {
            internet: true,
            limits: own,
            addresses: vec!["192.168.1.40:631".into()],
            ..Default::default()
        };
        s.save_settings("web", set.clone()).unwrap();
        assert_eq!(s.settings("web"), set);
        assert!(set.has_network() && !Settings::default().has_network());
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("memory_mb") && !text.contains("cpus"),
            "{text}"
        );
        s.save_settings("web", Settings::default()).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("limits") && !text.contains("addresses"));
    }

    #[test]
    fn paths_stay_inside_the_project() {
        let (t, s) = store();
        s.create("p", Settings::default()).unwrap();
        let dir = s.root.join("p");
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.html"), "x").unwrap();
        std::fs::write(t.path().join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(t.path().join("secret"), dir.join("link")).unwrap();
        std::os::unix::fs::symlink("sub", dir.join("inner")).unwrap();

        assert!(s.resolve("p", "sub/a.html").is_ok());
        assert!(s.resolve("p", "/sub/a.html").is_ok());
        assert!(s.resolve("p", "inner/a.html").is_ok());
        assert!(s.resolve("p", "../state").is_err());
        assert!(s.resolve("p", "sub/../../secret").is_err());
        assert!(
            s.resolve("p", "link").is_err(),
            "a symlink out of the project is refused"
        );
        assert!(s.resolve("nope", "").is_err());

        let names: Vec<_> = s
            .list_dir("p", "")
            .unwrap()
            .into_iter()
            .map(|e| (e.name, e.dir))
            .collect();
        assert_eq!(names[0], ("inner".into(), true));
        assert_eq!(names[1], ("sub".into(), true));
    }
}
