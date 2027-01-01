//! URL validation, redirect URI resolution, and DNS-level public-IP SSRF protection.

use cel_plugin_api::{BotError, BotResult};
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use ureq::Error as UreqError;
use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

pub type IpAllowFn = fn(IpAddr) -> bool;

#[derive(Debug, Clone, Copy)]
pub struct GuardedResolver {
    pub allow_ip: IpAllowFn,
}

impl Resolver for GuardedResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, UreqError> {
        let resolved = DefaultResolver::default().resolve(uri, config, timeout)?;
        let mut filtered = self.empty();
        for &addr in &resolved {
            if (self.allow_ip)(addr.ip()) {
                filtered.push(addr);
            }
        }
        if filtered.is_empty() {
            return Err(UreqError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "alamat lokal atau jaringan pribadi tidak boleh dibuka",
            )));
        }
        Ok(filtered)
    }
}

pub fn trim_wrapping_url(raw: &str) -> &str {
    raw.trim()
        .trim_matches(|c: char| matches!(c, '<' | '>' | '"' | '\'' | ',' | ')' | ']'))
}

fn has_blocked_hostname(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".home.arpa")
}

fn looks_like_non_http_scheme(raw: &str) -> bool {
    let head = raw.split('/').next().unwrap_or("");
    if let Some((before, after)) = head.split_once(':') {
        // Allow `host:port` where port is purely numeric; reject `javascript:1`, `data:...`, `file:...`.
        return !before.is_empty() && !after.chars().all(|c| c.is_ascii_digit());
    }
    false
}

/// Validates and normalizes a user-supplied URL into an `http://` or `https://` `Uri`.
pub fn validate_url(raw: &str, allow_ip: IpAllowFn) -> BotResult<Uri> {
    let cleaned = trim_wrapping_url(raw);
    if cleaned.is_empty() {
        return Err(BotError::Download("URL tidak boleh kosong".to_owned()));
    }
    if cleaned
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(BotError::Download(
            "URL mengandung spasi atau karakter kontrol yang tidak valid".to_owned(),
        ));
    }

    let normalized = if let Some((scheme, rest)) = cleaned.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(BotError::Download(
                "hanya URL _http://_ dan _https://_ yang diizinkan".to_owned(),
            ));
        }
        if rest.is_empty() {
            return Err(BotError::Download("URL tidak lengkap".to_owned()));
        }
        cleaned.to_owned()
    } else if looks_like_non_http_scheme(cleaned) {
        return Err(BotError::Download(
            "skema URL tidak diizinkan (hanya _http://_ / _https://_)".to_owned(),
        ));
    } else {
        format!("https://{cleaned}")
    };

    let uri: Uri = normalized
        .parse()
        .map_err(|_| BotError::Download("format URL tidak valid".to_owned()))?;

    let scheme = uri
        .scheme_str()
        .ok_or_else(|| BotError::Download("skema URL tidak ditemukan".to_owned()))?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(BotError::Download(
            "hanya URL _http://_ dan _https://_ yang diizinkan".to_owned(),
        ));
    }

    let authority = uri
        .authority()
        .ok_or_else(|| BotError::Download("host URL tidak ditemukan".to_owned()))?;
    if authority.as_str().contains('@') {
        return Err(BotError::Download(
            "URL tidak boleh mengandung kredensial user@host".to_owned(),
        ));
    }

    let host = authority.host();
    if host.is_empty() {
        return Err(BotError::Download("host URL kosong".to_owned()));
    }
    let bare_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);

    if let Ok(ip) = bare_host.parse::<IpAddr>() {
        if !allow_ip(ip) {
            return Err(BotError::Download(
                "alamat lokal atau jaringan pribadi tidak boleh dibuka".to_owned(),
            ));
        }
    } else {
        let blocks_loopback = !allow_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
        if blocks_loopback && has_blocked_hostname(bare_host) {
            return Err(BotError::Download(
                "host lokal atau jaringan internal tidak boleh dibuka".to_owned(),
            ));
        }
        if blocks_loopback && !bare_host.contains('.') {
            return Err(BotError::Download(
                "domain URL tidak valid (contoh: _https://example.com/file.png_)".to_owned(),
            ));
        }
    }

    Ok(uri)
}

/// Validates `--referer` header input (must be a clean `http://` or `https://` URL).
pub fn validate_referer(raw: &str) -> BotResult<String> {
    let cleaned = trim_wrapping_url(raw);
    if cleaned.is_empty() {
        return Err(BotError::Download("nilai _--referer_ tidak boleh kosong".to_owned()));
    }
    let uri = validate_url(cleaned, |_| true)?;
    let out = uri.to_string();
    ureq::http::HeaderValue::from_str(&out)
        .map_err(|_| BotError::Download("header _--referer_ tidak valid".to_owned()))?;
    Ok(out)
}

