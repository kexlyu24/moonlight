use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;
use url::Url;

/// Permitted scheme patterns in Chrome match patterns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SchemePattern {
    /// Scheme "*" matches both "http" and "https".
    All,
    /// Specific scheme: "http", "https", "file", "ftp", or "urn".
    Specific(String),
}

/// Host matching patterns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostPattern {
    /// Host "*" matches any host.
    All,
    /// Exact domain, e.g. "example.com".
    Domain(String),
    /// Subdomain wildcard, e.g. "*.example.com" (matches domain and any subdomain).
    Subdomains(String),
}

impl HostPattern {
    /// Returns the base domain string without leading wildcard, if applicable.
    pub fn domain(&self) -> Option<&str> {
        match self {
            Self::All => None,
            Self::Domain(d) => Some(d.as_str()),
            Self::Subdomains(d) => Some(d.strip_prefix("*.").unwrap_or(d.as_str())),
        }
    }
}

/// Errors occurring while parsing a Chrome match pattern.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MatchPatternError {
    #[error("pattern is empty")]
    Empty,
    #[error("missing '://' scheme separator in '{0}'")]
    MissingSchemeSeparator(String),
    #[error(
        "invalid scheme '{0}': allowed schemes are '*', 'http', 'https', 'file', 'ftp', 'urn'"
    )]
    InvalidScheme(String),
    #[error("empty host in pattern '{0}'")]
    EmptyHost(String),
    #[error(
        "invalid host '{0}': wildcard can only be '*' or start with '*.' and ports are not allowed"
    )]
    InvalidHost(String),
    #[error("invalid path '{0}': path must start with '/'")]
    InvalidPath(String),
    #[error("malformed pattern: {0}")]
    Malformed(String),
}

/// Parsed Chrome Extension match pattern (e.g. `<all_urls>`, `*://*.example.com/*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchPattern {
    pub is_all_urls: bool,
    pub scheme: SchemePattern,
    pub host: HostPattern,
    pub path: String,
}

impl MatchPattern {
    /// Parse a Chrome match pattern string.
    pub fn parse(pattern: &str) -> Result<Self, MatchPatternError> {
        if pattern.is_empty() {
            return Err(MatchPatternError::Empty);
        }

        if pattern == "<all_urls>" {
            return Ok(Self {
                is_all_urls: true,
                scheme: SchemePattern::All,
                host: HostPattern::All,
                path: "/*".to_string(),
            });
        }

        let Some((scheme_part, rest)) = pattern.split_once("://") else {
            return Err(MatchPatternError::MissingSchemeSeparator(
                pattern.to_string(),
            ));
        };

        let scheme = match scheme_part {
            "*" => SchemePattern::All,
            "http" | "https" | "file" | "ftp" | "urn" => {
                SchemePattern::Specific(scheme_part.to_ascii_lowercase())
            }
            _ => return Err(MatchPatternError::InvalidScheme(scheme_part.to_string())),
        };

        let Some(slash_idx) = rest.find('/') else {
            return Err(MatchPatternError::InvalidPath(rest.to_string()));
        };

        let host_part = &rest[..slash_idx];
        let path_part = &rest[slash_idx..];

        let host = if scheme_part == "file" {
            if host_part.is_empty() {
                HostPattern::Domain(String::new())
            } else if host_part == "*" {
                HostPattern::All
            } else if host_part.contains('*') || host_part.contains(':') {
                return Err(MatchPatternError::InvalidHost(host_part.to_string()));
            } else {
                HostPattern::Domain(host_part.to_ascii_lowercase())
            }
        } else {
            if host_part.is_empty() {
                return Err(MatchPatternError::EmptyHost(pattern.to_string()));
            }
            if host_part.contains(':') {
                return Err(MatchPatternError::InvalidHost(host_part.to_string()));
            }
            if host_part == "*" {
                HostPattern::All
            } else if let Some(domain) = host_part.strip_prefix("*.") {
                if domain.is_empty()
                    || domain.contains('*')
                    || domain.starts_with('.')
                    || domain.ends_with('.')
                    || domain.contains("..")
                {
                    return Err(MatchPatternError::InvalidHost(host_part.to_string()));
                }
                HostPattern::Subdomains(host_part.to_ascii_lowercase())
            } else {
                if host_part.contains('*')
                    || host_part.starts_with('.')
                    || host_part.ends_with('.')
                    || host_part.contains("..")
                {
                    return Err(MatchPatternError::InvalidHost(host_part.to_string()));
                }
                HostPattern::Domain(host_part.to_ascii_lowercase())
            }
        };

        Ok(Self {
            is_all_urls: false,
            scheme,
            host,
            path: path_part.to_string(),
        })
    }

