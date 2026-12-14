use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

use thiserror::Error;
use url::{Host, Url};

/// Maximum HTTP redirects followed per request.
pub const MAX_REDIRECTS: usize = 5;
/// Maximum response body size for feed JSON/HTML and cached media previews (32 MiB).
pub const MAX_FETCH_BYTES: usize = 32 * 1024 * 1024;
/// Maximum allowed URL length in characters/bytes.
pub const MAX_URL_LEN: usize = 2048;
/// Maximum video size for direct-add downloads (300 MiB).
pub const MAX_VIDEO_DIRECT_ADD_BYTES: u64 = 300 * 1024 * 1024;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SafetyError {
    #[error("URL is empty")]
    EmptyUrl,
    #[error("URL exceeds maximum length of {MAX_URL_LEN} characters")]
    UrlTooLong,
    #[error("URL contains disallowed control or whitespace characters")]
    InvalidCharacters,
    #[error("invalid URL syntax: {0}")]
    InvalidUrl(String),
    #[error("disallowed URL scheme (only http and https are permitted)")]
    DisallowedScheme,
    #[error("URL must not contain embedded credentials")]
    EmbeddedCredentials,
    #[error("URL is missing a host")]
    MissingHost,
    #[error("disallowed host format (bare numeric, hex, octal, or shorthand IP)")]
    DisallowedNumericHost,
    #[error("disallowed local or reserved hostname")]
    DisallowedHostname,
    #[error("disallowed IP address range")]
    DisallowedIp,
    #[error("host resolution failed")]
    ResolutionFailed,
}

/// Validates URL syntax, length, scheme, credentials, host format, and literal IPs
/// without performing DNS resolution.
pub fn validate_url_syntax(raw: &str) -> Result<Url, SafetyError> {
    if raw.is_empty() {
        return Err(SafetyError::EmptyUrl);
    }
    if raw.len() > MAX_URL_LEN || raw.chars().count() > MAX_URL_LEN {
        return Err(SafetyError::UrlTooLong);
    }
    if raw
        .chars()
        .any(|c| c.is_control() || c.is_ascii_whitespace())
    {
        return Err(SafetyError::InvalidCharacters);
    }

    // Inspect raw host before `url::Url` normalizes numeric/octal/hex hosts.
    let raw_host = extract_raw_host(raw)?;
    validate_raw_host_token(&raw_host)?;

    let parsed = Url::parse(raw).map_err(|e| SafetyError::InvalidUrl(e.to_string()))?;

    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err(SafetyError::DisallowedScheme),
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(SafetyError::EmbeddedCredentials);
    }

    match parsed.host() {
        None => return Err(SafetyError::MissingHost),
        Some(Host::Ipv4(v4)) => validate_ip(IpAddr::V4(v4))?,
        Some(Host::Ipv6(v6)) => validate_ip(IpAddr::V6(v6))?,
        Some(Host::Domain(domain)) => validate_hostname(domain)?,
    }

    Ok(parsed)
}

/// Validates URL syntax AND resolves the hostname, verifying EVERY resolved IP
/// is publicly routable and safe.
pub fn validate_url_and_resolve(raw: &str) -> Result<(Url, Vec<SocketAddr>), SafetyError> {
    let url = validate_url_syntax(raw)?;
    let port = url.port_or_known_default().ok_or(SafetyError::DisallowedScheme)?;
    let host_str = url.host_str().ok_or(SafetyError::MissingHost)?;
    let addrs = resolve_and_validate_host(host_str, port)?;
    Ok((url, addrs))
}

/// Resolves `host:port` and ensures at least one address exists and ALL addresses pass `validate_ip`.
pub fn resolve_and_validate_host(host: &str, port: u16) -> Result<Vec<SocketAddr>, SafetyError> {
    validate_raw_host_token(host)?;
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');

    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        validate_ip(ip)?;
        return Ok(vec![SocketAddr::new(ip, port)]);
    }

    validate_hostname(trimmed)?;

    let resolved: Vec<SocketAddr> = (trimmed, port)
        .to_socket_addrs()
        .map_err(|_| SafetyError::ResolutionFailed)?
        .collect();

    if resolved.is_empty() {
        return Err(SafetyError::ResolutionFailed);
    }

    for addr in &resolved {
        validate_ip(addr.ip())?;
    }

    Ok(resolved)
}

/// Extracts the raw host portion from a URL string prior to `url::Url` normalization.
fn extract_raw_host(raw: &str) -> Result<String, SafetyError> {
    let scheme_end = raw.find("://").ok_or(SafetyError::DisallowedScheme)?;
    let scheme = &raw[..scheme_end];
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(SafetyError::DisallowedScheme);
    }

    let rest = &raw[scheme_end + 3..];
    let authority_end = rest
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err(SafetyError::MissingHost);
    }
    if authority.contains('@') {
        return Err(SafetyError::EmbeddedCredentials);
    }

    if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open
            .find(']')
            .ok_or_else(|| SafetyError::InvalidUrl("unclosed IPv6 bracket".into()))?;
        return Ok(format!("[{}]", &after_open[..close]));
    }

    let host = match authority.rfind(':') {
        Some(colon) => &authority[..colon],
        None => authority,
    };
    if host.is_empty() {
        return Err(SafetyError::MissingHost);
    }
    Ok(host.to_string())
}

