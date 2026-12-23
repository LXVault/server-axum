---
name: repository-rules
description: Rules specific to the mcp-rag-server backend: the single schema file, layer boundaries, the two auth paths, and the embedding invariants.
---

# Repository Rules

Rules that are true for this backend and nowhere else. Conventions true for more than this
repository live in the shared set and are never restated here.

## Mode and shared set

This repository is a **Mode B consumer**. The shared instruction set is resolved through
the `lxagents-agents-base` MCP connector, as declared in the bootstrap block of
[`../../AGENTS.md`](../../AGENTS.md). Nothing from that set is copied into this repository.

## The schema is one idempotent file

`db/init.sql` is the only schema definition. There is no migrations folder, no migration
tool, and no numbered migration files.

* Every schema change is appended to `db/init.sql` and must be **safe to re-run on every
  boot**. Use `CREATE TABLE IF NOT EXISTS`, `ADD COLUMN IF NOT EXISTS`,
  `CREATE INDEX IF NOT EXISTS`, and guarded `DO $$ ... END $$` blocks for anything those
  cannot express.
* `apply_schema` in `src/db.rs` applies it on every boot unless `AUTO_MIGRATE=false`. The
  file is compiled into the program, so an edit needs a rebuild. It runs the whole script in one round trip through the simple
  query protocol, so the script must stay parameter free.
* A destructive statement, a `DROP` or a rewriting `ALTER`, is only acceptable inside a
  guard that makes it a no-op once applied. Assume the script runs against a database that
  already holds production rows.
* Existing databases and fresh ones take the same path. Never write a statement that only
  works on an empty database.

Schema documentation for humans lives in
[`../../wiki/information/architecture.md`](../../wiki/information/architecture.md), not in
this file.

## Layers

Request flow is `src/main.rs` to `src/app.rs` to `src/routes/`, with `src/http/` holding what
a handler receives and `src/services/` what handlers share.

* **Routes** own validation, authorization and SQL. `src/routes/mod.rs` only wires paths to
  handlers and to their request budgets.
* **HTTP** holds extractors and middleware: who is calling, how often, with what body.
* **Services** hold logic shared by more than one handler. Anything both the web path and the
  MCP path need goes here so the two behave identically. File ingestion is the worked
  example: `src/services/files.rs` is called by both `routes/files.rs` and
  `routes/knowledge.rs`.
* A handler returns `Result<_, ApiError>`. No `unwrap`, `expect` or indexing on anything a
  request or the database supplies.

## Two authentication paths, never mixed

* `SessionUser` in `src/http/auth.rs` verifies a JWT. It guards the human facing routes.
* `ProjectToken` in the same file verifies a per project token and carries the token, the
  user and the project. It guards `/api/mcp`. Membership and role are read fresh on every
  request, so a removal or a demotion applies to the next call.

**Security invariant: an MCP handler resolves the acting user and the target project
from `ProjectToken` only, never from the request body.** The MCP surface is driven by a
language model, so any identity or project taken from arguments is a privilege escalation
a prompt injection can reach. Do not add an MCP route that accepts a project id, a user
id, or a role as a parameter.

**Role checks go through `src/services/roles.rs`, not through a check of their own.**
`can_write(is_owner, role)` and `can_administer(is_owner, role)` are the only two questions the
application asks, and they take ownership as a separate flag because the owner is
`documents.owner_id` and not a role. `Access` in
`src/services/access.rs` asks them for a loaded project, on both paths. An inline
`is_owner || role == "admin"` puts back the bug that file exists to prevent.

## Embeddings

* There is **no server owned OpenRouter key**. Every embedding call spends the acting
  user's own key, decrypted per request by `src/services/user_keys.rs` from
  `user_openrouter_keys`. A missing key is a `412`, never a fallback to someone else's key.
* All outbound embedding traffic goes through `Embedder::embed` in `src/services/embeddings.rs`.
  Do not call the OpenRouter endpoint directly from a handler.
* **Content and vectors are separate tables.** `document_chunks` holds the text;
  `document_chunk_embeddings` holds one vector per `(chunk_id, model_name)`. Never add an
  embedding column back to `document_chunks`: that shape is what made a model change
  destroy a knowledge base, and the split is the fix.
* **A model change is additive and must stay that way.** Nothing deletes a vector
  implicitly. Selecting a different model only updates `documents.embedding_model`, and the
  old vectors stay so switching back costs nothing. The only route that removes a vector is
  the explicit delete, and it refuses to touch the model currently selected.
* **Report coverage wherever you report a chunk count.** A chunk with no row for the
  current model is invisible to search, so a bare count makes an uncovered knowledge base
  look empty. Use `src/services/coverage.rs` rather than counting chunks inline.
* The `embedding` column is a **dimensionless** `vector` so projects can choose models of
  different sizes, and two models' rows can sit in the table at once. That is why there is
  no HNSW or ivfflat index on it: pgvector's ANN indexes need a fixed dimension. Search
  uses exact KNN with `<=>`, joined on `model_name` so vectors from two models are never
  compared. Do not add an ANN index without first fixing the dimension.
* **Every write to a `model_name` column goes through `normalize_model`**, which trims
  and lower-cases, per the shared `agents_model_naming_convention` tool. Enforce the full
  `{platform}/{model}` shape with `normalize_chosen_model` where a person chooses a model;
  keep reads tolerant, because an older database may hold a bare name.
* **Backfilling is explicit and batched.** It spends the caller's OpenRouter credits, so
  nothing triggers it implicitly, and it stops at `BACKFILL_LIMIT` rather than
  running for minutes. It only inserts, so repeating it is safe.

## Naming

`documents` is the projects table. A project, a document and a knowledge base are the same
row; the table name predates the product naming and is load bearing across the schema, the
API and the client. Do not rename it opportunistically, and do not introduce a second word
for it in new code.

## What must not be introduced

* A second schema source, a migrations directory, or an ORM.
* A global or shared OpenRouter API key, in code, in `.env.example`, or in a default.
* Logging or auditing that records a decrypted API key, a token, or a password hash.
  `src/services/audit.rs` records the actor and the action, never the secret.
* An MCP route whose authorization depends on request arguments.

## Running it

`cargo run` for the server and `cargo test` for the tests. The end-to-end tests need
`TEST_DATABASE_URL` and `--include-ignored`, and a schema, SQL or handler change is not
verified without them. Say so plainly when reporting work rather than implying that plain
`cargo test` covered it. `cargo clippy --all-targets` and `cargo fmt --check` must be clean.
