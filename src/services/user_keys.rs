use sqlx::PgPool;
use uuid::Uuid;

use super::crypto::{Sealed, Vault};
use crate::http::error::ApiError;

/// The caller's own OpenRouter key, decrypted. There is no server-owned key to fall back to,
/// so a user without one is refused. `before` names what they were trying to do.
pub async fn require(db: &PgPool, vault: &Vault, user: Uuid, before: &str) -> Result<String, ApiError> {
    let sealed: Option<Sealed> = sqlx::query_as(
        "SELECT key_ciphertext, key_iv, key_auth_tag, key_salt, key_kdf
           FROM user_openrouter_keys
          WHERE user_id = $1",
    )
    .bind(user)
    .fetch_optional(db)
    .await?;
    let Some(sealed) = sealed else {
        return Err(ApiError::new(
            axum::http::StatusCode::PRECONDITION_FAILED,
            format!(
                "No OpenRouter API key configured for your account. Add your own key in the \
                 web app (Profile → OpenRouter API key) before {before}."
            ),
        ));
    };

    let api_key = vault.decrypt(&sealed).await.map_err(ApiError::internal)?;
    if sealed.is_legacy()
        && let Err(err) = upgrade(db, vault, user, &api_key).await
    {
        // The key was read, so the request goes on, and the next read tries this again.
        eprintln!("[user_keys] the stored key for user {user} stays on the old derivation: {err}");
    }
    Ok(api_key)
}

/// Rewrite a key stored before scrypt. `updated_at` is left alone, because it records when
/// the user set the key.
async fn upgrade(db: &PgPool, vault: &Vault, user: Uuid, api_key: &str) -> Result<(), String> {
    let sealed = vault.encrypt(api_key).await?;
    sqlx::query(
        "UPDATE user_openrouter_keys
            SET key_ciphertext = $2, key_iv = $3, key_auth_tag = $4, key_salt = $5, key_kdf = $6
          WHERE user_id = $1",
    )
    .bind(user)
    .bind(sealed.ciphertext)
    .bind(sealed.iv)
    .bind(sealed.auth_tag)
    .bind(sealed.salt)
    .bind(sealed.kdf)
    .execute(db)
    .await
    .map(|_| ())
    .map_err(|err| err.to_string())
}
