---
name: Project Status
description: What is true of this repository right now - capabilities, stack, health and the last change.
tags: [agents/state]
updated: 2026-12-23
---

# Project Status

The current state only. What is unfinished is in [[open-work]], what is broken in [[known-issues]].

## What exists

A working backend in Rust on axum. It compiles to one file, `mcp-rag-server`, which carries
the schema and is all the Docker image runs. It replaced an Express server with the same
routes, answers, schema and environment variables. Checked against the repository on
2026-12-23.

* Auth: register, login, JWT sessions, bcrypt password hashes.
* Projects: the `documents` table, with members and roles of `owner`, `admin`, `editor`,
  `viewer`.
* Per project execution tokens, at most one per user per project, presented by the MCP
  server so every action traces back to a user.
* Knowledge ingestion for `.md`, `.txt` and `.pdf`, chunked, embedded and stored.
* Semantic search by exact KNN over pgvector.
* Per user OpenRouter API keys, encrypted at rest with AES-256-GCM.
* An audit log of who did what through which token.
* A `/api/analysis` aggregate for the web app's charts.

## Stack

Rust 1.97 with axum and tokio, sqlx for PostgreSQL with pgvector, `pdf-extract` and `lopdf`
for PDF text, `jsonwebtoken` and `bcrypt` for auth, `aes-gcm` and `scrypt` for stored keys. Embeddings come from OpenRouter's
OpenAI compatible endpoint using each user's own key.

## Shared instruction set

Mode B consumer. The shared set is resolved through the `lxagents-agents-base` MCP
connector, adopted version `1.0.0`. Nothing from it is copied into this repository.

## What is not built

* No CI workflow, so nothing runs the tests unless a person or an agent does.
* No migrations tooling. `db/init.sql` is applied idempotently on boot instead.
* No automatic backfill. Changing a project's embedding model never spends the user's
  OpenRouter credits on its own, by design.

## Embedding model handling

Resolved in `1.1.0`. Content and vectors are separate tables:
`document_chunks` holds text, `document_chunk_embeddings` holds one vector per
`(chunk_id, model_name)`. A project can hold vectors for several models at once, changing
the selected model deletes nothing, and switching back to a model the project already
covered is instant.

Chunks with no vector for the newly selected model are reported as pending coverage rather
than silently missing, and `POST /api/documents/:id/embeddings/backfill` embeds them in
batches of 100 using the caller's own OpenRouter key. Removing a model's vectors is a
deliberate call and is refused for the model currently selected.

Verified against PostgreSQL 16 with pgvector 0.6.0: the migration moves an older
database's single vector per chunk into the new table, collapses case variants of a model
name, is a no-op on every later boot, and search returns ranked rows on migrated data.

## Last change

[[2026-12-23-rust-server]]
