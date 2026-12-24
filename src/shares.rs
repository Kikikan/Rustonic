//! The links of shares. A link is a random selector, which finds the share, and its signature with
//! a key that is kept outside the database. So the server can show a link again at any time, but
//! a copy of the database is not enough to open a share.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::access::{Access, explain};
use crate::config::{Config, ShareAccess};
use crate::db::create_private;
use crate::db::shares::{SELECTOR_LENGTH, Selector};

const KEY_FILE: &str = "share.key";
/// The block size of SHA-256, which HMAC takes as it is.
const KEY_LENGTH: usize = 64;
const SIGNATURE_LENGTH: usize = 32;

/// The longest description of a share, in characters.
pub const MAX_DESCRIPTION_LENGTH: usize = 1000;
/// The most songs in one share.
pub const MAX_SONGS: usize = 1000;

pub struct Links {
    signer: Hmac<Sha256>,
    public_url: String,
}

impl Links {
    /// Reads the key, or creates it the first time. `None` if sharing is off.
    pub fn open(config: &Config) -> Result<Option<Arc<Self>>, String> {
        if config.shares.access == ShareAccess::Off {
            return Ok(None);
        }
        let path = config.data_dir.join(KEY_FILE);
        let key = read_or_create(&path)?;
        Ok(Some(Arc::new(Self::new(key, &config.public_url))))
    }

    fn new(key: [u8; KEY_LENGTH], public_url: &str) -> Self {
        Self {
            signer: Hmac::new(&key.into()),
            public_url: public_url.to_owned(),
        }
    }

    pub fn url(&self, selector: &Selector) -> String {
        let signature = self.signer.clone().chain_update(selector).finalize();
        let mut bytes = selector.to_vec();
        bytes.extend_from_slice(&signature.into_bytes());
        let token = BASE64_URL_SAFE_NO_PAD.encode(bytes);
        format!("{}{}", self.public_url, path(&token))
    }

    /// The selector in a link's token, if this server signed it.
    pub fn verify(&self, token: &str) -> Option<Selector> {
        let (selector, signature) = decode(token)?;
        let signer = self.signer.clone().chain_update(selector);
        // Takes the same time wherever the first difference is.
        signer.verify_slice(&signature).ok()?;
        Some(selector)
    }
}

pub fn new_selector() -> Result<Selector, getrandom::Error> {
    let mut selector = [0; SELECTOR_LENGTH];
    getrandom::fill(&mut selector)?;
    Ok(selector)
}

/// The page of a share.
pub fn path(token: &str) -> String {
    format!("/share/{token}")
}

/// Whether the text has the form of a token. It then has only letters, digits, `-` and `_`.
pub fn is_token(text: &str) -> bool {
    decode(text).is_some()
}

fn decode(token: &str) -> Option<(Selector, [u8; SIGNATURE_LENGTH])> {
    let bytes = BASE64_URL_SAFE_NO_PAD.decode(token).ok()?;
    let (selector, signature) = bytes.split_at_checked(SELECTOR_LENGTH)?;
    Some((selector.try_into().ok()?, signature.try_into().ok()?))
}

fn read_or_create(path: &Path) -> Result<[u8; KEY_LENGTH], String> {
    let failed = |verb, error: &io::Error, access| {
        let problem = explain(error, path, access);
        format!(
            "cannot {verb} the key for shares {}: {problem}",
            path.display()
        )
    };
    match fs::read(path) {
        Ok(bytes) => bytes.try_into().map_err(|_| {
            format!(
                "the key for shares {} is damaged. Delete it to get a new one. The links that \
                 people already have then stop working.",
                path.display()
            )
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut key = [0; KEY_LENGTH];
            getrandom::fill(&mut key)
                .map_err(|error| format!("cannot create a key for shares: {error}"))?;
            create_private(path)
                .and_then(|mut file| {
                    file.write_all(&key)?;
                    file.sync_all()
                })
                .map_err(|error| failed("create", &error, Access::Write))?;
            Ok(key)
        }
        Err(error) => Err(failed("read", &error, Access::Read)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SELECTOR: Selector = [7; SELECTOR_LENGTH];

    fn token(links: &Links) -> String {
        let url = links.url(&SELECTOR);
        url.strip_prefix("https://a.example/share/")
            .unwrap()
            .to_owned()
    }

    #[test]
    fn only_links_signed_with_the_key_are_accepted() {
        let links = Links::new([1; KEY_LENGTH], "https://a.example");
        let token = token(&links);
        assert_eq!(token.len(), 64);
        assert!(is_token(&token));
        assert_eq!(links.verify(&token), Some(SELECTOR));
        let other = Links::new([2; KEY_LENGTH], "https://a.example");
        assert_eq!(other.verify(&token), None);

        // Any changed character spoils it.
        for index in 0..token.len() {
            let mut bytes = token.clone().into_bytes();
            bytes[index] = if bytes[index] == b'A' { b'B' } else { b'A' };
            assert_eq!(links.verify(std::str::from_utf8(&bytes).unwrap()), None);
        }
    }

    #[test]
    fn other_texts_are_not_tokens() {
        let links = Links::new([1; KEY_LENGTH], "https://a.example");
        let token = token(&links);
        for text in [
            "",
            "sh-1",
            "/evil.example",
            &token[1..],
            &format!("{token}AAAA"),
            &format!("{token}="),
            &format!("{}/..", &token[3..]),
        ] {
            assert!(!is_token(text), "{text}");
            assert_eq!(links.verify(text), None, "{text}");
        }
    }

    #[test]
    fn the_key_is_created_once_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        let key = read_or_create(&path).unwrap();
        assert_ne!(key, [0; KEY_LENGTH]);
        assert_eq!(read_or_create(&path).unwrap(), key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::write(&path, "short").unwrap();
        assert!(read_or_create(&path).unwrap_err().contains("damaged"));
    }
}
