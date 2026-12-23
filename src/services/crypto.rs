//! Encryption at rest for OpenRouter keys: AES-256-GCM, reversible because the server needs
//! the original for outbound calls.
//!
//! The AES key is derived per stored row, from `ENCRYPTION_KEY` and that row's own random
//! salt, through scrypt. The cost is not configurable: a derivation an environment variable
//! can cheapen fails silently.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

use super::cpu;

type Key = [u8; 32];

const SCRYPT: &str = "scrypt";
/// One unsalted pass, used before scrypt. Rows written with it are still read, and
/// `user_keys` rewrites them.
const LEGACY_SHA256: &str = "sha256";

const TAG_LENGTH: usize = 16;
const CACHE_LIMIT: usize = 64;

/// One encrypted value as `user_openrouter_keys` stores it. Everything is base64.
#[derive(Clone, sqlx::FromRow)]
pub struct Sealed {
    #[sqlx(rename = "key_ciphertext")]
    pub ciphertext: String,
    #[sqlx(rename = "key_iv")]
    pub iv: String,
    #[sqlx(rename = "key_auth_tag")]
    pub auth_tag: String,
    /// None on a row written before scrypt, as is `kdf`.
    #[sqlx(rename = "key_salt")]
    pub salt: Option<String>,
    #[sqlx(rename = "key_kdf")]
    pub kdf: Option<String>,
}

impl Sealed {
    pub fn is_legacy(&self) -> bool {
        self.kdf.as_deref().unwrap_or("").is_empty()
    }
}

pub struct Vault {
    secret: Arc<str>,
    /// Derived keys by salt, most recently used last. A derivation costs about 100 ms and
    /// 32 MiB, and the secret cannot change while the process runs.
    derived: Mutex<VecDeque<(Vec<u8>, Key)>>,
}

impl Vault {
    pub fn new(secret: &str) -> Self {
        Self { secret: secret.into(), derived: Mutex::default() }
    }

    pub async fn encrypt(&self, plaintext: &str) -> Result<Sealed, String> {
        let salt: [u8; 16] = rand::random();
        let iv: [u8; 12] = rand::random();
        // Not cached: a salt invented just now cannot be a hit, and would evict one that can.
        let key = self.scrypt(salt.to_vec()).await?;
        let mut sealed =
            cipher(&key).encrypt(&iv.into(), plaintext.as_bytes()).map_err(|_| "encryption failed")?;
        let tag = sealed.split_off(sealed.len() - TAG_LENGTH);
        Ok(Sealed {
            ciphertext: STANDARD.encode(sealed),
            iv: STANDARD.encode(iv),
            auth_tag: STANDARD.encode(tag),
            salt: Some(STANDARD.encode(salt)),
            kdf: Some(SCRYPT.to_owned()),
        })
    }

    /// Fails when the data was changed, the secret was rotated, or the derivation is unknown.
    pub async fn decrypt(&self, sealed: &Sealed) -> Result<String, String> {
        let decode = |text: &str| STANDARD.decode(text).map_err(|_| "stored key is not base64".to_owned());
        let key = match sealed.kdf.as_deref().filter(|kdf| !kdf.is_empty()).unwrap_or(LEGACY_SHA256) {
            SCRYPT => {
                let salt = sealed.salt.as_deref().ok_or("This key is marked scrypt but carries no salt")?;
                self.derive(decode(salt)?).await?
            }
            LEGACY_SHA256 => Sha256::digest(self.secret.as_bytes()).into(),
            // Named rather than guessed at: this is a corrupt row or a downgrade attempt.
            other => return Err(format!("Unknown key derivation function: {other}")),
        };
        let iv: [u8; 12] = decode(&sealed.iv)?.try_into().map_err(|_| "stored key has a malformed IV")?;
        let mut data = decode(&sealed.ciphertext)?;
        let tag = decode(&sealed.auth_tag)?;
        if tag.len() != TAG_LENGTH {
            return Err("stored key has a malformed tag".to_owned());
        }
        data.extend(tag);
        let plaintext = cipher(&key)
            .decrypt(&iv.into(), data.as_slice())
            .map_err(|_| "stored key does not authenticate: it was changed, or ENCRYPTION_KEY was rotated")?;
        String::from_utf8(plaintext).map_err(|_| "stored key is not text".to_owned())
    }

