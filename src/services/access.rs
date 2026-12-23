use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::roles::{self, Role};
use crate::{db::Timestamp, http::error::ApiError};

/// A row of `documents`, which is the projects table.
#[derive(Serialize, sqlx::FromRow)]
pub struct Document {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub title: String,
    pub summary: Option<String>,
    pub embedding_model: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// A project and one user's standing in it.
#[derive(sqlx::FromRow)]
pub struct Access {
    #[sqlx(flatten)]
    pub document: Document,
    pub is_owner: bool,
    /// As stored. An older database may hold a name that is no longer a role, which makes
    /// its holder a member who may only read.
    pub member_role: Option<String>,
}

impl Access {
    pub fn can_read(&self) -> bool {
        self.is_owner || self.member_role.is_some()
    }

    pub fn can_write(&self) -> bool {
        roles::can_write(self.is_owner, self.role())
    }

    pub fn can_administer(&self) -> bool {
        roles::can_administer(self.is_owner, self.role())
    }

    fn role(&self) -> Option<Role> {
        self.member_role.as_deref().and_then(Role::parse)
    }
}

/// The only access query. `missing` is the message when there is no such project.
pub async fn load(db: &PgPool, project: Uuid, user: Uuid, missing: &str) -> Result<Access, ApiError> {
    sqlx::query_as(
        "SELECT d.id, d.owner_id, d.title, d.summary, d.embedding_model, d.created_at, d.updated_at,
                (d.owner_id = $2) AS is_owner,
                (SELECT dm.role FROM document_members dm
                  WHERE dm.document_id = d.id AND dm.user_id = $2) AS member_role
           FROM documents d
          WHERE d.id = $1",
    )
    .bind(project)
    .bind(user)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| ApiError::not_found(missing))
}

/// Read an id from a path. Only the hyphenated form is an id here.
pub fn parse_id(text: &str, invalid: &str) -> Result<Uuid, ApiError> {
    match Uuid::try_parse(text) {
        Ok(id) if text.len() == 36 => Ok(id),
        _ => Err(ApiError::bad_request(invalid)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_hyphenated_uuids() {
        assert!(parse_id("00000000-0000-4000-8000-000000000000", "no").is_ok());
        for text in ["", "zz", "00000000000040008000000000000000", "{00000000-0000-4000-8000-000000000000}"] {
            assert!(parse_id(text, "no").is_err(), "{text}");
        }
    }
}
