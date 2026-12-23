---
name: agent-wiki-context-repository-map
description: Orientation for an agent before touching this backend. What lives where, how to run and verify it, entry points, and the gotchas that cost time.
---

# Repository Map

Read this before editing anything in `mcp-rag-server`. Underlying facts live once in
`wiki/` and are linked rather than repeated.

## What this is

A JSON API in Rust, on axum and sqlx, over PostgreSQL with pgvector. It backs two clients:
the React web app in `LXVault/client-reactjs` and the MCP server in `LXVault/mcp`. Both talk
to the same routes under `/api`. Concepts and vocabulary:
[`../../../wiki/information/overview.md`](../../../wiki/information/overview.md).

It replaced an Express server on 2026-12-23. History from before that names
`.js` and `.ts` files that no longer exist; `git show 244260c:src/...` still has them.

## Layout

| Path | Holds |
|---|---|
| `src/main.rs` | Boot: configuration, listener, database check, schema, graceful shutdown. Also the entry of the PDF child process. |
| `src/serve.rs` | The accept loop, with the connection time limits `axum::serve` does not have. |
| `src/app.rs` | `App`, the state every handler shares, and the service around the routes: CORS, security headers, body limit, `/health`, 404, error logging. |
| `src/config.rs` | Every environment variable, its fallback, and the production guards. |
| `src/db.rs` | The pool, `apply_schema`, and `Timestamp`, which every date in an answer uses. |
| `src/routes/` | One file per feature, holding its handlers and their SQL. `mod.rs` maps paths to them and gives each group its request budget. |
| `src/http/` | What stands between a request and a handler: `auth.rs`, `body.rs`, `client_ip.rs`, `rate_limit.rs`, `drain.rs`, `error.rs`. |
| `src/services/` | Logic more than one handler needs: access, roles, members, embeddings, chunks, coverage, file ingestion, PDF text, crypto, passwords, sessions, tokens, audit. |
| `db/init.sql` | The one and only schema definition. Idempotent by construction, and compiled into the program. |
| `tests/api.rs` | End-to-end tests: the real program, over HTTP, on a real database. |

## Running and verifying

```
cargo run            # PORT, default 4000
curl localhost:4000/health
cargo test
cargo clippy --all-targets
TEST_DATABASE_URL=postgresql://postgres@localhost:5432/postgres cargo test -- --include-ignored
```

Full setup, including the database: [`../../../wiki/environments/setup.md`](../../../wiki/environments/setup.md).

**Plain `cargo test` skips the database tests.** A change to SQL, the schema or a handler is
not verified until the last command has run. SQL is checked when it runs, not when it
compiles.

## Gotchas

* **The schema runs on every boot.** Any statement you add to `db/init.sql` executes against
  databases that already hold rows, every time the process starts. If it is not idempotent
  it is a bug that only shows up in production. It goes through the simple query protocol in
  one call, so it takes no bind parameters.
* **`documents` is the projects table.** A project, a document and a knowledge base are one
  row. The API, the client and the tokens all key off it.
* **Two ways to be someone.** `SessionUser` comes from a JWT and `ProjectToken` from a
  project token. An MCP handler takes the user and the project from `ProjectToken` alone; see
  [`../../rules/repository.md`](../../rules/repository.md) for why that is a security
  invariant.
* **Order the arguments of a handler with the body last.** axum runs extractors left to
  right, so `SessionUser` before `Fields` refuses a stranger before reading what they sent.
* **The upload handler takes the raw `Request`.** It opens the multipart body only after the
  access check. Taking `Multipart` as an argument would hold up to 200 MB for someone who is
  about to be refused.
* **Role checks go through `src/services/roles.rs`.** `can_write` and `can_administer` are
  the only two questions, and `Access` in `src/services/access.rs` asks them for a loaded
  project. Administration is stricter than writing on purpose: an editor who could grant
  roles could promote themselves.
* **A project token is checked against live membership on every request.** The query is in
  `src/http/auth.rs`. Without that join, removing someone would not stop their token.
* **A session is more than a signature.** `SessionUser` reads `users` on every request,
  because a deleted user's token must stop working and `ver` must match `token_version` or
  logout revokes nothing.
* **Sign-in timing is a security property.** `Passwords::matches` does one bcrypt comparison
  whether or not the account exists. Returning early for an unknown account tells anyone
  with a clock which accounts exist.
* **No server owned OpenRouter key.** Embedding calls spend the acting user's key. A missing
  key is a `412`.
* **A chunk's text and its vector are different rows.** `document_chunks` is content and
  `document_chunk_embeddings` is one vector per `(chunk_id, model_name)`. Write both in one
  transaction, through `chunks::insert`.
* **A chunk count is not a searchable count.** Search only sees chunks with a vector for the
  project's current model, so report `src/services/coverage.rs` beside a count.
* **The `embedding` column has no dimension and no ANN index,** so projects can use models of
  different sizes. Do not add an index without fixing the dimension first.
* **An upload is bounded by chunk count, not only by size.** `MAX_CHUNKS_PER_FILE` in
  `src/services/files.rs` must stay before the first embedding call.
* **A PDF is read in a child process,** this same program with one argument. A panic, a stack
  overflow or a loop in a PDF crate then costs one file. Do not call the crates directly, and
  do not set `panic = "abort"`: the child relies on catching a panic to try its second reader.
* **`TRUST_PROXY` is a number, never `true`.** Every rate limit rests on it. The default of
  `1` is right behind Render; use `0` for `cargo run` with no proxy.
* **Sign-in counts failures, not attempts.** The handler spends the budget first and refunds
  it on success, so concurrent guesses cannot all slip in before the first is counted.
* **Bcrypt and scrypt go through `src/services/cpu.rs`.** It keeps them off the async threads
  and runs four at a time. `spawn_blocking` alone starts hundreds, and each scrypt holds
  32 MiB.
* **`encrypt` never uses the derived-key cache.** Its salt is new, so it can never be a hit
  and would only push out entries that can.
* **A stored key with no `key_kdf` is old, not corrupt.** It opens through a single SHA-256
  and is rewritten under scrypt the first time it is read. That rewrite is best effort and
  must not fail the request. The two columns must stay nullable, because `db/init.sql` runs
  against databases that hold such rows.
* **The single SHA-256 in `src/services/api_tokens.rs` is correct.** It hashes 32 random
  bytes, so there is nothing for a slow hash to protect.
* **`sslmode` keeps node-postgres's meaning,** not libpq's; see `split_ssl_mode` in
  `src/db.rs`. sqlx alone would accept any certificate for `sslmode=require`.
* **Do not return error text you did not write.** A `5xx` is replaced by a fixed string in
  production, but an upload's `failed` list and the backfill's `502` are written by hand for
  the same reason. See the error section in
  [`../../../wiki/information/architecture.md`](../../../wiki/information/architecture.md).
* **`tests/support/mod.rs` holds values the Express server produced:** a session, a password
  hash and a stored key. They prove that existing accounts survive. Do not regenerate them
  with this code.

## Where things get documented

Human documentation goes in `wiki/`, agent knowledge in `.agents/wiki/`, memory in
`.agents/memory/`, and indexes in `.agents/index/`. The placement rules are in
[`../../../AGENTS.md`](../../../AGENTS.md); the shared set is resolved through the
`lxagents-agents-base` connector and is never copied into this repository.
