---
name: Known Issues
description: Confirmed defects and limitations in this repository that are not fixed yet.
tags: [agents/state]
updated: 2026-12-23
---

# Known Issues

Confirmed and not fixed. Remove an entry in the change that fixes it.

* `POST /api/mcp/project/members` accepts `role: "admin"`, although an admin grant is meant to
  be something a person confirms in the web app. Only the MCP server's own tool schema
  withholds it, so a direct call with a project token does not meet that limit.
* Rate limit counts are held in the process, so several instances would each allow the full
  budget.
* PDF text has no OCR, and an English PDF that contains any Thai is read by the parser with
  the plainer layout.
