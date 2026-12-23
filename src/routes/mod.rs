//! One file per feature. A handler validates, authorizes, runs its SQL and answers.

mod analysis;
mod auth;
mod files;
mod knowledge;
mod mcp;
mod me;
mod models;
mod projects;
mod tokens;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    middleware,
    routing::{delete, get, post, put},
};
use serde_json::json;

use crate::{
    app::App,
    http::rate_limit::{Group, Limiter, Limiters, limit},
};

/// The largest body any route accepts.
pub const LARGEST_BODY: usize = files::BODY_LIMIT;

/// A whole file travels as base64 inside one JSON field on this route.
const MCP_FILE_BODY_LIMIT: usize = 20 * 1024 * 1024;

/// Everything under `/api`. Each group has its own request budget.
pub fn router(app: &Arc<App>) -> Router<Arc<App>> {
    let budget = |pick: fn(&Limiters) -> &Limiter| {
        middleware::from_fn_with_state(Group { app: app.clone(), pick }, limit)
    };

    let register = Router::new()
        .route("/auth/register", post(auth::register))
        .route_layer(budget(|limiters| &limiters.register));

    let mcp = Router::new()
        .route("/mcp/me", get(mcp::whoami))
        .route("/mcp/project", get(mcp::get_project))
        .route("/mcp/projects", post(mcp::refuse_project_creation))
        .route("/mcp/project/title", put(mcp::set_title))
        .route("/mcp/project/description", put(mcp::set_description))
        .route("/mcp/project/members", post(mcp::add_member))
        .route("/mcp/search", post(knowledge::search))
        .route("/mcp/knowledge", post(knowledge::add))
        .route("/mcp/files", post(knowledge::upload).layer(DefaultBodyLimit::max(MCP_FILE_BODY_LIMIT)))
        .route_layer(budget(|limiters| &limiters.mcp));

    let web = Router::new()
        .route("/auth/logout", post(auth::logout))
        .route("/profile", get(me::profile))
        .route("/me/openrouter-key", get(me::key_status).put(me::set_key).delete(me::delete_key))
        .route("/analysis", get(analysis::summary))
        .route("/tokens", get(tokens::list))
        .route("/documents", get(projects::list).post(projects::create))
        .route("/documents/{id}", get(projects::read).put(projects::update))
        .route("/documents/{id}/members", get(projects::members).post(projects::add_member))
        .route("/documents/{id}/members/{user}", delete(projects::remove_member))
        .route(
            "/documents/{id}/files",
            get(files::list).post(files::upload).layer(DefaultBodyLimit::max(files::BODY_LIMIT)),
        )
        .route("/documents/{id}/files/{file}", delete(files::delete))
        .route("/documents/{id}/token", get(tokens::read).post(tokens::issue).delete(tokens::revoke))
        .route("/documents/{id}/embedding-model", get(models::read).put(models::choose))
        .route("/documents/{id}/embeddings/backfill", post(models::backfill))
        // A wildcard, because a model id has a slash in it.
        .route("/documents/{id}/embeddings/{*model}", delete(models::delete_vectors))
        .route_layer(budget(|limiters| &limiters.api));

    Router::new()
        // No budget: a liveness probe must not be able to use one up.
        .route("/ping", get(async || Json(json!({ "pong": true }))))
        // Its budget depends on the account in the body, so the handler spends it.
        .route("/auth/login", post(auth::login))
        .merge(register)
        .merge(mcp)
        .merge(web)
}
