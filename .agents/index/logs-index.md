---
name: logs-index
description: Release history of this backend, newest version first, with the files each version directory holds.
---

# Logs Index

**Scope:** `wiki/logs/`
**Parent:** [`root-index.md`](root-index.md)

## Versions

| Version | Summary | Files |
|---|---|---|
| [`3.0.1`](../../wiki/logs/3/0/1/CHANGELOG.md) | Uploads and backfills write to the database in batches, and shared access logic has one home. | `CHANGELOG.md` |
| [`3.0.0`](../../wiki/logs/3/0/0/CHANGELOG.md) | Strict TypeScript compiled to `dist/`, latest dependencies, a clean audit and an `npm test` suite. The API is unchanged; the build and start commands are not. | `CHANGELOG.md` |
| [`1.1.0`](../../wiki/logs/1/1/0/CHANGELOG.md) | One embedding per chunk per model, so changing a project's embedding model no longer destroys its knowledge base. | `CHANGELOG.md` |
| [`1.0.0`](../../wiki/logs/1/0/0/CHANGELOG.md) | The service as it stands, plus the agent instruction, knowledge and memory system. | `CHANGELOG.md` |

## Maintenance

Every version directory gets one row here, newest first, in the same commit that creates
it. A released log is never rewritten; corrections go in the next version's log. Creating
a version directory is a version claim and needs user approval.
