use axum::http::HeaderMap;
use std::env;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};

const FORWARDED_HEADER: &str = "x-forwarded-for";
const MAX_FORWARDED_HOPS: usize = 32;

/// A rate-limit key for a client. IPv6 clients are grouped by /64 so one host
/// cannot rotate through its prefix to get a fresh budget.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ClientKey {
    V4([u8; 4]),
    V6([u8; 8]),
}

impl ClientKey {
    pub(crate) fn from_ip(ip: IpAddr) -> Self {
        match normalize(ip) {
            IpAddr::V4(ip) => Self::V4(ip.octets()),
            IpAddr::V6(ip) => {
                let mut prefix = [0_u8; 8];
                prefix.copy_from_slice(&ip.octets()[..8]);
                Self::V6(prefix)
            }
        }
    }
}

#[derive(Clone, Debug)]
struct TrustedProxy {
    network: IpAddr,
    prefix: u8,
}

/// Resolves the client address from the socket peer and, only for configured
/// proxies, from X-Forwarded-For.
pub(crate) struct ClientAddresses {
    trusted: Vec<TrustedProxy>,
    warned: AtomicBool,
}

impl Default for ClientAddresses {
    fn default() -> Self {
        Self::parse("127.0.0.1/32,::1/128").expect("built-in trusted proxy list")
    }
}

impl ClientAddresses {
    pub(crate) fn from_env() -> io::Result<Self> {
        match env::var("RUDELGUCK_TRUSTED_PROXIES") {
            Ok(value) => Self::parse(&value),
            Err(env::VarError::NotPresent) => Ok(Self::default()),
            Err(error) => Err(io::Error::new(io::ErrorKind::InvalidInput, error)),
        }
    }

    pub(crate) fn parse(value: &str) -> io::Result<Self> {
        let value = value.trim();
        if value.is_empty() || value.eq_ignore_ascii_case("none") {
            return Ok(Self {
                trusted: Vec::new(),
                warned: AtomicBool::new(false),
            });
        }
        let mut trusted = Vec::new();
        for token in value.split(',') {
            let token = token.trim();
            if !token.is_empty() {
                trusted.push(parse_proxy(token)?);
            }
        }
        if trusted.is_empty() {
            return Err(invalid("no trusted proxies were configured"));
        }
        Ok(Self {
            trusted,
            warned: AtomicBool::new(false),
        })
    }

    pub(crate) fn key(&self, peer: SocketAddr, headers: &HeaderMap) -> ClientKey {
        ClientKey::from_ip(self.client_ip(peer, headers))
    }

    fn client_ip(&self, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
        let peer = normalize(peer.ip());
        if !self.is_trusted(peer) {
            if headers.contains_key(FORWARDED_HEADER) {
                self.warn_once(
                    "sign-in: ignoring X-Forwarded-For from an untrusted peer; set RUDELGUCK_TRUSTED_PROXIES if this is a reverse proxy",
                );
            }
            return peer;
        }
        let Some(value) = headers
            .get(FORWARDED_HEADER)
            .and_then(|value| value.to_str().ok())
        else {
            self.warn_once(
                "sign-in: trusted proxy peer sent no X-Forwarded-For; all clients from this address share one limit",
            );
            return peer;
        };
        let mut current = peer;
        for part in value.rsplit(',').take(MAX_FORWARDED_HOPS) {
            let Ok(candidate) = part.trim().parse::<IpAddr>() else {
                self.warn_once(
                    "sign-in: could not parse X-Forwarded-For; using the proxy address for limits",
                );
                break;
            };
            current = normalize(candidate);
            if !self.is_trusted(current) {
                break;
            }
        }
        current
    }

