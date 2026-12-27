// SPDX-License-Identifier: GPL-3.0-or-later
//! The people who use the page: each signs in with a name and a password of their own, has
//! chats of their own, and sees the projects that are theirs or that were shared with them.
//! The accounts stand in one file of the server's state folder, one a line (`auth::Account`),
//! read at each request: a change applies without a restart.
//!
//! The box's first account has an empty id. It is the one a box had before there were several:
//! what was made then (the chats, the projects without an owner) is its own.

use std::{io, path::Path, sync::Arc};

use crate::{
    App,
    auth::Account,
    projects::{CHAT, Settings, Store, is_chat},
};

/// Who asks. The box's own key (scripts on the box, root) is the first account with all doors
/// open: whoever can read the key can read the files.
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub admin: bool,
    pub all: bool,
}

pub type Who = axum::Extension<Arc<Person>>;

impl Person {
    pub fn of(a: &Account) -> Person {
        Person {
            id: a.id.clone(),
            name: a.name.clone(),
            admin: a.admin,
            all: false,
        }
    }

    pub fn the_box() -> Person {
        Person {
            id: String::new(),
            name: "the box".into(),
            admin: true,
            all: true,
        }
    }

    /// The space this person's chats are in.
    pub fn chats(&self) -> String {
        if self.id.is_empty() {
            CHAT.to_string()
        } else {
            format!("{CHAT}.{}", self.id)
        }
    }

    pub fn owns(&self, s: &Settings) -> bool {
        self.all || s.owner == self.id
    }

    /// Whether this person sees a project. One whose owner's account is gone is seen by those
    /// who look after the box, who can share it again.
    pub fn sees(&self, s: &Settings, accounts: &[Account]) -> bool {
        self.owns(s)
            || s.shared.iter().any(|x| x == EVERYONE || *x == self.id)
            || (self.admin && !accounts.iter().any(|a| a.id == s.owner))
    }
}

/// In `Settings::shared`: everybody who has an account, also those who come later.
pub const EVERYONE: &str = "*";

pub fn read(file: &Path) -> Vec<Account> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(Account::parse)
        .collect()
}

/// Changes the file, one change at a time, also between the server and a command on the box.
/// Nothing is written when `change` fails. A line that is not understood stops the change: it
/// may be an account of a newer version.
pub fn change<T>(
    file: &Path,
    change: impl FnOnce(&mut Vec<Account>) -> Result<T, String>,
) -> io::Result<T> {
    let said = |e: String| io::Error::new(io::ErrorKind::InvalidInput, e);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let gate = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(file.with_extension("lock"))?;
    // Let go when `gate` is closed.
    if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&gate), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let text = match std::fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        t => t?,
    };
    let mut all = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        all.push(Account::parse(line).ok_or_else(|| {
            said(format!(
                "{} holds a line that is not understood: nothing was changed",
                file.display()
            ))
        })?);
    }
    let done = change(&mut all).map_err(said)?;
    let text: String = all.iter().map(|a| a.line() + "\n").collect();
    crate::auth::write_whole(file, &text)?;
    Ok(done)
}

pub fn find<'a>(all: &'a mut [Account], name: &str) -> Result<&'a mut Account, String> {
    let name = name.trim();
    all.iter_mut()
        .find(|a| a.is_named(name))
        .ok_or_else(|| format!("there is no account '{name}'"))
}

/// Refuses to leave the box without somebody who looks after it.
pub fn still_looked_after(all: &[Account]) -> Result<(), String> {
    if all.iter().any(|a| a.admin) {
        Ok(())
    } else {
        Err(
            "this is the last account that looks after the box: make another one an admin first"
                .into(),
        )
    }
}

/// The names of all chat spaces there are on the disk.
pub fn chat_spaces(store: &Store) -> Vec<String> {
    std::fs::read_dir(store.state.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_chat(n))
        .collect()
}

/// Whether this person may still use the page: asked now and then by what stays open for
/// long, a socket on an agent or a terminal. For a project: whether they still see it.
pub fn still(app: &App, who: &Person, project: Option<&str>) -> bool {
    if who.all {
        return true;
    }
    let all = read(&app.account_file);
    all.iter().any(|a| a.id == who.id)
        && project.is_none_or(|p| is_chat(p) || who.sees(&app.store.settings(p), &all))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(id: &str, admin: bool) -> Person {
        Person {
            id: id.into(),
            name: id.into(),
            admin,
            all: false,
        }
    }

    #[test]
    fn who_sees_a_project() {
        let mut a = Account::new("Ann", "a long password", 1).unwrap();
        a.id = "a1".into();
        let all = [a];
        let own = Settings {
            owner: "a1".into(),
            ..Default::default()
        };
        let (ann, ben, boss) = (person("a1", false), person("b2", false), person("c3", true));
        assert!(ann.sees(&own, &all) && !ben.sees(&own, &all) && !boss.sees(&own, &all));
        assert!(Person::the_box().sees(&own, &all));
        let with = |x: &str| Settings {
            shared: vec![x.into()],
            ..own.clone()
        };
        assert!(ben.sees(&with("b2"), &all) && !ben.sees(&with("c3"), &all));
        assert!(ben.sees(&with(EVERYONE), &all) && !ben.owns(&with(EVERYONE)));
        // Its owner's account is gone.
        assert!(boss.sees(&own, &[]) && !ben.sees(&own, &[]));
        // Made before there were several accounts: the first one's.
        let old: Settings = serde_json::from_str(r#"{"internet": true}"#).unwrap();
        assert!(person("", true).owns(&old) && !ann.sees(&old, &all));
    }

    #[test]
    fn each_person_has_a_chat_space_and_only_those_are_chat_spaces() {
        assert_eq!(person("", true).chats(), CHAT);
        assert_eq!(person("a1b2c3d4", false).chats(), "_chat.a1b2c3d4");
        assert!(is_chat(CHAT) && is_chat("_chat.a1b2c3d4"));
        for no in [
            "chat",
            "_chat.",
            "_chat-x",
            "_chat.../x",
            "_chat.a/b",
            "site",
        ] {
            assert!(!is_chat(no), "{no}");
        }
    }

    #[test]
    fn a_change_that_fails_or_a_strange_line_leaves_the_file() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("account");
        change(&file, |all| {
            all.push(Account::new("Ann", "a long password", 1)?);
            Ok(())
        })
        .unwrap();
        let before = std::fs::read_to_string(&file).unwrap();
        assert_eq!(read(&file).len(), 1);
        assert!(
            change(&file, |all| {
                all.clear();
                still_looked_after(all)
            })
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
        std::fs::write(&file, format!("{before}something newer\n")).unwrap();
        assert!(change(&file, |_| Ok(())).is_err());
        assert_eq!(read(&file).len(), 1);
    }
}
