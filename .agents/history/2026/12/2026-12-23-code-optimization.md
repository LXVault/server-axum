---
name: Code Optimization
description: The responsibility and coupling audit of the backend, the refactors that followed it, and what was left alone.
tags: [agents/history]
date: 2026-12-23
---

# Code Optimization

**Goal.** One home for each fact and one responsibility per unit, so a change to a rule
reaches every caller.

**Objective.** `npm test` passes, and the same requests against a real PostgreSQL with
pgvector give the same responses and the same stored rows before and after.

**Detail.** Routes, status codes, the schema and both authentication paths stay as they are.
The owner asked for the audit on 2026-12-23. Part of a coordinated change with
`client-reactjs` and `mcp`.

## Findings

| Finding | Evidence | Cost |
|---|---|---|
| The project access query had four copies | `documentAccess.ts`, `mcpController.ts`, `projectModelController.ts`, `tokenController.ts` | A change to who may reach a project could miss one |
| `mcpController.ts` held several jobs in 625 lines | Token guards, project settings, members, search, ingestion | Unrelated changes met in one file |
| One statement per row on insert | `ingestFile`: two per chunk, up to 4,000 for a file at the chunk limit; the backfill: one per vector | A round trip each, inside an open transaction |
| The transaction block had three copies | `mcpController.ts`, `projectModelController.ts`, `fileIngest.ts` | Error handling to keep in step by hand |
| Environment read outside `env.ts` | `db.ts`, `migrate.ts` | Two hidden dependencies |

## Plan

| # | Title | Scope | Branch | PR |
|---|---|---|---|---|
| 1 | One home for shared logic | Access query, id check, member writes, missing-key message, transactions, environment | `refactor/project-access` | #21 |
| 2 | Batched inserts | Chunks and vectors written in batches | `perf/embedding-insert` | #22 |
| 3 | Split the MCP controller | Token guards, project and knowledge handlers in their own files | `refactor/mcp-controller` | #23 |
| 4 | Release 3.0.1 | Version, changelog, closing entry | `release/3.0.1` | #24 |

The owner approved merging and version `3.0.1` on 2026-12-23.

## Not changing

* The model picker's `DELETE .../embeddings/*model` route still answers 400 for every model,
  the known Express 5 defect in the repository map. Fixing it changes behaviour.
* Chunks are still embedded one call at a time. Sending several per call would change what is
  asked of OpenRouter and how a failure is reported.
* `documentController.ts` and `authController.ts` each hold one concept.

## Landed

### Task 1: `refactor/project-access`

* `loadAccess` and `isUuid` in `src/utils/documentAccess.ts` replace the copies in the token,
  project model and MCP controllers.
* `src/utils/members.ts` holds the user lookup and the member write that the web and MCP
  add-member routes each had.
* `withTransaction` in `src/config/db.ts` replaces three hand-written transaction blocks.
* `missingKeyMessage` in `src/utils/userKeys.ts` replaces three near-identical messages.
* `PG_POOL_MAX`, `PG_IDLE_TIMEOUT` and `AUTO_MIGRATE` are read in `src/config/env.ts`.
* One visible difference: the MCP route's invalid-role message lists the roles as
  `viewer, editor, admin`, the order the web route uses, instead of `editor, viewer, admin`.

### Task 2: `perf/embedding-insert`

* `src/utils/chunkStore.ts` writes chunks and vectors 100 rows per statement. File ingestion,
  the MCP add-knowledge route and the backfill all use it.
* Measured on a 935-chunk upload against a local PostgreSQL 16: 1,879 statements before, 28
  after. The gain grows with the distance to the database, since each statement is a round
  trip.

### Task 3: `refactor/mcp-controller`

* `mcpController.ts` keeps the project handlers. Search, add-knowledge and upload moved to
  `src/controllers/mcpKnowledgeController.ts`, and the token guards to
  `src/utils/tokenAccess.ts`. The handler bodies did not change.
* The paths in `.agents/rules/repository.md` follow the move. No rule changed.

### Task 4: `release/3.0.1`

Patch release: no interface changed. The changelog is `wiki/logs/3/0/1/CHANGELOG.md`.

## Verification

`npm test` passes. 214 requests, covering every MCP route and the project, member, token,
file and model routes as owner, admin, editor, viewer and non-member, were sent to the code
before and after against PostgreSQL 16 with pgvector 0.6.0 and a stub embeddings server. The
responses, chunks, vectors, audit rows and members match, apart from the role order noted
under task 1.
