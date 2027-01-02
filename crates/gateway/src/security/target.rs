use super::Access;
use std::net::IpAddr;

pub fn valid_target(host: &str, port: i32) -> bool {
    if !(1..=65535).contains(&port) {
        return false;
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn is_internal(addr: IpAddr) -> bool {
    match addr.to_canonical() {
        IpAddr::V4(v) => {
            v.is_loopback()
                || v.is_private()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_multicast()
                || v.is_broadcast()
        }
        IpAddr::V6(v) => {
            v.is_loopback()
                || v.is_unicast_link_local()
                || v.is_unique_local()
                || v.is_unspecified()
                || v.is_multicast()
                || (v.segments()[0] & 0xffc0 == 0xfec0)
        }
    }
}

/// Validate the actual resolved destination as well as the original host; no DNS or connection in stage 2.
pub fn target_rejected(host: &str, port: i32, resolved: &[IpAddr], access: &Access) -> bool {
    !valid_target(host, port)
        || (!access.allows_internal_host(host) && resolved.iter().copied().any(is_internal))
}
