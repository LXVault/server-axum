use std::sync::Arc;

use axum::{Json, extract::State};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::App,
    http::{auth::SessionUser, error::ApiError},
};

#[derive(Serialize, sqlx::FromRow)]
struct ProjectChunks {
    document_id: Uuid,
    title: String,
    chunk_count: i32,
}

#[derive(Serialize, sqlx::FromRow)]
struct RoleCount {
    role: String,
    count: i32,
}

/// `GET /api/analysis`. The figures behind the web app's charts, over every project the
/// caller owns or belongs to.
pub async fn summary(State(app): State<Arc<App>>, user: SessionUser) -> Result<Json<Value>, ApiError> {
    let projects: Vec<ProjectChunks> = sqlx::query_as(
        "SELECT d.id AS document_id, d.title, COUNT(dc.id)::int AS chunk_count
           FROM documents d
           LEFT JOIN document_members dm ON dm.document_id = d.id AND dm.user_id = $1
           LEFT JOIN document_chunks dc ON dc.document_id = d.id
          WHERE d.owner_id = $1 OR dm.user_id = $1
          GROUP BY d.id, d.title
          ORDER BY chunk_count DESC, d.title ASC",
    )
    .bind(user.id)
    .fetch_all(&app.db)
    .await?;
    let ids: Vec<Uuid> = projects.iter().map(|project| project.document_id).collect();
    let roles: Vec<RoleCount> = sqlx::query_as(
        "SELECT role, COUNT(*)::int AS count
           FROM document_members
          WHERE document_id = ANY($1)
          GROUP BY role
          ORDER BY count DESC",
    )
    .bind(ids)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({
        "totalDocuments": projects.len(),
        "totalChunks": projects.iter().map(|project| i64::from(project.chunk_count)).sum::<i64>(),
        "chunksPerDocument": projects,
        "roleDistribution": roles,
    })))
}
