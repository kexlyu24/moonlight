use crate::match_pattern::{MatchPattern, MatchPatternError};
use crate::ManifestV3;
use std::collections::{HashMap, HashSet};
use thiserror::Error;
use url::Url;

/// User-controlled site access mode for an extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteAccessMode {
    /// Extension can run on all requested sites in its manifest.
    OnAllSites,
    /// Extension cannot run on any site until the user clicks it (grants activeTab).
    OnClick,
    /// Extension can only run on explicitly permitted domains.
    OnSpecificSites(Vec<String>),
}

/// Errors returned when an extension tries to access an API or host without permission.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PermissionDenied {
    #[error("extension does not have permission '{0}'")]
    ApiNotGranted(String),
    #[error("extension does not have host permission for URL: {0}")]
    HostNotGranted(String),
    #[error("user site access restrictions prevent access to origin: {0}")]
    SiteAccessRestricted(String),
}

/// Manages and enforces permissions and site access restrictions for an extension.
#[derive(Debug, Clone)]
pub struct PermissionGate {
    api_permissions: HashSet<String>,
    host_permissions: Vec<MatchPattern>,
    optional_permissions: HashSet<String>,
    optional_hosts: Vec<MatchPattern>,
    granted_optional_apis: HashSet<String>,
    granted_optional_hosts: Vec<MatchPattern>,
    site_access_mode: SiteAccessMode,
    active_tab_grants: HashMap<u64, String>, // tab_id -> origin
}

impl Default for PermissionGate {
    fn default() -> Self {
        Self {
            api_permissions: HashSet::new(),
            host_permissions: Vec::new(),
            optional_permissions: HashSet::new(),
            optional_hosts: Vec::new(),
            granted_optional_apis: HashSet::new(),
            granted_optional_hosts: Vec::new(),
            site_access_mode: SiteAccessMode::OnAllSites,
            active_tab_grants: HashMap::new(),
        }
    }
}

impl PermissionGate {
    /// Creates a new empty `PermissionGate`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a `PermissionGate` from a parsed `ManifestV3`.
    pub fn from_manifest(manifest: &ManifestV3) -> Result<Self, MatchPatternError> {
        let mut api_permissions = HashSet::new();
        let mut host_permissions = Vec::new();
        let mut optional_permissions = HashSet::new();
        let mut optional_hosts = Vec::new();

        for perm in &manifest.permissions {
            if is_match_pattern_str(perm) {
                let pattern = MatchPattern::parse(perm)?;
                if !host_permissions.contains(&pattern) {
                    host_permissions.push(pattern);
                }
            } else {
                api_permissions.insert(perm.clone());
            }
        }

        for host_str in &manifest.host_permissions {
            let pattern = MatchPattern::parse(host_str)?;
            if !host_permissions.contains(&pattern) {
                host_permissions.push(pattern);
            }
        }

        for opt in &manifest.optional_permissions {
            if is_match_pattern_str(opt) {
                let pattern = MatchPattern::parse(opt)?;
                if !optional_hosts.contains(&pattern) {
                    optional_hosts.push(pattern);
                }
            } else {
                optional_permissions.insert(opt.clone());
            }
        }

        Ok(Self {
            api_permissions,
            host_permissions,
            optional_permissions,
            optional_hosts,
            granted_optional_apis: HashSet::new(),
            granted_optional_hosts: Vec::new(),
            site_access_mode: SiteAccessMode::OnAllSites,
            active_tab_grants: HashMap::new(),
        })
    }

    /// Checks if the extension has permission to use the given API.
    pub fn check_api(&self, api: &str) -> Result<(), PermissionDenied> {
        if self.api_permissions.contains(api) || self.granted_optional_apis.contains(api) {
            Ok(())
        } else {
            Err(PermissionDenied::ApiNotGranted(api.to_string()))
        }
    }

    /// Returns `true` if the extension has permission to use the given API.
    pub fn has_api(&self, api: &str) -> bool {
        self.check_api(api).is_ok()
    }

