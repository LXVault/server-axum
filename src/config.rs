//! Every environment variable the server reads, read once at start.
//!
//! Development has a fallback for each value, so the server starts with no `.env`.
//! Production does not: a process running on a constant published in this repository
//! signs sessions anyone can forge, so it refuses to start instead.

use std::time::Duration;

/// Published in this repository and in `.env.example`, so production rejects them.
const PUBLISHED_DEFAULTS: [(&str, &str); 3] = [
    ("JWT_SECRET", "default_jwt_secret_for_development"),
    ("ENCRYPTION_KEY", "default_encryption_key_change_me_in_production"),
    ("DATABASE_URL", "postgresql://mcp_user:mcp_password@localhost:5432/mcp_rag"),
];

const DEFAULT_CORS_ORIGIN: &str = "http://localhost:5173";

/// The deployed app sits behind exactly one proxy, which terminates TLS.
const DEFAULT_TRUST_PROXY_HOPS: usize = 1;

pub struct Config {
    pub node_env: String,
    pub port: u16,
    pub database_url: String,
    pub pg_pool_max: u32,
    pub pg_idle_timeout: Duration,
    pub auto_migrate: bool,
    pub jwt_secret: String,
    pub jwt_lifetime: Duration,
    pub bcrypt_cost: u32,
    pub encryption_key: String,
    pub openrouter_base_url: String,
    pub cors_origin: String,
    /// How many proxies in front of this process to believe `X-Forwarded-For` from.
    /// Too high and a client can forge its address past every rate limit.
    pub trust_proxy_hops: usize,
}

impl Config {
    /// `lookup` is the environment, passed in so tests do not touch the real one.
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        // An empty variable counts as unset.
        let var = |key: &str| lookup(key).filter(|value| !value.is_empty());
        let or = |key: &str, fallback: &str| var(key).unwrap_or_else(|| fallback.to_owned());
        let number = |key: &str, fallback: u32| {
            var(key).and_then(|v| v.trim().parse().ok()).filter(|n| *n != 0).unwrap_or(fallback)
        };
        let secret = |name: &str| {
            let (key, fallback) =
                PUBLISHED_DEFAULTS.iter().find(|(key, _)| *key == name).expect("listed above");
            or(key, fallback)
        };

        // A release build with no NODE_ENV is treated as production, so a host that
        // does not set it still gets the checks below.
        let node_env = or("NODE_ENV", if cfg!(debug_assertions) { "development" } else { "production" });
        let cors_origin = or("CORS_ORIGIN", DEFAULT_CORS_ORIGIN);
        if node_env == "production" {
            assert_production_secrets(var)?;
            let any_origin_allowed = or("ALLOW_ANY_ORIGIN", "").trim().eq_ignore_ascii_case("true");
            assert_production_cors(&cors_origin, any_origin_allowed)?;
        }

        let lifetime = or("JWT_EXPIRES_IN", "7d");
        Ok(Self {
            port: var("PORT").and_then(|v| v.trim().parse().ok()).filter(|p| *p != 0).unwrap_or(4000),
            database_url: secret("DATABASE_URL"),
            pg_pool_max: number("PG_POOL_MAX", 10),
            pg_idle_timeout: Duration::from_millis(number("PG_IDLE_TIMEOUT", 30_000).into()),
            auto_migrate: lookup("AUTO_MIGRATE").as_deref() != Some("false"),
            jwt_secret: secret("JWT_SECRET"),
            jwt_lifetime: parse_duration(&lifetime)
                .ok_or_else(|| format!("JWT_EXPIRES_IN is not a duration such as 7d or 12h: {lifetime}"))?,
            bcrypt_cost: number("BCRYPT_SALT_ROUNDS", 10).clamp(4, 31),
            encryption_key: secret("ENCRYPTION_KEY"),
            openrouter_base_url: or("OPENROUTER_BASE_URL", "https://openrouter.ai/api/v1"),
            trust_proxy_hops: match var("TRUST_PROXY").as_deref().map(str::trim) {
                None | Some("") => DEFAULT_TRUST_PROXY_HOPS,
                // `true` is not supported: it would trust the client's own header.
                Some(hops) => hops.parse().unwrap_or(0),
            },
            node_env,
            cors_origin,
        })
    }

    pub fn is_production(&self) -> bool {
        self.node_env == "production"
    }
}