/// Rejects bare decimal integers, hex (`0x...`), octal (`0177.0.0.1`), and
/// shortened IPv4 forms (`127.1`, `10.0.1`) that bypass naive host checks.
pub fn validate_raw_host_token(raw_host: &str) -> Result<(), SafetyError> {
    let host = raw_host.trim();
    if host.is_empty() {
        return Err(SafetyError::MissingHost);
    }

    // Bracketed IPv6 literal is checked via `validate_ip`.
    if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let ip: Ipv6Addr = inner
            .parse()
            .map_err(|_| SafetyError::InvalidUrl("invalid IPv6 literal".into()))?;
        return validate_ip(IpAddr::V6(ip));
    }

    // Standard dotted-quad IPv4 check (must have 4 decimal octets with NO leading zeros).
    let stripped = host.trim_end_matches('.');
    if stripped.is_empty() {
        return Err(SafetyError::MissingHost);
    }

    let labels: Vec<&str> = stripped.split('.').collect();

    // Check if every label looks like a numeric literal (decimal, hex, or octal).
    let all_numeric_like = labels.iter().all(|label| is_numeric_ip_part(label));
    if all_numeric_like {
        // Bare numeric host (e.g. `2130706433` or `0x7f000001` or `017700000001`) or
        // shorthand IPv4 (e.g. `127.1`, `192.168.1`): always reject.
        if labels.len() != 4 {
            return Err(SafetyError::DisallowedNumericHost);
        }
        // Reject hex (`0x...`) or octal (leading `0` with len > 1) in any octet.
        for label in &labels {
            if label.starts_with("0x")
                || label.starts_with("0X")
                || (label.len() > 1 && label.starts_with('0'))
                || !label.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(SafetyError::DisallowedNumericHost);
            }
            if label.parse::<u8>().is_err() {
                return Err(SafetyError::DisallowedNumericHost);
            }
        }
        // Reject trailing dot on an IPv4 address (e.g. `8.8.8.8.`).
        if host.ends_with('.') {
            return Err(SafetyError::DisallowedNumericHost);
        }
        let ip: Ipv4Addr = host
            .parse()
            .map_err(|_| SafetyError::DisallowedNumericHost)?;
        return validate_ip(IpAddr::V4(ip));
    }

    // Also reject a single label that is pure hex/digits even if mixed case `0x...`.
    if labels.len() == 1 && is_numeric_ip_part(labels[0]) {
        return Err(SafetyError::DisallowedNumericHost);
    }

    validate_hostname(host)
}

fn is_numeric_ip_part(part: &str) -> bool {
    if part.is_empty() {
        return false;
    }
    if let Some(hex_body) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        return !hex_body.is_empty() && hex_body.bytes().all(|b| b.is_ascii_hexdigit());
    }
    part.bytes().all(|b| b.is_ascii_digit())
}

fn validate_hostname(domain: &str) -> Result<(), SafetyError> {
    let lower = domain.trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return Err(SafetyError::MissingHost);
    }
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".home.arpa")
        || lower.ends_with(".localdomain")
        || lower == "metadata.google.internal"
    {
        return Err(SafetyError::DisallowedHostname);
    }
    Ok(())
}

/// Validates that an IP address is publicly routable and NOT loopback, private,
/// link-local, shared/CGNAT, unspecified, multicast, broadcast, or documentation.
pub fn validate_ip(ip: IpAddr) -> Result<(), SafetyError> {
    match ip {
        IpAddr::V4(v4) => validate_ipv4(v4),
        IpAddr::V6(v6) => validate_ipv6(v6),
    }
}

