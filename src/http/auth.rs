//! The two ways in, never mixed. A person signs in and presents a session; the MCP server
//! presents a project token. A handler takes `SessionUser` or `ProjectToken` as an argument,
//! so a route cannot be mounted without its check.

use std::sync::Arc;

use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, header, request::Parts},
};
use uuid::Uuid;

use super::error::ApiError;
use crate::{app::App, services::api_tokens};

/// The signed-in person behind a request.
pub struct SessionUser {
    pub id: Uuid,
}

impl FromRequestParts<Arc<App>> for SessionUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        let token = bearer(&parts.headers)
            .ok_or_else(|| ApiError::unauthorized("Missing or malformed Authorization header"))?;
        let refused = || ApiError::unauthorized("Invalid or expired token");
        let session = app.sessions.verify(token).ok_or_else(refused)?;

        // A signature only proves this server issued the token once. The user must still
        // exist, and signing out bumps `token_version`, which retires every older token.
        let version: Option<i32> = sqlx::query_scalar("SELECT token_version FROM users WHERE id = $1")
            .bind(session.user_id)
            .fetch_optional(&app.db)
            .await?;
        if version != Some(session.version) {
            return Err(refused());
        }
        Ok(Self { id: session.user_id })
    }
}

/// The project token behind a request to `/api/mcp`.
///
/// This is the only source of the acting user and the target project there. A language model
/// chooses the arguments, so an id taken from the body is one a prompt injection can set.
#[derive(sqlx::FromRow)]
pub struct ProjectToken {
    pub token_id: Uuid,
    pub user_id: Uuid,
    pub project_id: Uuid,
    pub username: String,
    pub project_title: String,
}

impl FromRequestParts<Arc<App>> for ProjectToken {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        let raw = bearer(&parts.headers)
            .or_else(|| parts.headers.get("x-api-token")?.to_str().ok())
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| ApiError::unauthorized("Missing API token"))?;

        // Checked against live membership every time, so removing a person from a project
        // stops their token on the next request.
        let token: Self = sqlx::query_as(
            "SELECT t.id AS token_id, t.user_id, t.project_id, u.username, d.title AS project_title
               FROM api_tokens t
               JOIN users u     ON u.id = t.user_id
               JOIN documents d ON d.id = t.project_id
               LEFT JOIN document_members dm
                      ON dm.document_id = t.project_id AND dm.user_id = t.user_id
              WHERE t.token_hash = $1
                AND t.is_active = TRUE
                AND (t.expires_at IS NULL OR t.expires_at > CURRENT_TIMESTAMP)
                AND (d.owner_id = t.user_id OR dm.user_id IS NOT NULL)",
        )
        .bind(api_tokens::hash(raw))
        .fetch_optional(&app.db)
        .await?
        .ok_or_else(|| ApiError::unauthorized("Invalid or revoked API token"))?;

        // Best effort, and the request does not wait for it.
        let (db, token_id) = (app.db.clone(), token.token_id);
        tokio::spawn(async move {
            let touched = sqlx::query("UPDATE api_tokens SET last_used_at = CURRENT_TIMESTAMP WHERE id = $1")
                .bind(token_id)
                .execute(&db)
                .await;
            if let Err(err) = touched {
                eprintln!("[api_tokens] last_used_at update failed: {err}");
            }
        });
        Ok(token)
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let token = headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?;
    token.split(' ').next().filter(|token| !token.is_empty())
}
