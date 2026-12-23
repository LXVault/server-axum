//! A project's embedding model. Changing it deletes nothing: vectors are kept per model, so
//! going back is free, and only `delete_vectors` ever removes one.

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
    http::{auth::SessionUser, body::Fields, error::ApiError},
    services::{
        access::{self, Access},
        audit::{self, Entry},
        chunks,
        coverage::{self, Coverage, StoredModel},
        embeddings::{self, SUGGESTED_MODELS},
        user_keys,
    },
};

/// Chunks per backfill request. Each is a call to OpenRouter, so an unbounded request would
/// run for minutes. The answer says what is left, and the caller repeats.
const BACKFILL_LIMIT: i64 = 100;

/// The model in use, what it can search, and what the project could switch to for free.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelState {
    model: Option<String>,
    models: [&'static str; 3],
    coverage: Coverage,
    stored_models: Vec<StoredModel>,
}

async fn model_state(app: &App, project: Uuid, selected: &str) -> Result<ModelState, ApiError> {
    let model = embeddings::normalize_model(selected);
    let (coverage, stored_models) = tokio::try_join!(
        coverage::of_model(&app.db, project, model.as_deref()),
        coverage::stored_models(&app.db, project),
    )?;
    Ok(ModelState { model, models: SUGGESTED_MODELS, coverage, stored_models })
}

/// Merge a `ModelState` into an answer that has fields of its own.
fn with_state(state: &ModelState, extra: Value) -> Json<Value> {
    let mut answer = json!(state);
    if let (Value::Object(fields), Value::Object(extra)) = (&mut answer, extra) {
        fields.extend(extra);
    }
    Json(answer)
}

async fn load(app: &App, id: &str, user: &SessionUser) -> Result<Access, ApiError> {
    let id = access::parse_id(id, "Invalid project id")?;
    access::load(&app.db, id, user.id, "Project not found").await
}

/// `GET /api/documents/{id}/embedding-model`
pub async fn read(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let access = load(&app, &id, &user).await?;
    if !access.can_read() {
        return Err(ApiError::forbidden("You do not have access to this project"));
    }
    let state = model_state(&app, access.document.id, &access.document.embedding_model).await?;
    Ok(with_state(&state, json!({ "canConfigure": access.can_administer() })))
}

/// `PUT /api/documents/{id}/embedding-model` with `{ model }`
pub async fn choose(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
    body: Fields,
) -> Result<Json<Value>, ApiError> {
    access::parse_id(&id, "Invalid project id")?;
    let model =
        body.text("model").as_deref().and_then(embeddings::normalize_chosen_model).ok_or_else(|| {
            ApiError::bad_request(
                "model must be a provider-namespaced OpenRouter model id of the form \
                 platform/model, for example openai/text-embedding-3-small",
            )
        })?;
    let access = load(&app, &id, &user).await?;
    if !access.can_administer() {
        return Err(ApiError::forbidden("Only the project owner or an admin can change the embedding model"));
    }
    let project = access.document.id;
    sqlx::query("UPDATE documents SET embedding_model = $2, updated_at = CURRENT_TIMESTAMP WHERE id = $1")
        .bind(project)
        .bind(&model)
        .execute(&app.db)
        .await?;
    let from = embeddings::normalize_model(&access.document.embedding_model);
    let details = json!({ "from": from, "to": model });
    record(&app, &user, "documents.set_embedding_model", "documents", project, details).await;
    let state = model_state(&app, project, &model).await?;
    Ok(with_state(&state, json!({ "canConfigure": true })))
}