    /// Checks if the extension has permission to access the given URL under the current site access mode and active tab grants.
    pub fn check_host(
        &self,
        url: &Url,
        active_tab_id: Option<u64>,
    ) -> Result<(), PermissionDenied> {
        // 1. Check activeTab grant if tab_id is provided and extension has activeTab permission
        if let Some(tab_id) = active_tab_id {
            let has_active_tab_perm = self.api_permissions.contains("activeTab")
                || self.granted_optional_apis.contains("activeTab");
            if has_active_tab_perm {
                if let Some(granted_origin) = self.active_tab_grants.get(&tab_id) {
                    if origin_matches(granted_origin, url) {
                        return Ok(());
                    }
                }
            }
        }

        // 2. Check site access mode restrictions
        match &self.site_access_mode {
            SiteAccessMode::OnClick => {
                return Err(PermissionDenied::SiteAccessRestricted(url.to_string()));
            }
            SiteAccessMode::OnSpecificSites(allowed_domains) => {
                let Some(url_host) = url.host_str() else {
                    return Err(PermissionDenied::SiteAccessRestricted(url.to_string()));
                };
                let matched = allowed_domains.iter().any(|d| domain_matches(d, url_host));
                if !matched {
                    return Err(PermissionDenied::SiteAccessRestricted(url.to_string()));
                }
            }
            SiteAccessMode::OnAllSites => {}
        }

        // 3. Check declared host permissions
        let host_granted = self.host_permissions.iter().any(|p| p.matches_url(url))
            || self
                .granted_optional_hosts
                .iter()
                .any(|p| p.matches_url(url));

        if host_granted {
            Ok(())
        } else {
            Err(PermissionDenied::HostNotGranted(url.to_string()))
        }
    }

    /// Returns `true` if the extension has host permission for the given URL.
    pub fn has_host(&self, url: &Url, active_tab_id: Option<u64>) -> bool {
        self.check_host(url, active_tab_id).is_ok()
    }

    /// Set the site access mode (e.g. OnAllSites, OnClick, OnSpecificSites).
    pub fn set_site_access_mode(&mut self, mode: SiteAccessMode) {
        self.site_access_mode = mode;
    }

    /// Get current site access mode.
    pub fn site_access_mode(&self) -> &SiteAccessMode {
        &self.site_access_mode
    }

    /// Grant an optional API permission declared in manifest `optional_permissions`.
    pub fn grant_optional_api(&mut self, api: &str) -> bool {
        if self.optional_permissions.contains(api) {
            self.granted_optional_apis.insert(api.to_string());
            true
        } else {
            false
        }
    }

    /// Revoke a previously granted optional API permission.
    pub fn revoke_optional_api(&mut self, api: &str) -> bool {
        self.granted_optional_apis.remove(api)
    }

    /// Grant an optional host match pattern declared in manifest `optional_permissions`.
    pub fn grant_optional_host(&mut self, pattern: MatchPattern) -> bool {
        if self.optional_hosts.contains(&pattern) {
            if !self.granted_optional_hosts.contains(&pattern) {
                self.granted_optional_hosts.push(pattern);
            }
            true
        } else {
            false
        }
    }

    /// Revoke a previously granted optional host pattern.
    pub fn revoke_optional_host(&mut self, pattern: &MatchPattern) -> bool {
        if let Some(pos) = self
            .granted_optional_hosts
            .iter()
            .position(|p| p == pattern)
        {
            self.granted_optional_hosts.remove(pos);
            true
        } else {
            false
        }
    }

    /// Temporarily grant host permission on active tab's origin for activeTab permission.
    ///
    /// Ignores empty or opaque `"null"` origins to prevent cross-origin opaque grants.
    pub fn grant_active_tab(&mut self, tab_id: u64, origin: String) {
        let trimmed = origin.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
            return;
        }
        self.active_tab_grants.insert(tab_id, trimmed.to_string());
    }

    /// Clear temporary activeTab grant when tab navigates or closes.
    pub fn clear_active_tab(&mut self, tab_id: u64) {
        self.active_tab_grants.remove(&tab_id);
    }

    pub fn api_permissions(&self) -> &HashSet<String> {
        &self.api_permissions
    }

    pub fn host_permissions(&self) -> &[MatchPattern] {
        &self.host_permissions
    }

    pub fn optional_permissions(&self) -> &HashSet<String> {
        &self.optional_permissions
    }

    pub fn optional_hosts(&self) -> &[MatchPattern] {
        &self.optional_hosts
    }

    pub fn granted_optional_apis(&self) -> &HashSet<String> {
        &self.granted_optional_apis
    }

    pub fn granted_optional_hosts(&self) -> &[MatchPattern] {
        &self.granted_optional_hosts
    }

    pub fn active_tab_grants(&self) -> &HashMap<u64, String> {
        &self.active_tab_grants
    }
}

/// Helper to determine if a manifest permission string is a match pattern.
fn is_match_pattern_str(s: &str) -> bool {
    s == "<all_urls>" || s.contains("://")
}

/// Helper to check if a granted origin matches a URL.
fn origin_matches(granted: &str, url: &Url) -> bool {
    let granted_clean = granted.trim().trim_end_matches('/');
    if granted_clean.is_empty() || granted_clean.eq_ignore_ascii_case("null") {
        return false;
    }
    if !url.origin().is_tuple() {
        return false;
    }
    let url_origin = url.origin().ascii_serialization();
    if granted_clean.eq_ignore_ascii_case(url_origin.trim_end_matches('/')) {
        return true;
    }
    if let Some(host) = url.host_str() {
        if granted_clean.eq_ignore_ascii_case(host) {
            return true;
        }
    }
    if let Ok(parsed) = Url::parse(granted) {
        if parsed.origin().is_tuple() && parsed.origin() == url.origin() {
            return true;
        }
    }
    false
}