    /// Check if a parsed URL matches this pattern.
    pub fn matches_url(&self, url: &Url) -> bool {
        if self.is_all_urls {
            return matches!(url.scheme(), "http" | "https" | "file" | "ftp" | "urn");
        }

        match &self.scheme {
            SchemePattern::All => {
                if url.scheme() != "http" && url.scheme() != "https" {
                    return false;
                }
            }
            SchemePattern::Specific(s) => {
                if !url.scheme().eq_ignore_ascii_case(s) {
                    return false;
                }
            }
        }

        if url.scheme() == "file" || url.scheme() == "urn" {
            match &self.host {
                HostPattern::All => {}
                HostPattern::Domain(d) => {
                    if !d.is_empty() {
                        if let Some(host) = url.host_str() {
                            if !host.eq_ignore_ascii_case(d) {
                                return false;
                            }
                        } else {
                            return false;
                        }
                    }
                }
                HostPattern::Subdomains(_) => return false,
            }
        } else {
            let Some(url_host) = url.host_str() else {
                return false;
            };

            match &self.host {
                HostPattern::All => {}
                HostPattern::Domain(domain) => {
                    if !url_host.eq_ignore_ascii_case(domain) {
                        return false;
                    }
                }
                HostPattern::Subdomains(domain_pat) => {
                    let domain = domain_pat.strip_prefix("*.").unwrap_or(domain_pat);
                    let lower_host = url_host.to_ascii_lowercase();
                    let lower_domain = domain.to_ascii_lowercase();
                    let is_exact = lower_host == lower_domain;
                    let is_subdomain = lower_host.ends_with(&format!(".{lower_domain}"));
                    if !is_exact && !is_subdomain {
                        return false;
                    }
                }
            }
        }

        if self.path == "/*" {
            return true;
        }

        if wildcard_match(&self.path, url.path()) {
            return true;
        }

        if let Some(query) = url.query() {
            let full = format!("{}?{}", url.path(), query);
            if wildcard_match(&self.path, &full) {
                return true;
            }
        }

        false
    }
}

/// Matches a string against a wildcard pattern containing `*`.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p_bytes = pattern.as_bytes();
    let t_bytes = text.as_bytes();
    let mut p_idx = 0;
    let mut t_idx = 0;
    let mut star_idx = None;
    let mut match_idx = 0;

    while t_idx < t_bytes.len() {
        if p_idx < p_bytes.len() && p_bytes[p_idx] == t_bytes[t_idx] {
            p_idx += 1;
            t_idx += 1;
        } else if p_idx < p_bytes.len() && p_bytes[p_idx] == b'*' {
            star_idx = Some(p_idx);
            p_idx += 1;
            match_idx = t_idx;
        } else if let Some(star) = star_idx {
            p_idx = star + 1;
            match_idx += 1;
            t_idx = match_idx;
        } else {
            return false;
        }
    }

    while p_idx < p_bytes.len() && p_bytes[p_idx] == b'*' {
        p_idx += 1;
    }

    p_idx == p_bytes.len()
}

