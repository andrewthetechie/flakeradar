//! Which redirect URIs a client may use, and when two of them match.

// Rust guideline compliant 2026-07-21

use reqwest::Url;

/// The longest redirect URI accepted.
pub const REDIRECT_MAX: usize = 2048;

/// Whether the URL's host is the machine the browser runs on.
#[must_use]
pub fn is_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// The URL, when it may be a redirect URI at all.
///
/// Accepted are `https`, `http` on the loopback host, a private scheme with a
/// dot in it (RFC 8252) and `cursor://`. A fragment or user information is
/// refused, and so is every scheme a browser would run or read by itself.
fn parse(uri: &str) -> Option<Url> {
    if uri.len() > REDIRECT_MAX || uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let url = Url::parse(uri).ok()?;
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let allowed = match url.scheme() {
        "https" => url.host().is_some(),
        "http" => is_loopback(&url),
        "cursor" => uri.starts_with("cursor://"),
        scheme => scheme.contains('.'),
    };
    allowed.then_some(url)
}

/// Whether a client may register or ask for `uri`.
#[must_use]
pub fn is_acceptable(uri: &str) -> bool {
    parse(uri).is_some()
}

/// Whether `requested` is the `registered` URI.
///
/// They are compared exactly, except that two loopback `http` URIs may differ in
/// their port: a native client listens on whichever one is free.
#[must_use]
pub fn matches(registered: &str, requested: &str) -> bool {
    let (Some(mut left), Some(mut right)) = (parse(registered), parse(requested)) else {
        return false;
    };
    if registered == requested {
        return true;
    }
    let loopback = |url: &Url| url.scheme() == "http" && is_loopback(url);
    loopback(&left)
        && loopback(&right)
        && {
            let _ = (left.set_port(None), right.set_port(None));
            true
        }
        && left == right
}

/// What the approval page shows as the place the answer goes to.
#[must_use]
pub fn display_host(uri: &str) -> String {
    let Some(url) = parse(uri) else {
        return String::new();
    };
    let host = url.host_str().unwrap_or_default();
    match url.scheme() {
        "https" | "http" => host.to_owned(),
        scheme => format!("{scheme}://{host}"),
    }
}
