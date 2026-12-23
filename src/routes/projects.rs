//! Projects and their members, for the web app. A project is a row of `documents`, and the
//! API calls it a document.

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
        access::{self, Access, Document},
        members::{self, Member},
        roles::Role,
    },
};

const INVALID_ID: &str = "Invalid document id";
const NOT_FOUND: &str = "Document not found";

#[derive(Serialize, sqlx::FromRow)]
struct ProjectSummary {
    id: Uuid,
    title: String,
    summary: Option<String>,
    owner_id: Uuid,
    is_owner: bool,
    role: String,
    created_at: Option<Timestamp>,
    updated_at: Option<Timestamp>,
    chunk_count: i32,
    file_count: i32,
}

/// `GET /api/documents`. Every project the caller owns or belongs to.
pub async fn list(State(app): State<Arc<App>>, user: SessionUser) -> Result<Json<Value>, ApiError> {
    let documents: Vec<ProjectSummary> = sqlx::query_as(
        "SELECT d.id, d.title, d.summary, d.owner_id,
                (d.owner_id = $1) AS is_owner,
                COALESCE(dm.role, 'owner') AS role,
                d.created_at, d.updated_at,
                (SELECT COUNT(*)::int FROM document_chunks dc WHERE dc.document_id = d.id) AS chunk_count,
                (SELECT COUNT(*)::int FROM document_files df WHERE df.document_id = d.id) AS file_count
           FROM documents d
           LEFT JOIN document_members dm ON dm.document_id = d.id AND dm.user_id = $1
          WHERE d.owner_id = $1 OR dm.user_id = $1
          ORDER BY d.updated_at DESC",
    )
    .bind(user.id)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "total": documents.len(), "documents": documents })))
}

#[derive(Serialize, sqlx::FromRow)]
struct CreatedProject {
    id: Uuid,
    title: String,
    summary: Option<String>,
    owner_id: Uuid,
    created_at: Timestamp,
    updated_at: Timestamp,
    #[sqlx(skip)]
    chunk_count: i32,
    is_owner: bool,
    role: String,
}

/// `POST /api/documents` with `{ title, summary? }`
pub async fn create(
    State(app): State<Arc<App>>,
    user: SessionUser,
    body: Fields,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let title = body.filled("title").ok_or_else(|| ApiError::bad_request("title is required"))?;
    let document: CreatedProject = sqlx::query_as(
        "INSERT INTO documents (owner_id, title, summary)
         VALUES ($1, $2, $3)
         RETURNING id, title, summary, owner_id, created_at, updated_at, TRUE AS is_owner, 'owner' AS role",
    )
    .bind(user.id)
    .bind(title)
    .bind(body.filled("summary"))
    .fetch_one(&app.db)
    .await?;
    Ok((StatusCode::CREATED, Json(json!({ "document": document }))))
}

/// `GET /api/documents/{id}`
pub async fn read(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let access = readable(&app, &id, &user).await?;
    Ok(Json(json!({
        "isOwner": access.is_owner,
        "role": if access.is_owner { Some("owner") } else { access.member_role.as_deref() },
        "canEdit": access.can_write(),
        "document": access.document,
    })))
}

/// `PUT /api/documents/{id}` with `{ title?, summary? }`. Changes only what was sent.
pub async fn update(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
    body: Fields,
) -> Result<Json<Value>, ApiError> {
    let id = access::parse_id(&id, INVALID_ID)?;
    let access = access::load(&app.db, id, user.id, NOT_FOUND).await?;
    if !access.can_write() {
        return Err(ApiError::forbidden("Only the project owner or an admin can edit this project"));
    }
    if !body.has("title") && !body.has("summary") {
        return Err(ApiError::bad_request("Provide title and/or summary to update"));
    }
    let title = body.filled("title");
    if body.has("title") && title.is_none() {
        return Err(ApiError::bad_request("title cannot be empty"));
    }
    let summary = if body.has("summary") { body.filled("summary") } else { access.document.summary };

    let document: Document = sqlx::query_as(
        "UPDATE documents
            SET title = $2, summary = $3, updated_at = CURRENT_TIMESTAMP
          WHERE id = $1
          RETURNING id, title, summary, owner_id, embedding_model, created_at, updated_at",
    )
    .bind(id)
    .bind(title.unwrap_or(access.document.title))
    .bind(summary)
    .fetch_one(&app.db)
    .await?;
    Ok(Json(json!({ "document": document })))
}