impl FromStr for MatchPattern {
    type Err = MatchPatternError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for MatchPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_all_urls {
            return write!(f, "<all_urls>");
        }
        let scheme = match &self.scheme {
            SchemePattern::All => "*",
            SchemePattern::Specific(s) => s.as_str(),
        };
        let host = match &self.host {
            HostPattern::All => "*",
            HostPattern::Domain(d) => d.as_str(),
            HostPattern::Subdomains(d) => d.as_str(),
        };
        write!(f, "{scheme}://{host}{}", self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_all_urls() {
        let pattern = MatchPattern::parse("<all_urls>").expect("should parse <all_urls>");
        assert!(pattern.is_all_urls);
        assert_eq!(pattern.scheme, SchemePattern::All);
        assert_eq!(pattern.host, HostPattern::All);
        assert_eq!(pattern.path, "/*");
        assert_eq!(pattern.to_string(), "<all_urls>");
    }

    #[test]
    fn test_all_urls_matching() {
        let pattern = MatchPattern::parse("<all_urls>").expect("should parse <all_urls>");
        assert!(pattern.matches_url(&Url::parse("http://example.com/test").unwrap()));
        assert!(pattern.matches_url(&Url::parse("https://sub.domain.org/path?q=1").unwrap()));
        assert!(pattern.matches_url(&Url::parse("file:///path/to/file.txt").unwrap()));
        assert!(pattern.matches_url(&Url::parse("ftp://ftp.example.com/files").unwrap()));
        assert!(pattern.matches_url(&Url::parse("urn:isbn:0451450523").unwrap()));

        // Disallowed schemes
        assert!(!pattern.matches_url(&Url::parse("javascript:alert(1)").unwrap()));
        assert!(!pattern.matches_url(&Url::parse("data:text/html,hello").unwrap()));
        assert!(!pattern.matches_url(&Url::parse("chrome-extension://abcdef/popup.html").unwrap()));
        assert!(!pattern.matches_url(&Url::parse("about:blank").unwrap()));
    }

    #[test]
    fn test_parse_valid_patterns() {
        let p1 = MatchPattern::parse("*://*.example.com/*").expect("valid pattern");
        assert_eq!(p1.scheme, SchemePattern::All);
        assert_eq!(
            p1.host,
            HostPattern::Subdomains("*.example.com".to_string())
        );
        assert_eq!(p1.path, "/*");
        assert_eq!(p1.to_string(), "*://*.example.com/*");

        let p2 = MatchPattern::parse("https://example.com/foo/bar").expect("valid pattern");
        assert_eq!(p2.scheme, SchemePattern::Specific("https".to_string()));
        assert_eq!(p2.host, HostPattern::Domain("example.com".to_string()));
        assert_eq!(p2.path, "/foo/bar");
        assert_eq!(p2.to_string(), "https://example.com/foo/bar");

        let p3 = MatchPattern::parse("file:///*").expect("valid file pattern");
        assert_eq!(p3.scheme, SchemePattern::Specific("file".to_string()));
        assert_eq!(p3.host, HostPattern::Domain("".to_string()));
        assert_eq!(p3.path, "/*");
        assert_eq!(p3.to_string(), "file:///*");
    }

    #[test]
    fn test_subdomain_wildcard_matching() {
        let pattern = MatchPattern::parse("*://*.example.com/*").expect("valid pattern");
        // Matches domain and subdomains
        assert!(pattern.matches_url(&Url::parse("https://example.com/foo").unwrap()));
        assert!(pattern.matches_url(&Url::parse("http://sub.example.com/").unwrap()));
        assert!(pattern.matches_url(&Url::parse("https://deep.sub.example.com/bar").unwrap()));

        // Does NOT match unrelated domains
        assert!(!pattern.matches_url(&Url::parse("https://notexample.com/").unwrap()));
        assert!(!pattern.matches_url(&Url::parse("https://example.com.attacker.com/").unwrap()));
        assert!(!pattern.matches_url(&Url::parse("http://myexample.com/").unwrap()));
    }

    #[test]
    fn test_exact_domain_matching() {
        let pattern = MatchPattern::parse("https://example.com/*").expect("valid pattern");
        assert!(pattern.matches_url(&Url::parse("https://example.com/").unwrap()));
        assert!(pattern.matches_url(&Url::parse("https://example.com/about").unwrap()));

        // Does not match subdomains
        assert!(!pattern.matches_url(&Url::parse("https://sub.example.com/").unwrap()));
        assert!(!pattern.matches_url(&Url::parse("https://notexample.com/").unwrap()));
    }

    #[test]
    fn test_scheme_matching() {
        let wildcard_scheme = MatchPattern::parse("*://example.com/*").expect("valid");
        assert!(wildcard_scheme.matches_url(&Url::parse("http://example.com/").unwrap()));
        assert!(wildcard_scheme.matches_url(&Url::parse("https://example.com/").unwrap()));
        assert!(!wildcard_scheme.matches_url(&Url::parse("ftp://example.com/").unwrap()));
        assert!(!wildcard_scheme.matches_url(&Url::parse("file:///example.com/").unwrap()));

        let https_only = MatchPattern::parse("https://example.com/*").expect("valid");
        assert!(https_only.matches_url(&Url::parse("https://example.com/").unwrap()));
        assert!(!https_only.matches_url(&Url::parse("http://example.com/").unwrap()));

        let file_pattern = MatchPattern::parse("file:///*").expect("valid");
        assert!(file_pattern.matches_url(&Url::parse("file:///etc/hosts").unwrap()));
        assert!(!file_pattern.matches_url(&Url::parse("http://example.com/").unwrap()));

        let ftp_pattern = MatchPattern::parse("ftp://ftp.example.com/*").expect("valid");
        assert!(ftp_pattern.matches_url(&Url::parse("ftp://ftp.example.com/pub/file").unwrap()));
        assert!(!ftp_pattern.matches_url(&Url::parse("http://ftp.example.com/pub/file").unwrap()));
    }

    #[test]
    fn test_path_matching() {
        let p_prefix = MatchPattern::parse("*://example.com/foo/*").expect("valid");
        assert!(p_prefix.matches_url(&Url::parse("http://example.com/foo/").unwrap()));
        assert!(p_prefix.matches_url(&Url::parse("http://example.com/foo/bar").unwrap()));
        assert!(p_prefix.matches_url(&Url::parse("http://example.com/foo/bar/baz").unwrap()));
        assert!(!p_prefix.matches_url(&Url::parse("http://example.com/foobar").unwrap()));

        let p_exact = MatchPattern::parse("*://example.com/foo/bar").expect("valid");
        assert!(p_exact.matches_url(&Url::parse("http://example.com/foo/bar").unwrap()));
        assert!(!p_exact.matches_url(&Url::parse("http://example.com/foo/bar/").unwrap()));
        assert!(!p_exact.matches_url(&Url::parse("http://example.com/foo/bar/baz").unwrap()));

        let p_wildcard = MatchPattern::parse("*://example.com/*.html").expect("valid");
        assert!(p_wildcard.matches_url(&Url::parse("http://example.com/index.html").unwrap()));
        assert!(p_wildcard.matches_url(&Url::parse("http://example.com/path/doc.html").unwrap()));
        assert!(!p_wildcard.matches_url(&Url::parse("http://example.com/index.htm").unwrap()));

        let p_query = MatchPattern::parse("*://example.com/search?*").expect("valid");
        assert!(p_query.matches_url(&Url::parse("http://example.com/search?q=rust").unwrap()));
    }

    #[test]
    fn test_invalid_patterns() {
        assert_eq!(MatchPattern::parse(""), Err(MatchPatternError::Empty));
        assert!(matches!(
            MatchPattern::parse("http:/example.com/*"),
            Err(MatchPatternError::MissingSchemeSeparator(_))
        ));
        assert!(matches!(
            MatchPattern::parse("chrome://settings/*"),
            Err(MatchPatternError::InvalidScheme(_))
        ));
        assert!(matches!(
            MatchPattern::parse("http://*.example.*/*"),
            Err(MatchPatternError::InvalidHost(_))
        ));
        assert!(matches!(
            MatchPattern::parse("http://foo*bar.com/*"),
            Err(MatchPatternError::InvalidHost(_))
        ));
        assert!(matches!(
            MatchPattern::parse("http://example.com:8080/*"),
            Err(MatchPatternError::InvalidHost(_))
        ));
        assert!(matches!(
            MatchPattern::parse("http:///*"),
            Err(MatchPatternError::EmptyHost(_))
        ));
        assert!(matches!(
            MatchPattern::parse("http://example.com"),
            Err(MatchPatternError::InvalidPath(_))
        ));
    }

    #[test]
    fn test_from_str() {
        let pattern: MatchPattern = "*://*.example.com/*".parse().expect("should parse");
        assert_eq!(pattern.scheme, SchemePattern::All);
        assert_eq!(pattern.host.domain(), Some("example.com"));
    }
}
