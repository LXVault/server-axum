use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use sqlx::PgPool;
use tower_http::{
    cors::{AllowHeaders, AllowOrigin, CorsLayer},
    normalize_path::NormalizePath,
    timeout::RequestBodyTimeoutLayer,
};

use crate::{
    config::Config,
    db,
    http::{drain::drain, error::ApiError, rate_limit::Limiters},
    routes,
    services::{crypto::Vault, embeddings::Embedder, passwords::Passwords, sessions::Sessions},
};

/// The JSON body limit. The MCP file route has its own; see `routes`.
const BODY_LIMIT: usize = 100 * 1024;

/// How long a client may pause while it sends a body.
const BODY_TIMEOUT: Duration = Duration::from_secs(30);

/// What every handler shares.
pub struct App {
    pub config: Config,
    pub db: PgPool,
    pub sessions: Sessions,
    pub passwords: Passwords,
    pub vault: Vault,
    pub embedder: Embedder,
    pub limiters: Limiters,
}

impl App {
    pub fn new(config: Config) -> Result<Self, String> {
        Ok(Self {
            db: db::connect(&config)?,
            sessions: Sessions::new(&config.jwt_secret, config.jwt_lifetime)?,
            passwords: Passwords::new(config.bcrypt_cost),
            vault: Vault::new(&config.encryption_key),
            embedder: Embedder::new(&config.openrouter_base_url)?,
            limiters: Limiters::default(),
            config,
        })
    }
}

/// The whole application. A trailing slash on a path is ignored.
pub fn service(app: Arc<App>) -> NormalizePath<Router> {
    let router = Router::new()
        .route("/", get(root))
        .route("/health", get(health))
        .nest("/api", routes::router(&app))
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
        .layer(middleware::from_fn(finish))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn_with_state(app.clone(), report_errors))
        .layer(middleware::from_fn(drain))
        .layer(RequestBodyTimeoutLayer::new(BODY_TIMEOUT))
        .layer(cors(&app.config.cors_origin))
        .layer(middleware::map_response(security_headers))
        .with_state(app);
    NormalizePath::trim_trailing_slash(router)
}

async fn root() -> Json<serde_json::Value> {
    Json(json!({
        "name": "mcp-rag-server",
        "version": env!("CARGO_PKG_VERSION"),
        "status": "running",
    }))
}

/// Unauthenticated, so the reason for a failure goes to the log and never to the caller:
/// a database error can name the user, the host and the credentials that failed.
async fn health(State(app): State<Arc<App>>) -> Response {
    match db::health_check(&app.db).await {
        Ok(()) => Json(json!({ "status": "ok" })).into_response(),
        Err(err) => {
            eprintln!("[health] database check failed: {err}");
            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "status": "degraded" }))).into_response()
        }
    }
}

async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response()
}

/// Run the handler to its end even if the client goes away. Dropped half way, an upload or a
/// backfill would lose embeddings the user has already paid for, and an action its audit row.
async fn finish(request: Request, next: Next) -> Response {
    let work = tokio::spawn(next.run(request)).await;
    work.unwrap_or_else(|panic| ApiError::internal(panic).into_response())
}

/// Log every refused or failed request. `ApiError` answers a server fault with a fixed
/// string; outside production the real message is put back, where it helps.
async fn report_errors(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let (method, uri) = (request.method().clone(), request.uri().clone());
    let mut response = next.run(request).await;
    let Some(err) = response.extensions_mut().remove::<ApiError>() else {
        return response;
    };
    eprintln!("[error] {method} {uri} -> {}: {}", err.status.as_u16(), err.message);
    if err.status.is_server_error() && !app.config.is_production() {
        *response.body_mut() = Json(json!({ "error": err.message })).into_response().into_body();
    }
    response
}

/// `*` reflects any origin. Anything else is a comma-separated allow list, compared without
/// trailing slashes. A request with no Origin is not a browser's and is not affected.
fn cors(allowed: &str) -> CorsLayer {
    let origins = if allowed.trim() == "*" {
        AllowOrigin::mirror_request()
    } else {
        let list: Vec<String> = allowed
            .split(',')
            .map(|origin| origin.trim().trim_end_matches('/').to_owned())
            .filter(|origin| !origin.is_empty())
            .collect();
        AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin.to_str().is_ok_and(|o| list.iter().any(|allowed| allowed == o.trim_end_matches('/')))
        })
    };
    CorsLayer::new().allow_origin(origins).allow_headers(AllowHeaders::mirror_request()).allow_methods([
        Method::GET,
        Method::HEAD,
        Method::PUT,
        Method::PATCH,
        Method::POST,
        Method::DELETE,
    ])
}

const SECURITY_HEADERS: [(HeaderName, &str); 12] = [
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self';base-uri 'self';font-src 'self' https: data:;form-action 'self';\
         frame-ancestors 'self';img-src 'self' data:;object-src 'none';script-src 'self';\
         script-src-attr 'none';style-src 'self' https: 'unsafe-inline';upgrade-insecure-requests",
    ),
    (HeaderName::from_static("cross-origin-opener-policy"), "same-origin"),
    (HeaderName::from_static("cross-origin-resource-policy"), "same-origin"),
    (HeaderName::from_static("origin-agent-cluster"), "?1"),
    (header::REFERRER_POLICY, "no-referrer"),
    (header::STRICT_TRANSPORT_SECURITY, "max-age=31536000; includeSubDomains"),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::X_DNS_PREFETCH_CONTROL, "off"),
    (HeaderName::from_static("x-download-options"), "noopen"),
    (header::X_FRAME_OPTIONS, "SAMEORIGIN"),
    (HeaderName::from_static("x-permitted-cross-domain-policies"), "none"),
    (header::X_XSS_PROTECTION, "0"),
];

async fn security_headers(mut response: Response) -> Response {
    for (name, value) in SECURITY_HEADERS {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    response
}
