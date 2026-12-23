//! Searching and adding to a project's knowledge, for the MCP server. The rule at the top of
//! `mcp.rs` about where identity comes from holds here too.

use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::mcp::{assert_can_write, record};
use crate::{
    app::App,
    http::{auth::ProjectToken, body::Fields, error::ApiError},
    services::{
        access,
        chunks::{self, EmbeddedText},
        coverage, embeddings,
        files::{self, ALLOWED_TYPES, FileType, Upload},
        user_keys,
    },
};

const KEY_NEEDED_FOR: &str = "using semantic search";
const DEFAULT_RESULTS: i64 = 5;
const MAX_RESULTS: i64 = 25;

#[derive(Serialize, sqlx::FromRow)]
struct Match {
    id: Uuid,
    chunk_index: i32,
    content: String,
    /// Cosine similarity; 1 is the same direction.
    score: f64,
}

/// `POST /api/mcp/search` with `{ query, limit? }`
pub async fn search(
    State(app): State<Arc<App>>,
    token: ProjectToken,
    body: Fields,
) -> Result<Json<Value>, ApiError> {
    let query = body.filled("query").ok_or_else(|| ApiError::bad_request("query is required"))?;
    let limit = result_limit(body.text("limit"));
    let api_key = user_keys::require(&app.db, &app.vault, token.user_id, KEY_NEEDED_FOR).await?;
    let access = access::load(&app.db, token.project_id, token.user_id, "Project not found").await?;
    let model = usable_model(&access.document.embedding_model)?;
    let vector = app.embedder.embed(&api_key, &model, &query).await?;

    // Exact nearest neighbours. The join on the model is what makes the comparison valid:
    // vectors from two models have different sizes and are not comparable.
    let results: Vec<Match> = sqlx::query_as(
        "SELECT c.id, c.chunk_index, c.content, 1 - (e.embedding <=> $2::vector) AS score
           FROM document_chunks c
           JOIN document_chunk_embeddings e ON e.chunk_id = c.id AND e.model_name = $3
          WHERE c.document_id = $1
          ORDER BY e.embedding <=> $2::vector
          LIMIT $4",
    )
    .bind(token.project_id)
    .bind(chunks::vector_literal(&vector))
    .bind(&model)
    .bind(limit)
    .fetch_all(&app.db)
    .await?;
    let coverage = coverage::of_model(&app.db, token.project_id, Some(&model)).await?;

    let details = json!({ "query": query, "model": model, "results": results.len() });
    record(&app, &token, "mcp.search", "documents", token.project_id, Some(details)).await;
    Ok(Json(json!({
        "query": query,
        "model": model,
        "total": results.len(),
        "results": results,
        "coverage": {
            "searchable_chunks": coverage.embedded,
            "total_chunks": coverage.total,
            "chunks_awaiting_embedding": coverage.pending,
        },
    })))
}

/// `POST /api/mcp/knowledge` with `{ content }`
pub async fn add(
    State(app): State<Arc<App>>,
    token: ProjectToken,
    body: Fields,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let content = body.filled("content").ok_or_else(|| ApiError::bad_request("content is required"))?;
    let access = assert_can_write(&app, &token).await?;
    let api_key = user_keys::require(&app.db, &app.vault, token.user_id, KEY_NEEDED_FOR).await?;
    let model = usable_model(&access.document.embedding_model)?;
    let vector = app.embedder.embed(&api_key, &model, &content).await?;

    let chunk = [EmbeddedText { content, vector }];
    let mut tx = app.db.begin().await?;
    let stored = chunks::insert(&mut tx, token.project_id, None, &model, &chunk).await?;
    tx.commit().await?;
    let [EmbeddedText { content, .. }] = chunk;
    let stored = stored.first().ok_or_else(|| ApiError::internal("the chunk was not stored"))?;

    let details =
        json!({ "chunk_index": stored.chunk_index, "model": model, "length": content.chars().count() });
    record(&app, &token, "mcp.add_knowledge", "document_chunks", stored.id, Some(details)).await;
    let chunk = json!({
        "id": stored.id,
        "chunk_index": stored.chunk_index,
        "content": content,
        "created_at": stored.created_at,
        "embedding_model": model,
    });
    Ok((StatusCode::CREATED, Json(json!({ "chunk": chunk }))))
}