/// Helper to check if a URL host matches an allowed domain specification.
fn domain_matches(allowed_domain: &str, url_host: &str) -> bool {
    let allowed = allowed_domain
        .trim()
        .trim_start_matches("*.")
        .to_ascii_lowercase();
    if allowed.is_empty() {
        return false;
    }
    let url_host_lower = url_host.to_ascii_lowercase();
    url_host_lower == allowed || url_host_lower.ends_with(&format!(".{allowed}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_manifest;

    #[test]
    fn test_api_permissions_granted_and_denied() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0",
            "permissions": ["storage", "alarms"]
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest");
        let gate = PermissionGate::from_manifest(&manifest).expect("valid gate");

        assert!(gate.check_api("storage").is_ok());
        assert!(gate.check_api("alarms").is_ok());
        assert_eq!(
            gate.check_api("tabs"),
            Err(PermissionDenied::ApiNotGranted("tabs".to_string()))
        );
        assert_eq!(
            gate.check_api("activeTab"),
            Err(PermissionDenied::ApiNotGranted("activeTab".to_string()))
        );
    }

    #[test]
    fn test_host_permissions_allow_and_deny() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0",
            "host_permissions": [
                "https://*.example.com/*",
                "http://my-site.org/api/*"
            ]
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest");
        let gate = PermissionGate::from_manifest(&manifest).expect("valid gate");

        let u1 = Url::parse("https://example.com/page").unwrap();
        let u2 = Url::parse("https://sub.example.com/foo").unwrap();
        let u3 = Url::parse("http://my-site.org/api/v1").unwrap();
        let u4 = Url::parse("http://my-site.org/other").unwrap();
        let u5 = Url::parse("https://attacker.com/").unwrap();

        assert!(gate.check_host(&u1, None).is_ok());
        assert!(gate.check_host(&u2, None).is_ok());
        assert!(gate.check_host(&u3, None).is_ok());
        assert_eq!(
            gate.check_host(&u4, None),
            Err(PermissionDenied::HostNotGranted(u4.to_string()))
        );
        assert_eq!(
            gate.check_host(&u5, None),
            Err(PermissionDenied::HostNotGranted(u5.to_string()))
        );
    }

    #[test]
    fn test_host_permissions_in_permissions_field() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0",
            "permissions": ["storage", "<all_urls>", "*://*.example.com/*"]
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest");
        let gate = PermissionGate::from_manifest(&manifest).expect("valid gate");

        assert!(gate.check_api("storage").is_ok());
        assert_eq!(gate.host_permissions().len(), 2);
        let url = Url::parse("https://anything.com/page").unwrap();
        assert!(gate.check_host(&url, None).is_ok());
    }

    #[test]
    fn test_site_access_on_click() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0",
            "permissions": ["activeTab"],
            "host_permissions": ["<all_urls>"]
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest");
        let mut gate = PermissionGate::from_manifest(&manifest).expect("valid gate");

        gate.set_site_access_mode(SiteAccessMode::OnClick);
        assert_eq!(gate.site_access_mode(), &SiteAccessMode::OnClick);

        let url = Url::parse("https://example.com/test").unwrap();

        // Without activeTab grant -> Denied with SiteAccessRestricted
        assert_eq!(
            gate.check_host(&url, None),
            Err(PermissionDenied::SiteAccessRestricted(url.to_string()))
        );

        // Grant active tab for tab 42 on "https://example.com"
        gate.grant_active_tab(42, "https://example.com".to_string());

        // Check host with matching tab_id
        assert!(gate.check_host(&url, Some(42)).is_ok());

        // Check host with wrong tab_id
        assert_eq!(
            gate.check_host(&url, Some(99)),
            Err(PermissionDenied::SiteAccessRestricted(url.to_string()))
        );

        // Check host with different origin on tab 42
        let other_url = Url::parse("https://other.com/test").unwrap();
        assert_eq!(
            gate.check_host(&other_url, Some(42)),
            Err(PermissionDenied::SiteAccessRestricted(
                other_url.to_string()
            ))
        );

        // Clear active tab
        gate.clear_active_tab(42);
        assert_eq!(
            gate.check_host(&url, Some(42)),
            Err(PermissionDenied::SiteAccessRestricted(url.to_string()))
        );
    }

    #[test]
    fn test_site_access_on_specific_sites() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0",
            "host_permissions": ["<all_urls>"]
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest");
        let mut gate = PermissionGate::from_manifest(&manifest).expect("valid gate");

        gate.set_site_access_mode(SiteAccessMode::OnSpecificSites(vec![
            "allowed.com".to_string(),
            "*.wildcard.org".to_string(),
        ]));

        let u1 = Url::parse("https://allowed.com/path").unwrap();
        let u2 = Url::parse("https://sub.allowed.com/path").unwrap();
        let u3 = Url::parse("https://wildcard.org/").unwrap();
        let u4 = Url::parse("https://deep.sub.wildcard.org/").unwrap();
        let u5 = Url::parse("https://forbidden.com/").unwrap();

        assert!(gate.check_host(&u1, None).is_ok());
        assert!(gate.check_host(&u2, None).is_ok());
        assert!(gate.check_host(&u3, None).is_ok());
        assert!(gate.check_host(&u4, None).is_ok());
        assert_eq!(
            gate.check_host(&u5, None),
            Err(PermissionDenied::SiteAccessRestricted(u5.to_string()))
        );
    }

    #[test]
    fn test_site_access_specific_sites_still_needs_host_permission() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0",
            "host_permissions": ["https://foo.com/*"]
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest");
        let mut gate = PermissionGate::from_manifest(&manifest).expect("valid gate");

        gate.set_site_access_mode(SiteAccessMode::OnSpecificSites(vec![
            "foo.com".to_string(),
            "bar.com".to_string(),
        ]));

        let foo_url = Url::parse("https://foo.com/index").unwrap();
        let bar_url = Url::parse("https://bar.com/index").unwrap();
        let baz_url = Url::parse("https://baz.com/index").unwrap();

        // foo.com: allowed in site access AND declared in host_permissions
        assert!(gate.check_host(&foo_url, None).is_ok());

        // bar.com: allowed in site access, but NOT declared in host_permissions
        assert_eq!(
            gate.check_host(&bar_url, None),
            Err(PermissionDenied::HostNotGranted(bar_url.to_string()))
        );

        // baz.com: NOT allowed in site access
        assert_eq!(
            gate.check_host(&baz_url, None),
            Err(PermissionDenied::SiteAccessRestricted(baz_url.to_string()))
        );
    }

    #[test]
    fn test_active_tab_requires_permission() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0"
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest without activeTab");
        let mut gate = PermissionGate::from_manifest(&manifest).expect("valid gate");

        gate.grant_active_tab(1, "https://example.com".to_string());
        let url = Url::parse("https://example.com/").unwrap();

        // Fails because manifest didn't declare activeTab
        assert_eq!(
            gate.check_host(&url, Some(1)),
            Err(PermissionDenied::HostNotGranted(url.to_string()))
        );
    }

    #[test]
    fn test_optional_permissions_api() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0",
            "optional_permissions": ["tabs", "bookmarks"]
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest");
        let mut gate = PermissionGate::from_manifest(&manifest).expect("valid gate");

        // Initially not granted
        assert_eq!(
            gate.check_api("tabs"),
            Err(PermissionDenied::ApiNotGranted("tabs".to_string()))
        );

        // Grant optional API
        assert!(gate.grant_optional_api("tabs"));
        assert!(gate.check_api("tabs").is_ok());

        // Attempt to grant unlisted optional API
        assert!(!gate.grant_optional_api("cookies"));
        assert_eq!(
            gate.check_api("cookies"),
            Err(PermissionDenied::ApiNotGranted("cookies".to_string()))
        );

        // Revoke optional API
        assert!(gate.revoke_optional_api("tabs"));
        assert_eq!(
            gate.check_api("tabs"),
            Err(PermissionDenied::ApiNotGranted("tabs".to_string()))
        );
    }

    #[test]
    fn test_optional_permissions_host() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0",
            "optional_permissions": ["https://*.optional.com/*"]
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest");
        let mut gate = PermissionGate::from_manifest(&manifest).expect("valid gate");

        let url = Url::parse("https://sub.optional.com/path").unwrap();
        let pattern = MatchPattern::parse("https://*.optional.com/*").unwrap();

        // Initially denied
        assert_eq!(
            gate.check_host(&url, None),
            Err(PermissionDenied::HostNotGranted(url.to_string()))
        );

        // Grant optional host
        assert!(gate.grant_optional_host(pattern.clone()));
        assert!(gate.check_host(&url, None).is_ok());

        // Revoke optional host
        assert!(gate.revoke_optional_host(&pattern));
        assert_eq!(
            gate.check_host(&url, None),
            Err(PermissionDenied::HostNotGranted(url.to_string()))
        );
    }

    #[test]
    fn test_invalid_match_pattern_in_manifest() {
        let json = r#"{
            "manifest_version": 3,
            "name": "Test Extension",
            "version": "1.0.0",
            "host_permissions": ["invalid://domain"]
        }"#;
        let manifest = parse_manifest(json).expect("valid manifest");
        let result = PermissionGate::from_manifest(&manifest);
        assert!(result.is_err());
    }
}