/// `POST /api/documents/{id}/embeddings/backfill`
///
/// Embeds the chunks that have no vector for the current model, on the caller's own key. It
/// only adds rows, so repeating it is safe.
pub async fn backfill(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let access = load(&app, &id, &user).await?;
    if !access.can_administer() {
        return Err(ApiError::forbidden("Only the project owner or an admin can generate embeddings"));
    }
    let project = access.document.id;
    let model = embeddings::normalize_model(&access.document.embedding_model)
        .ok_or_else(|| ApiError::bad_request("This project has no usable embedding model set"))?;
    let api_key = user_keys::require(&app.db, &app.vault, user.id, "generating embeddings").await?;

    let pending: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT c.id, c.content
           FROM document_chunks c
           LEFT JOIN document_chunk_embeddings e ON e.chunk_id = c.id AND e.model_name = $2
          WHERE c.document_id = $1 AND e.chunk_id IS NULL
          ORDER BY c.chunk_index ASC
          LIMIT $3",
    )
    .bind(project)
    .bind(&model)
    .bind(BACKFILL_LIMIT)
    .fetch_all(&app.db)
    .await?;

    // Stops at the first failure: it is usually the key or the model, and going on would
    // spend the user's credits on the same error.
    let mut vectors: Vec<(Uuid, Vec<f64>)> = Vec::new();
    let mut failed: Option<Uuid> = None;
    for (chunk, content) in &pending {
        match app.embedder.embed(&api_key, &model, content).await {
            Ok(vector) => vectors.push((*chunk, vector)),
            Err(err) => {
                eprintln!("[backfill] project {project} model {model}: {}", err.message);
                failed = Some(*chunk);
                break;
            }
        }
    }
    if !vectors.is_empty() {
        let rows: Vec<(Uuid, &[f64])> = vectors.iter().map(|(id, vector)| (*id, vector.as_slice())).collect();
        let mut tx = app.db.begin().await?;
        chunks::insert_embeddings(&mut tx, &model, &rows).await?;
        tx.commit().await?;
    }
    let details = json!({ "model": model, "embedded": vectors.len(), "failed": failed.iter().count() });
    record(&app, &user, "documents.backfill_embeddings", "documents", project, details).await;

    let state = model_state(&app, project, &model).await?;
    if vectors.is_empty() && failed.is_some() {
        let error = "Could not generate embeddings. The embedding provider rejected the request — check that \
                     your OpenRouter API key is valid and that the project's model is one that provider serves.";
        return Ok((StatusCode::BAD_GATEWAY, with_state(&state, json!({ "error": error }))));
    }
    let failed: Vec<Value> = failed.iter().map(|id| json!({ "id": id })).collect();
    Ok((StatusCode::OK, with_state(&state, json!({ "embedded": vectors.len(), "failed": failed }))))
}

/// `DELETE /api/documents/{id}/embeddings/{model}`. Never the model in use, which would leave
/// the project unsearchable.
pub async fn delete_vectors(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path((id, model)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    access::parse_id(&id, "Invalid project id")?;
    let model =
        embeddings::normalize_model(&model).ok_or_else(|| ApiError::bad_request("Invalid model name"))?;
    let access = load(&app, &id, &user).await?;
    if !access.can_administer() {
        return Err(ApiError::forbidden("Only the project owner or an admin can delete embeddings"));
    }
    let project = access.document.id;
    let selected = &access.document.embedding_model;
    if embeddings::normalize_model(selected).as_ref() == Some(&model) {
        return Err(ApiError::conflict(
            "That model is the one this project currently searches with. Select a different model first \
             if you want to remove its embeddings.",
        ));
    }
    let removed = sqlx::query(
        "DELETE FROM document_chunk_embeddings e
          USING document_chunks c
          WHERE e.chunk_id = c.id AND c.document_id = $1 AND e.model_name = $2",
    )
    .bind(project)
    .bind(&model)
    .execute(&app.db)
    .await?
    .rows_affected();
    if removed == 0 {
        return Err(ApiError::not_found("This project holds no embeddings for that model"));
    }
    let details = json!({ "model": model, "removed": removed });
    record(&app, &user, "documents.delete_model_embeddings", "document_chunk_embeddings", project, details)
        .await;
    let state = model_state(&app, project, selected).await?;
    Ok(with_state(&state, json!({ "removed": removed })))
}

async fn record(app: &App, user: &SessionUser, action: &str, table: &str, project: Uuid, details: Value) {
    let entry = Entry {
        user_id: user.id,
        token_id: None,
        action,
        table,
        resource_id: project,
        details: Some(details),
    };
    audit::record(&app.db, entry).await;
}
