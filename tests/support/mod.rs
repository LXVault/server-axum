//! Starts the server, its database and a stand-in for OpenRouter.

use std::{
    net::SocketAddr,
    process::Stdio,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use axum::{Json, Router, routing::post};
use reqwest::{Client, Method, RequestBuilder, StatusCode, multipart};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    process::{Child, Command},
    task::JoinHandle,
};

const PASSWORD: &str = "secret123";
/// Written by the Node libraries the Express server used. They exist only for this test.
const NODE_JWT_SECRET: &str = "node-jwt-secret";
const NODE_ENCRYPTION_KEY: &str = "node encryption key";

pub struct NodeValues {
    pub user: &'static str,
    pub session: &'static str,
    /// Of `PASSWORD`.
    pub password_hash: &'static str,
    /// The oldest stored form: no salt, and a single SHA-256 as the derivation.
    pub key_ciphertext: &'static str,
    pub key_iv: &'static str,
    pub key_auth_tag: &'static str,
}

pub const NODE: NodeValues = NodeValues {
    user: "5b0c1f8e-3f0a-4c53-9a51-0d9a4c1b7e11",
    session: "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiI1YjBjMWY4ZS0zZjBhLTRjNTMtOWE1MS0wZDlhNGMxYjdlMTEiLCJ1c2VybmFtZSI6Im9sZCIsInZlciI6MCwiaWF0IjoxNzk4MDM5Nzg5LCJleHAiOjQ5NTM3OTk3ODksImF1ZCI6Im1jcC1yYWctc2VydmVyLWFwaSIsImlzcyI6Im1jcC1yYWctc2VydmVyIn0.NG28xlG5-tgAGAcnT_9eCqxlORIRqbiEmYuTTso32e4",
    password_hash: "$2b$04$1k0hG9xTCYsIzC2yr/KkquWPSVLkZnbgWYhCIrA2dCEIUJOAMdjJq",
    key_ciphertext: "zMRDDD1etj9RQnFuZiOe",
    key_iv: "voRCUEAO8tZTUwQx",
    key_auth_tag: "v3r650dAVzKWrlIUmcc7aA==",
};

static NEXT: AtomicU32 = AtomicU32::new(0);

pub struct Server {
    pub http: Client,
    pub origin: String,
    database: Option<Database>,
    _process: Child,
}

impl Server {
    pub async fn start() -> Self {
        Self::start_with(&[]).await
    }

    pub async fn start_with(variables: &[(&str, &str)]) -> Self {
        let database = Database::create().await;
        let openrouter = fake_openrouter().await;
        let mut all = vec![
            ("NODE_ENV", "development"),
            ("JWT_SECRET", NODE_JWT_SECRET),
            ("ENCRYPTION_KEY", NODE_ENCRYPTION_KEY),
            ("DATABASE_URL", database.url.as_str()),
            ("OPENROUTER_BASE_URL", openrouter.as_str()),
        ];
        all.extend_from_slice(variables);
        let mut server = Self::spawn(&all).await;
        // The schema is applied after the server starts to listen.
        server.wait_for_schema(&database).await;
        server.database = Some(database);
        server
    }

    pub async fn without_database() -> Self {
        Self::with_database_at("postgresql://nobody@localhost:1/none").await
    }

    pub async fn with_database_at(url: &str) -> Self {
        Self::spawn(&[("DATABASE_URL", url)]).await
    }