fn assert_production_secrets(var: impl Fn(&str) -> Option<String>) -> Result<(), String> {
    let keys_where = |test: &dyn Fn(Option<String>, &str) -> bool| {
        let keys = PUBLISHED_DEFAULTS.iter().filter(|(key, default)| test(var(key), default));
        keys.map(|(key, _)| *key).collect::<Vec<_>>().join(", ")
    };
    let unset = keys_where(&|value, _| value.is_none());
    let defaulted = keys_where(&|value, default| value.as_deref() == Some(default));

    let mut problems = Vec::new();
    if !unset.is_empty() {
        problems.push(format!("not set: {unset}"));
    }
    if !defaulted.is_empty() {
        problems.push(format!("still set to the published default: {defaulted}"));
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Refusing to start in production. The following must be set to real values in this \
         environment: {}. The defaults in this repository are public, so a process running on \
         them offers forgeable sessions and readable stored keys. Generate each with \
         `openssl rand -hex 32`.",
        problems.join("; ")
    ))
}

/// A wildcard is not exploitable while the API uses bearer tokens, but becomes so the
/// moment cookies are added, so production has to ask for it by name.
fn assert_production_cors(cors_origin: &str, any_origin_allowed: bool) -> Result<(), String> {
    if cors_origin.trim() != "*" || any_origin_allowed {
        return Ok(());
    }
    Err("Refusing to start in production: CORS_ORIGIN is `*`, which lets any origin read \
         responses from this API. Set CORS_ORIGIN to the frontend origin (for example \
         https://app.example.com), or set ALLOW_ANY_ORIGIN=true to accept the wildcard \
         deliberately."
        .to_owned())
}

/// Read `7d`, `12h`, `30 minutes`. A bare number is milliseconds, which is what the same
/// value has always meant for `JWT_EXPIRES_IN`.
fn parse_duration(text: &str) -> Option<Duration> {
    let text = text.trim().to_ascii_lowercase();
    let split = text.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(text.len());
    let (amount, unit) = text.split_at(split);
    let seconds = match unit.trim() {
        "" | "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => 0.001,
        "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86_400.0,
        "w" | "week" | "weeks" => 604_800.0,
        "y" | "yr" | "yrs" | "year" | "years" => 31_557_600.0,
        _ => return None,
    };
    Duration::try_from_secs_f64(amount.parse::<f64>().ok()? * seconds).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: [(&str, &str); 4] = [
        ("NODE_ENV", "production"),
        ("JWT_SECRET", "real-jwt"),
        ("ENCRYPTION_KEY", "real-encryption"),
        ("DATABASE_URL", "postgresql://real@db/app"),
    ];

    fn load(base: &[(&str, &str)], extra: &[(&str, &str)]) -> Result<Config, String> {
        let find = |list: &[(&str, &str)], key: &str| {
            list.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).to_owned())
        };
        Config::from_env(|key| find(extra, key).or_else(|| find(base, key)))
    }

    #[test]
    fn development_starts_on_the_fallbacks() {
        let config = load(&[], &[]).unwrap();
        assert_eq!((config.port, config.trust_proxy_hops, config.bcrypt_cost), (4000, 1, 10));
        assert!(config.auto_migrate && !config.is_production());
    }

    #[test]
    fn production_refuses_unset_and_published_secrets() {
        assert!(load(&REAL, &[]).is_ok());
        for (key, default) in PUBLISHED_DEFAULTS {
            let unset = load(&REAL, &[(key, "")]).err().unwrap();
            assert!(unset.contains(&format!("not set: {key}")), "{unset}");
            let published = load(&REAL, &[(key, default)]).err().unwrap();
            assert!(published.contains(&format!("published default: {key}")), "{published}");
        }
    }

    #[test]
    fn production_refuses_an_unconfirmed_wildcard_origin() {
        let refused = load(&REAL, &[("CORS_ORIGIN", " * ")]).err().unwrap();
        assert!(refused.contains("ALLOW_ANY_ORIGIN"));
        assert!(load(&REAL, &[("CORS_ORIGIN", "*"), ("ALLOW_ANY_ORIGIN", "true")]).is_ok());
        assert!(load(&REAL, &[("CORS_ORIGIN", "https://app.example.com")]).is_ok());
    }

    #[test]
    fn trust_proxy_is_a_count_and_never_true() {
        for (value, hops) in [("", 1), ("0", 0), ("2", 2), ("true", 0), ("-1", 0)] {
            assert_eq!(load(&[], &[("TRUST_PROXY", value)]).unwrap().trust_proxy_hops, hops, "{value}");
        }
    }

    #[test]
    fn session_lifetimes() {
        let seconds = |text| parse_duration(text).map(|d| d.as_secs());
        assert_eq!(seconds("7d"), Some(604_800));
        assert_eq!(seconds("12 hours"), Some(43_200));
        assert_eq!(seconds("3600000"), Some(3600));
        assert_eq!(seconds("soon"), None);
        assert!(load(&[], &[("JWT_EXPIRES_IN", "soon")]).is_err());
    }
}