fn validate_ipv4(v4: Ipv4Addr) -> Result<(), SafetyError> {
    let o = v4.octets();
    // 0.0.0.0/8 (this network / unspecified)
    if o[0] == 0 {
        return Err(SafetyError::DisallowedIp);
    }
    // 10.0.0.0/8 (private)
    if o[0] == 10 {
        return Err(SafetyError::DisallowedIp);
    }
    // 100.64.0.0/10 (shared / CGNAT, RFC 6598)
    if o[0] == 100 && (o[1] & 0b1100_0000) == 64 {
        return Err(SafetyError::DisallowedIp);
    }
    // 127.0.0.0/8 (loopback)
    if v4.is_loopback() {
        return Err(SafetyError::DisallowedIp);
    }
    // 169.254.0.0/16 (link-local + cloud metadata)
    if v4.is_link_local() {
        return Err(SafetyError::DisallowedIp);
    }
    // 172.16.0.0/12 (private)
    if o[0] == 172 && (o[1] & 0b1111_0000) == 16 {
        return Err(SafetyError::DisallowedIp);
    }
    // 192.0.0.0/24 (IETF protocol assignments)
    if o[0] == 192 && o[1] == 0 && o[2] == 0 {
        return Err(SafetyError::DisallowedIp);
    }
    // 192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24 (documentation)
    if v4.is_documentation() {
        return Err(SafetyError::DisallowedIp);
    }
    // 192.168.0.0/16 (private)
    if o[0] == 192 && o[1] == 168 {
        return Err(SafetyError::DisallowedIp);
    }
    // 198.18.0.0/15 (benchmarking)
    if o[0] == 198 && (o[1] & 0b1111_1110) == 18 {
        return Err(SafetyError::DisallowedIp);
    }
    // 224.0.0.0/4 (multicast)
    if v4.is_multicast() {
        return Err(SafetyError::DisallowedIp);
    }
    // 240.0.0.0/4 (reserved + 255.255.255.255 broadcast)
    if o[0] >= 240 || v4.is_broadcast() {
        return Err(SafetyError::DisallowedIp);
    }
    Ok(())
}

fn validate_ipv6(v6: Ipv6Addr) -> Result<(), SafetyError> {
    if v6.is_unspecified() || v6.is_loopback() || v6.is_multicast() {
        return Err(SafetyError::DisallowedIp);
    }

    // Check IPv4-mapped (`::ffff:a.b.c.d`) and deprecated IPv4-compatible (`::a.b.c.d`).
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return validate_ipv4(mapped);
    }
    let s = v6.segments();
    if s[0..6] == [0, 0, 0, 0, 0, 0] {
        let embedded = Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        );
        return validate_ipv4(embedded);
    }

    // NAT64 well-known prefix 64:ff9b::/96 and local-use 64:ff9b:1::/48.
    if s[0] == 0x0064 && s[1] == 0xff9b {
        if s[2] == 1 {
            return Err(SafetyError::DisallowedIp);
        }
        if s[2..6] == [0, 0, 0, 0] {
            let embedded = Ipv4Addr::new(
                (s[6] >> 8) as u8,
                (s[6] & 0xff) as u8,
                (s[7] >> 8) as u8,
                (s[7] & 0xff) as u8,
            );
            return validate_ipv4(embedded);
        }
    }

    // 6to4 prefix 2002::/16 embeds an IPv4 address in segments 1..=2.
    if s[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
            (s[1] >> 8) as u8,
            (s[1] & 0xff) as u8,
            (s[2] >> 8) as u8,
            (s[2] & 0xff) as u8,
        );
        return validate_ipv4(embedded);
    }

    // Teredo 2001:0000::/32 — reject tunneling into internal networks.
    if s[0] == 0x2001 && s[1] == 0x0000 {
        return Err(SafetyError::DisallowedIp);
    }

    // Discard-only 0100::/64
    if s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0 {
        return Err(SafetyError::DisallowedIp);
    }

    // Unique local (private) fc00::/7
    if (s[0] & 0xfe00) == 0xfc00 {
        return Err(SafetyError::DisallowedIp);
    }

    // Link-local fe80::/10
    if (s[0] & 0xffc0) == 0xfe80 {
        return Err(SafetyError::DisallowedIp);
    }

    // Deprecated site-local fec0::/10
    if (s[0] & 0xffc0) == 0xfec0 {
        return Err(SafetyError::DisallowedIp);
    }

    // Documentation 2001:db8::/32
    if s[0] == 0x2001 && s[1] == 0x0db8 {
        return Err(SafetyError::DisallowedIp);
    }

    Ok(())
}

/// Custom `ureq::Resolver` that enforces SSRF IP validation at connection time,
/// preventing DNS rebinding TOCTOU attacks.
#[derive(Debug, Default, Clone, Copy)]
pub struct SafeResolver;

impl ureq::Resolver for SafeResolver {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        let (host, port) = split_netloc(netloc)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid netloc"))?;
        resolve_and_validate_host(host, port).map_err(|e| {
            let kind = match e {
                SafetyError::ResolutionFailed => io::ErrorKind::NotFound,
                _ => io::ErrorKind::PermissionDenied,
            };
            io::Error::new(kind, e.to_string())
        })
    }
}

fn split_netloc(netloc: &str) -> Option<(&str, u16)> {
    if let Some(rest) = netloc.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &netloc[..close + 2];
        let port_str = rest[close + 1..].strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, port));
    }
    let colon = netloc.rfind(':')?;
    let host = &netloc[..colon];
    let port = netloc[colon + 1..].parse::<u16>().ok()?;
    Some((host, port))
}
