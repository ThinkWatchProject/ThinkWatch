use crate::errors::AppError;

/// Validate password complexity:
/// - at least 8 characters
/// - contains at least one uppercase letter
/// - contains at least one lowercase letter
/// - contains at least one digit
pub fn validate_password(password: &str) -> Result<(), AppError> {
    if password.len() < 8 {
        return Err(AppError::BadRequest(
            "Password must be at least 8 characters".into(),
        ));
    }
    let has_upper = password.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = password.chars().any(|c| c.is_ascii_lowercase());
    let has_digit = password.chars().any(|c| c.is_ascii_digit());
    if !has_upper || !has_lower || !has_digit {
        return Err(AppError::BadRequest(
            "Password must contain at least one uppercase letter, one lowercase letter, and one digit".into(),
        ));
    }
    Ok(())
}

/// Validate basic email format: `<local>@<domain>` with a `.` somewhere
/// in the domain, no leading/trailing dot in the domain. Conservative
/// rather than RFC-strict — we want to keep typos out of the DB
/// (`foo`, `foo@`, `@bar.com`, `foo@.bar`, `foo@bar.`) without
/// rejecting weird-but-legal addresses.
///
/// ASCII-only. We restrict to ASCII for two reasons:
///   1. The PoW layer hashes `email` in both Rust (`str::to_lowercase`)
///      and JavaScript (`String.prototype.toLowerCase`) — these
///      diverge on a few non-ASCII codepoints (Greek final sigma,
///      Turkish dotless-i in some locales) which would produce
///      byte-different hashes and lock the user out.
///   2. SMTPUTF8 deliverability is still patchy in 2026; a tenant
///      configuring an upstream mail provider without explicit
///      SMTPUTF8 support would see all non-ASCII addresses bounce.
///
/// If you ever need to accept IDN/Unicode addresses, normalise via
/// IDNA Punycode + Unicode UAX #31 NFC before storage AND grind, so
/// both sides of the PoW hash agree.
pub fn validate_email(email: &str) -> Result<(), AppError> {
    // RFC 5321 caps the entire address at 254 chars; longer is
    // either deliberately oversized (DoS via huge insert error
    // text) or guaranteed to be rejected by the DB column anyway.
    // Reject up front with a clean 400 instead of letting it land
    // as an opaque DB error mid-request.
    if email.len() > 254 {
        return Err(AppError::BadRequest(
            "Email too long (max 254 chars)".into(),
        ));
    }
    if !email.is_ascii() {
        return Err(AppError::BadRequest(
            "Email must contain ASCII characters only".into(),
        ));
    }
    let parts: Vec<&str> = email.splitn(2, '@').collect();
    if parts.len() != 2
        || parts[0].is_empty()
        || parts[1].is_empty()
        || !parts[1].contains('.')
        || parts[1].starts_with('.')
        || parts[1].ends_with('.')
    {
        return Err(AppError::BadRequest("Invalid email format".into()));
    }
    // Local-part max 64 chars per RFC 5321 — same DoS guard scope.
    if parts[0].len() > 64 {
        return Err(AppError::BadRequest(
            "Email local part too long (max 64 chars)".into(),
        ));
    }
    Ok(())
}

