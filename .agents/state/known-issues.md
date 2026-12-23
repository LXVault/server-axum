---
name: Known Issues
description: Confirmed defects and limitations in this repository that are not fixed yet.
tags: [agents/state]
updated: 2026-12-23
---

# Known Issues

Confirmed and not fixed. Remove an entry in the change that fixes it.

* `DELETE /api/documents/:id/embeddings/*model` answers 400 for every model. Express 5 hands
  the wildcard over as an array, so `normalizeModelName` in
  `src/controllers/projectModelController.ts` returns null.
* `POST /api/mcp/project/members` accepts `role: "admin"`, while the comment on
  `createProject` says an admin grant is something a person confirms in the web app. Only the
  MCP server's own tool schema withholds it, so a direct call with a project token does not
  meet that limit.
