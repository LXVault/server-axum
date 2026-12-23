# Local Setup

## Requirements

* Rust 1.97 or newer, from [rustup.rs](https://rustup.rs), and a C compiler, which some
  dependencies need (`build-essential` on Debian, the Xcode command line tools on macOS,
  the Visual Studio C++ build tools on Windows).
* PostgreSQL 14 or newer with the `pgvector` extension available. The schema runs
  `CREATE EXTENSION IF NOT EXISTS vector` on boot, so the extension must be installed on
  the server even though the database does not need it enabled beforehand.

## Steps

```
cp .env.example .env      # optional, every value has a fallback
cargo run
```

The first build compiles every dependency and takes a few minutes. Later ones take seconds.
For the server the way production runs it:

```
cargo build --release
./target/release/mcp-rag-server
```

A release build treats an unset `NODE_ENV` as `production`, so it refuses to start without
real secrets. Set `NODE_ENV=development` to try one locally.

The server listens on `PORT`, default `4000`. Every variable and its fallback:
[env.md](env.md).

## Verify

```
curl localhost:4000/health
```

A healthy server answers `{"status":"ok"}`. If it answers `503` with
`{"status":"degraded"}`, the process is running but `DATABASE_URL` is wrong or the database
is unreachable; the API still serves requests and every database backed route will error.
The reason is on the server log and nowhere else — this endpoint is unauthenticated, and a
database error message can name the user, the host and the credentials that failed.

On boot the log shows three lines worth reading:

```
[server] listening on port 4000 (development)
[db] connection OK
[migrate] schema applied (db/init.sql)
```

With `AUTO_MIGRATE=false` the last line says it was skipped. If the schema could not be
applied, it says why.

## Database

Point `DATABASE_URL` at any PostgreSQL instance with pgvector. The schema creates itself
on first boot, so an empty database is enough:

```
createdb mcp_rag
psql mcp_rag -c 'CREATE EXTENSION IF NOT EXISTS vector'
```

The second line is optional, since the schema does it too, but running it first tells you
straight away whether the extension is installed.

## Using the API

Register, then use the returned token as a bearer token:

```
curl -X POST localhost:4000/api/auth/register \
  -H 'Content-Type: application/json' \
  -d '{"username":"demo","email":"demo@example.com","password":"secret123"}'

curl localhost:4000/api/documents -H 'Authorization: Bearer <token>'
```

Anything that embeds text, uploading a file, adding knowledge, searching, needs an
OpenRouter API key on the acting user's account. Set it through the web app under Profile,
or with `PUT /api/me/openrouter-key`. Without one those routes answer `412` with an
explanation rather than failing silently.

## Testing

```
cargo test
cargo clippy --all-targets
cargo fmt --check
```

`cargo test` runs the unit tests, which sit next to the code they test, and the two
end-to-end tests that need no database. The rest of `tests/api.rs` starts the real program
against a real PostgreSQL with pgvector and calls it over HTTP. Point it at a server where
the role may create databases:

```
TEST_DATABASE_URL=postgresql://postgres@localhost:5432/postgres \
  cargo test -- --include-ignored
```

Each of those tests creates a database of its own and drops it at the end. OpenRouter is
replaced by a stand-in inside the test, so nothing is spent and no key is needed.