    fn is_trusted(&self, ip: IpAddr) -> bool {
        let ip = normalize(ip);
        self.trusted.iter().any(|proxy| match (ip, proxy.network) {
            (IpAddr::V4(ip), IpAddr::V4(network)) => {
                v4_prefix_match(u32::from(ip), u32::from(network), proxy.prefix)
            }
            (IpAddr::V6(ip), IpAddr::V6(network)) => {
                v6_prefix_match(u128::from(ip), u128::from(network), proxy.prefix)
            }
            _ => false,
        })
    }

    fn warn_once(&self, message: &str) {
        if !self.warned.swap(true, Ordering::Relaxed) {
            eprintln!("{message}");
        }
    }
}

fn parse_proxy(token: &str) -> io::Result<TrustedProxy> {
    let (address, prefix) = match token.rsplit_once('/') {
        Some((address, prefix)) => {
            let prefix = prefix
                .parse::<u8>()
                .map_err(|_| invalid(&format!("invalid trusted proxy prefix in {token:?}")))?;
            (address, Some(prefix))
        }
        None => (token, None),
    };
    let network = address
        .parse::<IpAddr>()
        .map_err(|_| invalid(&format!("invalid trusted proxy address {token:?}")))?;
    let max = if network.is_ipv4() { 32 } else { 128 };
    let prefix = prefix.unwrap_or(max);
    if prefix > max {
        return Err(invalid(&format!(
            "trusted proxy prefix in {token:?} must be at most {max}"
        )));
    }
    Ok(TrustedProxy { network, prefix })
}

fn normalize(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(ip)),
        ip => ip,
    }
}

fn v4_prefix_match(a: u32, b: u32, prefix: u8) -> bool {
    prefix == 0 || (a >> (32 - prefix)) == (b >> (32 - prefix))
}

fn v6_prefix_match(a: u128, b: u128, prefix: u8) -> bool {
    prefix == 0 || (a >> (128 - prefix)) == (b >> (128 - prefix))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn peer(value: &str) -> SocketAddr {
        value.parse().unwrap()
    }

    fn forwarded(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(FORWARDED_HEADER, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn loopback_proxy_uses_the_rightmost_untrusted_address() {
        let addresses = ClientAddresses::default();
        let ip = addresses.client_ip(
            peer("127.0.0.1:443"),
            &forwarded("198.51.100.7, 203.0.113.9"),
        );
        assert_eq!(ip, "203.0.113.9".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn untrusted_peers_cannot_spoof_forwarded_addresses() {
        let addresses = ClientAddresses::default();
        let ip = addresses.client_ip(peer("198.51.100.1:443"), &forwarded("203.0.113.9"));
        assert_eq!(ip, "198.51.100.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn malformed_forwarded_headers_fall_back_to_the_peer() {
        let addresses = ClientAddresses::default();
        let ip = addresses.client_ip(peer("127.0.0.1:443"), &forwarded("203.0.113.9, unknown"));
        assert_eq!(ip, "127.0.0.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn configured_proxy_cidrs_are_honored() {
        let addresses = ClientAddresses::parse("10.0.0.0/8").unwrap();
        let trusted = addresses.client_ip(peer("10.1.2.3:443"), &forwarded("203.0.113.9"));
        assert_eq!(trusted, "203.0.113.9".parse::<IpAddr>().unwrap());

        let untrusted = addresses.client_ip(peer("127.0.0.1:443"), &forwarded("203.0.113.9"));
        assert_eq!(untrusted, "127.0.0.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn ipv6_keys_share_a_slash_64_and_v4_mapped_addresses_are_v4() {
        let first = ClientKey::from_ip("2001:db8:1:2::1".parse().unwrap());
        let second = ClientKey::from_ip("2001:db8:1:2:ffff::2".parse().unwrap());
        let other = ClientKey::from_ip("2001:db8:1:3::1".parse().unwrap());
        assert_eq!(first, second);
        assert_ne!(first, other);

        let mapped = ClientKey::from_ip("::ffff:192.0.2.1".parse().unwrap());
        assert_eq!(mapped, ClientKey::V4([192, 0, 2, 1]));
    }
}
