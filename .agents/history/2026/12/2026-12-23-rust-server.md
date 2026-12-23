---
name: Rust Server
description: The Express server rewritten in Rust on axum - what stayed the same, what changed on purpose, and how the two were compared.
tags: [agents/history]
date: 2026-12-23
---

# Rust Server

**Goal.** The owner asked on 2026-12-23 for the server to be rewritten in Rust and named
`server-axum`, with nothing left to do once they rename the repository.

**Objective.** The same requests to the old and the new server give the same answers and the
same stored rows, except for the differences listed below. Accounts, sessions, project tokens
and stored OpenRouter keys made by the old server keep working.

**Detail.** The database schema, the environment variables, the port and every route stay as
they are. `client-reactjs` and `mcp` change only their references to this repository.

## Plan

| # | Title | Scope | Branch | PR |
|---|---|---|---|---|
| 1 | Rust server | Everything in this repository | `refactor/axum-server` | #25 |
| 2 | Release | Version, changelog, closing entry | `release/{version}` | |

The rewrite is one pull request because half a server cannot run. It waits for the owner to
rename the repository, and is not merged before that. The version is proposed as `4.0.0`,
since the build and start commands change, and is not approved yet.

## Different on purpose

| What | Before | Now |
|---|---|---|
| `DELETE /documents/{id}/embeddings/{model}` | 400 for every model | Works |
| Upload of an unsupported type | "Unexpected file field" | Names the allowed types |
| Non-ASCII upload filenames | Garbled | Kept |
| Blank `summary` on a new project | Stored as an empty string | Stored as null, as an update already did |
| A list or object where text is expected | Turned into text such as `[object Object]` | Treated as missing |
| Malformed JSON | The parser's own message | One that starts "The request body" |
| `contentBase64` that is only padding | "File is empty" | "not valid base64" |
| `JWT_EXPIRES_IN` that is not a duration | Sign-in fails | The server does not start |
| `NODE_ENV` unset in a release build | Development, guards off | Production, guards on |
| Chunk size | 1000 UTF-16 units | 1000 characters, which differs for emoji only |
| PDF text | Had page markers such as `-- 1 of 4 --` | None. Spacing differs a little |
| `.env` values with `$` or `#`, and lines that cannot be read | Taken as written; ignored | `$name` is replaced unless quoted; the start stops. See `wiki/environments/env.md` |
| `DATABASE_URL` to a transaction-mode pooler | Works | Needs `max_prepared_statements` above 0 |
| `null` for a title or summary | Stored as the text `null` | Refused for a title, cleared for a summary |
| `contentBase64` with a data-URL prefix or a stray last character | Stored as garbage or cut | 400 |
| Multipart names only in `filename*`, in Latin-1, or with capitalised keys | Accepted | Refused. No browser sends them |
| Text or a PDF containing a NUL character | Text failed; PDF kept it out | Stored without it |
| Paths | Any letter case | Case matters |
| JSON with a byte order mark or in UTF-16 | Accepted | 400 |
| `ETag` and `304`, compressed request bodies | Supported by Express, used by neither client | Gone |

## Decisions

* **A PDF is read in a child process.** Of 161 damaged files, 24 made `pdf-extract` panic, and
  a stack overflow cannot be caught at all. A child also has a time limit that really stops it.
* **Two PDF crates.** `pdf-extract` keeps the better layout but puts spaces inside Thai words.
  `lopdf` keeps them whole and reads files the first one fails on.
* **SQL is checked when it runs,** not when it compiles. sqlx's compile-time check needs a
  database or a generated folder in every build, the Docker one included. The end-to-end
  tests cover the queries instead.
* **The name of the program stays `mcp-rag-server`.** Session tokens name it as their issuer,
  so changing it there would sign everyone out.

## Landed

### Task 1: `refactor/axum-server`

* `src/`, `Cargo.toml`, `Cargo.lock` and `Dockerfile` replace the TypeScript source, the npm
  files and the old image.
* `tests/api.rs` replaces `test/` and the four stub-database harnesses. It runs the real
  program against a real PostgreSQL.
* The wiki, the repository rules and the repository map describe the Rust code. No rule
  changed in meaning.
* Encryption was checked for post-quantum safety, at the owner's request. Both outgoing
  connections already offer X25519MLKEM768 first; two tests now hold that. Stored data and
  signatures use nothing a quantum computer breaks, so they did not change. The reasons are
  in `wiki/information/architecture.md`, under Secrets.

## Verification

* 319 requests were replayed against the last Express version and this one, on PostgreSQL 16
  with pgvector 0.6.0 and a stand-in for OpenRouter, as owner, admin, editor, viewer,
  non-member and through project tokens. Answers and stored rows match, apart from the list
  above.
* `cargo test -- --include-ignored`: 35 unit and 13 end-to-end tests pass. One of them signs
  in with a session, a password hash and a stored key that the Node code wrote.
* The web app of `client-reactjs` was driven in a browser against both servers. 16 page
  states have the same HTML. All eight tools of `mcp` work against this one.
* The image was built, started in production mode as `nobody`, applied the schema and read a
  PDF.
* Three reviewers compared the code with the Express source. What they found is fixed or in
  the list above. The largest were work lost when a client disconnects, a certificate that was
  no longer checked for `sslmode=require`, unbounded memory in a burst of key writes, and no
  time limit on quiet connections.

Not checked: known advisories for the Rust dependencies (`cargo audit`), a real Render deployment, a real OpenRouter call, and `linux/arm64`.
