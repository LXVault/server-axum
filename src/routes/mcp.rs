//! The project a token is bound to, for the MCP server.
//!
//! The acting user and the project come from `ProjectToken` and from nowhere else. Never add
//! a route here that takes a project id, a user id or the caller's role as an argument.

use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::projects::member_form;
use crate::{
    app::App,
    db::Timestamp,
    http::{auth::ProjectToken, body::Fields, error::ApiError},
    services::{
        access::{self, Access, Document},
        audit::{self, Entry},
        coverage, embeddings, members,
    },
};

const NOT_FOUND: &str = "Project not found";

/// Record what a token was used for.
pub async fn record(
    app: &App,
    token: &ProjectToken,
    action: &str,
    table: &str,
    id: Uuid,
    details: Option<Value>,
) {
    let entry = Entry {
        user_id: token.user_id,
        token_id: Some(token.token_id),
        action,
        table,
        resource_id: id,
        details,
    };
    audit::record(&app.db, entry).await;
}

/// Refuse a token whose user may not write. Call this before anything that spends the user's
/// OpenRouter credits.
pub async fn assert_can_write(app: &App, token: &ProjectToken) -> Result<Access, ApiError> {
    let access = access::load(&app.db, token.project_id, token.user_id, NOT_FOUND).await?;
    if !access.can_write() {
        return Err(ApiError::forbidden(
            "Forbidden: writing requires the project owner, or an editor or admin role",
        ));
    }
    Ok(access)
}

/// `GET /api/mcp/me`
pub async fn whoami(State(app): State<Arc<App>>, token: ProjectToken) -> Json<Value> {
    record(&app, &token, "mcp.whoami", "documents", token.project_id, None).await;
    Json(json!({
        "user": { "id": token.user_id, "username": token.username },
        "project": { "id": token.project_id, "title": token.project_title },
        "tokenId": token.token_id,
    }))
}

#[derive(Serialize)]
struct ProjectDetails {
    #[serde(flatten)]
    project: ProjectText,
    embedding_model: String,
    created_at: Option<Timestamp>,
    chunk_count: i32,
    searchable_chunk_count: i32,
    chunks_awaiting_embedding: i32,
}

/// `GET /api/mcp/project`. Says how much search can reach, so an assistant can explain an
/// empty result.
pub async fn get_project(State(app): State<Arc<App>>, token: ProjectToken) -> Result<Json<Value>, ApiError> {
    let access = access::load(&app.db, token.project_id, token.user_id, NOT_FOUND).await?;
    let model = embeddings::normalize_model(&access.document.embedding_model);
    let coverage = coverage::of_model(&app.db, token.project_id, model.as_deref()).await?;
    record(&app, &token, "mcp.get_project", "documents", token.project_id, None).await;
    let Document { id, title, summary, embedding_model, created_at, updated_at, .. } = access.document;
    let project = ProjectDetails {
        project: ProjectText { id, title, summary, updated_at },
        embedding_model,
        created_at,
        chunk_count: coverage.total,
        searchable_chunk_count: coverage.embedded,
        chunks_awaiting_embedding: coverage.pending,
    };
    Ok(Json(json!({ "project": project })))
}

/// `POST /api/mcp/projects`, always refused.
///
/// Not a role question: a token is issued for one project, and creating another is outside
/// that whatever role its user has. A person does it in the web app.
pub async fn refuse_project_creation(_: ProjectToken) -> ApiError {
    ApiError::forbidden(
        "A project API token cannot create a project. Create one in the web app, then mint a token \
         for it from that project's Access Tokens page.",
    )
}

#[derive(Serialize, sqlx::FromRow)]
struct ProjectText {
    id: Uuid,
    title: String,
    summary: Option<String>,
    updated_at: Option<Timestamp>,
}

/// `PUT /api/mcp/project/title` with `{ title }`
pub async fn set_title(
    State(app): State<Arc<App>>,
    token: ProjectToken,
    body: Fields,
) -> Result<Json<Value>, ApiError> {
    let title = body.filled("title").ok_or_else(|| ApiError::bad_request("title is required"))?;
    assert_can_write(&app, &token).await?;
    let project: ProjectText = sqlx::query_as(
        "UPDATE documents SET title = $2, updated_at = CURRENT_TIMESTAMP
          WHERE id = $1
          RETURNING id, title, summary, updated_at",
    )
    .bind(token.project_id)
    .bind(title)
    .fetch_one(&app.db)
    .await?;
    let details = json!({ "title": project.title });
    record(&app, &token, "mcp.change_project_title", "documents", project.id, Some(details)).await;
    Ok(Json(json!({ "project": project })))
}

/// `PUT /api/mcp/project/description` with `{ description }`. Blank clears it.
pub async fn set_description(
    State(app): State<Arc<App>>,
    token: ProjectToken,
    body: Fields,
) -> Result<Json<Value>, ApiError> {
    if body.text("description").is_none() {
        return Err(ApiError::bad_request("description is required"));
    }
    assert_can_write(&app, &token).await?;
    let project: ProjectText = sqlx::query_as(
        "UPDATE documents SET summary = $2, updated_at = CURRENT_TIMESTAMP
          WHERE id = $1
          RETURNING id, title, summary, updated_at",
    )
    .bind(token.project_id)
    .bind(body.filled("description"))
    .fetch_one(&app.db)
    .await?;
    let length = project.summary.as_deref().map_or(0, |summary| summary.chars().count());
    let details = json!({ "length": length });
    record(&app, &token, "mcp.change_project_description", "documents", project.id, Some(details)).await;
    Ok(Json(json!({ "project": project })))
}

/// `POST /api/mcp/project/members` with `{ identifier, role? }`
pub async fn add_member(
    State(app): State<Arc<App>>,
    token: ProjectToken,
    body: Fields,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (identifier, role) = member_form(&body)?;
    let access = access::load(&app.db, token.project_id, token.user_id, NOT_FOUND).await?;
    if !access.can_administer() {
        return Err(ApiError::forbidden("Forbidden: you must be the project owner or an admin"));
    }
    let person = members::find_person(&app.db, &identifier)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("No user found matching \"{identifier}\"")))?;
    if person.id == access.document.owner_id {
        return Err(ApiError::conflict("That user already owns this project"));
    }
    let member = members::upsert(&app.db, token.project_id, person, role).await?;
    let details = json!({ "addedUserId": member.user_id, "role": member.role });
    record(&app, &token, "mcp.add_member", "document_members", token.project_id, Some(details)).await;
    Ok((StatusCode::CREATED, Json(json!({ "member": member }))))
}
