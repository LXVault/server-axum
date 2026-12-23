use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::App,
    db::Timestamp,
    http::{auth::SessionUser, body::Fields, error::ApiError},
};

#[derive(Serialize, sqlx::FromRow)]
struct Profile {
    id: Uuid,
    username: String,
    email: String,
    created_at: Timestamp,
    updated_at: Timestamp,
}

/// `GET /api/profile`
pub async fn profile(State(app): State<Arc<App>>, user: SessionUser) -> Result<Json<Value>, ApiError> {
    let profile: Profile =
        sqlx::query_as("SELECT id, username, email, created_at, updated_at FROM users WHERE id = $1")
            .bind(user.id)
            .fetch_optional(&app.db)
            .await?
            .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(json!({ "user": profile })))
}

#[derive(sqlx::FromRow)]
struct KeyHint {
    key_last4: Option<String>,
    updated_at: Timestamp,
}

/// `GET /api/me/openrouter-key`. The key itself is never returned.
pub async fn key_status(State(app): State<Arc<App>>, user: SessionUser) -> Result<Json<Value>, ApiError> {
    let hint: Option<KeyHint> =
        sqlx::query_as("SELECT key_last4, updated_at FROM user_openrouter_keys WHERE user_id = $1")
            .bind(user.id)
            .fetch_optional(&app.db)
            .await?;
    Ok(Json(json!({
        "configured": hint.is_some(),
        "last4": hint.as_ref().and_then(|hint| hint.key_last4.as_deref()),
        "updatedAt": hint.as_ref().map(|hint| hint.updated_at),
    })))
}

/// `PUT /api/me/openrouter-key` with `{ apiKey }`. Replaces any previous key.
pub async fn set_key(
    State(app): State<Arc<App>>,
    user: SessionUser,
    body: Fields,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let api_key = body.filled("apiKey").ok_or_else(|| ApiError::bad_request("apiKey is required"))?;
    let length = api_key.chars().count();
    if length < 8 {
        return Err(ApiError::bad_request("apiKey looks too short to be valid"));
    }
    let last4: String = api_key.chars().skip(length - 4).collect();
    let sealed = app.vault.encrypt(&api_key).await.map_err(ApiError::internal)?;

    let hint: KeyHint = sqlx::query_as(
        "INSERT INTO user_openrouter_keys
           (user_id, key_ciphertext, key_iv, key_auth_tag, key_salt, key_kdf, key_last4, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, CURRENT_TIMESTAMP)
         ON CONFLICT (user_id)
         DO UPDATE SET key_ciphertext = EXCLUDED.key_ciphertext,
                       key_iv         = EXCLUDED.key_iv,
                       key_auth_tag   = EXCLUDED.key_auth_tag,
                       key_salt       = EXCLUDED.key_salt,
                       key_kdf        = EXCLUDED.key_kdf,
                       key_last4      = EXCLUDED.key_last4,
                       updated_at     = CURRENT_TIMESTAMP
         RETURNING key_last4, updated_at",
    )
    .bind(user.id)
    .bind(sealed.ciphertext)
    .bind(sealed.iv)
    .bind(sealed.auth_tag)
    .bind(sealed.salt)
    .bind(sealed.kdf)
    .bind(last4)
    .fetch_one(&app.db)
    .await?;
    let status = json!({ "configured": true, "last4": hint.key_last4, "updatedAt": hint.updated_at });
    Ok((StatusCode::CREATED, Json(status)))
}

/// `DELETE /api/me/openrouter-key`
pub async fn delete_key(State(app): State<Arc<App>>, user: SessionUser) -> Result<StatusCode, ApiError> {
    let deleted = sqlx::query("DELETE FROM user_openrouter_keys WHERE user_id = $1")
        .bind(user.id)
        .execute(&app.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError::not_found("No OpenRouter key configured"));
    }
    Ok(StatusCode::NO_CONTENT)
}
