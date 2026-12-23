use tokio::sync::OnceCell;

use super::cpu;

pub struct Passwords {
    cost: u32,
    /// The hash of a password nobody holds.
    decoy: OnceCell<String>,
}

impl Passwords {
    pub fn new(cost: u32) -> Self {
        Self { cost, decoy: OnceCell::new() }
    }

    pub async fn hash(&self, password: String) -> Result<String, String> {
        let cost = self.cost;
        cpu::run(move || bcrypt::hash(password, cost)).await?.map_err(|err| err.to_string())
    }

    /// Compare a password with a stored hash, or with a decoy when there is no account.
    ///
    /// Both cases cost one bcrypt comparison. Answering early for a missing account would be
    /// about a hundred times faster, which tells a caller which accounts exist however
    /// generic the message is.
    pub async fn matches(&self, password: String, stored: Option<String>) -> Result<bool, String> {
        let make_decoy = || self.hash(super::api_tokens::generate());
        let decoy = self.decoy.get_or_try_init(make_decoy).await?.clone();
        let exists = stored.is_some();
        let hash = stored.unwrap_or(decoy);
        let equal = cpu::run(move || bcrypt::verify(password, &hash).unwrap_or(false)).await?;
        Ok(exists && equal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn accepts_hashes_the_node_server_wrote() {
        // bcryptjs, cost 4, password "passw0rd!!".
        let stored = "$2b$04$GWVl4R3CZe40S1vNRZQZuu.kZ1JUkQ3qbbhGT0PzmIE77XvXEwk0.".to_owned();
        let passwords = Passwords::new(4);
        assert!(passwords.matches("passw0rd!!".into(), Some(stored.clone())).await.unwrap());
        assert!(!passwords.matches("wrong".into(), Some(stored)).await.unwrap());
        assert!(!passwords.matches("passw0rd!!".into(), None).await.unwrap());
        assert!(!passwords.matches("x".into(), Some("not a hash".into())).await.unwrap());
    }

    #[tokio::test]
    async fn hashes_long_passwords_as_bcryptjs_does() {
        // Only the first 72 bytes count.
        let passwords = Passwords::new(4);
        let hash = passwords.hash("x".repeat(100)).await.unwrap();
        assert!(hash.starts_with("$2b$04$"));
        assert!(passwords.matches("x".repeat(72), Some(hash)).await.unwrap());
    }
}
