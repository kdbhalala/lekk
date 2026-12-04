//! Browser pane input. The webview itself lives in the app; this module stays GUI-free.

use url::Url;

/// Turn typed text into a URL to load: add `https://` when no scheme is given.
/// Only http, https and file are allowed. Spaces and other unsafe characters are
/// percent-encoded and a non-ASCII host becomes punycode, so wry always gets valid ASCII.
pub fn normalize_url(input: &str) -> Result<String, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("Enter a URL".into());
    }
    let candidate = if has_scheme(s) {
        s.to_string()
    } else {
        format!("https://{s}")
    };
    let url = Url::parse(&candidate).map_err(|e| format!("Invalid URL: {e}"))?;
    match url.scheme() {
        "http" | "https" | "file" => Ok(url.into()),
        other => Err(format!("Scheme {other} is not allowed")),
    }
}

/// `scheme:` at the start, unless a port follows (`localhost:8000` has no scheme).
fn has_scheme(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        && !rest.starts_with(|c: char| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::normalize_url;

    fn ok(input: &str) -> String {
        normalize_url(input).unwrap()
    }

    #[test]
    fn adds_https_and_encodes() {
        assert_eq!(ok(" example.com "), "https://example.com/");
        assert_eq!(ok("example.com/a b"), "https://example.com/a%20b");
        assert_eq!(ok("münchen.de"), "https://xn--mnchen-3ya.de/");
        assert_eq!(
            ok("localhost:8000/?q=ä#x"),
            "https://localhost:8000/?q=%C3%A4#x"
        );
        assert_eq!(ok("http://localhost:1"), "http://localhost:1/");
        assert_eq!(ok("HTTPS://x.y"), "https://x.y/");
        assert_eq!(ok("file:///tmp/a b.html"), "file:///tmp/a%20b.html");
        // A no-break space (option+space) in a path is encoded, not passed raw.
        assert_eq!(ok("x.com/a\u{a0}b"), "https://x.com/a%C2%A0b");
    }

    #[test]
    fn refuses_other_schemes_and_junk() {
        assert!(normalize_url("javascript:alert(1)").is_err());
        assert!(normalize_url("ftp://x").is_err());
        assert!(normalize_url("data:text/html,hi").is_err());
        assert!(normalize_url("  ").is_err());
        assert!(normalize_url("http://exa mple.com").is_err());
    }
}
