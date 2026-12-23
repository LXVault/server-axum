use std::{
    convert::Infallible,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

use axum::{
    extract::{ConnectInfo, FromRef, FromRequestParts},
    http::{HeaderMap, request::Parts},
};

use crate::app::App;

/// The caller's address as a rate limit counts it.
pub struct ClientIp(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp
where
    Arc<App>: FromRef<S>,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Infallible> {
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|info| info.0.ip().to_string());
        let hops = Arc::<App>::from_ref(state).config.trust_proxy_hops;
        Ok(Self(bucket(&client_address(peer.unwrap_or_default(), &parts.headers, hops))))
    }
}

/// Walk back from the connecting peer through `X-Forwarded-For`, one entry per trusted
/// proxy. Entries further left were written by the client and are not believed.
fn client_address(peer: String, headers: &HeaderMap, hops: usize) -> String {
    // Lossy, so a client cannot have the proxy's entry ignored by adding a byte that is not
    // text to its own.
    let lines: Vec<_> = headers
        .get_all("x-forwarded-for")
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()))
        .collect();
    let forwarded: Vec<&str> = lines
        .iter()
        .flat_map(|line| line.split(','))
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .collect();
    match hops.min(forwarded.len()) {
        0 => peer,
        trusted => forwarded[forwarded.len() - trusted].to_owned(),
    }
}

/// One IPv6 host can use a whole subnet, so those are counted per /56 rather than per
/// address.
fn bucket(address: &str) -> String {
    match address.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(IpAddr::V6(ip)) => Ipv6Addr::from_bits(ip.to_bits() & (u128::MAX << 72)).to_string(),
        Ok(ip) => ip.to_string(),
        Err(_) => address.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn only_trusted_hops_are_believed() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "forged, 1.1.1.1, 2.2.2.2".parse().unwrap());
        let resolve = |hops| client_address("9.9.9.9".to_owned(), &headers, hops);
        assert_eq!(resolve(0), "9.9.9.9");
        assert_eq!(resolve(1), "2.2.2.2");
        assert_eq!(resolve(2), "1.1.1.1");
        headers.insert("x-forwarded-for", HeaderValue::from_bytes(b"\xff, 5.5.5.5").unwrap());
        assert_eq!(client_address("9.9.9.9".to_owned(), &headers, 1), "5.5.5.5");
        assert_eq!(client_address("9.9.9.9".to_owned(), &HeaderMap::new(), 1), "9.9.9.9");
    }

    #[test]
    fn ipv6_addresses_in_one_subnet_share_a_bucket() {
        assert_eq!(bucket("2001:db8:0:1::1"), bucket("2001:db8:0:ff::2"));
        assert_ne!(bucket("2001:db8:0:1::1"), bucket("2001:db8:1::1"));
        assert_eq!(bucket("::ffff:1.2.3.4"), "1.2.3.4");
    }
}
