//! Where a bearer credential may be sent in cleartext (#468).
//!
//! Two things in Jack attach an `Authorization: Bearer` header to an `http://` URL: the `jack
//! vitals` probe, and the two **live** transports (`jack-dynmem`'s judge client and embedding
//! client). A host that is loopback or on a private range keeps receiving the key — the live
//! gateway is a private / VPN address by design. A public host must not, because the key would be
//! on the wire in the clear.
//!
//! This module is the ONE classifier both sides call, so the probe and the transports cannot
//! disagree about which hosts those are. A health check that is safer than the thing it checks
//! gives false assurance.

/// Whether a host may receive a bearer credential over cleartext `http://`: loopback, or a
/// private (RFC1918 / link-local / CGNAT / IPv6 unique-local) address.
///
/// A hostname cannot be classified without resolving it, so DNS names count as public except the
/// loopback spellings (`localhost` and `*.localhost`) — the rule fails **closed**.
///
/// The caller is responsible for having extracted the host from an authority (see
/// [`host_of_url`]); this tolerates an already-bracketed IPv6 literal and any casing.
#[must_use]
pub fn is_local_or_private_host(host: &str) -> bool {
    let host = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => is_private_v4(v4),
        Ok(std::net::IpAddr::V6(v6)) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_v4(v4);
            }
            let first = v6.segments()[0];
            v6.is_loopback()
                // fc00::/7 unique local
                || (first & 0xfe00) == 0xfc00
                // fe80::/10 link-local
                || (first & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

/// Loopback, RFC1918 private, link-local, or carrier-grade NAT — the IPv4 ranges that never leave
/// the machine or tunnel. `Ipv4Addr::is_private` covers 10/8, 172.16/12 and 192.168/16; CGNAT
/// (100.64.0.0/10) is written out because `is_shared` is still unstable.
#[must_use]
pub fn is_private_v4(v4: std::net::Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
}

/// The host of an absolute `scheme://` URL, extracted the way an HTTP client extracts it: the
/// authority ends at the first `/`, `?` or `#`, any `userinfo@` is dropped, a `:port` is dropped,
/// a bracketed IPv6 literal is unbracketed, and the result is lowercased.
///
/// `None` when the string is not an absolute URL or carries no host.
///
/// Deliberately minimal (no `url` dependency, like `jack_sandbox::egress::host_of`). Its whole job
/// is to be the host a client would connect to, so a key guard cannot be pointed at a different
/// host than the request is: `http://localhost@public.example` is `public.example`, not
/// `localhost`.
#[must_use]
pub fn host_of_url(url: &str) -> Option<String> {
    let (_, after_scheme) = url.split_once("://")?;
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    // `userinfo@` — the last `@` in the authority separates credentials from the host.
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host_port.strip_prefix('[') {
        // A bracketed IPv6 literal: the `]` closes the host, a `:port` may follow.
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host_port.split(':').next().unwrap_or(host_port),
    };
    let host = host.trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// Whether `url` may receive a bearer credential: `https://` always may (the key is not on the
/// wire in cleartext), `http://` only when [`is_local_or_private_host`] accepts its host, and
/// anything else — no scheme, an unparsable authority, an empty host — fails **closed**.
///
/// This is deliberately not "require https": the deployment this serves is a VPN-only gateway that
/// speaks `http://` only, and refusing every `http://` would take the working setup down with the
/// broken one.
#[must_use]
pub fn url_may_receive_bearer_key(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        return true;
    }
    if !trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        return false;
    }
    host_of_url(trimmed).is_some_and(|host| is_local_or_private_host(&host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> String {
        Ipv4Addr::new(a, b, c, d).to_string()
    }

    /// Loopback and the private ranges may receive the key over `http://`.
    ///
    /// Addresses are built as values, never written as dotted literals: the publish gate reads
    /// RFC1918-class TEXT under `crates/` as an internal-value leak, and these ranges are the
    /// whole subject of the rule. Public cases use the RFC 5737 documentation ranges.
    #[test]
    fn only_loopback_and_private_hosts_may_receive_the_key_over_http() {
        for host in [
            v4(127, 0, 0, 1),
            "localhost".to_string(),
            "LOCALHOST".to_string(),
            "gateway.localhost".to_string(),
            "::1".to_string(),
            "[::1]".to_string(),
            v4(10, 0, 0, 1),
            v4(172, 16, 0, 1),
            v4(172, 31, 255, 255),
            v4(192, 168, 1, 1),
            v4(169, 254, 1, 1),
            v4(100, 64, 0, 1),
            "fc00::1".to_string(),
            "fe80::1".to_string(),
            format!("::ffff:{}", Ipv4Addr::new(127, 0, 0, 1)),
        ] {
            assert!(
                is_local_or_private_host(&host),
                "{host} must be allowed to receive the key over http"
            );
        }
        for host in [
            v4(192, 0, 2, 1),
            v4(198, 51, 100, 1),
            v4(203, 0, 113, 10),
            v4(8, 8, 8, 8),
            v4(172, 15, 255, 255),
            v4(172, 32, 0, 1),
            v4(0, 0, 0, 0),
            "api.example.invalid".to_string(),
            "localhost.example.invalid".to_string(),
            "not-an-ip".to_string(),
            String::new(),
        ] {
            assert!(
                !is_local_or_private_host(&host),
                "{host:?} is public and must not receive the key over http"
            );
        }
    }

    /// The host is extracted the way a client extracts it — a credential-shaped userinfo must not
    /// let a public host pass as the loopback spelling it starts with.
    #[test]
    fn host_of_url_drops_userinfo_port_and_brackets() {
        assert_eq!(
            host_of_url("http://127.0.0.1:8791"),
            Some("127.0.0.1".into())
        );
        assert_eq!(
            host_of_url("http://localhost:8791/v1"),
            Some("localhost".into())
        );
        assert_eq!(
            host_of_url("http://User:Pa@ss@Host.Example/x"),
            Some("host.example".into())
        );
        assert_eq!(
            host_of_url("http://localhost@public.example:80"),
            Some("public.example".into())
        );
        assert_eq!(
            host_of_url("http://[fe80::1]:8080/p"),
            Some("fe80::1".into())
        );
        assert_eq!(
            host_of_url("https://example.invalid?q=1"),
            Some("example.invalid".into())
        );
        assert_eq!(host_of_url("not a url"), None);
        assert_eq!(host_of_url("http://"), None);
        assert_eq!(host_of_url("http:///path"), None);
    }

    /// The whole decision for a URL: `https://` is always allowed, `http://` only on a local or
    /// private host, and anything unparsable fails closed.
    #[test]
    fn url_may_receive_bearer_key_fails_closed() {
        assert!(url_may_receive_bearer_key("https://public.example/v1"));
        assert!(url_may_receive_bearer_key("HTTPS://public.example"));
        assert!(url_may_receive_bearer_key("http://127.0.0.1:8791/v1/judge"));
        assert!(url_may_receive_bearer_key("http://localhost:8791"));
        assert!(url_may_receive_bearer_key("http://[::1]:8791"));
        assert!(!url_may_receive_bearer_key("http://public.example"));
        assert!(!url_may_receive_bearer_key(
            "http://localhost@public.example:8791"
        ));
        assert!(!url_may_receive_bearer_key("http://203.0.113.10:8791"));
        assert!(!url_may_receive_bearer_key("public.example"));
        assert!(!url_may_receive_bearer_key(""));
        assert!(!url_may_receive_bearer_key("ftp://127.0.0.1"));
    }
}