/// Canonical normalization used wherever the email needs to be a
/// stable identifier (DB lookup key, PoW hash input, audit log
/// identity, rate-limit Redis keys). Trim + ASCII lowercase. Since
/// `validate_email` rejects non-ASCII, `to_ascii_lowercase()` is
/// safe and matches JavaScript `String.prototype.toLowerCase()`
/// byte-for-byte on the accepted character set.
pub fn normalize_email(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

// --- Outbound URL + header validation (shared SSRF + injection guards) ---
//
// Used by every handler that configures an upstream endpoint:
// providers, MCP servers, MCP store install, log forwarders, OIDC
// issuer, dynamic settings. Lives here rather than in any one
// handler so the cross-module super:: calls collapse.

/// Headers a tenant admin is never allowed to supply as a "custom header"
/// on an upstream call — overriding these would let a key's role forge
/// auth, smuggle cookies, or break HTTP framing.
const BLOCKED_HEADERS: &[&str] = &[
    "host",
    "authorization",
    "cookie",
    "set-cookie",
    "transfer-encoding",
    "content-length",
    "connection",
    "proxy-authorization",
    "te",
    "upgrade",
];
const MAX_CUSTOM_HEADERS: usize = 20;
const MAX_HEADER_NAME_LEN: usize = 128;
const MAX_HEADER_VALUE_LEN: usize = 4096;

pub fn validate_custom_headers(
    headers: &std::collections::HashMap<String, String>,
) -> Result<(), AppError> {
    if headers.len() > MAX_CUSTOM_HEADERS {
        return Err(AppError::BadRequest(format!(
            "Too many custom headers (max {MAX_CUSTOM_HEADERS})"
        )));
    }
    for (name, value) in headers {
        if name.len() > MAX_HEADER_NAME_LEN || value.len() > MAX_HEADER_VALUE_LEN {
            return Err(AppError::BadRequest(format!(
                "Header '{name}' exceeds size limit (name max {MAX_HEADER_NAME_LEN}, value max {MAX_HEADER_VALUE_LEN})"
            )));
        }
        if BLOCKED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(AppError::BadRequest(format!(
                "Header '{name}' is not allowed as a custom header"
            )));
        }
        // Valid header-name characters per RFC 7230.
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
        {
            return Err(AppError::BadRequest(format!(
                "Header name '{name}' contains invalid characters"
            )));
        }
        // Reject CR/LF in values (HTTP header injection).
        if value.bytes().any(|b| b == b'\r' || b == b'\n') {
            return Err(AppError::BadRequest(format!(
                "Header '{name}' value contains invalid characters"
            )));
        }
    }
    Ok(())
}

/// Checks an outbound URL before the server calls it. The server holds one
/// (`validate_url` in production); integration tests swap in a permissive
/// one so a mock listening on loopback can be reached.
pub type UrlValidator = std::sync::Arc<dyn Fn(&str) -> Result<(), AppError> + Send + Sync>;

/// The production validator: [`validate_url`].
pub fn production_url_validator() -> UrlValidator {
    std::sync::Arc::new(validate_url)
}

/// A connection-time DNS resolver that rejects loopback, private, link-local,
/// metadata, multicast and other non-public addresses. This closes the TOCTOU
/// gap between save-time URL validation and the actual outbound connection:
/// every fresh DNS resolution is checked before reqwest receives an address.
pub fn safe_dns_resolver() -> std::sync::Arc<dyn reqwest::dns::Resolve> {
    std::sync::Arc::new(SafeDnsResolver)
}

struct SafeDnsResolver;

impl reqwest::dns::Resolve for SafeDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = tokio::task::spawn_blocking(move || {
                use std::net::ToSocketAddrs;
                (host.as_str(), 0u16)
                    .to_socket_addrs()
                    .map(|iter| iter.collect::<Vec<_>>())
            })
            .await
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
            if addrs.is_empty() || addrs.iter().any(|addr| is_blocked_ip(&addr.ip())) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "outbound DNS resolution returned a blocked address",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

pub fn validate_url(url_str: &str) -> Result<(), AppError> {
    let parsed =
        url::Url::parse(url_str).map_err(|_| AppError::BadRequest("Invalid URL".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::BadRequest("URL must use http or https".into()));
    }
    let raw_host = parsed
        .host_str()
        .ok_or_else(|| AppError::BadRequest("URL must contain a host".into()))?;
    // Strip a single trailing dot before the blocklist compare —
    // `http://localhost./x` parses to host_str() == "localhost." which
    // is a different string from "localhost" and would bypass the
    // exact-match check. DNS resolves both forms identically.
    let host = raw_host.trim_end_matches('.');

    // Block well-known loopback / metadata hostnames.
    let blocked_hosts = [
        "localhost",
        "127.0.0.1",
        "0.0.0.0",
        "169.254.169.254",
        "[::1]",
        "metadata.google.internal",
    ];
    if blocked_hosts.contains(&host) {
        return Err(AppError::BadRequest("URL points to blocked address".into()));
    }

    // Block obviously private hostnames (IP literals).
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if is_blocked_ip(&ip) {
            return Err(AppError::BadRequest("URL points to private network".into()));
        }
        // IP literal — no DNS rebinding risk.
        return Ok(());
    }

    // For hostnames, do a single blocking DNS resolution. Caller must
    // run from `spawn_blocking` if it can't tolerate the brief block.
    let resolved: Vec<std::net::IpAddr> = std::net::ToSocketAddrs::to_socket_addrs(&(host, 80))
        .map(|addrs| addrs.map(|a| a.ip()).collect())
        .unwrap_or_default();

    if resolved.is_empty() {
        return Err(AppError::BadRequest(
            "URL host could not be resolved".into(),
        ));
    }
    for ip in &resolved {
        if is_blocked_ip(ip) {
            return Err(AppError::BadRequest(
                "URL resolves to a private or loopback address".into(),
            ));
        }
    }

    Ok(())
}

