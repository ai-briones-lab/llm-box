// SPDX-License-Identifier: GPL-3.0-or-later
//! What the person who installed the box lets the page's users do: a file only root can write
//! (`/etc/llm-box/permissions`, changed with `sudo llm-box permissions NAME on|off`), read again
//! at each request, so a change applies without a restart.
//!
//! The file: one `NAME = on` or `NAME = off` a line; empty lines and lines starting with `#`
//! are skipped. No file, or no line for a name: allowed. A restriction that cannot be read must
//! not open anything, so:
//! - a known name with anything but `on` or `off` is off, and so is a name given both;
//! - a line that is not `NAME = ...` with a known name turns every permission off (it may be a
//!   restriction with a typing mistake in its name);
//! - a file that is there and cannot be read turns every permission off.
//!
//! `llm-box permissions` (bin/llm-box) reads the file by the same rules and says what is wrong.

use std::{io, path::PathBuf, sync::Mutex};

/// The table of permissions: `Variant "name in the file" "what it lets the page do"`. A new
/// permission is one line here, one in `permission_table` of bin/llm-box and its name in
/// web-addresses.sh (tests compare the lists), and its check where the server does the thing.
macro_rules! permissions {
    ($($variant:ident $name:literal $what:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Permission { $($variant,)* }

        impl Permission {
            pub const ALL: &'static [Permission] = &[$(Permission::$variant,)*];

            pub fn name(self) -> &'static str {
                match self { $(Permission::$variant => $name,)* }
            }

            /// Completes "This box does not let the page ...".
            pub fn what(self) -> &'static str {
                match self { $(Permission::$variant => $what,)* }
            }
        }
    };
}

permissions! {
    Internet "internet" "switch a project's Internet access",
    Limits "limits" "change a project's limits",
    Create "create" "create projects",
    Rename "rename" "rename projects",
    Delete "delete" "delete projects",
    Model "model" "change the model",
    Terminal "terminal" "use the terminal",
    Addresses "addresses" "change the local addresses a project may reach",
    Reset "reset" "reset a project's system",
    Restore "restore" "restore a backup",
    Search "search" "search online in its chats",
    ChatCode "chatcode" "use files and run code in its chats",
    Rewind "rewind" "put a project's files back to an earlier state",
    Mail "mail" "connect a mailbox",
    Voice "voice" "write down what people say into the microphone",
    Complete "complete" "suggest code in people's own editors",
}

/// What the file says, as read at one moment.
#[derive(Debug, Default, PartialEq)]
pub struct Read {
    off: Vec<Permission>,
    /// Only for those who look after the box (`accounts`).
    admins: Vec<Permission>,
    /// Something in the file was not understood: nothing a permission guards is allowed.
    all_off: bool,
    /// What is wrong in the file, for the server's log.
    pub problems: Vec<String>,
}

impl Read {
    pub fn allows(&self, p: Permission) -> bool {
        !self.all_off && !self.off.contains(&p)
    }

    pub fn allows_to(&self, p: Permission, admin: bool) -> bool {
        self.allows(p) && (admin || !self.admins.contains(&p))
    }

    fn unreadable(problem: String) -> Read {
        Read {
            all_off: true,
            problems: vec![problem],
            ..Default::default()
        }
    }
}

/// What may stand around a name and a value (the same as in bin/llm-box).
const BLANK: [char; 3] = [' ', '\t', '\r'];

pub fn parse(text: &str) -> Read {
    let mut read = Read::default();
    let mut on = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_matches(BLANK);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let known = line.split_once('=').and_then(|(name, value)| {
            let p = Permission::ALL
                .iter()
                .find(|p| p.name() == name.trim_matches(BLANK))?;
            Some((*p, value.trim_matches(BLANK)))
        });
        match known {
            Some((p, "on")) => on.push(p),
            Some((p, "off")) => read.off.push(p),
            // What the chats can do is asked for the box, not for a person.
            Some((p, "admins")) if !matches!(p, Permission::Search | Permission::ChatCode) => {
                read.admins.push(p);
            }
            Some((p, value)) => {
                read.off.push(p);
                read.problems.push(format!(
                    "line {}: '{value}' is neither on nor off, nor admins where that is possible: {} is off",
                    n + 1,
                    p.name()
                ));
            }
            None => {
                read.all_off = true;
                read.problems.push(format!(
                    "line {}: '{line}' is not a permission: everything is off",
                    n + 1
                ));
            }
        }
    }
    for p in on.into_iter().chain(read.admins.clone()) {
        if read.off.contains(&p) {
            read.problems
                .push(format!("{} is given more than once: it is off", p.name()));
        }
    }
    read
}

