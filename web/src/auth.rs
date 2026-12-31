// SPDX-License-Identifier: GPL-3.0-or-later
//! Who may use the page: accounts (a name and a password each, see `accounts`), the server's own key (a secret in a file, also accepted as a Bearer token on the
//! box), a session cookie derived from the key and the account, and per-project tokens for the artifact view.

use std::{io::Read, path::Path};

use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const COOKIE: &str = "llmbox";

/// OWASP's figure for PBKDF2-SHA256 (2023): a few hundredths of a second on a processor with SHA
/// instructions, slow enough against guessing from a stolen account file.
pub const ITERATIONS: u32 = 600_000;
const SCHEME: &str = "pbkdf2-sha256";
pub const MIN_PASSWORD: usize = 8;

/// One account, kept as a line `name<TAB>pbkdf2-sha256<TAB>iterations<TAB>salt<TAB>hash`, and
/// but for the box's first one also `<TAB>id<TAB>admin` or `<TAB>id<TAB>member`.
#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub name: String,
    iterations: u32,
    salt: Vec<u8>,
    hash: Vec<u8>,
    /// What this person's things are kept under, whatever the name becomes. Empty: the first.
    pub id: String,
    /// Whether this person looks after the box (see `permissions`).
    pub admin: bool,
}

impl Account {
    pub fn new(name: &str, password: &str, iterations: u32) -> Result<Self, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return Err("the name must be 1 to 64 characters, without tabs".into());
        }
        if password.chars().count() < MIN_PASSWORD || password.chars().any(char::is_control) {
            return Err(format!(
                "the password must be at least {MIN_PASSWORD} characters"
            ));
        }
        let mut salt = vec![0u8; 16];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut salt))
            .map_err(|e| e.to_string())?;
        let hash = derive(password, &salt, iterations);
        Ok(Account {
            name: name.to_string(),
            iterations,
            salt,
            hash,
            id: String::new(),
            admin: true,
        })
    }

    /// A new password for the same person: the browsers signed in with the old one are out.
    pub fn with_password(&self, password: &str, iterations: u32) -> Result<Self, String> {
        Ok(Account {
            id: self.id.clone(),
            admin: self.admin,
            ..Account::new(&self.name, password, iterations)?
        })
    }

    pub fn new_id() -> std::io::Result<String> {
        let mut bytes = [0u8; 4];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(hex::encode(bytes))
    }

    /// Names are told apart whatever the size of their letters.
    pub fn is_named(&self, name: &str) -> bool {
        self.name.to_lowercase() == name.trim().to_lowercase()
    }

    pub fn parse(line: &str) -> Option<Self> {
        let mut f = line.trim_end_matches(['\n', '\r']).split('\t');
        let (name, scheme, iterations, salt, hash) =
            (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
        if scheme != SCHEME || name.is_empty() {
            return None;
        }
        let (id, admin) = match (f.next(), f.next(), f.next()) {
            (None, None, None) => ("", true),
            (Some(id), Some(role @ ("admin" | "member")), None)
                if id == "-" || id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                (if id == "-" { "" } else { id }, role == "admin")
            }
            _ => return None,
        };
        Some(Account {
            name: name.to_string(),
            iterations: iterations.parse().ok().filter(|&n| n > 0)?,
            salt: hex::decode(salt).ok()?,
            hash: hex::decode(hash).ok().filter(|h| h.len() == 32)?,
            id: id.to_string(),
            admin,
        })
    }

    pub fn line(&self) -> String {
        let line = format!(
            "{}\t{SCHEME}\t{}\t{}\t{}",
            self.name,
            self.iterations,
            hex::encode(&self.salt),
            hex::encode(&self.hash)
        );
        match (self.id.as_str(), self.admin) {
            // As before there were several.
            ("", true) => line,
            (id, admin) => format!(
                "{line}\t{}\t{}",
                if id.is_empty() { "-" } else { id },
                if admin { "admin" } else { "member" }
            ),
        }
    }

    /// Takes the time of one derivation whatever the name, so a wrong name says nothing more.
    pub fn matches(&self, name: &str, password: &str) -> bool {
        let hash = derive(password, &self.salt, self.iterations);
        let same_hash = same(&hash, &self.hash);
        self.is_named(name) & same_hash
    }
}

fn derive(password: &str, salt: &[u8], iterations: u32) -> Vec<u8> {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut out);
    out.to_vec()
}

/// 32 random bytes in hex.
pub fn random_key() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(hex::encode(bytes))
}

#[derive(Clone)]
pub struct Keys {
    key: String,
}

impl Keys {
    pub fn new(key: String) -> Self {
        Keys { key }
    }

    /// Reads the key file, or creates it (mode 600) with 32 random bytes in hex.
    pub fn load_or_create(path: &Path) -> std::io::Result<Self> {
        if let Ok(text) = std::fs::read_to_string(path) {
            let key = text.trim().to_string();
            if !key.is_empty() {
                return Ok(Keys { key });
            }
        }
        let key = random_key()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_private(path, &format!("{key}\n"))?;
        Ok(Keys { key })
    }

