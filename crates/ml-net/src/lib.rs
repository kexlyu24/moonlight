//! Network policy, tracker blocking, declarativeNetRequest, and request interception for Moonlight.
//!
//! Provides:
//! - Built-in tracker & ad blocker engine (`BuiltinTrackerBlocker`)
//! - Chrome Manifest V3 `declarativeNetRequest` rule evaluator (`DnrEngine`)
//! - Central policy & shield coordinator (`NetworkPolicy`)
//! - Per-tab block metrics & breakdown for the Omnibox Shield popover

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use thiserror::Error;
use url::Url;

/// Network policy subsystem error variants.
#[derive(Debug, Error)]
pub enum NetError {
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),

    #[error("Rule parsing error: {0}")]
    RuleParsing(String),

    #[error("Policy lock poisoned")]
    Poisoned,
}

/// Web resource type for network requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceType {
    MainFrame,
    SubFrame,
    Stylesheet,
    Script,
    Image,
    Font,
    XmlHttpRequest,
    Ping,
    Media,
    Websocket,
    Other,
}

/// Classification of request relation to document origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DomainType {
    FirstParty,
    ThirdParty,
}

/// Action to apply when a rule condition is met.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DnrAction {
    Block,
    Allow,
    UpgradeScheme,
    Redirect {
        url: String,
    },
    ModifyHeaders {
        #[serde(default)]
        response_headers: Vec<HeaderOperation>,
    },
}

/// Header modification instruction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderOperation {
    pub header: String,
    pub operation: String,
    pub value: Option<String>,
}

/// Matching condition for a declarativeNetRequest rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnrCondition {
    pub url_filter: Option<String>,
    pub regex_filter: Option<String>,
    pub is_url_filter_case_sensitive: Option<bool>,
    pub domains: Option<Vec<String>>,
    pub excluded_domains: Option<Vec<String>>,
    pub resource_types: Option<Vec<ResourceType>>,
    pub excluded_resource_types: Option<Vec<ResourceType>>,
    pub domain_type: Option<DomainType>,
}

/// A declarativeNetRequest rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnrRule {
    pub id: u32,
    pub priority: u32,
    pub action: DnrAction,
    pub condition: DnrCondition,
}

/// Information about a candidate network request evaluated by `NetworkPolicy`.
#[derive(Debug, Clone)]
pub struct RequestDetails<'a> {
    pub tab_id: u64,
    pub url: &'a Url,
    pub initiator: Option<&'a Url>,
    pub resource_type: ResourceType,
}

/// Outcome of evaluating a network request against active network policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestVerdict {
    Allow,
    Block {
        reason: String,
        rule_id: Option<u32>,
    },
    Redirect {
        target: Url,
    },
    UpgradeScheme {
        upgraded_url: Url,
    },
}

/// Engine evaluating Chrome declarativeNetRequest rulesets.
#[derive(Debug, Default, Clone)]
pub struct DnrEngine {
    rules: Vec<DnrRule>,
}

impl DnrEngine {
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    /// Add a rule to the active DNR ruleset.
    pub fn add_rule(&mut self, rule: DnrRule) {
        self.rules.push(rule);
        // Sort rules by priority descending
        self.rules.sort_by_key(|a| std::cmp::Reverse(a.priority));
    }

    /// Load multiple DNR rules from JSON data without panicking.
    pub fn load_rules_from_json(&mut self, json_str: &str) -> Result<usize, NetError> {
        let rules: Vec<DnrRule> =
            serde_json::from_str(json_str).map_err(|e| NetError::RuleParsing(e.to_string()))?;
        let count = rules.len();
        for rule in rules {
            self.add_rule(rule);
        }
        Ok(count)
    }

    /// Number of active DNR rules.
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// Clear all rules.
    pub fn clear(&mut self) {
        self.rules.clear();
    }

    /// Evaluate request details against registered DNR rules.
    pub fn evaluate(&self, details: &RequestDetails) -> Option<(DnrAction, u32)> {
        for rule in &self.rules {
            if self.matches_condition(&rule.condition, details) {
                return Some((rule.action.clone(), rule.id));
            }
        }
        None
    }

