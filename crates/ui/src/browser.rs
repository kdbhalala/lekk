//! Browser pane input. The webview itself lives in the app; this module stays GUI-free.

/// Turn typed text into a URL to load: add `https://` when no scheme is given.
/// Only http, https and file are allowed.
pub fn normalize_url(input: &str) -> Result<String, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("Enter a URL".into());
    }
    // wry panics when macOS rejects the URL, so pass only RFC 3986 characters.
    // ponytail: no IDN or space escaping; type punycode or %20.
    if let Some(c) = s
        .chars()
        .find(|&c| !(c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c)))
    {
        return Err(format!("URL has an invalid character {c:?}"));
    }
    // A scheme is letters/digits/+-. before "://"; "localhost:8000" has none.
    let scheme = s.split_once("://").map(|(a, _)| a).filter(|a| {
        a.starts_with(|c: char| c.is_ascii_alphabetic())
            && a.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    });
    match scheme.map(str::to_ascii_lowercase).as_deref() {
        None => Ok(format!("https://{s}")),
        Some("http" | "https" | "file") => Ok(s.to_string()),
        Some(other) => Err(format!("Scheme {other} is not allowed")),
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_url;

    #[test]
    fn adds_https_and_filters_schemes() {
        assert_eq!(
            normalize_url(" example.com ").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            normalize_url("localhost:8000/a").unwrap(),
            "https://localhost:8000/a"
        );
        assert_eq!(
            normalize_url("http://localhost:1").unwrap(),
            "http://localhost:1"
        );
        assert_eq!(normalize_url("HTTPS://x.y").unwrap(), "HTTPS://x.y");
        assert_eq!(
            normalize_url("file:///tmp/a.html").unwrap(),
            "file:///tmp/a.html"
        );
        assert!(normalize_url("javascript://alert(1)").is_err());
        assert!(normalize_url("ftp://x").is_err());
        assert!(normalize_url("  ").is_err());
        assert!(normalize_url("http://local\u{200b}host").is_err());
        assert!(normalize_url("a b.com").is_err());
        assert!(normalize_url("x.com/<script>").is_err());
    }
}
