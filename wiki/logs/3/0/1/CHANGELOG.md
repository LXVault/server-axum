# 3.0.1

Released 2026-12-23.

Uploads and backfills now write to the database in batches, and the rules the controllers
shared are each written once.

**What you need to do: nothing.** No route, schema, environment variable or start command
changed.

## Changed

* Saving a file writes chunks and vectors up to 100 rows per statement instead of one. A
  935-chunk upload runs 28 statements instead of 1,879. The embedding calls to OpenRouter are
  unchanged and still take most of an upload.
* `POST /api/mcp/project/members` lists the roles as `viewer, editor, admin` when it rejects
  one, matching the web route. The order used to differ.
* Internally, one access query serves every controller, and the MCP controller is split into
  project and knowledge handlers.