/// `host` as it goes into a URL — a domain name in lower case, an IPv4
/// address, or an IPv6 address in brackets (given with or without them) —
/// or `None` when it is empty or is anything more than a host: a scheme, a
/// port, a path, a user or anything else that would change the URL's
/// shape.
///
/// The rule for `general.public_host`: saving a value it refuses is an
/// error, and one already stored counts as not set.
pub fn bare_host(host: &str) -> Option<String> {
    let host = host.trim();
    if host.is_empty() {
        return None;
    }
    let bracketed;
    let host = if host.parse::<std::net::Ipv6Addr>().is_ok() {
        bracketed = format!("[{host}]");
        bracketed.as_str()
    } else {
        host
    };
    let parsed = url::Host::parse(host).ok()?.to_string();
    parsed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
        .then_some(parsed)
}

/// Checks an AWS region code such as `us-east-1` or `us-gov-west-1`.
///
/// Bedrock providers keep a region where other providers keep a URL, and
/// the host is built from it: `bedrock-runtime.{region}.amazonaws.com`.
/// So this is a host check as much as a format one — anything beyond
/// dash-joined lowercase words and a trailing number could carry the
/// request, and the credential riding on it, to another host.
pub fn validate_aws_region(region: &str) -> Result<(), AppError> {
    tw_bedrock::endpoint::validate_region(region)
        .map_err(|_| AppError::BadRequest("Invalid AWS region: expected one like us-east-1".into()))
}

/// Aggregate "do not connect to" check covering loopback, unspecified
/// (0.0.0.0 / ::), private ranges, link-local, ULA, IPv4-mapped IPv6,
/// 6to4, and IPv6 multicast.
pub fn is_blocked_ip(ip: &std::net::IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || is_private_ip(ip) || is_link_local(ip) {
        return true;
    }
    if let std::net::IpAddr::V6(v6) = ip {
        // IPv4-mapped IPv6 (::ffff:0:0/96) — re-check the v4 payload.
        if let Some(v4) = v6.to_ipv4_mapped() {
            let inner = std::net::IpAddr::V4(v4);
            if inner.is_loopback()
                || inner.is_unspecified()
                || is_private_ip(&inner)
                || is_link_local(&inner)
            {
                return true;
            }
        }
        // 6to4 (2002::/16) — embeds an IPv4 address; reject conservatively.
        let segs = v6.segments();
        if segs[0] == 0x2002 {
            return true;
        }
        // IPv6 multicast ff00::/8
        if (segs[0] & 0xff00) == 0xff00 {
            return true;
        }
    }
    false
}

fn is_private_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 10
                || (octets[0] == 172 && (16..=31).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 168)
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        }
        std::net::IpAddr::V6(v6) => {
            let segments = v6.segments();
            (segments[0] & 0xfe00) == 0xfc00
        }
    }
}