    fn matches_condition(&self, cond: &DnrCondition, details: &RequestDetails) -> bool {
        // Resource type match
        if let Some(ref allowed_types) = cond.resource_types {
            if !allowed_types.contains(&details.resource_type) {
                return false;
            }
        }
        if let Some(ref excluded_types) = cond.excluded_resource_types {
            if excluded_types.contains(&details.resource_type) {
                return false;
            }
        }

        // Domain type (FirstParty vs ThirdParty)
        if let Some(domain_type) = cond.domain_type {
            let req_host = details.url.host_str().unwrap_or("");
            let init_host = details.initiator.and_then(|i| i.host_str()).unwrap_or("");

            let is_first_party = !req_host.is_empty()
                && !init_host.is_empty()
                && (req_host == init_host
                    || req_host.ends_with(&format!(".{init_host}"))
                    || init_host.ends_with(&format!(".{req_host}")));

            match domain_type {
                DomainType::FirstParty if !is_first_party => return false,
                DomainType::ThirdParty if is_first_party => return false,
                _ => {}
            }
        }

        // Initiator domain filters
        let init_host = details.initiator.and_then(|i| i.host_str()).unwrap_or("");
        if let Some(ref domains) = cond.domains {
            let matched = domains
                .iter()
                .any(|d| init_host == d || init_host.ends_with(&format!(".{d}")));
            if !matched {
                return false;
            }
        }
        if let Some(ref excluded_domains) = cond.excluded_domains {
            let excluded = excluded_domains
                .iter()
                .any(|d| init_host == d || init_host.ends_with(&format!(".{d}")));
            if excluded {
                return false;
            }
        }

        // URL filter matching
        if let Some(ref filter) = cond.url_filter {
            let case_sensitive = cond.is_url_filter_case_sensitive.unwrap_or(false);
            let url_str = details.url.as_str();

            if case_sensitive {
                if !url_str.contains(filter) {
                    return false;
                }
            } else {
                let lower_url = url_str.to_ascii_lowercase();
                let lower_filter = filter.to_ascii_lowercase();
                if !lower_url.contains(&lower_filter) {
                    return false;
                }
            }
        }

        true
    }
}

/// Built-in tracker and telemetry blocker with curated privacy domain lists.
#[derive(Debug, Clone)]
pub struct BuiltinTrackerBlocker {
    blocked_hosts: HashSet<&'static str>,
    blocked_patterns: Vec<&'static str>,
}

impl Default for BuiltinTrackerBlocker {
    fn default() -> Self {
        Self::new()
    }
}

impl BuiltinTrackerBlocker {
    pub fn new() -> Self {
        let mut blocked_hosts = HashSet::new();
        // Common analytics, tracker, and fingerprinting hosts
        blocked_hosts.insert("google-analytics.com");
        blocked_hosts.insert("googletagmanager.com");
        blocked_hosts.insert("doubleclick.net");
        blocked_hosts.insert("criteo.com");
        blocked_hosts.insert("criteo.net");
        blocked_hosts.insert("hotjar.com");
        blocked_hosts.insert("scorecardresearch.com");
        blocked_hosts.insert("outbrain.com");
        blocked_hosts.insert("taboola.com");
        blocked_hosts.insert("segment.io");
        blocked_hosts.insert("mixpanel.com");
        blocked_hosts.insert("amplitude.com");
        blocked_hosts.insert("adservice.google.com");
        blocked_hosts.insert("pagead2.googlesyndication.com");

        let blocked_patterns = vec![
            "facebook.net/tr",
            "facebook.com/tr",
            "/pixel.gif",
            "/telemetry/beacon",
            "/collect?v=",
        ];

        Self {
            blocked_hosts,
            blocked_patterns,
        }
    }

    /// Check whether a given URL corresponds to a known tracker.
    pub fn should_block(&self, url: &Url) -> bool {
        if let Some(host) = url.host_str() {
            let lower_host = host.to_ascii_lowercase();
            for blocked in &self.blocked_hosts {
                if lower_host == *blocked || lower_host.ends_with(&format!(".{blocked}")) {
                    return true;
                }
            }
        }

        let url_str = url.as_str();
        for pattern in &self.blocked_patterns {
            if url_str.contains(pattern) {
                return true;
            }
        }

        false
    }
}

/// Per-tab aggregated block statistics feeding the Omnibox Shield badge & popover.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabShieldStats {
    pub total_blocked: u32,
    pub builtin_blocked: u32,
    pub extension_blocked: u32,
    pub third_party_cookies_blocked: u32,
    pub is_https: bool,
    pub blocked_domains: HashMap<String, u32>,
}

impl TabShieldStats {
    pub fn record_block(&mut self, domain: &str, is_builtin: bool) {
        self.total_blocked += 1;
        if is_builtin {
            self.builtin_blocked += 1;
        } else {
            self.extension_blocked += 1;
        }
        *self.blocked_domains.entry(domain.to_string()).or_insert(0) += 1;
    }
}

/// Central network policy and request filter coordinator for Moonlight.
#[derive(Clone)]
pub struct NetworkPolicy {
    inner: Arc<Mutex<PolicyState>>,
}

