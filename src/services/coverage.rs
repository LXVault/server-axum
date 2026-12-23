//! How much of a project one embedding model can search.
//!
//! A chunk has one vector per model, and search returns nothing for a chunk with no vector
//! for the current one. So a bare chunk count makes an uncovered project look empty, and
//! every endpoint that reports a count reports this as well.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Serialize, sqlx::FromRow)]
pub struct Coverage {
    pub total: i32,
    pub embedded: i32,
    pub pending: i32,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct StoredModel {
    pub model_name: String,
    pub chunks: i32,
}

pub async fn of_model(db: &PgPool, project: Uuid, model: Option<&str>) -> Result<Coverage, sqlx::Error> {
    sqlx::query_as(
        "SELECT COUNT(c.id)::int AS total,
                COUNT(e.chunk_id)::int AS embedded,
                (COUNT(c.id) - COUNT(e.chunk_id))::int AS pending
           FROM document_chunks c
           LEFT JOIN document_chunk_embeddings e ON e.chunk_id = c.id AND e.model_name = $2
          WHERE c.document_id = $1",
    )
    .bind(project)
    .bind(model)
    .fetch_one(db)
    .await
}

/// Every model the project already holds vectors for. Going back to one of these is free.
pub async fn stored_models(db: &PgPool, project: Uuid) -> Result<Vec<StoredModel>, sqlx::Error> {
    sqlx::query_as(
        "SELECT e.model_name, COUNT(*)::int AS chunks
           FROM document_chunk_embeddings e
           JOIN document_chunks c ON c.id = e.chunk_id
          WHERE c.document_id = $1
          GROUP BY e.model_name
          ORDER BY chunks DESC, e.model_name ASC",
    )
    .bind(project)
    .fetch_all(db)
    .await
}
