use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::App,
    db::Timestamp,
    http::{auth::SessionUser, body::Fields, client_ip::ClientIp, error::ApiError},
    services::api_tokens,
};

#[derive(Serialize, sqlx::FromRow)]
struct User {
    id: Uuid,
    username: String,
    email: String,
    token_version: i32,
    created_at: Timestamp,
    updated_at: Timestamp,
}

/// `POST /api/auth/register`
pub async fn register(
    State(app): State<Arc<App>>,
    body: Fields,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let given = |key| body.text(key).filter(|text| !text.is_empty());
    let (Some(username), Some(email), Some(password)) =
        (given("username"), given("email"), given("password"))
    else {
        return Err(ApiError::bad_request("username, email and password are required"));
    };
    if !looks_like_email(&email) {
        return Err(ApiError::bad_request("Invalid email format"));
    }
    if password.encode_utf16().count() < 6 {
        return Err(ApiError::bad_request("Password must be at least 6 characters"));
    }

    let password_hash = app.passwords.hash(password).await.map_err(ApiError::internal)?;
    let user: User = sqlx::query_as(
        "INSERT INTO users (username, email, password_hash)
         VALUES ($1, $2, $3)
         RETURNING id, username, email, token_version, created_at, updated_at",
    )
    .bind(username)
    .bind(email)
    .bind(password_hash)
    .fetch_one(&app.db)
    .await
    .map_err(|err| match err.as_database_error() {
        // Does not say which of the two is taken, so it is less use for finding accounts.
        Some(db) if db.is_unique_violation() => ApiError::conflict(
            "That username or email cannot be used for a new account. If you already have one, sign in instead.",
        ),
        _ => err.into(),
    })?;
    Ok((StatusCode::CREATED, Json(signed_in(&app, &user)?)))
}

/// `POST /api/auth/login`
///
/// Only failures spend the budget, and it is per address and account: one address trying
/// many accounts, and one account tried from many addresses, both run out.
pub async fn login(State(app): State<Arc<App>>, ip: ClientIp, body: Fields) -> Response {
    let account = body.filled("email").unwrap_or_default().to_lowercase();
    // Hashed, because the email is whatever was sent and the key is kept for 15 minutes.
    let key = format!("{}:{}", ip.0, api_tokens::hash(&account));
    let budget = app.limiters.login.hit(&key);
    if let Some(refusal) = budget.refusal() {
        return refusal;
    }
    let result = check_credentials(&app, &body).await;
    if result.is_ok() {
        app.limiters.login.refund(&key);
    }
    budget.advertise(result.into_response())
}

async fn check_credentials(app: &App, body: &Fields) -> Result<Json<Value>, ApiError> {
    #[derive(sqlx::FromRow)]
    struct Account {
        #[sqlx(flatten)]
        user: User,
        password_hash: String,
    }

    let given = |key| body.text(key).filter(|text| !text.is_empty());
    let (Some(email), Some(password)) = (given("email"), given("password")) else {
        return Err(ApiError::bad_request("email and password are required"));
    };
    let account: Option<Account> = sqlx::query_as(
        "SELECT id, username, email, password_hash, token_version, created_at, updated_at
           FROM users WHERE email = $1",
    )
    .bind(email)
    .fetch_optional(&app.db)
    .await?;

    // Compared even when there is no account; see `Passwords::matches`.
    let stored = account.as_ref().map(|account| account.password_hash.clone());
    let matches = app.passwords.matches(password, stored).await.map_err(ApiError::internal)?;
    match account {
        Some(account) if matches => Ok(Json(signed_in(app, &account.user)?)),
        _ => Err(ApiError::unauthorized("Invalid credentials")),
    }
}

fn signed_in(app: &App, user: &User) -> Result<Value, ApiError> {
    let token = app.sessions.sign(user.id, &user.username, user.token_version).map_err(ApiError::internal)?;
    Ok(json!({ "user": user, "token": token }))
}

/// `POST /api/auth/logout`. Retires every session token the user holds.
pub async fn logout(State(app): State<Arc<App>>, user: SessionUser) -> Result<StatusCode, ApiError> {
    sqlx::query("UPDATE users SET token_version = token_version + 1 WHERE id = $1")
        .bind(user.id)
        .execute(&app.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// One `@`, no spaces, and a dot inside the domain.
fn looks_like_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else { return false };
    let dot_inside =
        |domain: &str| domain.char_indices().any(|(at, c)| c == '.' && at > 0 && at + 1 < domain.len());
    !local.is_empty() && !domain.contains('@') && !email.contains(char::is_whitespace) && dot_inside(domain)
}

#[cfg(test)]
mod tests {
    use super::looks_like_email;

    #[test]
    fn email_shape() {
        for good in ["a@b.co", "a.b+c@x.y.z", "ก@ข.ไทย", "a@b..c"] {
            assert!(looks_like_email(good), "{good}");
        }
        for bad in ["", "a", "a@b", "@b.co", "a@.co", "a@b.", "a@b@c.d", "a b@c.d"] {
            assert!(!looks_like_email(bad), "{bad}");
        }
    }
}
