use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

/// One row of `audit_logs`: who did what, to what, through which token.
/// Never put a key, a token or a password hash in `details`.
pub struct Entry<'a> {
    pub user_id: Uuid,
    pub token_id: Option<Uuid>,
    /// A short verb, such as `mcp.search`.
    pub action: &'a str,
    pub table: &'a str,
    pub resource_id: Uuid,
    pub details: Option<Value>,
}

/// Append an entry. A failure is logged and never fails the request it describes.
pub async fn record(db: &PgPool, entry: Entry<'_>) {
    let inserted = sqlx::query(
        "INSERT INTO audit_logs (user_id, token_id, action_type, resource_table, resource_id, action_details)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(entry.user_id)
    .bind(entry.token_id)
    .bind(entry.action)
    .bind(entry.table)
    .bind(entry.resource_id)
    .bind(entry.details)
    .execute(db)
    .await;
    if let Err(err) = inserted {
        eprintln!("[audit] failed to record {}: {err}", entry.action);
    }
}
