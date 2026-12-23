---
name: Open Work
description: Work in this repository that is agreed or in flight and not finished.
tags: [agents/state]
updated: 2026-12-23
---

# Open Work

* **Rust server**, [[2026-12-23-rust-server]]. The pull request is open and must not be merged
  until the owner has renamed the repository to `server-axum`. After that: merge, release
  (`4.0.0` proposed, not approved), then merge the reference changes in `client-reactjs` and
  `mcp`. If Render runs this service on its Node runtime, the owner has to change it to Docker
  first; see `wiki/environments/docker.md`.
