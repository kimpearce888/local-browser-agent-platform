//! Split-Plane Egress Proxy decision primitives (PSD §3.4, invariant 4/5).
//!
//! DNS is resolved immediately before `connect()` upstream; these functions
//! classify the *resolved* address (and literal IPs) to block loopback,
//! RFC1918, CGNAT, link-local (incl. cloud metadata), multicast, unspecified,
//! IPv4-mapped-IPv6 pivots, and documentation ranges unless an admin
//! explicitly whitelists them.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddrClass {
    Loopback,
    Rfc1918,
    Cgnat,
    LinkLocal,
    /// Cloud metadata endpoint (169.254.169.254 / fd00:ec2::254).
    Metadata,
    Multicast,
    Unspecified,
    /// IPv4-mapped IPv6 (`::ffff:0:0/96`) — a classic SSRF bypass vector.
    Ipv4MappedIpv6,
    /// 2001:db8::/32 documentation range; never a real inference target.
    DocumentationV6,
    /// Unique-local IPv6 (fc00::/7) — the IPv6 RFC1918 analogue.
    UniqueLocalV6,
    /// Publicly routable address: the only class allowed by default.
    Global,
}

impl AddrClass {
    /// Restricted-mode policy: only `Global` may leave the machine.
    #[must_use]
    pub const fn is_blocked_by_default(self) -> bool {
        !matches!(self, AddrClass::Global)
    }
}

/// Classify any IP address.
#[must_use]
pub fn classify(ip: IpAddr) -> AddrClass {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn classify_v4(ip: Ipv4Addr) -> AddrClass {
    let o = ip.octets();
    if ip.is_loopback() {
        AddrClass::Loopback
    } else if o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
    {
        AddrClass::Rfc1918
    } else if o[0] == 100 && (64..=127).contains(&o[1]) {
        AddrClass::Cgnat
    } else if ip.is_link_local() {
        if ip == Ipv4Addr::new(169, 254, 169, 254) || ip == Ipv4Addr::new(169, 254, 170, 2) {
            AddrClass::Metadata
        } else {
            AddrClass::LinkLocal
        }
    } else if ip.is_multicast() {
        AddrClass::Multicast
    } else if ip.is_unspecified() {
        AddrClass::Unspecified
    } else if ip.is_broadcast() {
        AddrClass::Multicast
    } else if ip.is_documentation() {
        AddrClass::DocumentationV6
    } else {
        AddrClass::Global
    }
}

fn classify_v6(ip: Ipv6Addr) -> AddrClass {
    if let Some(v4) = ip.to_ipv4_mapped() {
        // ::ffff:a.b.c.d — classify as the embedded IPv4 to stop mapped bypasses.
        return classify_v4(v4);
    }
    if ip.is_loopback() {
        AddrClass::Loopback
    } else if ip.is_unspecified() {
        AddrClass::Unspecified
    } else if ip == Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x0254) {
        // fd00:ec2::254 — AWS IMDS IPv6 endpoint (text groups are hex).
        AddrClass::Metadata
    } else if (ip.segments()[0] & 0xfe00) == 0xfc00 {
        AddrClass::UniqueLocalV6
    } else if ip.is_multicast() {
        AddrClass::Multicast
    } else if ip.segments()[0] == 0x2001 && ip.segments()[1] == 0x0db8 {
        AddrClass::DocumentationV6
    } else {
        AddrClass::Global
    }
}

/// Runtime host deny list: exact hosts plus registrable domains matched on
/// the host or any subdomain. Chromium and Python traffic both cross this
/// check (split-plane coverage).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDenyList {
    exact: Vec<String>,
    domains: Vec<String>,
}

impl HostDenyList {
    /// Restricted-mode default: PostHog + Browser Use telemetry/feedback
    /// endpoints (PITFALLS #9: `ANONYMIZED_TELEMETRY=false` does NOT stop
    /// `browser_use.feedback()`; only network denial does).
    ///
    /// The concrete upstream telemetry host set is re-verified with live
    /// captures in M3-02; entries here are the documented vendors' canonical
    /// ingestion hosts.
    #[must_use]
    pub fn telemetry_default() -> Self {
        Self::new(
            &[
                "us.i.posthog.com",
                "eu.i.posthog.com",
                "us-assets.i.posthog.com",
                "api.browser-use.com",
                "cloud.browser-use.com",
            ],
            &["posthog.com", "browser-use.com"],
        )
    }

