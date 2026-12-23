use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Part of what a token means, not of where it is deployed, so not configurable. Changing
/// either signs everyone out.
const ISSUER: &str = "mcp-rag-server";
const AUDIENCE: &str = "mcp-rag-server-api";

#[derive(Serialize, Deserialize)]
struct Claims {
    sub: Uuid,
    username: String,
    /// The user's `token_version` when this was signed. Tokens from before the claim existed
    /// have none, and mean 0.
    #[serde(default)]
    ver: i32,
    iat: u64,
    exp: u64,
    iss: String,
    aud: String,
}

/// What a valid session token says.
pub struct Session {
    pub user_id: Uuid,
    pub version: i32,
}

pub struct Sessions {
    signing: EncodingKey,
    verifying: DecodingKey,
    validation: Validation,
    lifetime: Duration,
}

impl Sessions {
    pub fn new(secret: &str, lifetime: Duration) -> Result<Self, String> {
        // Pinned to one algorithm, issuer and audience, so the token does not get to choose.
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_issuer(&[ISSUER]);
        validation.set_audience(&[AUDIENCE]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.leeway = 0;
        Ok(Self {
            signing: EncodingKey::from_secret(secret.as_bytes()).map_err(|err| err.to_string())?,
            verifying: DecodingKey::from_secret(secret.as_bytes()).map_err(|err| err.to_string())?,
            validation,
            lifetime,
        })
    }

    pub fn sign(&self, user_id: Uuid, username: &str, version: i32) -> Result<String, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|err| err.to_string())?;
        let claims = Claims {
            sub: user_id,
            username: username.to_owned(),
            ver: version,
            iat: now.as_secs(),
            exp: (now + self.lifetime).as_secs(),
            iss: ISSUER.to_owned(),
            aud: AUDIENCE.to_owned(),
        };
        encode(&Header::new(Algorithm::HS256), &claims, &self.signing).map_err(|err| err.to_string())
    }

    /// None when the token is invalid, expired, or not one this server signed.
    pub fn verify(&self, token: &str) -> Option<Session> {
        let claims = decode::<Claims>(token, &self.verifying, &self.validation).ok()?.claims;
        Some(Session { user_id: claims.sub, version: claims.ver })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(86_400);

    #[test]
    fn a_signed_token_verifies_and_carries_its_version() {
        let sessions = Sessions::new("secret", DAY).unwrap();
        let user = Uuid::from_u128(7);
        let token = sessions.sign(user, "alice", 4).unwrap();
        let session = sessions.verify(&token).unwrap();
        assert_eq!((session.user_id, session.version), (user, 4));
        assert!(sessions.verify(&format!("{token}x")).is_none());
        assert!(Sessions::new("other", DAY).unwrap().verify(&token).is_none());
    }

    #[test]
    fn tokens_that_are_not_this_servers_are_refused() {
        let sessions = Sessions::new("secret", DAY).unwrap();
        let key = EncodingKey::from_secret(b"secret").unwrap();
        let verify = |algorithm, change: fn(&mut serde_json::Value)| {
            let mut claims = serde_json::json!({
                "sub": Uuid::from_u128(7), "username": "alice", "iat": 1, "exp": 4_000_000_000_u64,
                "iss": ISSUER, "aud": AUDIENCE,
            });
            change(&mut claims);
            sessions.verify(&encode(&Header::new(algorithm), &claims, &key).unwrap())
        };
        assert_eq!(verify(Algorithm::HS256, |_| ()).unwrap().version, 0, "no ver claim means 0");
        assert!(verify(Algorithm::HS512, |_| ()).is_none());
        assert!(verify(Algorithm::HS256, |claims| claims["iss"] = "someone-else".into()).is_none());
        assert!(verify(Algorithm::HS256, |claims| claims["aud"] = "elsewhere".into()).is_none());
        assert!(verify(Algorithm::HS256, |claims| claims["exp"] = 2.into()).is_none());
    }
}
