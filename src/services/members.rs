use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::roles::Role;
use crate::db::Timestamp;

#[derive(sqlx::FromRow)]
pub struct Person {
    pub id: Uuid,
    username: String,
    email: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Member {
    pub user_id: Uuid,
    pub username: String,
    pub email: String,
    pub role: String,
    pub added_at: Option<Timestamp>,
}

/// Find the user a member form names, by exact username or email.
pub async fn find_person(db: &PgPool, identifier: &str) -> Result<Option<Person>, sqlx::Error> {
    sqlx::query_as("SELECT id, username, email FROM users WHERE username = $1 OR email = $1")
        .bind(identifier)
        .fetch_optional(db)
        .await
}

/// Add a person to a project, or change their role if they already belong to it.
pub async fn upsert(db: &PgPool, project: Uuid, person: Person, role: Role) -> Result<Member, sqlx::Error> {
    let (role, added_at) = sqlx::query_as(
        "INSERT INTO document_members (document_id, user_id, role)
         VALUES ($1, $2, $3)
         ON CONFLICT (document_id, user_id) DO UPDATE SET role = EXCLUDED.role
         RETURNING role, added_at",
    )
    .bind(project)
    .bind(person.id)
    .bind(role.as_str())
    .fetch_one(db)
    .await?;
    Ok(Member { user_id: person.id, username: person.username, email: person.email, role, added_at })
}
