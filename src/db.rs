use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Serialize, Serializer};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
};

use crate::config::Config;

/// How long a request waits for a pooled connection before it answers 500.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
/// Shorter, so a liveness probe gets its 503 before it gives up.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

/// Built into the binary, so the server cannot start without its schema.
const SCHEMA: &str = include_str!("../db/init.sql");

/// The pool connects on first use, so an unreachable database does not stop the start.
pub fn connect(config: &Config) -> Result<PgPool, String> {
    let (url, ssl_mode) = split_ssl_mode(&config.database_url);
    // The error is not repeated: it could quote the URL, which holds a password.
    let options: PgConnectOptions =
        url.parse().map_err(|_| "DATABASE_URL is not a valid PostgreSQL connection string")?;
    // PgBouncer refuses a connection that sets this, and binary results do not need it.
    let mut options = options.extra_float_digits(None);
    if let Some(ssl_mode) = ssl_mode {
        options = options.ssl_mode(ssl_mode);
    }
    Ok(PgPoolOptions::new()
        .max_connections(config.pg_pool_max)
        .idle_timeout(config.pg_idle_timeout)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .connect_lazy_with(options))
}

/// Take the TLS settings out of the URL and read them the way node-postgres does, which is
/// stricter than libpq: every mode that uses TLS checks the certificate, except `no-verify`.
/// Without this, a URL that used to refuse a forged certificate would accept it.
fn split_ssl_mode(url: &str) -> (String, Option<PgSslMode>) {
    // A socket directory goes in `?host=`, which leaves the host itself empty.
    let url = url.replacen("@/", "@localhost/", 1);
    let Some((address, query)) = url.split_once('?') else { return (url, None) };
    let pairs = || query.split('&').map(|pair| pair.split_once('=').unwrap_or((pair, "")));
    let value = |key| pairs().rfind(|(k, _)| *k == key).map(|(_, value)| value.to_ascii_lowercase());

    let as_libpq = value("uselibpqcompat").as_deref() == Some("true");
    let ssl_mode = match (value("sslmode").as_deref(), value("ssl").as_deref()) {
        (Some("disable"), _) | (None, Some("false" | "0")) => Some(PgSslMode::Disable),
        (Some("no-verify"), _) => Some(PgSslMode::Require),
        (Some("prefer"), _) if as_libpq => Some(PgSslMode::Prefer),
        (Some("require"), _) if as_libpq => Some(PgSslMode::Require),
        (Some("verify-ca"), _) if as_libpq => Some(PgSslMode::VerifyCa),
        (Some(_), _) | (_, Some(_)) => Some(PgSslMode::VerifyFull),
        // Naming the authority to trust means checking against it.
        (None, None) => value("sslrootcert").map(|_| PgSslMode::VerifyFull),
    };
    let ours = |key: &str| matches!(key, "sslmode" | "ssl" | "uselibpqcompat");
    let others: Vec<String> =
        pairs().filter(|(key, _)| !ours(key)).map(|(key, value)| format!("{key}={value}")).collect();
    (format!("{address}?{}", others.join("&")), ssl_mode)
}

pub async fn health_check(db: &PgPool) -> Result<(), String> {
    match tokio::time::timeout(HEALTH_TIMEOUT, sqlx::query("SELECT 1").execute(db)).await {
        Ok(result) => result.map(|_| ()).map_err(|err| err.to_string()),
        Err(_) => Err("no answer in time".to_owned()),
    }
}

/// Apply `db/init.sql`. Every statement in it is safe to run again, so this runs on every
/// start. It goes through the simple query protocol, which takes no bind parameters.
pub async fn apply_schema(db: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(SCHEMA).execute(db).await.map(|_| ())
}

/// A `timestamptz`, written to JSON the way a JavaScript `Date` is: UTC, milliseconds, `Z`.
#[derive(Clone, Copy, Debug, sqlx::Type)]
#[sqlx(transparent)]
pub struct Timestamp(DateTime<Utc>);

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0.format("%Y-%m-%dT%H:%M:%S%.3fZ"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_checks_the_certificate_unless_told_not_to() {
        for (given, address, mode) in [
            ("p://u@h/d", "p://u@h/d", "None"),
            ("p://u@h/d?sslmode=Require", "p://u@h/d?", "Some(VerifyFull)"),
            ("p://u@h/d?a=1&sslmode=prefer&b=2", "p://u@h/d?a=1&b=2", "Some(VerifyFull)"),
            ("p://u@h/d?ssl=true", "p://u@h/d?", "Some(VerifyFull)"),
            ("p://u@h/d?ssl=true&sslmode=no-verify", "p://u@h/d?", "Some(Require)"),
            ("p://u@h/d?sslmode=disable&ssl=true", "p://u@h/d?", "Some(Disable)"),
            ("p://u@h/d?sslmode=require&uselibpqcompat=true", "p://u@h/d?", "Some(Require)"),
            ("p://u@h/d?sslrootcert=/ca.pem", "p://u@h/d?sslrootcert=/ca.pem", "Some(VerifyFull)"),
            ("p://u@/d?host=/tmp", "p://u@localhost/d?host=/tmp", "None"),
        ] {
            let (url, ssl_mode) = split_ssl_mode(given);
            assert_eq!((url.as_str(), format!("{ssl_mode:?}").as_str()), (address, mode), "{given}");
        }
    }

    #[test]
    fn timestamps_have_milliseconds_and_a_z() {
        let at = DateTime::from_timestamp(1_766_502_489, 123_987_000).unwrap();
        assert_eq!(serde_json::to_string(&Timestamp(at)).unwrap(), "\"2025-12-23T15:08:09.123Z\"");
    }
}