#[derive(Debug)]
pub struct Permissions {
    file: PathBuf,
    /// The problems last written to the log: said once, not at each request.
    logged: Mutex<Vec<String>>,
}

impl Permissions {
    pub fn new(file: PathBuf) -> Self {
        Permissions {
            file,
            logged: Mutex::default(),
        }
    }

    pub fn read(&self) -> Read {
        let read = match std::fs::read(&self.file) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => parse(&text),
                Err(_) => Read::unreadable("it is not text: everything is off".into()),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Read::default(),
            Err(e) => Read::unreadable(format!("{e}: everything is off")),
        };
        let mut logged = self.logged.lock().unwrap();
        if *logged != read.problems {
            for p in &read.problems {
                eprintln!("permissions ({}): {p}", self.file.display());
            }
            if read.problems.is_empty() {
                eprintln!("permissions ({}): understood again", self.file.display());
            }
            logged.clone_from(&read.problems);
        }
        read
    }

    pub fn allows(&self, p: Permission) -> bool {
        self.read().allows(p)
    }
}

#[cfg(test)]
mod tests {
    use super::{Permission::*, *};

    fn off(text: &str) -> Vec<&'static str> {
        let read = parse(text);
        Permission::ALL
            .iter()
            .filter(|p| !read.allows(**p))
            .map(|p| p.name())
            .collect()
    }

    #[test]
    fn what_is_not_named_is_allowed() {
        assert!(off("").is_empty());
        assert!(off("# nothing\n\n  # still nothing\ninternet = on\n").is_empty());
        assert_eq!(
            off("internet = off\n  delete=off  \r\nmodel = on\n"),
            ["internet", "delete"]
        );
        assert!(parse("internet = off\n").problems.is_empty());
    }

    #[test]
    fn some_are_for_admins_only() {
        let read = parse("model = admins\nsearch = admins\nmodel = on\n");
        assert!(read.allows(Model) && read.allows_to(Model, true) && !read.allows_to(Model, false));
        assert!(read.allows_to(Delete, false));
        assert!(!read.allows_to(Search, true) && read.problems.len() == 1);
        assert!(!parse("model = admins\nmodel = off\n").allows_to(Model, true));
    }

    #[test]
    fn a_value_that_is_not_on_or_off_turns_that_name_off() {
        for bad in [
            "terminal = yes",
            "terminal =",
            "terminal = ON",
            "terminal = on # x",
        ] {
            let read = parse(&format!("{bad}\nmodel = on\n"));
            assert_eq!(off(&format!("{bad}\nmodel = on\n")), ["terminal"], "{bad}");
            assert_eq!(read.problems.len(), 1, "{bad}");
        }
        // Said twice: off wins, wherever it stands.
        assert_eq!(off("model = off\nmodel = on\n"), ["model"]);
        assert_eq!(off("model = on\nmodel = off\n"), ["model"]);
        assert_eq!(parse("model = on\nmodel = off\n").problems.len(), 1);
        assert!(parse("model = off\nmodel = off\n").problems.is_empty());
    }

    #[test]
    fn a_line_that_names_no_permission_turns_everything_off() {
        for bad in [
            "internt = off",
            "delete off",
            "Internet = off",
            "= off",
            "\u{feff}x",
        ] {
            let read = parse(&format!("model = on\n{bad}\n"));
            assert!(Permission::ALL.iter().all(|p| !read.allows(*p)), "{bad}");
            assert!(read.problems[0].starts_with("line 2: "), "{read:?}");
        }
    }

    #[test]
    fn the_file_is_read_again_each_time_and_a_missing_one_allows() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("permissions");
        let p = Permissions::new(file.clone());
        assert!(p.allows(Delete));
        std::fs::write(&file, "delete = off\n").unwrap();
        assert!(!p.allows(Delete) && p.allows(Create));
        std::fs::write(&file, [b'd', 0xff, 0xfe]).unwrap();
        assert!(!p.allows(Create), "not text: everything is off");
        std::fs::remove_file(&file).unwrap();
        // A folder in its place cannot be read as a file.
        std::fs::create_dir(&file).unwrap();
        assert!(!p.allows(Create));
        std::fs::remove_dir(&file).unwrap();
        assert!(p.allows(Create));
    }

    #[test]
    fn names_are_short_lowercase_words() {
        for p in Permission::ALL {
            assert!(p.name().bytes().all(|b| b.is_ascii_lowercase()), "{p:?}");
            assert!(!p.what().is_empty());
        }
    }
}
