//! Access control for the debug routes: client address resolution, IP
//! allowlisting, bearer tokens and per-record access keys.

use crate::state::DebugState;
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{
    fmt,
    net::{IpAddr, SocketAddr},
    str::FromStr,
};
use subtle::ConstantTimeEq;

/// Header that carries a record's access key (used by the toolbar).
pub const KEY_HEADER: &str = "x-debugbar-key";
/// Header that carries the request id.
pub const ID_HEADER: &str = "x-debugbar-request-id";

/// An IPv4 or IPv6 network in CIDR notation. A bare address is a /32 or /128.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

/// Returned when an [`IpNet`] cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidIpNet;

impl fmt::Display for InvalidIpNet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid IP address or network")
    }
}

impl std::error::Error for InvalidIpNet {}

impl IpNet {
    /// `true` when `ip` falls inside this network. IPv4-mapped IPv6
    /// addresses are compared as IPv4.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, canonical(ip)) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                mask_v4(net.into(), self.prefix) == mask_v4(ip.into(), self.prefix)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                mask_v6(net.into(), self.prefix) == mask_v6(ip.into(), self.prefix)
            }
            _ => false,
        }
    }
}

impl FromStr for IpNet {
    type Err = InvalidIpNet;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let (addr, prefix) = match s.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix.parse::<u8>().map_err(|_| InvalidIpNet)?)),
            None => (s, None),
        };
        let addr = canonical(addr.parse::<IpAddr>().map_err(|_| InvalidIpNet)?);
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(max);
        if prefix > max {
            return Err(InvalidIpNet);
        }
        Ok(Self { addr, prefix })
    }
}

fn mask_v4(value: u32, prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        value & (u32::MAX << (32 - u32::from(prefix)))
    }
}

fn mask_v6(value: u128, prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        value & (u128::MAX << (128 - u32::from(prefix)))
    }
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// Resolves the client address.
///
/// `X-Forwarded-For` is only consulted when the socket peer is a trusted
/// proxy. The chain is walked from right to left and the first hop that is
/// not a trusted proxy is the client. A malformed entry makes the address
/// unknown, which the allowlist treats as a denial.
pub fn client_ip(peer: Option<IpAddr>, headers: &HeaderMap, trusted: &[IpNet]) -> Option<IpAddr> {
    let mut current = canonical(peer?);
    let is_trusted = |ip: IpAddr| trusted.iter().any(|n| n.contains(ip));
    if !is_trusted(current) {
        return Some(current);
    }
    let hops: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect();
    for hop in hops.iter().rev() {
        if !is_trusted(current) {
            return Some(current);
        }
        current = canonical(hop.parse().ok()?);
    }
    Some(current)
}

pub(crate) fn peer_addr(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

/// `true` when the request carries the configured bearer token. Without a
/// configured token, access is only granted in development.
pub(crate) fn token_ok(state: &DebugState, headers: &HeaderMap) -> bool {
    match state.config.token.as_deref() {
        None => state.config.is_development(),
        Some(expected) => headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .is_some_and(|given| bool::from(given.as_bytes().ct_eq(expected.as_bytes()))),
    }
}

/// `true` when the request carries the access key of a specific record.
pub(crate) fn key_ok(headers: &HeaderMap, expected: &str) -> bool {
    !expected.is_empty()
        && headers
            .get(KEY_HEADER)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|given| bool::from(given.as_bytes().ct_eq(expected.as_bytes())))
}

pub(crate) fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        "unauthorized",
    )
        .into_response()
}

/// Outer middleware of the debug router: expiry, IP allowlist and audit log.
pub(crate) async fn guard(State(state): State<DebugState>, req: Request, next: Next) -> Response {
    let client = client_ip(peer_addr(&req), req.headers(), state.trusted_proxies());
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    let response = if !state.is_active() {
        StatusCode::NOT_FOUND.into_response()
    } else if !state.ip_allowed(client) {
        StatusCode::FORBIDDEN.into_response()
    } else {
        next.run(req).await
    };

    state.audit(client, &method, &path, response.status());
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nets(list: &[&str]) -> Vec<IpNet> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }

    #[test]
    fn cidr_matching() {
        let net: IpNet = "10.1.0.0/16".parse().unwrap();
        assert!(net.contains("10.1.200.3".parse().unwrap()));
        assert!(!net.contains("10.2.0.1".parse().unwrap()));
        assert!(net.contains("::ffff:10.1.0.9".parse().unwrap()));

        let v6: IpNet = "fd00::/8".parse().unwrap();
        assert!(v6.contains("fd12::1".parse().unwrap()));
        assert!(!v6.contains("fe80::1".parse().unwrap()));

        let any: IpNet = "0.0.0.0/0".parse().unwrap();
        assert!(any.contains("8.8.8.8".parse().unwrap()));

        assert!("10.0.0.1/33".parse::<IpNet>().is_err());
        assert!("nope".parse::<IpNet>().is_err());
    }

    #[test]
    fn forwarded_for_requires_trusted_peer() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.9, 10.0.0.2".parse().unwrap());
        let peer = Some("10.0.0.1".parse().unwrap());

        // Untrusted peer: header ignored.
        assert_eq!(client_ip(peer, &headers, &[]), peer);

        // Trusted proxies: walk until the first untrusted hop.
        let trusted = nets(&["10.0.0.0/24"]);
        assert_eq!(
            client_ip(peer, &headers, &trusted),
            Some("203.0.113.9".parse().unwrap())
        );

        // Spoofed leftmost entries are not reached.
        headers.insert(
            "x-forwarded-for",
            "127.0.0.1, 198.51.100.7, 10.0.0.2".parse().unwrap(),
        );
        assert_eq!(
            client_ip(peer, &headers, &trusted),
            Some("198.51.100.7".parse().unwrap())
        );

        // Garbage makes the client unknown.
        headers.insert("x-forwarded-for", "garbage".parse().unwrap());
        assert_eq!(client_ip(peer, &headers, &trusted), None);
    }
}
