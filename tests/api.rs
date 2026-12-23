//! The real program, over HTTP, against a real PostgreSQL with pgvector.
//!
//! Ignored by default because they need a database server. Run them with
//! `TEST_DATABASE_URL=postgresql://postgres@localhost:5432/postgres cargo test -- --include-ignored`
//! The role must be able to create databases: each test makes one and drops it at the end.

mod support;

use std::time::Duration;

use reqwest::{Method, StatusCode, multipart};
use serde_json::{Value, json};
use support::{NODE, Server, form};

const SMALL: &str = "openai/text-embedding-3-small";
const LARGE: &str = "openai/text-embedding-3-large";

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn roles_decide_what_each_person_and_their_assistant_can_do() {
    let server = Server::start().await;
    let owner = server.user("owner").await;
    let project = server.project(&owner, "Atlas").await;
    let base = format!("/documents/{project}");

    // read, edit, administer
    let matrix = [("admin", 200, 200, 201), ("editor", 200, 200, 403), ("viewer", 200, 403, 403)];
    for (role, read, edit, administer) in matrix {
        let member = server.user(role).await;
        server.add_member(&owner, &project, role, role).await;
        let token = server.project_token(&member, &project).await;
        let newcomer = format!("invited-by-{role}");
        server.user(&newcomer).await;
        let invite = json!({ "identifier": newcomer, "role": "viewer" });

        for (method, path, body, expected) in [
            (Method::GET, base.clone(), json!({}), read),
            (Method::PUT, base.clone(), json!({ "title": "Atlas" }), edit),
            (Method::POST, format!("{base}/members"), invite.clone(), administer),
        ] {
            let (status, answer) = server.call(method, &path, &member, body).await;
            assert_eq!(status, expected, "{role} on the web, {path}: {answer}");
        }
        for (method, path, body, expected) in [
            (Method::GET, "/mcp/project", json!({}), read),
            (Method::PUT, "/mcp/project/title", json!({ "title": "Atlas" }), edit),
            (Method::POST, "/mcp/project/members", invite.clone(), administer),
            // Whatever the role: a token is for one project.
            (Method::POST, "/mcp/projects", json!({ "title": "Another" }), 403),
        ] {
            let (status, answer) = server.call(method, path, &token, body).await;
            assert_eq!(status, expected, "{role} through a token, {path}: {answer}");
        }
    }

    let stranger = server.user("stranger").await;
    let (status, _) = server.call(Method::GET, &base, &stranger, json!({})).await;
    assert_eq!(status, 403);
    let (status, _) = server.call(Method::GET, "/mcp/me", &stranger, json!({})).await;
    assert_eq!(status, 401, "a session is not a project token");
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn access_ends_when_it_is_taken_away() {
    let server = Server::start().await;
    let owner = server.user("owner").await;
    let project = server.project(&owner, "Atlas").await;
    let member = server.user("member").await;
    server.add_member(&owner, &project, "member", "editor").await;
    let token = server.project_token(&member, &project).await;

    // A demotion applies to the next call.
    server.add_member(&owner, &project, "member", "viewer").await;
    let title = json!({ "title": "Mine" });
    assert_eq!(server.call(Method::PUT, "/mcp/project/title", &token, title).await.0, 403);

    // A removal stops the token, and adding the person back does not restart it.
    let (_, people) =
        server.call(Method::GET, &format!("/documents/{project}/members"), &owner, json!({})).await;
    let id = people["members"][0]["user_id"].as_str().unwrap();
    let path = format!("/documents/{project}/members/{id}");
    assert_eq!(server.call(Method::DELETE, &path, &owner, json!({})).await.0, 204);
    assert_eq!(server.call(Method::GET, "/mcp/me", &token, json!({})).await.0, 401);
    server.add_member(&owner, &project, "member", "editor").await;
    assert_eq!(server.call(Method::GET, "/mcp/me", &token, json!({})).await.0, 401);

    // Signing out ends every session, and signing in starts a new one.
    assert_eq!(server.call(Method::POST, "/auth/logout", &member, json!({})).await.0, 204);
    assert_eq!(server.call(Method::GET, "/profile", &member, json!({})).await.0, 401);
    let again = server.login("member").await;
    assert_eq!(server.call(Method::GET, "/profile", &again, json!({})).await.0, 200);
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn knowledge_goes_in_and_search_finds_it() {
    let server = Server::start().await;
    let owner = server.user("owner").await;
    let project = server.project(&owner, "Atlas").await;
    let token = server.project_token(&owner, &project).await;
    let files = format!("/documents/{project}/files");

    // Nothing is embedded without the person's own key.
    let note = || form(&[("files", "note.md", b"A note about otters.")]);
    assert_eq!(server.upload(&files, &owner, note()).await.0, 412);
    let key = json!({ "apiKey": "sk-or-test-1234" });
    assert_eq!(server.call(Method::PUT, "/me/openrouter-key", &owner, key).await.0, 201);

    let (status, answer) = server
        .upload(
            &files,
            &owner,
            form(&[
                ("files", "note.md", b"A note about otters."),
                ("files", "english.pdf", include_bytes!("fixtures/english.pdf")),
                ("files", "ไทย.pdf", include_bytes!("fixtures/thai.pdf")),
                ("files", "broken.pdf", b"not a pdf"),
            ]),
        )
        .await;
    assert_eq!(status, 201, "{answer}");
    assert_eq!(answer["files"].as_array().unwrap().len(), 3);
    assert_eq!(answer["files"][2]["filename"], "ไทย.pdf");
    let failed = json!([{ "filename": "broken.pdf", "error": "the file could not be read as text" }]);
    assert_eq!(answer["failed"], failed);

    let query = json!({ "query": "The knowledge base remembers this sentence.", "limit": 1 });
    let (_, found) = server.call(Method::POST, "/mcp/search", &token, query).await;
    assert_eq!(found["total"], 1);
    assert_eq!(found["results"][0]["content"], "The knowledge base remembers this sentence.");
    assert!((found["results"][0]["score"].as_f64().unwrap() - 1.0).abs() < 1e-6);

    let added = json!({ "content": "Otters hold hands." });
    assert_eq!(server.call(Method::POST, "/mcp/knowledge", &token, added).await.0, 201);
    let encoded = json!({ "filename": "b.txt", "contentBase64": "SGVsbG8=" });
    assert_eq!(server.call(Method::POST, "/mcp/files", &token, encoded).await.0, 201);

    // The file's chunks go with it.
    let id = answer["files"][0]["id"].as_str().unwrap();
    assert_eq!(server.call(Method::DELETE, &format!("{files}/{id}"), &owner, json!({})).await.0, 204);
    let (_, details) = server.call(Method::GET, "/mcp/project", &token, json!({})).await;
    assert_eq!(details["project"]["chunk_count"], 4);
    assert_eq!(server.count("SELECT count(*) FROM audit_logs WHERE token_id IS NOT NULL").await, 4);
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn changing_the_model_keeps_the_old_vectors_until_they_are_deleted() {
    let server = Server::start().await;
    let owner = server.user("owner").await;
    let project = server.project(&owner, "Atlas").await;
    let token = server.project_token(&owner, &project).await;
    let key = json!({ "apiKey": "sk-or-test-1234" });
    server.call(Method::PUT, "/me/openrouter-key", &owner, key).await;
    server.call(Method::POST, "/mcp/knowledge", &token, json!({ "content": "Otters." })).await;

    let model = format!("/documents/{project}/embedding-model");
    let vectors = |model: &str| format!("/documents/{project}/embeddings/{model}");
    let (status, _) = server.call(Method::DELETE, &vectors(SMALL), &owner, json!({})).await;
    assert_eq!(status, 409, "the model in use");

    let (_, state) = server.call(Method::PUT, &model, &owner, json!({ "model": LARGE })).await;
    assert_eq!(state["coverage"], json!({ "total": 1, "embedded": 0, "pending": 1 }));
    let (_, state) = server.call(Method::POST, &vectors("backfill"), &owner, json!({})).await;
    assert_eq!((&state["embedded"], &state["coverage"]["pending"]), (&json!(1), &json!(0)));
    assert_eq!(state["storedModels"].as_array().unwrap().len(), 2);

    let (status, state) = server.call(Method::DELETE, &vectors(SMALL), &owner, json!({})).await;
    assert_eq!((status, &state["removed"]), (StatusCode::OK, &json!(1)), "{state}");
    assert_eq!(state["storedModels"], json!([{ "model_name": LARGE, "chunks": 1 }]));
}

/// The embedding is paid for once it is asked for, so it must not be lost with the connection.
#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn work_finishes_after_the_client_leaves() {
    let server = Server::start().await;
    let owner = server.user("owner").await;
    let project = server.project(&owner, "Atlas").await;
    let token = server.project_token(&owner, &project).await;
    let key = json!({ "apiKey": "sk-or-test-1234" });
    server.call(Method::PUT, "/me/openrouter-key", &owner, key).await;

    let request = server
        .request(Method::POST, "/mcp/knowledge", &token)
        .json(&json!({ "content": "slow otters" }))
        .timeout(Duration::from_millis(200));
    assert!(request.send().await.unwrap_err().is_timeout());
    let recorded = "SELECT count(*) FROM audit_logs WHERE action_type = 'mcp.add_knowledge'";
    for _ in 0..100 {
        if server.count(recorded).await == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the note was not stored");
}

/// Rows and tokens written by the Express server this one replaced.
#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn accounts_sessions_and_keys_from_the_node_server_still_work() {
    let server = Server::start().await;
    server
        .execute(&format!(
            "INSERT INTO users (id, username, email, password_hash)
             VALUES ('{0}', 'old', 'old@example.com', '{1}');
             INSERT INTO user_openrouter_keys (user_id, key_ciphertext, key_iv, key_auth_tag, key_last4)
             VALUES ('{0}', '{2}', '{3}', '{4}', '1234')",
            NODE.user, NODE.password_hash, NODE.key_ciphertext, NODE.key_iv, NODE.key_auth_tag
        ))
        .await;
    assert_eq!(server.call(Method::GET, "/profile", NODE.session, json!({})).await.0, 200);
    let session = server.login("old").await;

    // Reading the key once moves it to the slower derivation, and it still opens after that.
    let project = server.project(&session, "Old").await;
    let token = server.project_token(&session, &project).await;
    for round in 1..=2 {
        let note = json!({ "content": "Otters." });
        let (status, answer) = server.call(Method::POST, "/mcp/knowledge", &token, note).await;
        assert_eq!(status, 201, "round {round}: {answer}");
    }
    let upgraded = "SELECT count(*) FROM user_openrouter_keys WHERE key_kdf IS NOT NULL";
    assert_eq!(server.count(upgraded).await, 1);
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn refusals_do_not_leak() {
    let server = Server::start_with(&[
        ("NODE_ENV", "production"),
        ("JWT_SECRET", "a real secret"),
        ("ENCRYPTION_KEY", "a real key"),
        ("CORS_ORIGIN", "https://app.example.com/"),
    ])
    .await;
    let owner = server.user("owner").await;

    // The same words whichever of the two is taken.
    let taken = |username: &str, email: &str| json!({ "username": username, "email": email, "password": "secret123" });
    let by_name = server.call(Method::POST, "/auth/register", "", taken("owner", "new@example.com")).await;
    let by_email = server.call(Method::POST, "/auth/register", "", taken("new", "owner@example.com")).await;
    assert_eq!(by_name.0, 409);
    assert_eq!(by_name, by_email);

    // A database error is logged, never returned.
    let title = json!({ "title": "x".repeat(300) });
    let (status, answer) = server.call(Method::POST, "/documents", &owner, title).await;
    assert_eq!((status.as_u16(), answer), (500, json!({ "error": "Internal Server Error" })));

    for (origin, allowed) in [("https://app.example.com", true), ("https://evil.example.com", false)] {
        let response =
            server.request(Method::GET, "/ping", "").header("origin", origin).send().await.unwrap();
        assert_eq!(response.headers().contains_key("access-control-allow-origin"), allowed, "{origin}");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert!(response.headers().contains_key("content-security-policy"));
    }
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn budgets_run_out() {
    let server = Server::start().await;
    server.user("owner").await;
    let attempt = |email: &'static str, password: &'static str| {
        let body = json!({ "email": email, "password": password });
        server
            .request(Method::POST, "/auth/login", "")
            .header("x-forwarded-for", "198.51.100.7")
            .json(&body)
            .send()
    };
    // A correct password spends nothing.
    for _ in 0..12 {
        assert_eq!(attempt("owner@example.com", "secret123").await.unwrap().status(), 200);
    }
    for _ in 0..10 {
        assert_eq!(attempt("owner@example.com", "wrong").await.unwrap().status(), 401);
    }
    let refused = attempt("owner@example.com", "secret123").await.unwrap();
    assert_eq!(refused.status(), 429);
    assert!(refused.headers().contains_key("retry-after"));
    assert_eq!(attempt("other@example.com", "wrong").await.unwrap().status(), 401, "its own budget");
}

/// The client must be able to read a refusal that came before its upload was read.
#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn a_refused_upload_gets_its_answer() {
    let server = Server::start().await;
    let owner = server.user("owner").await;
    let project = server.project(&owner, "Atlas").await;
    let stranger = server.user("stranger").await;
    let files = format!("/documents/{project}/files");
    let big = vec![b'a'; 10 * 1024 * 1024 + 1];
    let upload = || form(&[("files", "big.txt", &big)]);

    assert_eq!(server.upload(&files, "", upload()).await.0, 401);
    assert_eq!(server.upload(&files, &stranger, upload()).await.0, 403);
    let too_large = (StatusCode::PAYLOAD_TOO_LARGE, json!({ "error": "File too large" }));
    assert_eq!(server.upload(&files, &owner, upload()).await, too_large);
    let (status, _) = server.upload(&files, &owner, form(&[("files", "a.exe", b"x")])).await;
    assert_eq!(status, 400);
    let (status, _) = server.upload(&files, &owner, multipart::Form::new()).await;
    assert_eq!(status, 400);
    assert_eq!(server.call(Method::GET, &files, &owner, json!({})).await.1["total"], json!(0));
}

#[tokio::test]
async fn production_refuses_to_start_on_published_or_wildcard_settings() {
    let real = [
        ("NODE_ENV", "production"),
        ("JWT_SECRET", "a real secret"),
        ("ENCRYPTION_KEY", "a real key"),
        ("DATABASE_URL", "postgresql://nobody@localhost:1/none"),
    ];
    let missing = support::run_to_exit(&real[..1]).await;
    assert!(missing.contains("JWT_SECRET, ENCRYPTION_KEY, DATABASE_URL"), "{missing}");
    let mut wildcard = real.to_vec();
    wildcard.push(("CORS_ORIGIN", "*"));
    let refusal = support::run_to_exit(&wildcard).await;
    assert!(refusal.contains("ALLOW_ANY_ORIGIN"), "{refusal}");
}

/// No database is needed to stay up, only to be healthy.
#[tokio::test]
async fn health_says_only_that_the_database_is_away() {
    let server = Server::without_database().await;
    let response = server.http.get(format!("{}/health", server.origin)).send().await.unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(response.json::<Value>().await.unwrap(), json!({ "status": "degraded" }));
    assert_eq!(server.call(Method::GET, "/ping", "", json!({})).await.1, json!({ "pong": true }));
}

/// Traffic recorded today must stay secret from a quantum computer later. That rests on the
/// key exchange, so both connections the server opens must offer the post-quantum one first.
#[tokio::test]
async fn connections_offer_post_quantum_key_exchange() {
    let (address, hello) = support::record_tls_hello(true).await;
    let _server = Server::with_database_at(&format!("postgresql://u@{address}/d?sslmode=require")).await;
    assert!(support::offers_ml_kem(&hello.await.unwrap()), "the database connection");
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn embedding_calls_offer_post_quantum_key_exchange() {
    let (address, hello) = support::record_tls_hello(false).await;
    let openrouter = format!("https://{address}");
    let server = Server::start_with(&[("OPENROUTER_BASE_URL", &openrouter)]).await;
    let owner = server.user("owner").await;
    let project = server.project(&owner, "Atlas").await;
    let token = server.project_token(&owner, &project).await;
    let key = json!({ "apiKey": "sk-or-test-1234" });
    server.call(Method::PUT, "/me/openrouter-key", &owner, key).await;
    let note = json!({ "content": "Otters." });
    assert_eq!(server.call(Method::POST, "/mcp/knowledge", &token, note).await.0, 502);
    assert!(support::offers_ml_kem(&hello.await.unwrap()), "the connection to OpenRouter");
}
