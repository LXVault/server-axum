use sha2::{Digest, Sha256};

/// Recognisable, so a leaked token is easy to spot in a log or by a scanner.
const PREFIX: &str = "mcp_";

/// A new token. The caller sees it once; only its hash is stored.
pub fn generate() -> String {
    format!("{PREFIX}{}", hex(&rand::random::<[u8; 32]>()))
}

/// One SHA-256 pass is enough here: the input is 32 random bytes, not something a person
/// chose, so there is nothing to guess.
pub fn hash(token: &str) -> String {
    hex(&Sha256::digest(token))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_prefixed_random_and_hashed_as_before() {
        let token = generate();
        assert!(token.starts_with(PREFIX) && token.len() == PREFIX.len() + 64);
        assert_ne!(token, generate());
        assert_eq!(hash("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
