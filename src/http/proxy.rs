//! Trusted-proxy helpers for forwarded client headers.
//!
//! `X-Forwarded-For` and `X-Forwarded-Proto` are only honored when the TCP peer
//! is loopback or listed in `TRUSTED_PROXIES`. Client-controlled leftmost hops
//! are ignored so spoofed headers cannot bypass rate limits or force HTTPS.

use std::net::IpAddr;

/// Whether `peer` may supply forwarded client headers.
pub(crate) fn peer_is_trusted(peer: IpAddr, trusted_proxies: &[IpAddr]) -> bool {
    peer.is_loopback() || trusted_proxies.contains(&peer)
}

/// Resolve the original client IP for rate limiting.
///
/// When the peer is untrusted, the TCP address is used and `X-Forwarded-For` is
/// ignored. When trusted, the header is walked **right to left**, skipping IPs
/// that are themselves trusted proxies, so:
/// - a single reverse proxy yields the address it observed;
/// - a chain of trusted proxies yields the first untrusted hop (the client);
/// - spoofed leftmost values cannot replace the real client.
pub(crate) fn client_ip_from_forwarded(
    forwarded_for: Option<&str>,
    peer: IpAddr,
    trusted_proxies: &[IpAddr],
) -> IpAddr {
    if !peer_is_trusted(peer, trusted_proxies) {
        return peer;
    }

    let mut hops: Vec<IpAddr> = forwarded_for
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse().ok())
        .collect();

    while hops.last().is_some_and(|ip| peer_is_trusted(*ip, trusted_proxies)) {
        hops.pop();
    }

    hops.last().copied().unwrap_or(peer)
}

/// Whether the closest trusted proxy reported HTTPS.
///
/// Uses the **rightmost** `X-Forwarded-Proto` token so a client cannot spoof
/// HTTPS by prepending values ahead of the proxy's own hop.
pub(crate) fn forwarded_proto_is_https(forwarded_proto: Option<&str>) -> bool {
    forwarded_proto
        .and_then(|value| value.split(',').map(str::trim).rfind(|part| !part.is_empty()))
        .is_some_and(|part| part.eq_ignore_ascii_case("https"))
}

#[cfg(test)]
mod tests {
    use super::{client_ip_from_forwarded, forwarded_proto_is_https, peer_is_trusted};
    use std::net::IpAddr;

    #[test]
    fn untrusted_peer_ignores_forwarded_for() {
        let peer = IpAddr::from([198, 51, 100, 1]);
        assert_eq!(client_ip_from_forwarded(Some("203.0.113.10"), peer, &[]), peer);
    }

    #[test]
    fn single_proxy_uses_rightmost_client_ip() {
        let peer = IpAddr::from([127, 0, 0, 1]);
        assert_eq!(
            client_ip_from_forwarded(Some("203.0.113.10"), peer, &[]),
            IpAddr::from([203, 0, 113, 10])
        );
        // Spoofed leftmost hop must not win.
        assert_eq!(
            client_ip_from_forwarded(Some("198.51.100.99, 203.0.113.10"), peer, &[]),
            IpAddr::from([203, 0, 113, 10])
        );
    }

    #[test]
    fn multi_proxy_skips_trusted_hops_from_the_right() {
        let peer = IpAddr::from([10, 0, 0, 2]);
        let trusted = [IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 2])];
        assert_eq!(
            client_ip_from_forwarded(Some("198.51.100.99, 203.0.113.44, 10.0.0.1"), peer, &trusted),
            IpAddr::from([203, 0, 113, 44])
        );
    }

    #[test]
    fn invalid_forwarded_for_falls_back_to_peer() {
        let peer = IpAddr::from([127, 0, 0, 1]);
        assert_eq!(client_ip_from_forwarded(Some("not-an-ip"), peer, &[]), peer);
        assert_eq!(client_ip_from_forwarded(None, peer, &[]), peer);
    }

    #[test]
    fn loopback_peer_is_always_trusted() {
        assert!(peer_is_trusted(IpAddr::from([127, 0, 0, 1]), &[]));
        assert!(peer_is_trusted(IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1]), &[]));
        assert!(!peer_is_trusted(IpAddr::from([10, 0, 0, 5]), &[]));
    }

    #[test]
    fn forwarded_proto_uses_rightmost_token() {
        assert!(forwarded_proto_is_https(Some("https")));
        assert!(forwarded_proto_is_https(Some("http, https")));
        assert!(!forwarded_proto_is_https(Some("https, http")));
        assert!(!forwarded_proto_is_https(Some("http")));
        assert!(!forwarded_proto_is_https(None));
    }
}