    #[must_use]
    pub fn new(exact: &[&str], domains: &[&str]) -> Self {
        Self {
            exact: exact.iter().map(|s| s.to_ascii_lowercase()).collect(),
            domains: domains.iter().map(|s| s.to_ascii_lowercase()).collect(),
        }
    }

    /// True when `host` equals an entry or is a subdomain of a domain entry.
    #[must_use]
    pub fn is_blocked(&self, host: &str) -> bool {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return true;
        }
        if self.exact.contains(&host) {
            return true;
        }
        self.domains
            .iter()
            .any(|d| host == *d || host.ends_with(&format!(".{d}")))
    }
}

/// Convenience alias naming the shipped default list.
pub type TelemetryDenyList = HostDenyList;

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    #[test]
    fn all_private_and_metadata_classes_block_by_default() {
        let cases: Vec<(IpAddr, AddrClass)> = vec![
            (v4(127, 0, 0, 1), AddrClass::Loopback),
            (v4(127, 200, 1, 9), AddrClass::Loopback),
            (v4(10, 0, 0, 1), AddrClass::Rfc1918),
            (v4(172, 16, 5, 4), AddrClass::Rfc1918),
            (v4(192, 168, 1, 1), AddrClass::Rfc1918),
            (v4(100, 64, 0, 1), AddrClass::Cgnat),
            (v4(169, 254, 169, 254), AddrClass::Metadata),
            (v4(169, 254, 170, 2), AddrClass::Metadata),
            (v4(169, 254, 3, 7), AddrClass::LinkLocal),
            (v4(224, 0, 0, 251), AddrClass::Multicast),
            (v4(0, 0, 0, 0), AddrClass::Unspecified),
            ("::1".parse().unwrap(), AddrClass::Loopback),
            ("::".parse().unwrap(), AddrClass::Unspecified),
            ("::ffff:10.0.0.1".parse().unwrap(), AddrClass::Rfc1918),
            (
                "::ffff:169.254.169.254".parse().unwrap(),
                AddrClass::Metadata,
            ),
            ("fd00:ec2::254".parse().unwrap(), AddrClass::Metadata),
            (
                "fd12:3455:5a67:abcd::1".parse().unwrap(),
                AddrClass::UniqueLocalV6,
            ),
            ("2001:db8::1".parse().unwrap(), AddrClass::DocumentationV6),
            ("ff02::1".parse().unwrap(), AddrClass::Multicast),
        ];
        for (ip, class) in cases {
            assert_eq!(classify(ip), class, "{ip}");
            assert!(class.is_blocked_by_default(), "{ip} ({class:?}) must block");
        }
    }

    #[test]
    fn public_addresses_are_allowed() {
        for ip in ["8.8.8.8", "1.1.1.1", "93.184.216.34", "2606:4700::1111"] {
            let ip: IpAddr = ip.parse().unwrap();
            assert_eq!(classify(ip), AddrClass::Global, "{ip}");
            assert!(!classify(ip).is_blocked_by_default());
        }
    }

    #[test]
    fn mapped_ipv6_cannot_smuggle_private_v4() {
        // The classic SSRF bypass: ::ffff:127.0.0.1 must classify as Loopback.
        assert_eq!(
            classify("::ffff:127.0.0.1".parse().unwrap()),
            AddrClass::Loopback
        );
    }

    #[test]
    fn telemetry_deny_list_blocks_vendors_and_subdomains() {
        let list = HostDenyList::telemetry_default();
        for host in [
            "us.i.posthog.com",
            "eu.i.posthog.com",
            "posthog.com",
            "app.posthog.com",
            "api.browser-use.com",
            "cloud.browser-use.com",
        ] {
            assert!(list.is_blocked(host), "{host} must be blocked");
        }
        assert!(!list.is_blocked("my-lm-studio.local"));
        assert!(!list.is_blocked("localhost-lm.example.org"));
        // Trailing dot and case normalization.
        assert!(list.is_blocked("US.I.PostHog.COM."));
    }

    #[test]
    fn empty_and_lookalike_hosts() {
        let list = HostDenyList::telemetry_default();
        assert!(list.is_blocked(""));
        // Suffix spoofing must not pass ("notposthog.com" != subdomain of posthog.com).
        assert!(!list.is_blocked("notposthog.com"));
        assert!(!list.is_blocked("posthog.community"));
    }
}