fn is_link_local(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 169 && octets[1] == 254
        }
        std::net::IpAddr::V6(v6) => {
            let segments = v6.segments();
            (segments[0] & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_password() {
        assert!(validate_password("Abcdef1x").is_ok());
    }

    #[test]
    fn too_short() {
        assert!(validate_password("Ab1").is_err());
    }

    #[test]
    fn email_rejects_non_ascii() {
        // Rejecting Greek-sigma / Cyrillic / CJK keeps PoW hash
        // byte-parity between Rust and JS — see validate_email
        // docstring.
        assert!(validate_email("Σigma@example.com").is_err());
        assert!(validate_email("用户@example.com").is_err());
        assert!(validate_email("alice@münchen.de").is_err());
        // Plain ASCII addresses still accepted.
        assert!(validate_email("alice@example.com").is_ok());
        assert!(validate_email("a.b+tag@example.co.uk").is_ok());
    }

    #[test]
    fn normalize_email_strips_whitespace_and_lowercases() {
        assert_eq!(
            normalize_email("  Alice@Example.COM  "),
            "alice@example.com"
        );
        assert_eq!(normalize_email("alice@example.com"), "alice@example.com");
        // Tabs and weird whitespace too.
        assert_eq!(normalize_email("\tBOB@X.io\n"), "bob@x.io");
    }

    #[test]
    fn email_rejects_oversize_addresses() {
        // RFC 5321 caps the whole address at 254 chars.
        let local = "a".repeat(60);
        let domain = format!("{}.com", "b".repeat(220));
        let too_long = format!("{local}@{domain}");
        assert!(too_long.len() > 254);
        assert!(validate_email(&too_long).is_err());

        // Local-part > 64 chars also rejected even if total fits.
        let oversize_local = format!("{}@example.com", "a".repeat(65));
        assert!(validate_email(&oversize_local).is_err());

        // Boundary cases that should pass.
        assert!(validate_email("alice@example.com").is_ok());
        let max_local = format!("{}@example.com", "a".repeat(64));
        assert!(validate_email(&max_local).is_ok());
    }

    #[test]
    fn no_uppercase() {
        assert!(validate_password("abcdef12").is_err());
    }

    #[test]
    fn no_lowercase() {
        assert!(validate_password("ABCDEF12").is_err());
    }

    #[test]
    fn no_digit() {
        assert!(validate_password("Abcdefgh").is_err());
    }

    // ---------------------------------------------------------------
    // URL + header validation tests (moved from handlers::providers)
    // ---------------------------------------------------------------

    use std::collections::HashMap;

    /// DNS-dependent: `validate_url` resolves the host to check the IP
    /// isn't in a blocked range. Sandboxes / offline dev environments
    /// without DNS would fail this — gate behind `#[ignore]` so
    /// `make precommit` skips it; CI runs the full suite (`cargo
    /// nextest run --include-ignored` in the network-on stage).
    #[test]
    #[ignore = "needs DNS resolution (api.openai.com); CI runs it"]
    fn validate_url_accepts_public_https() {
        assert!(validate_url("https://api.openai.com/v1").is_ok());
        assert!(validate_url("https://generativelanguage.googleapis.com").is_ok());
    }

    #[test]
    fn validate_url_rejects_localhost_with_trailing_dot() {
        // `localhost.` parses as a distinct host_str from `localhost`
        // but resolves identically. The blocklist must normalise.
        assert!(validate_url("http://localhost./admin").is_err());
        assert!(validate_url("http://LOCALHOST./x").is_err());
        assert!(validate_url("http://metadata.google.internal./x").is_err());
    }

    #[test]
    fn validate_url_rejects_private_ips() {
        assert!(validate_url("http://127.0.0.1:8080").is_err());
        assert!(validate_url("http://localhost:3000").is_err());
        assert!(validate_url("http://0.0.0.0").is_err());
        assert!(validate_url("http://169.254.169.254/metadata").is_err());
        assert!(validate_url("http://[::1]:8080").is_err());
        assert!(validate_url("http://10.0.0.1").is_err());
        assert!(validate_url("http://192.168.1.1").is_err());
        assert!(validate_url("http://172.16.0.1").is_err());
        assert!(validate_url("http://100.64.1.1").is_err()); // CGNAT
    }

    #[test]
    fn validate_url_rejects_ipv4_mapped_ipv6_loopback() {
        assert!(validate_url("http://[::ffff:127.0.0.1]").is_err());
        assert!(validate_url("http://[::ffff:10.0.0.1]").is_err());
    }

    #[test]
    fn validate_url_rejects_6to4_and_ula() {
        assert!(validate_url("http://[2002::1]").is_err());
        assert!(validate_url("http://[fc00::1]").is_err());
        assert!(validate_url("http://[fd12:3456::1]").is_err());
        assert!(validate_url("http://[fe80::1]").is_err());
        assert!(validate_url("http://[ff02::1]").is_err());
    }

    #[test]
    fn validate_url_rejects_non_http() {
        assert!(validate_url("ftp://example.com").is_err());
        assert!(validate_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn validate_url_rejects_no_host() {
        assert!(validate_url("http://").is_err());
    }

    #[test]
    fn validate_aws_region_accepts_region_codes() {
        for region in [
            "us-east-1",
            "eu-central-2",
            "ap-southeast-7",
            "us-gov-west-1",
        ] {
            assert!(validate_aws_region(region).is_ok(), "{region}");
        }
    }

    #[test]
    fn validate_aws_region_rejects_anything_that_could_change_the_host() {
        for bad in [
            "",
            "us-east",
            "useast1",
            "US-EAST-1",
            "us--east-1",
            "-us-east-1",
            "us-east-1.evil.example",
            "evil.example#",
            "evil.example/x?-1",
            "https://bedrock-runtime.us-east-1.amazonaws.com",
        ] {
            assert!(validate_aws_region(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn validate_custom_headers_accepts_valid() {
        let mut headers = HashMap::new();
        headers.insert("X-Custom".to_string(), "value".to_string());
        assert!(validate_custom_headers(&headers).is_ok());
    }

    #[test]
    fn validate_custom_headers_rejects_blocked() {
        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), "Bearer xxx".to_string());
        assert!(validate_custom_headers(&headers).is_err());
    }

    #[test]
    fn validate_custom_headers_rejects_crlf_injection() {
        let mut headers = HashMap::new();
        headers.insert(
            "X-Custom".to_string(),
            "value\r\nInjected: true".to_string(),
        );
        assert!(validate_custom_headers(&headers).is_err());
    }

    #[test]
    fn validate_custom_headers_rejects_too_many() {
        let headers: HashMap<String, String> = (0..25)
            .map(|i| (format!("X-H{i}"), "v".to_string()))
            .collect();
        assert!(validate_custom_headers(&headers).is_err());
    }

    #[test]
    fn is_private_ip_detects_rfc1918() {
        assert!(is_private_ip(&"10.0.0.1".parse().unwrap()));
        assert!(is_private_ip(&"172.16.0.1".parse().unwrap()));
        assert!(is_private_ip(&"192.168.1.1".parse().unwrap()));
        assert!(!is_private_ip(&"8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn is_private_ip_detects_cgnat() {
        assert!(is_private_ip(&"100.64.0.1".parse().unwrap()));
        assert!(is_private_ip(&"100.127.255.255".parse().unwrap()));
        assert!(!is_private_ip(&"100.63.255.255".parse().unwrap()));
    }

    #[test]
    fn bare_host_takes_a_host_name_or_an_ip_address_only() {
        assert_eq!(
            bare_host("GW.Example.com").as_deref(),
            Some("gw.example.com")
        );
        assert_eq!(bare_host(" 10.0.0.5 ").as_deref(), Some("10.0.0.5"));
        assert_eq!(bare_host("gateway").as_deref(), Some("gateway"));
        assert_eq!(bare_host("::1").as_deref(), Some("[::1]"));
        assert_eq!(bare_host("[fd00::5]").as_deref(), Some("[fd00::5]"));
        for bad in [
            "",
            "   ",
            "gw.example.com:8443",
            "https://gw.example.com",
            "gw.example.com/v1",
            "user@gw.example.com",
            "gw.example.com?x=1",
            "gw example",
            "gw.example.com#top",
            "${GATEWAY_HOST}",
            "[::1]:3000",
        ] {
            assert_eq!(bare_host(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn is_link_local_ipv4() {
        assert!(is_link_local(&"169.254.1.1".parse().unwrap()));
        assert!(!is_link_local(&"169.255.1.1".parse().unwrap()));
    }
}