fn normalize_dot_segments(path: &str) -> String {
    let trailing_slash = path.ends_with('/') && path.len() > 1;
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    let mut out = format!("/{}", stack.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// Resolves a `Location` redirect target or embedded media reference against `base`,
/// then runs `validate_url` on the resolved URL.
pub fn resolve_redirect_uri(base: &Uri, location: &str, allow_ip: IpAllowFn) -> BotResult<Uri> {
    let loc = location.trim();
    if loc.is_empty() || loc.chars().any(char::is_control) {
        return Err(BotError::Download("header redirect Location tidak valid".to_owned()));
    }

    // Drop any URL fragment before resolution.
    let loc = loc.split('#').next().unwrap_or(loc);

    let scheme = base.scheme_str().unwrap_or("https");
    let authority = base
        .authority()
        .map(|a| a.as_str())
        .ok_or_else(|| BotError::Download("base URI tanpa authority".to_owned()))?;

    let candidate = if let Some((sc, _)) = loc.split_once("://") {
        if !sc.eq_ignore_ascii_case("http") && !sc.eq_ignore_ascii_case("https") {
            return Err(BotError::Download(
                "redirect ke skema non-HTTP(S) ditolak".to_owned(),
            ));
        }
        loc.to_owned()
    } else if looks_like_non_http_scheme(loc) {
        return Err(BotError::Download(
            "redirect ke skema non-HTTP(S) ditolak".to_owned(),
        ));
    } else if let Some(rest) = loc.strip_prefix("//") {
        format!("{scheme}://{rest}")
    } else if loc.starts_with('/') {
        format!("{scheme}://{authority}{loc}")
    } else if loc.starts_with('?') {
        format!("{scheme}://{authority}{}{loc}", base.path())
    } else {
        let (rel_path, rel_query) = match loc.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (loc, None),
        };
        let base_path = base.path();
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        let joined = normalize_dot_segments(&format!("{dir}{rel_path}"));
        match rel_query {
            Some(q) => format!("{scheme}://{authority}{joined}?{q}"),
            None => format!("{scheme}://{authority}{joined}"),
        }
    };

    validate_url(&candidate, allow_ip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssweb::guard::is_public;

    #[test]
    fn accepts_valid_public_urls_and_normalizes_bare_domains() {
        let u1 = validate_url("<https://cdn.example.com/a/b.png?x=1>", is_public).unwrap();
        assert_eq!(u1.to_string(), "https://cdn.example.com/a/b.png?x=1");

        let u2 = validate_url("example.com/video.mp4", is_public).unwrap();
        assert_eq!(u2.to_string(), "https://example.com/video.mp4");

        let u3 = validate_url("http://1.1.1.1:8080/media.bin", is_public).unwrap();
        assert_eq!(u3.to_string(), "http://1.1.1.1:8080/media.bin");
    }

    #[test]
    fn blocks_ssrf_schemes_userinfo_and_private_ips() {
        for bad in [
            "",
            "file:///etc/passwd",
            "ftp://example.com/a.zip",
            "javascript:alert(1)",
            "data:text/html,hi",
            "http://user:pass@example.com/a.png",
            "http://127.0.0.1/secret",
            "http://[::1]/secret",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/file",
            "http://192.168.1.1/file",
            "http://localhost:3000/a.mp4",
            "http://api.internal/data",
            "bukanurl",
        ] {
            assert!(validate_url(bad, is_public).is_err(), "harus ditolak: {bad}");
        }
    }

    #[test]
    fn resolves_relative_protocol_relative_and_rejects_ssrf_redirects() {
        let base: Uri = "https://cdn.example.com/dir/sub/page.html?v=1"
            .parse()
            .unwrap();
        assert_eq!(
            resolve_redirect_uri(&base, "../video.mp4?token=abc#frag", is_public)
                .unwrap()
                .to_string(),
            "https://cdn.example.com/dir/video.mp4?token=abc"
        );
        assert_eq!(
            resolve_redirect_uri(&base, "/root.png", is_public)
                .unwrap()
                .to_string(),
            "https://cdn.example.com/root.png"
        );
        assert_eq!(
            resolve_redirect_uri(&base, "//media.example.org/x.mp3", is_public)
                .unwrap()
                .to_string(),
            "https://media.example.org/x.mp3"
        );
        assert_eq!(
            resolve_redirect_uri(&base, "?dl=1", is_public)
                .unwrap()
                .to_string(),
            "https://cdn.example.com/dir/sub/page.html?dl=1"
        );
        assert!(resolve_redirect_uri(&base, "http://127.0.0.1/admin", is_public).is_err());
        assert!(resolve_redirect_uri(&base, "file:///etc/passwd", is_public).is_err());
    }

    #[test]
    fn guarded_resolver_blocks_loopback_ips() {
        let resolver = GuardedResolver { allow_ip: is_public };
        let cfg = Config::default();
        let timeout = NextTimeout {
            after: ureq::unversioned::transport::time::Duration::NotHappening,
            reason: ureq::Timeout::Global,
            ..Default::default()
        };
        let uri: Uri = "http://127.0.0.1:8080/test".parse().unwrap();
        assert!(resolver.resolve(&uri, &cfg, timeout).is_err());
        let allow_resolver = GuardedResolver { allow_ip: |_| true };
        assert!(allow_resolver.resolve(&uri, &cfg, timeout).is_ok());
    }
}