/// `GET /api/documents/{id}/members`. The owner, then everyone the project is shared with.
pub async fn members(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let access = readable(&app, &id, &user).await?;
    let document = &access.document;
    let owner: Option<Member> = sqlx::query_as(
        "SELECT id AS user_id, username, email, 'owner' AS role, $2 AS added_at FROM users WHERE id = $1",
    )
    .bind(document.owner_id)
    .bind(document.created_at)
    .fetch_optional(&app.db)
    .await?;
    let members: Vec<Member> = sqlx::query_as(
        "SELECT u.id AS user_id, u.username, u.email, dm.role, dm.added_at
           FROM document_members dm
           JOIN users u ON u.id = dm.user_id
          WHERE dm.document_id = $1
          ORDER BY dm.added_at ASC",
    )
    .bind(document.id)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({
        "document": { "id": document.id, "title": document.title },
        "owner": owner,
        "members": members,
        "canManage": access.can_administer(),
    })))
}

/// `POST /api/documents/{id}/members` with `{ identifier, role? }`
pub async fn add_member(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
    body: Fields,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let id = access::parse_id(&id, INVALID_ID)?;
    let (identifier, role) = member_form(&body)?;
    let access = access::load(&app.db, id, user.id, NOT_FOUND).await?;
    if !access.can_administer() {
        return Err(ApiError::forbidden("Only the project owner or an admin can add members"));
    }
    // Does not repeat the identifier: this is where a signed-in user could otherwise read
    // the user table one guess at a time.
    let person = members::find_person(&app.db, &identifier)
        .await?
        .ok_or_else(|| ApiError::not_found("No user matches that username or email"))?;
    if person.id == access.document.owner_id {
        return Err(ApiError::conflict("That user already owns this document"));
    }
    let member = members::upsert(&app.db, id, person, role).await?;
    Ok((StatusCode::CREATED, Json(json!({ "member": member }))))
}

/// Read `{ identifier, role? }`, which the MCP route takes too.
pub fn member_form(body: &Fields) -> Result<(String, Role), ApiError> {
    let identifier = body
        .filled("identifier")
        .ok_or_else(|| ApiError::bad_request("identifier (username or email) is required"))?;
    let role = if body.has("role") {
        let named = body.text("role").and_then(|name| Role::parse(&name));
        named.ok_or_else(|| ApiError::bad_request(format!("role must be one of: {}", Role::NAMES)))?
    } else {
        Role::Editor
    };
    Ok((identifier, role))
}

/// `DELETE /api/documents/{id}/members/{user}`
pub async fn remove_member(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path((id, member)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let id = access::parse_id(&id, "Invalid id")?;
    let member = access::parse_id(&member, "Invalid id")?;
    let access = access::load(&app.db, id, user.id, NOT_FOUND).await?;
    if !access.can_administer() {
        return Err(ApiError::forbidden("Only the project owner or an admin can remove members"));
    }

    // Losing the membership already stops their token. Deactivating it as well stops it
    // working again if they are added back later.
    let mut tx = app.db.begin().await?;
    let removed = sqlx::query("DELETE FROM document_members WHERE document_id = $1 AND user_id = $2")
        .bind(id)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    if removed.rows_affected() == 0 {
        return Err(ApiError::not_found("Member not found on this document"));
    }
    sqlx::query(
        "UPDATE api_tokens SET is_active = FALSE WHERE project_id = $1 AND user_id = $2 AND is_active",
    )
    .bind(id)
    .bind(member)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn readable(app: &App, id: &str, user: &SessionUser) -> Result<Access, ApiError> {
    let id = access::parse_id(id, INVALID_ID)?;
    let access = access::load(&app.db, id, user.id, NOT_FOUND).await?;
    if !access.can_read() {
        return Err(ApiError::forbidden("You do not have access to this document"));
    }
    Ok(access)
}
