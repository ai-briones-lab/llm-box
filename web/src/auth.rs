// SPDX-License-Identifier: GPL-3.0-or-later
//! The page's key: one secret in a file, a session cookie derived from it, and per-project
//! tokens for the artifact view.

use std::{io::Read, path::Path};

use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const COOKIE: &str = "llmbox";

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
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let key = hex::encode(bytes);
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

    pub fn session_cookie(&self) -> String {
        self.mac("session")
    }

    /// Short enough for a URL, long enough not to be guessed (128 bits).
    pub fn view_token(&self, project: &str) -> String {
        self.mac(&format!("view:{project}"))[..32].to_string()
    }

    pub fn key_matches(&self, candidate: &str) -> bool {
        same(candidate.trim().as_bytes(), self.key.as_bytes())
    }

    pub fn cookie_matches(&self, candidate: &str) -> bool {
        same(candidate.as_bytes(), self.session_cookie().as_bytes())
    }

    pub fn view_token_matches(&self, project: &str, candidate: &str) -> bool {
        same(candidate.as_bytes(), self.view_token(project).as_bytes())
    }
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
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
        assert_eq!(a.session_cookie(), b.session_cookie());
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
    fn reads_a_cookie_among_others() {
        assert_eq!(cookie_value("a=1; llmbox=xyz; b=2", COOKIE), Some("xyz"));
        assert_eq!(cookie_value("a=1", COOKIE), None);
    }
}
