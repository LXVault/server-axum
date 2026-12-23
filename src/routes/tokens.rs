//! Project tokens: what a person gives their assistant. One per user per project.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::App,
    db::Timestamp,
    http::{auth::SessionUser, body::Fields, error::ApiError},
    services::{
        access::{self, Access},
        api_tokens,
    },
};

const INVALID_ID: &str = "Invalid project id";
/// A token can be revoked at any time. This ends the ones nobody revokes.
const LIFETIME_DAYS: i32 = 90;
const MAX_NAME_LENGTH: usize = 100;

#[derive(Serialize, sqlx::FromRow)]
struct TokenInfo {
    id: Uuid,
    project_id: Uuid,
    token_name: String,
    is_active: Option<bool>,
    expires_at: Option<Timestamp>,
    last_used_at: Option<Timestamp>,
    created_at: Option<Timestamp>,
}

#[derive(Serialize, sqlx::FromRow)]
struct ListedToken {
    #[serde(flatten)]
    #[sqlx(flatten)]
    info: TokenInfo,
    project_title: String,
}

/// `GET /api/tokens`. Every token the caller holds, never its value.
pub async fn list(State(app): State<Arc<App>>, user: SessionUser) -> Result<Json<Value>, ApiError> {
    let tokens: Vec<ListedToken> = sqlx::query_as(
        "SELECT t.id, t.project_id, d.title AS project_title, t.token_name, t.is_active,
                t.expires_at, t.last_used_at, t.created_at
           FROM api_tokens t
           JOIN documents d ON d.id = t.project_id
          WHERE t.user_id = $1
          ORDER BY t.created_at DESC",
    )
    .bind(user.id)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "total": tokens.len(), "tokens": tokens })))
}

/// `GET /api/documents/{id}/token`. The caller's own token for this project, or null.
pub async fn read(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let access = readable(&app, &id, &user).await?;
    let token: Option<TokenInfo> = sqlx::query_as(
        "SELECT id, project_id, token_name, is_active, expires_at, last_used_at, created_at
           FROM api_tokens
          WHERE user_id = $1 AND project_id = $2",
    )
    .bind(user.id)
    .bind(access.document.id)
    .fetch_optional(&app.db)
    .await?;
    Ok(Json(json!({ "token": token })))
}

/// `POST /api/documents/{id}/token` with `{ name? }`. Issues a token, or replaces the one the
/// caller has, which stops working at once. The value is in this answer and nowhere else.
pub async fn issue(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
    body: Fields,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let access = readable(&app, &id, &user).await?;
    let project = &access.document;
    // The default is cut as well: a title may be longer than a token name can be.
    let name = body.filled("name").unwrap_or_else(|| format!("{} token", project.title));
    let name: String = name.chars().take(MAX_NAME_LENGTH).collect();
    let token = api_tokens::generate();
    let info: TokenInfo = sqlx::query_as(
        "INSERT INTO api_tokens (user_id, project_id, token_hash, token_name, is_active, expires_at)
         VALUES ($1, $2, $3, $4, TRUE, CURRENT_TIMESTAMP + make_interval(days => $5))
         ON CONFLICT (user_id, project_id)
         DO UPDATE SET token_hash   = EXCLUDED.token_hash,
                       token_name   = EXCLUDED.token_name,
                       is_active    = TRUE,
                       expires_at   = EXCLUDED.expires_at,
                       last_used_at = NULL,
                       created_at   = CURRENT_TIMESTAMP
         RETURNING id, project_id, token_name, is_active, last_used_at, expires_at, created_at",
    )
    .bind(user.id)
    .bind(project.id)
    .bind(api_tokens::hash(&token))
    .bind(name)
    .bind(LIFETIME_DAYS)
    .fetch_one(&app.db)
    .await?;
    let answer = json!({
        "token": token,
        "tokenInfo": info,
        "project": { "id": project.id, "title": project.title },
    });
    Ok((StatusCode::CREATED, Json(answer)))
}

/// `DELETE /api/documents/{id}/token`
pub async fn revoke(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = access::parse_id(&id, INVALID_ID)?;
    let deleted = sqlx::query("DELETE FROM api_tokens WHERE user_id = $1 AND project_id = $2")
        .bind(user.id)
        .bind(id)
        .execute(&app.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError::not_found("No token found for this project"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn readable(app: &App, id: &str, user: &SessionUser) -> Result<Access, ApiError> {
    let id = access::parse_id(id, INVALID_ID)?;
    let access = access::load(&app.db, id, user.id, "Project not found").await?;
    if !access.can_read() {
        return Err(ApiError::forbidden("You do not have access to this project"));
    }
    Ok(access)
}
