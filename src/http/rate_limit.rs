//! Request budgets. They bound how often a caller asks; the size limits bound what one
//! request costs. Every one is keyed on the client address, so each is only as good as
//! `TRUST_PROXY`.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{FromRef, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use super::{client_ip::ClientIp, error::ApiError};
use crate::app::App;

const MINUTE: Duration = Duration::from_secs(60);

pub struct Limiters {
    /// Everything under `/api` that has no budget of its own.
    pub api: Limiter,
    /// Higher, because an assistant makes a burst of calls by design.
    pub mcp: Limiter,
    /// Counts failures only, per address and account, so nobody is locked out by signing in.
    pub login: Limiter,
    /// Keyed on the address alone: the account is what is being created.
    pub register: Limiter,
}

impl Default for Limiters {
    fn default() -> Self {
        const SLOW_DOWN: &str = "Too many requests. Slow down and try again shortly.";
        Self {
            api: Limiter::new(MINUTE, 60, SLOW_DOWN),
            mcp: Limiter::new(MINUTE, 120, SLOW_DOWN),
            login: Limiter::new(
                15 * MINUTE,
                10,
                "Too many failed sign-in attempts for this account. Try again later.",
            ),
            register: Limiter::new(
                15 * MINUTE,
                10,
                "Too many accounts created from this address. Try again later.",
            ),
        }
    }
}

/// A fixed window per key, counted in this process.
/// shortcut: counts are per process, move them to PostgreSQL or Redis to run two instances.
pub struct Limiter {
    window: Duration,
    limit: u32,
    message: &'static str,
    windows: Mutex<Windows>,
}

struct Windows {
    by_key: HashMap<String, Window>,
    next_sweep: Instant,
}

struct Window {
    hits: u32,
    ends: Instant,
}

/// What a caller has left after one request.
pub struct Budget {
    policy: String,
    state: String,
    seconds_left: u64,
    exceeded: Option<&'static str>,
}

impl Limiter {
    fn new(window: Duration, limit: u32, message: &'static str) -> Self {
        let windows = Windows { by_key: HashMap::new(), next_sweep: Instant::now() + window };
        Self { window, limit, message, windows: Mutex::new(windows) }
    }

    /// Count one request against `key`.
    pub fn hit(&self, key: &str) -> Budget {
        let now = Instant::now();
        let mut windows = self.windows.lock().unwrap();
        if now >= windows.next_sweep {
            windows.by_key.retain(|_, window| window.ends > now);
            windows.next_sweep = now + self.window;
        }
        let fresh = || Window { hits: 0, ends: now + self.window };
        let window = windows.by_key.entry(key.to_owned()).or_insert_with(fresh);
        if window.ends <= now {
            *window = fresh();
        }
        window.hits = window.hits.saturating_add(1);

        let remaining = self.limit.saturating_sub(window.hits);
        let seconds_left = (window.ends - now).as_secs_f64().ceil() as u64;
        Budget {
            policy: format!("{};w={}", self.limit, self.window.as_secs()),
            state: format!("limit={}, remaining={remaining}, reset={seconds_left}", self.limit),
            seconds_left,
            exceeded: (window.hits > self.limit).then_some(self.message),
        }
    }

    /// Give back a request that should not have counted.
    pub fn refund(&self, key: &str) {
        if let Some(window) = self.windows.lock().unwrap().by_key.get_mut(key) {
            window.hits = window.hits.saturating_sub(1);
        }
    }
}

impl Budget {
    /// The refusal to answer with, when the budget is spent.
    pub fn refusal(&self) -> Option<Response> {
        let message = self.exceeded?;
        let mut response = ApiError::new(StatusCode::TOO_MANY_REQUESTS, message).into_response();
        response.headers_mut().insert(header::RETRY_AFTER, self.seconds_left.into());
        Some(self.advertise(response))
    }

    /// Tell the client what it has left, so it can back off before it is cut off.
    pub fn advertise(&self, mut response: Response) -> Response {
        fn set(headers: &mut HeaderMap, name: &'static str, value: &str) {
            headers.insert(name, HeaderValue::from_str(value).expect("digits and ASCII punctuation"));
        }
        set(response.headers_mut(), "ratelimit-policy", &self.policy);
        set(response.headers_mut(), "ratelimit", &self.state);
        response
    }
}

/// Which budget a group of routes spends from.
#[derive(Clone)]
pub struct Group {
    pub app: Arc<App>,
    pub pick: fn(&Limiters) -> &Limiter,
}

impl FromRef<Group> for Arc<App> {
    fn from_ref(group: &Group) -> Self {
        group.app.clone()
    }
}

/// Middleware that spends one request from the group's budget, per address.
pub async fn limit(State(group): State<Group>, ip: ClientIp, request: Request, next: Next) -> Response {
    let budget = (group.pick)(&group.app.limiters).hit(&ip.0);
    match budget.refusal() {
        Some(refusal) => refusal,
        None => budget.advertise(next.run(request).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_refuses_past_its_limit_and_then_starts_over() {
        let limiter = Limiter::new(Duration::from_millis(40), 2, "no");
        assert!(limiter.hit("a").exceeded.is_none());
        assert_eq!(limiter.hit("a").state, "limit=2, remaining=0, reset=1");
        assert!(limiter.hit("a").exceeded.is_some());
        assert!(limiter.hit("b").exceeded.is_none(), "another caller has their own budget");
        std::thread::sleep(Duration::from_millis(50));
        assert!(limiter.hit("a").exceeded.is_none());
        assert_eq!(limiter.windows.lock().unwrap().by_key.len(), 1, "ended windows are dropped");
    }

    #[test]
    fn a_refund_returns_the_request() {
        let limiter = Limiter::new(MINUTE, 1, "no");
        for _ in 0..5 {
            assert!(limiter.hit("a").exceeded.is_none());
            limiter.refund("a");
        }
    }
}
