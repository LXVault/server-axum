use std::sync::Arc;

use axum::{
    Json,
    extract::{FromRequest, Multipart, Path, Request, State, multipart::MultipartError},
    http::StatusCode,
};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::App,
    db::Timestamp,
    http::{auth::SessionUser, error::ApiError},
    services::{
        access,
        audit::{self, Entry},
        files::{self, ALLOWED_TYPES, FileType, MAX_FILE_BYTES, StoredFile, Upload},
        user_keys,
    },
};

// Every one of these bounds what a single request can make the process hold.
const MAX_FILES: usize = 20;
const MAX_TEXT_FIELDS: usize = 10;
const MAX_TEXT_FIELD_BYTES: usize = 64 * 1024;
/// Every file and field at its own limit, plus room for the part headers.
pub const BODY_LIMIT: usize =
    MAX_FILES * MAX_FILE_BYTES + MAX_TEXT_FIELDS * MAX_TEXT_FIELD_BYTES + 1024 * 1024;

const INVALID_ID: &str = "Invalid document id";
const NOT_FOUND: &str = "Document not found";

#[derive(Serialize, sqlx::FromRow)]
struct ListedFile {
    id: Uuid,
    filename: String,
    file_type: String,
    byte_size: Option<i32>,
    chunk_count: i32,
    created_at: Timestamp,
    uploaded_by: Option<String>,
}

/// `GET /api/documents/{id}/files`. What the project's knowledge was built from.
pub async fn list(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = access::parse_id(&id, INVALID_ID)?;
    let access = access::load(&app.db, id, user.id, NOT_FOUND).await?;
    if !access.can_read() {
        return Err(ApiError::forbidden("You do not have access to this document"));
    }
    let files: Vec<ListedFile> = sqlx::query_as(
        "SELECT f.id, f.filename, f.file_type, f.byte_size, f.chunk_count, f.created_at,
                u.username AS uploaded_by
           FROM document_files f
           LEFT JOIN users u ON u.id = f.uploaded_by
          WHERE f.document_id = $1
          ORDER BY f.created_at DESC",
    )
    .bind(id)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({ "total": files.len(), "files": files, "canManage": access.can_write() })))
}

#[derive(Serialize)]
struct Failure {
    filename: String,
    error: &'static str,
}

/// `POST /api/documents/{id}/files`, a multipart form with one or more `files`.
///
/// The body is read only after the caller is known to have write access. Read first, it
/// would let anyone make the process hold 200 MB before being refused.
pub async fn upload(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path(id): Path<String>,
    request: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let id = access::parse_id(&id, INVALID_ID)?;
    let access = access::load(&app.db, id, user.id, NOT_FOUND).await?;
    if !access.can_read() {
        return Err(ApiError::forbidden("You do not have access to this document"));
    }
    if !access.can_write() {
        return Err(ApiError::forbidden("Only the project owner, or an editor or admin, can do this"));
    }

    let received = receive(request).await?;
    if received.is_empty() {
        let message = format!("No files received. Attach one or more {ALLOWED_TYPES} files.");
        return Err(ApiError::bad_request(message));
    }
    let api_key = user_keys::require(&app.db, &app.vault, user.id, "uploading files").await?;
    let model = &access.document.embedding_model;

    // One at a time and reported one by one, so a bad file does not discard the others.
    let mut stored: Vec<StoredFile> = Vec::new();
    let mut failed: Vec<Failure> = Vec::new();
    for (filename, bytes) in received {
        let upload =
            Upload { project: id, user: user.id, api_key: &api_key, model, filename: &filename, bytes };
        match files::ingest(&app.db, &app.embedder, upload).await {
            Ok(file) => {
                let entry = Entry {
                    user_id: user.id,
                    token_id: None,
                    action: "documents.upload_file",
                    table: "document_files",
                    resource_id: file.id,
                    details: Some(json!({
                        "filename": file.filename, "chunks": file.chunk_count, "model": model,
                    })),
                };
                audit::record(&app.db, entry).await;
                stored.push(file);
            }
            Err(err) => {
                eprintln!("[upload] \"{filename}\" failed: {}", err.message);
                failed.push(Failure { filename, error: explain(&err) });
            }
        }
    }

    if stored.is_empty() {
        let reasons: Vec<String> = failed.iter().map(|f| format!("{}: {}", f.filename, f.error)).collect();
        let error = format!("No files could be ingested — {}", reasons.join("; "));
        return Ok((StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "error": error, "failed": failed }))));
    }
    Ok((StatusCode::CREATED, Json(json!({ "files": stored, "failed": failed }))))
}

