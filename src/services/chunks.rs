use sqlx::PgConnection;
use uuid::Uuid;

use crate::db::Timestamp;

/// Rows per INSERT. One statement per row costs a round trip each inside an open
/// transaction; one for a whole file would build a parameter of tens of megabytes.
const INSERT_BATCH_SIZE: usize = 100;

#[derive(sqlx::FromRow)]
pub struct StoredChunk {
    pub id: Uuid,
    pub chunk_index: i32,
    pub created_at: Timestamp,
}

/// A piece of text and its vector. The two are always stored together.
pub struct EmbeddedText {
    pub content: String,
    pub vector: Vec<f64>,
}

/// Store one model's vectors for chunks that already exist. A chunk that already has a
/// vector for the model keeps it. Run this inside a transaction.
pub async fn insert_embeddings(
    tx: &mut PgConnection,
    model: &str,
    rows: &[(Uuid, &[f64])],
) -> Result<(), sqlx::Error> {
    for batch in rows.chunks(INSERT_BATCH_SIZE) {
        let ids: Vec<Uuid> = batch.iter().map(|(id, _)| *id).collect();
        let vectors: Vec<String> = batch.iter().map(|(_, vector)| vector_literal(vector)).collect();
        let dimensions: Vec<i32> = batch.iter().map(|(_, vector)| vector.len() as i32).collect();
        sqlx::query(
            "INSERT INTO document_chunk_embeddings (chunk_id, model_name, embedding, dimensions)
             SELECT t.chunk_id, $2, t.embedding::vector, t.dimensions
               FROM unnest($1::uuid[], $3::text[], $4::int[]) AS t(chunk_id, embedding, dimensions)
             ON CONFLICT (chunk_id, model_name) DO NOTHING",
        )
        .bind(ids)
        .bind(model)
        .bind(vectors)
        .bind(dimensions)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// Append chunks to a project, each with its vector, numbered on from the project's highest
/// `chunk_index`. `file` is None for text added directly. Run this inside a transaction.
pub async fn insert(
    tx: &mut PgConnection,
    project: Uuid,
    file: Option<Uuid>,
    model: &str,
    chunks: &[EmbeddedText],
) -> Result<Vec<StoredChunk>, sqlx::Error> {
    let mut stored = Vec::with_capacity(chunks.len());
    for batch in chunks.chunks(INSERT_BATCH_SIZE) {
        let contents: Vec<&str> = batch.iter().map(|chunk| chunk.content.as_str()).collect();
        let mut rows: Vec<StoredChunk> = sqlx::query_as(
            "INSERT INTO document_chunks (document_id, file_id, content, chunk_index)
             SELECT $1, $2, t.content, base.next + t.position - 1
               FROM unnest($3::text[]) WITH ORDINALITY AS t(content, position),
                    (SELECT COALESCE(MAX(chunk_index) + 1, 0) AS next
                       FROM document_chunks WHERE document_id = $1) AS base
             RETURNING id, chunk_index, created_at",
        )
        .bind(project)
        .bind(file)
        .bind(contents)
        .fetch_all(&mut *tx)
        .await?;
        // RETURNING promises no order, and each id has to meet its own vector.
        rows.sort_by_key(|row| row.chunk_index);
        let vectors: Vec<(Uuid, &[f64])> =
            rows.iter().zip(batch).map(|(row, chunk)| (row.id, chunk.vector.as_slice())).collect();
        insert_embeddings(tx, model, &vectors).await?;
        stored.append(&mut rows);
    }
    Ok(stored)
}

/// The text form pgvector reads, such as `[1,2.5,-3]`. Cast it with `$n::vector`.
pub fn vector_literal(vector: &[f64]) -> String {
    let numbers: Vec<String> = vector.iter().map(f64::to_string).collect();
    format!("[{}]", numbers.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_as_text() {
        assert_eq!(vector_literal(&[1.0, 2.5, -3.0]), "[1,2.5,-3]");
    }
}