/// `POST /api/mcp/files` with `{ filename, content }`, or `contentBase64` for a PDF.
pub async fn upload(
    State(app): State<Arc<App>>,
    token: ProjectToken,
    body: Fields,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let filename = body.filled("filename").ok_or_else(|| ApiError::bad_request("filename is required"))?;
    if FileType::of(&filename).is_none() {
        return Err(ApiError::bad_request(format!("Unsupported file type. Allowed: {ALLOWED_TYPES}")));
    }
    let given = |key| body.text(key).filter(|text| !text.is_empty());
    let bytes = match (given("contentBase64"), given("content")) {
        (Some(encoded), _) => decode_base64(&encoded)
            .ok_or_else(|| ApiError::bad_request("contentBase64 is not valid base64"))?,
        (None, Some(text)) => text.into_bytes(),
        (None, None) => {
            let message = "Provide file contents as \"content\" (text) or \"contentBase64\"";
            return Err(ApiError::bad_request(message));
        }
    };

    let access = assert_can_write(&app, &token).await?;
    let api_key = user_keys::require(&app.db, &app.vault, token.user_id, KEY_NEEDED_FOR).await?;
    let model = &access.document.embedding_model;
    let upload = Upload {
        project: token.project_id,
        user: token.user_id,
        api_key: &api_key,
        model,
        filename: &filename,
        bytes,
    };
    let file = files::ingest(&app.db, &app.embedder, upload).await?;
    let details = json!({ "filename": file.filename, "chunks": file.chunk_count, "model": model });
    record(&app, &token, "mcp.upload_file", "document_files", file.id, Some(details)).await;
    Ok((StatusCode::CREATED, Json(json!({ "file": file }))))
}

fn usable_model(stored: &str) -> Result<String, ApiError> {
    embeddings::normalize_model(stored)
        .ok_or_else(|| ApiError::bad_request(format!("Invalid embedding model id: {stored}")))
}

/// The whole number a limit starts with, within bounds. Anything else is the default.
fn result_limit(limit: Option<String>) -> i64 {
    let text = limit.unwrap_or_default();
    let end = text.char_indices().find(|(at, c)| !(c.is_ascii_digit() || (*at == 0 && *c == '-')));
    match text[..end.map_or(text.len(), |(at, _)| at)].parse::<i64>() {
        Ok(0) | Err(_) => DEFAULT_RESULTS,
        Ok(limit) => limit.clamp(1, MAX_RESULTS),
    }
}

/// Accepts line breaks, either alphabet, and missing padding, because callers differ.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    const LENIENT: GeneralPurposeConfig = GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true);
    const ENGINE: GeneralPurpose = GeneralPurpose::new(&alphabet::STANDARD, LENIENT);
    let standard = |c: char| match c {
        '-' => '+',
        '_' => '/',
        c => c,
    };
    let text: String = text.chars().filter(|c| !c.is_ascii_whitespace()).map(standard).collect();
    ENGINE.decode(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_bounded() {
        let cases =
            [("", 5), ("0", 5), ("3", 3), ("7.9", 7), ("10 rows", 10), ("-4", 1), ("900", 25), ("x", 5)];
        for (text, expected) in cases {
            assert_eq!(result_limit(Some(text.to_owned())), expected, "{text}");
        }
        assert_eq!(result_limit(None), 5);
    }

    #[test]
    fn base64_in_the_forms_callers_send() {
        for text in ["+/8=", "+/8", "-_8", "+/\n8=", "+/9="] {
            assert_eq!(decode_base64(text), Some(vec![0xfb, 0xff]), "{text}");
        }
        assert_eq!(decode_base64("not base64!"), None);
    }
}
