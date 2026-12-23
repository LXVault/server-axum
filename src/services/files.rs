//! Adding a file to a project's knowledge. The web upload and the MCP upload both come
//! through `ingest`.

use axum::http::StatusCode;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    chunks::{self, EmbeddedText},
    embeddings::{self, Embedder},
    pdf,
};
use crate::{db::Timestamp, http::error::ApiError};

pub const ALLOWED_TYPES: &str = ".md, .txt, .pdf";
pub const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;

/// Bounds the work rather than the input: 10 MB of dense text is about 11,000 chunks, each
/// one an embedding call paid for by the caller. 2000 is a judgement, about 2 MB of text.
const MAX_CHUNKS_PER_FILE: usize = 2000;

/// In characters. The overlap keeps a sentence that crosses a boundary findable.
const CHUNK_SIZE: usize = 1000;
const CHUNK_OVERLAP: usize = 100;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FileType {
    Markdown,
    Text,
    Pdf,
}

impl FileType {
    /// By extension. None for a type that cannot be ingested.
    pub fn of(filename: &str) -> Option<Self> {
        match filename.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "md" => Some(Self::Markdown),
            "txt" => Some(Self::Text),
            "pdf" => Some(Self::Pdf),
            _ => None,
        }
    }

    /// As stored in `document_files.file_type`.
    fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Text => "txt",
            Self::Pdf => "pdf",
        }
    }
}

/// A row of `document_files`.
#[derive(Serialize, sqlx::FromRow)]
pub struct StoredFile {
    pub id: Uuid,
    pub document_id: Uuid,
    pub uploaded_by: Uuid,
    pub filename: String,
    pub file_type: String,
    pub byte_size: i32,
    pub chunk_count: i32,
    pub created_at: Timestamp,
}

pub struct Upload<'a> {
    pub project: Uuid,
    pub user: Uuid,
    pub api_key: &'a str,
    /// The project's model, in any spelling.
    pub model: &'a str,
    pub filename: &'a str,
    pub bytes: Vec<u8>,
}

/// Read, chunk, embed and store one file. The file and its chunks go in together or not at
/// all, so a partly embedded file never reaches search.
pub async fn ingest(db: &PgPool, embedder: &Embedder, upload: Upload<'_>) -> Result<StoredFile, ApiError> {
    let Upload { project, user, api_key, model, filename, bytes } = upload;
    let file_type = FileType::of(filename).ok_or_else(|| {
        ApiError::bad_request(format!("Unsupported file type \"{filename}\". Allowed: {ALLOWED_TYPES}"))
    })?;
    if bytes.is_empty() {
        return Err(ApiError::bad_request(format!("File \"{filename}\" is empty")));
    }
    if bytes.len() > MAX_FILE_BYTES {
        let message = format!("File \"{filename}\" is too large (max 10 MB)");
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, message));
    }

    let byte_size = bytes.len() as i32;
    let unreadable = |message| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message);
    let text = match file_type {
        FileType::Pdf => pdf::extract_text(bytes).await.map_err(|err| {
            eprintln!("[files] \"{filename}\" could not be parsed: {err}");
            unreadable(format!("Could not read \"{filename}\" as text"))
        })?,
        FileType::Markdown | FileType::Text => String::from_utf8_lossy(&bytes).into_owned(),
    };
    // PostgreSQL cannot store this one character, and some PDFs have it in their text.
    let text = text.replace('\0', "");
    let pieces = split_text(&text);
    if pieces.is_empty() {
        return Err(unreadable(format!("No readable text found in \"{filename}\"")));
    }
    // Before the first embedding call, which is the point of the limit.
    if pieces.len() > MAX_CHUNKS_PER_FILE {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "\"{filename}\" produces {} chunks, over the limit of {MAX_CHUNKS_PER_FILE}. Split it into \
                 smaller files, or remove the repetition that is padding it out.",
                pieces.len()
            ),
        ));
    }
    let model = embeddings::normalize_model(model)
        .ok_or_else(|| ApiError::bad_request(format!("Invalid embedding model id: {model}")))?;

    // Embedded before the transaction opens, so no connection is held across slow calls.
    let mut embedded = Vec::with_capacity(pieces.len());
    for content in pieces {
        let vector = embedder.embed(api_key, &model, &content).await?;
        embedded.push(EmbeddedText { content, vector });
    }

    let mut tx = db.begin().await?;
    let file: StoredFile = sqlx::query_as(
        "INSERT INTO document_files (document_id, uploaded_by, filename, file_type, byte_size, chunk_count)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, document_id, uploaded_by, filename, file_type, byte_size, chunk_count, created_at",
    )
    .bind(project)
    .bind(user)
    .bind(filename)
    .bind(file_type.as_str())
    .bind(byte_size)
    .bind(embedded.len() as i32)
    .fetch_one(&mut *tx)
    .await?;
    chunks::insert(&mut tx, project, Some(file.id), &model, &embedded).await?;
    sqlx::query("UPDATE documents SET updated_at = CURRENT_TIMESTAMP WHERE id = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(file)
}

/// Split text into overlapping pieces, ending each at a line or sentence break when there is
/// one in the back half of the window.
fn split_text(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n");
    let blank = |c: char| c.is_whitespace() || c == '\u{feff}';
    let chars: Vec<char> = text.trim_matches(blank).chars().collect();

    let mut pieces = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let mut end = (start + CHUNK_SIZE).min(chars.len());
        if end < chars.len() {
            let window = &chars[start..end];
            let line = window.iter().rposition(|c| *c == '\n');
            let sentence = window.windows(2).rposition(|pair| pair == ['.', ' ']);
            if let Some(at) = line.max(sentence).filter(|at| *at > CHUNK_SIZE / 2) {
                end = start + at + 1;
            }
        }
        let piece: String = chars[start..end].iter().collect();
        let piece = piece.trim_matches(blank);
        if !piece.is_empty() {
            pieces.push(piece.to_owned());
        }
        if end == chars.len() {
            break;
        }
        start = end - CHUNK_OVERLAP;
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_come_from_the_extension() {
        assert_eq!(FileType::of("Notes.MD"), Some(FileType::Markdown));
        assert_eq!(FileType::of("a.b.pdf"), Some(FileType::Pdf));
        for name in ["archive.tar.gz", "no-extension", "a.exe", "a.txt/", "txt"] {
            assert_eq!(FileType::of(name), None, "{name}");
        }
    }

    #[test]
    fn short_text_is_one_piece() {
        assert!(split_text(" \u{feff}\n ").is_empty());
        assert_eq!(split_text("\u{feff}short text\r\n"), ["short text"]);
    }

    #[test]
    fn long_text_breaks_at_sentences_and_overlaps() {
        let text: String = (0..80).map(|i| format!("ประโยคที่ {i} is here. ")).collect();
        let pieces = split_text(&text);
        assert!(pieces.len() > 1);
        assert!(pieces.iter().all(|piece| piece.chars().count() <= CHUNK_SIZE));
        assert!(pieces[0].ends_with("is here."));
        let overlap: String = pieces[1].chars().take(50).collect();
        assert!(pieces[0].contains(overlap.trim()));
    }

    #[test]
    fn text_with_no_breaks_is_cut_at_the_window() {
        let pieces = split_text(&"x".repeat(2500));
        assert_eq!(pieces.iter().map(String::len).collect::<Vec<_>>(), [1000, 1000, 700]);
    }
}