    fn mac(&self, purpose: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_bytes()).expect("any key length");
        mac.update(purpose.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    /// The browser of this account: it goes with the password, the account and the role.
    pub fn session_cookie(&self, account: &Account) -> String {
        self.mac(&format!("session:{}", account.line()))
    }

    /// Kept beside the key of this account's editor (`complete`), which ends as a session does.
    pub fn editor_mark(&self, account: &Account) -> String {
        self.mac(&format!("editor:{}", account.line()))
    }

    /// Short enough for a URL, long enough not to be guessed (128 bits).
    pub fn view_token(&self, project: &str) -> String {
        self.mac(&format!("view:{project}"))[..32].to_string()
    }

    pub fn key_matches(&self, candidate: &str) -> bool {
        same(candidate.trim().as_bytes(), self.key.as_bytes())
    }

    pub fn cookie_matches(&self, account: &Account, candidate: &str) -> bool {
        same(
            candidate.as_bytes(),
            self.session_cookie(account).as_bytes(),
        )
    }

    pub fn view_token_matches(&self, project: &str, candidate: &str) -> bool {
        same(candidate.as_bytes(), self.view_token(project).as_bytes())
    }
}

pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A private file, whole or as it was.
pub fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("new");
    write_private(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(text.as_bytes())
}

/// The value of one cookie in a Cookie header.
pub fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|part| {
        let (k, v) = part.trim().split_once('=')?;
        (k == name).then_some(v)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_file_is_created_once_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/key");
        let a = Keys::load_or_create(&path).unwrap();
        let b = Keys::load_or_create(&path).unwrap();
        assert_eq!(a.view_token("p"), b.view_token("p"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim().len(), 64);
    }

    #[test]
    fn tokens_differ_per_project_and_key() {
        let k = Keys::new("one".into());
        assert_ne!(k.view_token("a"), k.view_token("b"));
        assert_ne!(k.view_token("a"), Keys::new("two".into()).view_token("a"));
        assert!(k.view_token_matches("a", &k.view_token("a")));
        assert!(!k.view_token_matches("b", &k.view_token("a")));
        assert!(k.key_matches(" one\n"));
        assert!(!k.key_matches("on"));
    }

    #[test]
    fn an_account_checks_its_name_and_password_and_survives_a_file() {
        let a = Account::new(" équipe ", "un mot de passe", 1000).unwrap();
        assert_eq!(a.name, "équipe");
        assert!(a.matches("équipe", "un mot de passe"));
        assert!(a.matches(" équipe\n", "un mot de passe"));
        assert!(!a.matches("équipe", "un mot de pass"));
        assert!(!a.matches("autre", "un mot de passe"));
        assert!(!a.line().contains("un mot de passe"));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account");
        write_whole(&path, &format!("{}\n", a.line())).unwrap();
        assert_eq!(crate::accounts::read(&path), vec![a.clone()]);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let b = Account::new("équipe", "un mot de passe", 1000).unwrap();
        assert_ne!(a.line(), b.line(), "each account gets its own salt");
        let k = Keys::new("k".into());
        assert_ne!(k.session_cookie(&a), k.session_cookie(&b));
        assert!(k.cookie_matches(&a, &k.session_cookie(&a)));
        assert!(!k.cookie_matches(&b, &k.session_cookie(&a)));
    }

    #[test]
    fn an_account_keeps_its_id_and_its_role() {
        let first = Account::new("Ann", "a long password", 1).unwrap();
        assert_eq!(
            first.line().split('\t').count(),
            5,
            "as older boxes wrote it"
        );
        assert!(first.admin && first.id.is_empty());
        let ben = Account {
            id: Account::new_id().unwrap(),
            admin: false,
            ..Account::new("Ben", "a long password", 1).unwrap()
        };
        let less = Account {
            admin: false,
            ..first.clone()
        };
        for a in [&first, &ben, &less] {
            assert_eq!(Account::parse(&a.line()).as_ref(), Some(a));
        }
        assert!(ben.is_named(" bEN ") && ben.matches("BEN", "a long password"));
        let again = ben.with_password("another password", 1).unwrap();
        assert_eq!((&again.id, again.admin), (&ben.id, false));
        assert!(again.matches("Ben", "another password"));
        for end in ["\tadmin", "\t../x\tadmin", "\t-\tboss", "\t-\tadmin\tx"] {
            assert_eq!(Account::parse(&(first.line() + end)), None, "{end}");
        }
    }

    #[test]
    fn a_bad_account_is_refused() {
        assert!(Account::new("", "longenough", 1).is_err());
        assert!(Account::new("a\tb", "longenough", 1).is_err());
        assert!(Account::new("a", "short", 1).is_err());
        assert_eq!(Account::parse("a\tmd5\t1\t00\t00"), None);
        assert_eq!(Account::parse("garbage"), None);
        assert_eq!(Account::parse(""), None);
    }

    #[test]
    fn reads_a_cookie_among_others() {
        assert_eq!(cookie_value("a=1; llmbox=xyz; b=2", COOKIE), Some("xyz"));
        assert_eq!(cookie_value("a=1", COOKIE), None);
    }
}