    async fn derive(&self, salt: Vec<u8>) -> Result<Key, String> {
        if let Some(key) = self.cached(&salt) {
            return Ok(key);
        }
        let key = self.scrypt(salt.clone()).await?;
        let mut derived = self.derived.lock().unwrap();
        derived.push_back((salt, key));
        if derived.len() > CACHE_LIMIT {
            derived.pop_front();
        }
        Ok(key)
    }

    fn cached(&self, salt: &[u8]) -> Option<Key> {
        let mut derived = self.derived.lock().unwrap();
        let index = derived.iter().position(|(known, _)| known == salt)?;
        let hit = derived.remove(index)?;
        let key = hit.1;
        derived.push_back(hit);
        Some(key)
    }

    async fn scrypt(&self, salt: Vec<u8>) -> Result<Key, String> {
        let secret = self.secret.clone();
        let derive = move || {
            let params = scrypt::Params::new(15, 8, 1).map_err(|err| err.to_string())?;
            let mut key = Key::default();
            scrypt::scrypt(secret.as_bytes(), &salt, &params, &mut key).map_err(|err| err.to_string())?;
            Ok(key)
        };
        cpu::run(derive).await?
    }
}

fn cipher(key: &Key) -> Aes256Gcm {
    Aes256Gcm::new(key.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by the Node.js server with this secret, one row per derivation.
    const SECRET: &str = "compat-secret";
    const PLAINTEXT: &str = "sk-or-compat-ไทย";

    fn row(ciphertext: &str, iv: &str, auth_tag: &str, salt: Option<&str>, kdf: Option<&str>) -> Sealed {
        Sealed {
            ciphertext: ciphertext.into(),
            iv: iv.into(),
            auth_tag: auth_tag.into(),
            salt: salt.map(Into::into),
            kdf: kdf.map(Into::into),
        }
    }

    #[tokio::test]
    async fn opens_what_the_node_server_stored() {
        let vault = Vault::new(SECRET);
        let scrypt = row(
            "psYj1+FzRdaeQjDzABGRiTHWjUQjtA==",
            "jBlep0sCatUtaYWP",
            "gKIMg7UBoxuQY0MBSARYuQ==",
            Some("IrMA4a6oj5vOZwoI47OoFg=="),
            Some("scrypt"),
        );
        let legacy = row(
            "KzZd8GcckqaV06t/8Ud1QyRz4ALqPw==",
            "D+a+Pa4o+9Parl8P",
            "QfIzsuG4S6CNMCo7EYsCCg==",
            None,
            None,
        );
        assert_eq!(vault.decrypt(&scrypt).await.unwrap(), PLAINTEXT);
        assert_eq!(vault.decrypt(&legacy).await.unwrap(), PLAINTEXT);
        assert!(legacy.is_legacy() && !scrypt.is_legacy());
        assert!(Vault::new("rotated").decrypt(&scrypt).await.is_err());
        assert!(Vault::new("rotated").decrypt(&legacy).await.is_err());
    }

    #[tokio::test]
    async fn round_trips_under_a_fresh_salt_and_iv() {
        let vault = Vault::new(SECRET);
        let (first, second) =
            (vault.encrypt("secret").await.unwrap(), vault.encrypt("secret").await.unwrap());
        assert_ne!(first.salt, second.salt);
        assert_ne!(first.iv, second.iv);
        assert_eq!(first.kdf.as_deref(), Some(SCRYPT));
        assert_eq!(vault.decrypt(&first).await.unwrap(), "secret");
        assert_eq!(vault.derived.lock().unwrap().len(), 1, "reading caches the derived key");
    }

    #[tokio::test]
    async fn refuses_a_row_that_was_changed() {
        let vault = Vault::new(SECRET);
        let good = vault.encrypt("secret").await.unwrap();
        let other = vault.encrypt("secret").await.unwrap();
        for bad in [
            Sealed { ciphertext: other.ciphertext.clone(), ..good.clone() },
            Sealed { iv: other.iv.clone(), ..good.clone() },
            Sealed { auth_tag: other.auth_tag.clone(), ..good.clone() },
            Sealed { auth_tag: String::new(), ..good.clone() },
            Sealed { salt: other.salt.clone(), ..good.clone() },
            Sealed { salt: None, ..good.clone() },
            Sealed { kdf: None, ..good.clone() },
        ] {
            assert!(vault.decrypt(&bad).await.is_err());
        }
        let unknown = Sealed { kdf: Some("rot13".into()), ..good };
        assert!(vault.decrypt(&unknown).await.unwrap_err().contains("rot13"));
    }
}