struct PolicyState {
    global_blocking_enabled: bool,
    https_only_mode: bool,
    disabled_origins: HashSet<String>,
    builtin_blocker: BuiltinTrackerBlocker,
    dnr_engine: DnrEngine,
    tab_stats: HashMap<u64, TabShieldStats>,
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkPolicy {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(PolicyState {
                global_blocking_enabled: true,
                https_only_mode: true,
                disabled_origins: HashSet::new(),
                builtin_blocker: BuiltinTrackerBlocker::new(),
                dnr_engine: DnrEngine::new(),
                tab_stats: HashMap::new(),
            })),
        }
    }

    /// Access the DNR engine mutably to register or modify extension rules.
    pub fn with_dnr_mut<F, R>(&self, f: F) -> Result<R, NetError>
    where
        F: FnOnce(&mut DnrEngine) -> R,
    {
        let mut state = self.inner.lock().map_err(|_| NetError::Poisoned)?;
        Ok(f(&mut state.dnr_engine))
    }

    /// Toggle global tracker blocking (from Settings > Privacy).
    pub fn set_global_blocking(&self, enabled: bool) -> Result<(), NetError> {
        let mut state = self.inner.lock().map_err(|_| NetError::Poisoned)?;
        state.global_blocking_enabled = enabled;
        Ok(())
    }

    /// Check if global tracker blocking is active.
    pub fn is_global_blocking_enabled(&self) -> bool {
        self.inner
            .lock()
            .map(|s| s.global_blocking_enabled)
            .unwrap_or(true)
    }

    /// Toggle per-site shield protection (from the Shield popover).
    pub fn set_origin_blocking(&self, origin: &str, enabled: bool) -> Result<(), NetError> {
        let mut state = self.inner.lock().map_err(|_| NetError::Poisoned)?;
        if enabled {
            state.disabled_origins.remove(origin);
        } else {
            state.disabled_origins.insert(origin.to_string());
        }
        Ok(())
    }

    /// Check if shields are active for a specific origin.
    pub fn is_origin_blocking_enabled(&self, origin: &str) -> bool {
        self.inner
            .lock()
            .map(|s| s.global_blocking_enabled && !s.disabled_origins.contains(origin))
            .unwrap_or(true)
    }

    /// Retrieve shield metrics for a specific tab.
    pub fn get_tab_shield_stats(&self, tab_id: u64) -> TabShieldStats {
        self.inner
            .lock()
            .ok()
            .and_then(|s| s.tab_stats.get(&tab_id).cloned())
            .unwrap_or_default()
    }

    /// Reset metrics for a tab upon navigation.
    pub fn reset_tab_stats(&self, tab_id: u64, is_https: bool) -> Result<(), NetError> {
        let mut state = self.inner.lock().map_err(|_| NetError::Poisoned)?;
        let stats = TabShieldStats {
            is_https,
            ..Default::default()
        };
        state.tab_stats.insert(tab_id, stats);
        Ok(())
    }

    /// Clean up tab metrics when a tab closes.
    pub fn remove_tab(&self, tab_id: u64) -> Result<(), NetError> {
        let mut state = self.inner.lock().map_err(|_| NetError::Poisoned)?;
        state.tab_stats.remove(&tab_id);
        Ok(())
    }

    /// Intercept and evaluate a network request against active policies, DNR rules, and tracker blocklists.
    pub fn evaluate_request(&self, details: &RequestDetails) -> RequestVerdict {
        let mut state = match self.inner.lock() {
            Ok(s) => s,
            Err(_) => return RequestVerdict::Allow,
        };

        // 1. HTTPS-Only Mode Upgrade
        if state.https_only_mode
            && details.url.scheme() == "http"
            && details.url.host_str() != Some("localhost")
            && details.url.host_str() != Some("127.0.0.1")
        {
            let mut upgraded = details.url.clone();
            if upgraded.set_scheme("https").is_ok() {
                return RequestVerdict::UpgradeScheme {
                    upgraded_url: upgraded,
                };
            }
        }

        // 2. Check site-specific or global blocking override
        let initiator_origin = details
            .initiator
            .map(|u| format!("{}://{}", u.scheme(), u.host_str().unwrap_or("")));
        let origin_disabled = initiator_origin
            .as_ref()
            .map(|orig| state.disabled_origins.contains(orig))
            .unwrap_or(false);

        if !state.global_blocking_enabled || origin_disabled {
            return RequestVerdict::Allow;
        }

        let req_domain = details.url.host_str().unwrap_or("unknown").to_string();

        // 3. DeclarativeNetRequest rules matching
        if let Some((action, rule_id)) = state.dnr_engine.evaluate(details) {
            match action {
                DnrAction::Block => {
                    let stats = state.tab_stats.entry(details.tab_id).or_default();
                    stats.record_block(&req_domain, false);
                    return RequestVerdict::Block {
                        reason: "declarativeNetRequest".to_string(),
                        rule_id: Some(rule_id),
                    };
                }
                DnrAction::Allow => {
                    return RequestVerdict::Allow;
                }
                DnrAction::UpgradeScheme => {
                    let mut upgraded = details.url.clone();
                    if upgraded.set_scheme("https").is_ok() {
                        return RequestVerdict::UpgradeScheme {
                            upgraded_url: upgraded,
                        };
                    }
                }
                DnrAction::Redirect { url: target_str } => {
                    if let Ok(target) = Url::parse(&target_str) {
                        return RequestVerdict::Redirect { target };
                    }
                }
                DnrAction::ModifyHeaders { .. } => {
                    return RequestVerdict::Allow;
                }
            }
        }

        // 4. Built-in tracker blocker matching
        if state.builtin_blocker.should_block(details.url) {
            let stats = state.tab_stats.entry(details.tab_id).or_default();
            stats.record_block(&req_domain, true);
            return RequestVerdict::Block {
                reason: "BuiltinTrackerBlocker".to_string(),
                rule_id: None,
            };
        }

        RequestVerdict::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_builtin_tracker_blocker_detection() {
        let blocker = BuiltinTrackerBlocker::new();

        let ga_url = Url::parse("https://www.google-analytics.com/analytics.js").unwrap();
        assert!(blocker.should_block(&ga_url));

        let doubleclick = Url::parse("https://ad.doubleclick.net/adj/some_ad").unwrap();
        assert!(blocker.should_block(&doubleclick));

        let fb_pixel = Url::parse("https://www.facebook.com/tr?id=12345&ev=PageView").unwrap();
        assert!(blocker.should_block(&fb_pixel));

        let legit_url = Url::parse("https://rust-lang.org/learn").unwrap();
        assert!(!blocker.should_block(&legit_url));
    }

    #[test]
    fn test_dnr_rule_matching_and_priority() {
        let mut engine = DnrEngine::new();

        // Low priority allow rule
        engine.add_rule(DnrRule {
            id: 1,
            priority: 1,
            action: DnrAction::Allow,
            condition: DnrCondition {
                url_filter: Some("special-banner".to_string()),
                ..Default::default()
            },
        });

        // High priority block rule
        engine.add_rule(DnrRule {
            id: 2,
            priority: 10,
            action: DnrAction::Block,
            condition: DnrCondition {
                url_filter: Some("banner".to_string()),
                ..Default::default()
            },
        });

        let test_url = Url::parse("https://example.com/images/special-banner.png").unwrap();
        let details = RequestDetails {
            tab_id: 1,
            url: &test_url,
            initiator: None,
            resource_type: ResourceType::Image,
        };

        let result = engine.evaluate(&details);
        assert!(result.is_some());
        let (action, rule_id) = result.unwrap();
        assert_eq!(rule_id, 2);
        assert_eq!(action, DnrAction::Block);
    }

    #[test]
    fn test_network_policy_evaluation_and_shield_metrics() {
        let policy = NetworkPolicy::new();

        let tab_id = 42;
        policy.reset_tab_stats(tab_id, true).unwrap();

        let tracker_url = Url::parse("https://google-analytics.com/collect").unwrap();
        let initiator = Url::parse("https://example.com/").unwrap();

        let req = RequestDetails {
            tab_id,
            url: &tracker_url,
            initiator: Some(&initiator),
            resource_type: ResourceType::XmlHttpRequest,
        };

        let verdict = policy.evaluate_request(&req);
        assert!(matches!(verdict, RequestVerdict::Block { .. }));

        let stats = policy.get_tab_shield_stats(tab_id);
        assert_eq!(stats.total_blocked, 1);
        assert_eq!(stats.builtin_blocked, 1);
        assert_eq!(stats.blocked_domains.get("google-analytics.com"), Some(&1));

        // Disable blocking for example.com
        policy
            .set_origin_blocking("https://example.com", false)
            .unwrap();
        assert!(!policy.is_origin_blocking_enabled("https://example.com"));

        let verdict_disabled = policy.evaluate_request(&req);
        assert_eq!(verdict_disabled, RequestVerdict::Allow);
    }

    #[test]
    fn test_https_only_mode_upgrade() {
        let policy = NetworkPolicy::new();

        let insecure_url = Url::parse("http://example.org/path").unwrap();
        let req = RequestDetails {
            tab_id: 10,
            url: &insecure_url,
            initiator: None,
            resource_type: ResourceType::MainFrame,
        };

        let verdict = policy.evaluate_request(&req);
        match verdict {
            RequestVerdict::UpgradeScheme { upgraded_url } => {
                assert_eq!(upgraded_url.scheme(), "https");
                assert_eq!(upgraded_url.host_str(), Some("example.org"));
            }
            other => panic!("Expected UpgradeScheme, got {other:?}"),
        }
    }
}