/// Read the uploaded files into memory, refusing the request at the first limit it passes.
async fn receive(request: Request) -> Result<Vec<(String, Vec<u8>)>, ApiError> {
    let too_large = |message| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, message);
    let malformed = |err: MultipartError| ApiError::new(err.status(), err.body_text());

    let mut files = Vec::new();
    let mut text_fields = 0;
    // Anything but a multipart form carries no files.
    let Ok(mut form) = Multipart::from_request(request, &()).await else { return Ok(files) };
    while let Some(mut field) = form.next_field().await.map_err(malformed)? {
        let filename = field.file_name().map(clean_filename);
        let limit = match &filename {
            // A file input left empty.
            Some(name) if name.is_empty() => continue,
            Some(_) if files.len() == MAX_FILES => return Err(too_large("Too many files")),
            Some(_) if field.name() != Some("files") => {
                return Err(ApiError::bad_request("Unexpected file field"));
            }
            Some(name) if FileType::of(name).is_none() => {
                let message = format!("Unsupported file type. Allowed: {ALLOWED_TYPES}");
                return Err(ApiError::bad_request(message));
            }
            Some(_) => MAX_FILE_BYTES,
            None => {
                text_fields += 1;
                if text_fields > MAX_TEXT_FIELDS {
                    return Err(too_large("Too many fields"));
                }
                MAX_TEXT_FIELD_BYTES
            }
        };
        let mut bytes = Vec::new();
        while let Some(part) = field.chunk().await.map_err(malformed)? {
            if bytes.len() + part.len() > limit {
                return Err(too_large(if filename.is_some() {
                    "File too large"
                } else {
                    "Field value too long"
                }));
            }
            bytes.extend_from_slice(&part);
        }
        if let Some(name) = filename {
            files.push((name, bytes));
        }
    }
    Ok(files)
}

/// The name without its folders. Browsers write a quote or a line break in it as `%22`,
/// `%0D` or `%0A`, and leave a real percent sign alone.
fn clean_filename(name: &str) -> String {
    let name = name.replace("%22", "\"").replace("%0D", "\r").replace("%0A", "\n");
    name.rsplit(['/', '\\']).next().unwrap_or_default().to_owned()
}

/// What to tell the caller about a file that failed. The error itself may come from the PDF
/// reader, the database or OpenRouter, so it is logged and never returned.
fn explain(err: &ApiError) -> &'static str {
    match err.status.as_u16() {
        _ if err.key_rejected => "OpenRouter rejected your API key — check the key in your profile",
        400 => "the file type or contents are not supported",
        413 => "the file is too large, or produces too many chunks",
        422 => "the file could not be read as text",
        502 => "the embedding provider could not be reached",
        _ => "the file could not be processed",
    }
}

/// `DELETE /api/documents/{id}/files/{file}`. Its chunks and vectors go with it.
pub async fn delete(
    State(app): State<Arc<App>>,
    user: SessionUser,
    Path((id, file)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let id = access::parse_id(&id, "Invalid id")?;
    let file = access::parse_id(&file, "Invalid id")?;
    let access = access::load(&app.db, id, user.id, NOT_FOUND).await?;
    if !access.can_write() {
        return Err(ApiError::forbidden("Only the project owner or an admin can delete files"));
    }
    let deleted: Option<(String, i32)> = sqlx::query_as(
        "DELETE FROM document_files WHERE id = $1 AND document_id = $2 RETURNING filename, chunk_count",
    )
    .bind(file)
    .bind(id)
    .fetch_optional(&app.db)
    .await?;
    let (filename, chunks) = deleted.ok_or_else(|| ApiError::not_found("File not found on this project"))?;

    let entry = Entry {
        user_id: user.id,
        token_id: None,
        action: "documents.delete_file",
        table: "document_files",
        resource_id: file,
        details: Some(json!({ "filename": filename, "chunks": chunks })),
    };
    audit::record(&app.db, entry).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::clean_filename;

    #[test]
    fn filenames_lose_their_folders_and_browser_escapes() {
        for (sent, stored) in
            [("a.md", "a.md"), ("a/b\\c.md", "c.md"), ("a%22b.md", "a\"b.md"), ("50%25.md", "50%25.md")]
        {
            assert_eq!(clean_filename(sent), stored);
        }
    }
}
