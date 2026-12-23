# Environment Variables

Every variable has a fallback in `src/config.rs`, so a debug build starts without a `.env`
file. The fallbacks are development conveniences; two of them are unsafe in production and
are marked below.

**In production the fallbacks stop being available.** When `NODE_ENV=production`,
`assert_production_secrets` runs before the process listens, and it refuses to start if `JWT_SECRET` or `ENCRYPTION_KEY` is unset or
still holds its published default. `DATABASE_URL` is included in the same check. A
deployment that boots is therefore a deployment that did not run on published constants.

`assert_production_cors` runs alongside it and refuses a wildcard `CORS_ORIGIN` unless
`ALLOW_ANY_ORIGIN=true` says it was meant. Two guards, both before
the process can listen.

The guard rejects a value *equal to the default* as well as an absent one, and reports
which of the two it found, because copying `.env.example` and leaving the line untouched is
the likelier mistake and produces the same failure.

| Variable | Default | Purpose |
|---|---|---|
| `NODE_ENV` | `development` in a debug build, `production` in a release build | Reported on the boot line. `production` is what arms the guards above and hides the text of `5xx` errors. The name is from the Node version of this server and is kept so deployments need no change. |
| `PORT` | `4000` | Listener port. |
| `DATABASE_URL` | `postgresql://mcp_user:mcp_password@localhost:5432/mcp_rag` | PostgreSQL connection string. The database must have pgvector available. Required in production. |
| `JWT_SECRET` | `default_jwt_secret_for_development` | Signs session tokens. **Required in production**, or anyone can mint a valid session. |
| `JWT_EXPIRES_IN` | `7d` | Session lifetime, such as `7d`, `12h` or `30m`. A bare number is milliseconds. The server refuses to start on anything else. |
| `BCRYPT_SALT_ROUNDS` | `10` | Password hashing cost. |
| `ENCRYPTION_KEY` | `default_encryption_key_change_me_in_production` | Combined with each stored key's own random salt and passed through scrypt (`N=2**15`, `r=8`) to derive the AES-256-GCM key that encrypts a user's OpenRouter key. **Required in production.** Rotating it makes every stored key undecryptable. |
| `OPENROUTER_BASE_URL` | `https://openrouter.ai/api/v1` | Base URL for the OpenAI compatible embeddings endpoint. |
| `CORS_ORIGIN` | `http://localhost:5173` | Comma-separated allow list of browser origins. Trailing slashes are stripped before comparison, so `https://app.com/` and `https://app.com` both match. `*` reflects any origin and **production refuses to start on it** unless `ALLOW_ANY_ORIGIN=true`. Set it in production, or browsers refuse the answers. |
| `ALLOW_ANY_ORIGIN` | unset | Set to `true` to let production run with `CORS_ORIGIN=*`. Only for a deployment with no browser client, or one where a single origin serves both the API and the app. |
| `TRUST_PROXY` | `1` | How many proxies sit in front of the process, so a request's address is the client's and not the proxy's. A number only; anything else, `true` included, trusts no proxy. Set it to `0` to call the server directly. |
| `AUTO_MIGRATE` | unset | Set to the string `false` to stop `db/init.sql` being applied on boot. Any other value, including unset, applies it. |
| `PG_POOL_MAX` | `10` | Maximum pooled connections. |
| `PG_IDLE_TIMEOUT` | `30000` | Idle client timeout in milliseconds. |

## Notes

**`TRUST_PROXY` is the setting most easily got wrong.** It controls whether the server
believes `X-Forwarded-For`, and every rate limit in this application keys on that address.

* **`1` (the default)** — trust one hop. Correct for the deployed app, where Render
  terminates TLS and forwards.
* **`0`** — trust nothing; the address is the connecting peer. This is what you want for
  `cargo run` with no proxy in front. Empty counts as unset, which means `1`.
* **`true` is not supported,** and trusts nothing. It would trust the whole chain, which means trusting whatever the
  last hop wrote, and the last hop is the client. That hands anyone a working bypass of
  every per-IP limit by editing a header, so it is not supported rather than
  discouraged.

Too high and limits can be forged; too low and every caller in production shares one
bucket, so a single noisy client exhausts the budget for everyone. If you put your own
nginx in front of Render, that is a second hop and this must become `2`.

**`CORS_ORIGIN` is a named allow list, and production will not accept a wildcard.** The API
authenticates with bearer tokens rather than cookies, so `*` is not currently exploitable —
there is no ambient credential for a hostile page to ride. It becomes critical the moment
cookie auth or `credentials: true` is added, and the order of those two events is not
something a configuration file can enforce. So the wildcard has to be asked for by name
(`ALLOW_ANY_ORIGIN=true`) rather than inherited from a default. Set it to the real frontend
origin in production; the development default is the Vite server's.

**`DATABASE_URL` and TLS.** `sslmode=require`, `prefer`, `verify-ca`, `verify-full` and
`ssl=true` all check the server's certificate. `sslmode=no-verify` encrypts without checking,
and `sslmode=disable` does not encrypt. With none of them, TLS is used when the server offers
it, without checking the certificate. A private authority goes in `sslrootcert`. This is stricter than `psql`, where `require` checks
nothing.

**`DATABASE_URL` and connection poolers.** Use the direct address of the database, or a pooler
in session mode. In transaction mode PgBouncer needs `max_prepared_statements` above 0,
because the server prepares its statements.

**Quoting in `.env`.** Put a value in single quotes if it contains `$`, `#` or a space.
Without them `$name` is replaced by a variable. A line that cannot be read stops the start.
Variables set by the host are used as they are.

**There is no OpenRouter API key here.** Keys belong to users, are supplied through the web
app, and are stored encrypted. A variable holding a shared key would let one user's
project spend another user's credits, so nothing in this repository reads one.

**`.env.example` also lists frontend variables** such as `VITE_API_URL` and
`FRONTEND_PORT`. The backend does not read them; they are there because the two services
were once brought up from one compose file.

## Rotating the secrets in a running deployment

The guard stops a future misconfiguration. It cannot reach back to a deployment that
already booted on the published constants, so rotation is a deployment step, and the two
secrets behave differently.

Rotating `JWT_SECRET` invalidates every outstanding session: users are signed out and sign
in again. Rotating `ENCRYPTION_KEY` makes every stored OpenRouter key undecryptable, and
each user has to re-enter theirs. Neither loses data, but both are user-visible, so they
are worth doing deliberately rather than as part of a larger change.
