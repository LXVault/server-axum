# Docker

## The image

`Dockerfile` has two stages:

1. **build**, on `rust:1.97-slim-trixie`, compiles the dependencies first against an empty
   program, so Docker reuses that layer until `Cargo.toml` or `Cargo.lock` changes. Then it
   compiles the server. Both use `--locked`, so the image is built from exactly the versions
   in `Cargo.lock`.
2. **runtime**, on `debian:trixie-slim`, holds the CA certificates and the one compiled file. It
   exposes `4000` and runs `mcp-rag-server` as the unprivileged `nobody` user.

```
docker build -t mcp-rag-server .
docker run --rm -p 4000:4000 \
  -e DATABASE_URL='postgresql://user:pass@host:5432/mcp_rag' \
  -e JWT_SECRET='...' \
  -e ENCRYPTION_KEY='...' \
  -e CORS_ORIGIN='https://your-web-app.example.com' \
  mcp-rag-server
```

The image sets `NODE_ENV=production`, so it runs with the guards armed: if `JWT_SECRET`,
`ENCRYPTION_KEY` or `DATABASE_URL` is missing or still holds its published default, the
process exits at startup rather than serving.

A first build compiles every dependency and takes several minutes. Later builds that change
only `src/` take a fraction of that.

## What it expects at runtime

A reachable PostgreSQL with pgvector, and the variables in [env.md](env.md). The container
carries no database of its own.

**The schema applies itself on boot.** `db/init.sql` is compiled into the program, which
applies it after it starts to listen. A fresh database needs no init step, no entrypoint
script and no init container, so this works on managed platforms such as Render, which offer
no hook to run SQL before the process starts.

## What is not in the image

The runtime stage copies only the program and the CA certificates from the build stage, so no source, documentation or
toolchain ships. `.dockerignore` keeps the same things, and `.env` files, out of the build.

## Moving a Render service from the Node version

* **A service that builds the `Dockerfile`** needs no change. It builds the new one on the
  next deploy. If its `DATABASE_URL` goes through a transaction-mode pooler, read the note in
  [env.md](env.md) first.
* **A service on Render's Node runtime** cannot build this version, because there is no
  `package.json`. Change its runtime to Docker before deploying. Render's API and Blueprints
  can change it; see
  [Render's note](https://render.com/changelog/change-an-existing-services-runtime-via-api-or-blueprint.md).
  Creating a second service from this repository and moving the address over works too.

The environment variables, the port and the health check path stay the same.

## No compose file

A `docker-compose.yml.example` existed early on and was removed in favour of deploying to
Render. Bring up a database yourself and point `DATABASE_URL` at it.