    async fn spawn(variables: &[(&str, &str)]) -> Self {
        let port = free_port().await;
        let process = command(variables)
            .env("PORT", port.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let server = Self {
            // The proxy a developer may have configured is not for localhost.
            http: Client::builder().no_proxy().build().unwrap(),
            origin: format!("http://localhost:{port}"),
            database: None,
            _process: process,
        };
        for _ in 0..200 {
            if server.http.get(format!("{}/api/ping", server.origin)).send().await.is_ok() {
                return server;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the server did not start");
    }

    async fn wait_for_schema(&self, database: &Database) {
        let mut connection = database.connect().await;
        for _ in 0..200 {
            let ready: bool = sqlx::query_scalar("SELECT to_regclass('audit_logs') IS NOT NULL")
                .fetch_one(&mut connection)
                .await
                .unwrap();
            if ready {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the schema was not applied");
    }

    /// A request from an address of its own, so tests do not share a request budget.
    pub fn request(&self, method: Method, path: &str, token: &str) -> RequestBuilder {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let address = format!("10.{}.{}.{}", n >> 16 & 255, n >> 8 & 255, n & 255);
        let request = self.http.request(method, format!("{}/api{path}", self.origin));
        let request = request.header("x-forwarded-for", address);
        if token.is_empty() { request } else { request.bearer_auth(token) }
    }

    pub async fn call(&self, method: Method, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        answer(self.request(method, path, token).json(&body)).await
    }

    pub async fn upload(&self, path: &str, token: &str, form: multipart::Form) -> (StatusCode, Value) {
        answer(self.request(Method::POST, path, token).multipart(form)).await
    }

    /// Register someone and return their session token.
    pub async fn user(&self, name: &str) -> String {
        let body = json!({ "username": name, "email": format!("{name}@example.com"), "password": PASSWORD });
        let (status, answer) = self.call(Method::POST, "/auth/register", "", body).await;
        assert_eq!(status, 201, "{answer}");
        text(&answer["token"])
    }

    pub async fn login(&self, name: &str) -> String {
        let body = json!({ "email": format!("{name}@example.com"), "password": PASSWORD });
        let (status, answer) = self.call(Method::POST, "/auth/login", "", body).await;
        assert_eq!(status, 200, "{answer}");
        text(&answer["token"])
    }

    pub async fn project(&self, owner: &str, title: &str) -> String {
        let (status, answer) = self.call(Method::POST, "/documents", owner, json!({ "title": title })).await;
        assert_eq!(status, 201, "{answer}");
        text(&answer["document"]["id"])
    }

    pub async fn add_member(&self, owner: &str, project: &str, name: &str, role: &str) {
        let body = json!({ "identifier": name, "role": role });
        let path = format!("/documents/{project}/members");
        assert_eq!(self.call(Method::POST, &path, owner, body).await.0, 201);
    }

    pub async fn project_token(&self, session: &str, project: &str) -> String {
        let path = format!("/documents/{project}/token");
        let (status, answer) = self.call(Method::POST, &path, session, json!({})).await;
        assert_eq!(status, 201, "{answer}");
        text(&answer["token"])
    }

    pub async fn execute(&self, sql: &str) {
        let mut connection = self.database.as_ref().unwrap().connect().await;
        connection.execute(sqlx::raw_sql(AssertSqlSafe(sql))).await.unwrap();
    }

    pub async fn count(&self, sql: &'static str) -> i64 {
        let mut connection = self.database.as_ref().unwrap().connect().await;
        sqlx::query_scalar(sql).fetch_one(&mut connection).await.unwrap()
    }
}

/// Start the program and return what it printed before refusing to run.
pub async fn run_to_exit(variables: &[(&str, &str)]) -> String {
    let run = command(variables).env("PORT", free_port().await.to_string()).output();
    let output = tokio::time::timeout(Duration::from_secs(10), run).await.expect("it started").unwrap();
    assert!(!output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

pub fn form(files: &[(&'static str, &'static str, &[u8])]) -> multipart::Form {
    files.iter().fold(multipart::Form::new(), |form, (field, name, bytes)| {
        form.part(*field, multipart::Part::bytes(bytes.to_vec()).file_name(*name))
    })
}

fn command(variables: &[(&str, &str)]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mcp-rag-server"));
    command.env_clear().envs(variables.iter().copied()).env("BCRYPT_SALT_ROUNDS", "4").kill_on_drop(true);
    // Away from the repository, so a developer's own .env is not read.
    command.current_dir(std::env::temp_dir());
    command
}

async fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port()
}

async fn answer(request: RequestBuilder) -> (StatusCode, Value) {
    let response = request.send().await.unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

/// Answers with a vector that depends only on the text, so equal texts score 1. Takes a while
/// over a text that starts with "slow".
async fn fake_openrouter() -> String {
    let embed = async |Json(request): Json<Value>| {
        let input = text(&request["input"]);
        if input.starts_with("slow") {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let mut vector = [0.01_f64; 8];
        for (at, byte) in input.bytes().enumerate() {
            vector[at % 8] += f64::from(byte) * (1.0 + at as f64);
        }
        Json(json!({ "data": [{ "embedding": vector }] }))
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().route("/embeddings", post(embed));
    tokio::spawn(async move { axum::serve(listener, router).await });
    origin
}

/// Accept one connection, keep the first thing its TLS client says, and hang up. A PostgreSQL
/// client asks whether it may use TLS first.
pub async fn record_tls_hello(postgres: bool) -> (SocketAddr, JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hello = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        if postgres {
            stream.read_exact(&mut [0; 8]).await.unwrap();
            stream.write_all(b"S").await.unwrap();
        }
        let mut header = [0; 5];
        stream.read_exact(&mut header).await.unwrap();
        let mut hello = vec![0; usize::from(u16::from_be_bytes([header[3], header[4]]))];
        stream.read_exact(&mut hello).await.unwrap();
        hello
    });
    (address, hello)
}

/// Whether the message carries a key for X25519MLKEM768: its number, 0x11EC, then the length
/// of that key, 1216. A client sends a key only for the exchange it prefers.
pub fn offers_ml_kem(hello: &[u8]) -> bool {
    hello.windows(4).any(|bytes| bytes == [0x11, 0xEC, 0x04, 0xC0])
}

struct Database {
    admin_url: String,
    url: String,
    name: String,
}

impl Database {
    async fn create() -> Self {
        let admin_url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL is not set");
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("mcp_rag_test_{}_{id}", std::process::id());
        let mut admin = PgConnection::connect(&admin_url).await.unwrap();
        admin.execute(AssertSqlSafe(format!("CREATE DATABASE {name}"))).await.unwrap();
        let (server, _) = admin_url.rsplit_once('/').expect("TEST_DATABASE_URL names a database");
        Self { url: format!("{server}/{name}"), admin_url, name }
    }

    async fn connect(&self) -> PgConnection {
        PgConnection::connect(&self.url).await.unwrap()
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let (admin_url, name) = (self.admin_url.clone(), self.name.clone());
        // Dropping is synchronous and a test's runtime is ending, so this needs its own.
        let cleanup = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let mut admin = PgConnection::connect(&admin_url).await?;
                let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                admin.execute(AssertSqlSafe(sql)).await
            })
        });
        if !matches!(cleanup.join(), Ok(Ok(_))) {
            eprintln!("could not drop the test database {}", self.name);
        }
    }
}
