//! `chrome.tabs` API implementation decoupled from `ml-shell` via [`TabsHost`].
//!
//! Enforces Chrome MV3 privacy redaction in Rust: sensitive tab fields (`url`, `title`)
//! are stripped unless the calling extension holds `"tabs"` permission or has host
//! permission (including temporary `activeTab` grants) for the tab's URL.

use crate::{normalize_extension_url, ApiError, ExtensionEvent};
use ml_ext::{MatchPattern, PermissionGate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

/// Portable tab metadata exposed to `chrome.tabs` (redacted before returning to JS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabInfo {
    pub id: u64,
    pub index: usize,
    pub window_id: u64,
    pub active: bool,
    pub pinned: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Options for creating a new tab via [`TabsHost::create_tab`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabCreateOptions {
    pub url: Option<String>,
    pub active: bool,
    pub pinned: bool,
    pub window_id: Option<u64>,
}

/// Options for updating an existing tab via [`TabsHost::update_tab`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabUpdateOptions {
    pub url: Option<String>,
    pub active: Option<bool>,
    pub pinned: Option<bool>,
}

/// Host abstraction implemented by the browser shell (or test harness) to manage tabs.
pub trait TabsHost {
    fn list_tabs(&self) -> Vec<TabInfo>;
    fn get_tab(&self, tab_id: u64) -> Option<TabInfo>;
    fn active_tab_id(&self) -> Option<u64>;
    fn create_tab(&mut self, opts: TabCreateOptions) -> Result<TabInfo, ApiError>;
    fn update_tab(&mut self, tab_id: u64, opts: TabUpdateOptions) -> Result<TabInfo, ApiError>;
    fn remove_tabs(&mut self, tab_ids: &[u64]) -> Result<(), ApiError>;
}

/// Deterministic in-memory [`TabsHost`] for unit tests and headless extension harnesses.
#[derive(Debug, Clone, Default)]
pub struct InMemoryTabsHost {
    next_id: u64,
    tabs: Vec<TabInfo>,
}

impl InMemoryTabsHost {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            tabs: Vec::new(),
        }
    }

    /// Insert a pre-populated tab (convenient for test fixtures).
    pub fn push_tab(
        &mut self,
        url: impl Into<String>,
        title: impl Into<String>,
        active: bool,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        if active {
            for t in &mut self.tabs {
                t.active = false;
            }
        }
        let index = self.tabs.len();
        self.tabs.push(TabInfo {
            id,
            index,
            window_id: 1,
            active,
            pinned: false,
            status: "complete".to_string(),
            url: Some(url.into()),
            title: Some(title.into()),
        });
        id
    }

    fn reindex(&mut self) {
        for (idx, tab) in self.tabs.iter_mut().enumerate() {
            tab.index = idx;
        }
    }
}

impl TabsHost for InMemoryTabsHost {
    fn list_tabs(&self) -> Vec<TabInfo> {
        self.tabs.clone()
    }

    fn get_tab(&self, tab_id: u64) -> Option<TabInfo> {
        self.tabs.iter().find(|t| t.id == tab_id).cloned()
    }

    fn active_tab_id(&self) -> Option<u64> {
        self.tabs.iter().find(|t| t.active).map(|t| t.id)
    }

    fn create_tab(&mut self, opts: TabCreateOptions) -> Result<TabInfo, ApiError> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        if opts.active {
            for t in &mut self.tabs {
                t.active = false;
            }
        }
        let url = opts.url.unwrap_or_else(|| "about:blank".to_string());
        let tab = TabInfo {
            id,
            index: self.tabs.len(),
            window_id: opts.window_id.unwrap_or(1),
            active: opts.active,
            pinned: opts.pinned,
            status: "complete".to_string(),
            url: Some(url),
            title: Some(String::new()),
        };
        self.tabs.push(tab.clone());
        Ok(tab)
    }

    fn update_tab(&mut self, tab_id: u64, opts: TabUpdateOptions) -> Result<TabInfo, ApiError> {
        let Some(target_idx) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return Err(ApiError::InvalidArguments(format!(
                "no tab with id {tab_id}"
            )));
        };
        if opts.active == Some(true) {
            for t in &mut self.tabs {
                t.active = t.id == tab_id;
            }
        }
        let tab = &mut self.tabs[target_idx];
        if let Some(url) = opts.url {
            tab.url = Some(url);
        }
        if let Some(active) = opts.active {
            tab.active = active;
        }
        if let Some(pinned) = opts.pinned {
            tab.pinned = pinned;
        }
        Ok(tab.clone())
    }

    fn remove_tabs(&mut self, tab_ids: &[u64]) -> Result<(), ApiError> {
        for &id in tab_ids {
            if !self.tabs.iter().any(|t| t.id == id) {
                return Err(ApiError::InvalidArguments(format!("no tab with id {id}")));
            }
        }
        self.tabs.retain(|t| !tab_ids.contains(&t.id));
        self.reindex();
        Ok(())
    }
}

/// Check whether `permissions` allows the extension to inspect sensitive fields (`url`, `title`)
/// of `tab`. Requires either the `"tabs"` API permission or matching host / `activeTab` permission.
pub fn can_inspect_tab(permissions: &PermissionGate, tab: &TabInfo) -> bool {
    if permissions.check_api("tabs").is_ok() {
        return true;
    }
    let Some(raw_url) = tab.url.as_deref() else {
        return false;
    };
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
    permissions.check_host(&parsed, Some(tab.id)).is_ok()
}

/// Strip sensitive fields (`url`, `title`) from `tab` when the extension is not permitted to see them.
pub fn redact_tab(permissions: &PermissionGate, mut tab: TabInfo) -> TabInfo {
    if !can_inspect_tab(permissions, &tab) {
        tab.url = None;
        tab.title = None;
    }
    tab
}

/// Validate a navigation target URL passed to `tabs.create` or `tabs.update`.
///
/// Permits `http://`, `https://`, `about:blank`, relative extension paths (resolved against
/// `ext_id`), and `chrome-extension://<ext_id>/...`. Rejects `javascript:`, `data:`, `file:`,
/// `blob:`, `moonlight:`, control characters, and cross-extension URLs.
pub fn validate_navigation_url(ext_id: &str, raw_url: &str) -> Result<String, ApiError> {
    if raw_url.is_empty() || raw_url.chars().any(char::is_control) {
        return Err(ApiError::InvalidArguments(format!(
            "invalid tab URL: '{raw_url}'"
        )));
    }
    if raw_url == "about:blank" {
        return Ok("about:blank".to_string());
    }

    // Relative URL (no scheme before '/', '?', '#') resolves within the caller's own extension.
    let before_delim = raw_url
        .find(['/', '?', '#'])
        .map_or(raw_url, |idx| &raw_url[..idx]);
    if !before_delim.contains(':') {
        return normalize_extension_url(ext_id, raw_url);
    }

    let parsed = Url::parse(raw_url)
        .map_err(|e| ApiError::InvalidArguments(format!("malformed tab URL '{raw_url}': {e}")))?;

    match parsed.scheme() {
        "http" | "https" => Ok(parsed.to_string()),
        "chrome-extension" => {
            if !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.port().is_some()
            {
                return Err(ApiError::InvalidArguments(
                    "chrome-extension:// URLs may not contain userinfo or ports".to_string(),
                ));
            }
            let host = parsed.host_str().unwrap_or("");
            if !host.eq_ignore_ascii_case(ext_id) {
                return Err(ApiError::InvalidArguments(
                    "extensions may only open their own chrome-extension:// URLs".to_string(),
                ));
            }
            let suffix = match (parsed.query(), parsed.fragment()) {
                (Some(q), Some(f)) => format!("{}?{q}#{f}", parsed.path()),
                (Some(q), None) => format!("{}?{q}", parsed.path()),
                (None, Some(f)) => format!("{}#{f}", parsed.path()),
                (None, None) => parsed.path().to_string(),
            };
            normalize_extension_url(ext_id, &suffix)
        }
        other => Err(ApiError::InvalidArguments(format!(
            "disallowed URL scheme '{other}:' in chrome.tabs"
        ))),
    }
}

/// Side-effect reported to [`crate::ApiDispatcher`] when a `chrome.tabs` call navigates or closes tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TabMutation {
    Navigated(u64),
    Removed(Vec<u64>),
}

pub(crate) fn handle_tabs_call(
    ext_id: &str,
    ctx_id: u64,
    permissions: &PermissionGate,
    host: &mut dyn TabsHost,
    method: &str,
    args: &Value,
) -> Result<(Value, Vec<ExtensionEvent>, Option<TabMutation>), ApiError> {
    let arr = match args {
        Value::Null => &[][..],
        Value::Array(items) => items.as_slice(),
        _ => {
            return Err(ApiError::InvalidArguments(format!(
                "tabs.{method} expects an argument array"
            )));
        }
    };

    match method {
        "get" => {
            let tab_id = arr.first().and_then(Value::as_u64).ok_or_else(|| {
                ApiError::InvalidArguments("tabs.get requires integer tabId".to_string())
            })?;
            let tab = host
                .get_tab(tab_id)
                .ok_or_else(|| ApiError::InvalidArguments(format!("no tab with id {tab_id}")))?;
            let redacted = redact_tab(permissions, tab);
            let val = serde_json::to_value(redacted)
                .map_err(|e| ApiError::InvalidArguments(format!("serialize tab: {e}")))?;
            Ok((val, Vec::new(), None))
        }
        "query" => {
            let query_obj = arr.first().and_then(Value::as_object).ok_or_else(|| {
                ApiError::InvalidArguments("tabs.query expects a queryInfo object".to_string())
            })?;

            let filter_active = parse_opt_bool(query_obj, "active", "tabs.query")?;
            let filter_pinned = parse_opt_bool(query_obj, "pinned", "tabs.query")?;
            let filter_window_id = parse_opt_u64(query_obj, "windowId", "tabs.query")?;
            let filter_status = match query_obj.get("status") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_str()
                        .ok_or_else(|| {
                            ApiError::InvalidArguments(
                                "tabs.query 'status' must be a string".to_string(),
                            )
                        })?
                        .to_string(),
                ),
            };
            let url_patterns = parse_url_filter_patterns(query_obj)?;

            let mut matched = Vec::new();
            for tab in host.list_tabs() {
                if let Some(a) = filter_active {
                    if tab.active != a {
                        continue;
                    }
                }
                if let Some(p) = filter_pinned {
                    if tab.pinned != p {
                        continue;
                    }
                }
                if let Some(w) = filter_window_id {
                    if tab.window_id != w {
                        continue;
                    }
                }
                if let Some(ref s) = filter_status {
                    if &tab.status != s {
                        continue;
                    }
                }
                if let Some(ref patterns) = url_patterns {
                    // Prevent URL-filter probing of tabs the extension is not allowed to inspect.
                    if !can_inspect_tab(permissions, &tab) {
                        continue;
                    }
                    let Some(raw_url) = tab.url.as_deref() else {
                        continue;
                    };
                    let Ok(parsed) = Url::parse(raw_url) else {
                        continue;
                    };
                    if !patterns.iter().any(|p| p.matches_url(&parsed)) {
                        continue;
                    }
                }
                matched.push(redact_tab(permissions, tab));
            }

            let val = serde_json::to_value(matched)
                .map_err(|e| ApiError::InvalidArguments(format!("serialize tabs: {e}")))?;
            Ok((val, Vec::new(), None))
        }
        "create" => {
            let props = arr.first().and_then(Value::as_object).ok_or_else(|| {
                ApiError::InvalidArguments(
                    "tabs.create expects a createProperties object".to_string(),
                )
            })?;
            let url = match props.get("url") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let s = v.as_str().ok_or_else(|| {
                        ApiError::InvalidArguments("tabs.create 'url' must be a string".to_string())
                    })?;
                    Some(validate_navigation_url(ext_id, s)?)
                }
            };
            let active = parse_opt_bool(props, "active", "tabs.create")?.unwrap_or(true);
            let pinned = parse_opt_bool(props, "pinned", "tabs.create")?.unwrap_or(false);
            let window_id = parse_opt_u64(props, "windowId", "tabs.create")?;

            let created = host.create_tab(TabCreateOptions {
                url,
                active,
                pinned,
                window_id,
            })?;
            let val = serde_json::to_value(redact_tab(permissions, created))
                .map_err(|e| ApiError::InvalidArguments(format!("serialize tab: {e}")))?;
            Ok((val, Vec::new(), None))
        }
        "update" => {
            // Chrome accepts update(updateProperties) or update(tabId, updateProperties)
            let (tab_id, props_val) = match arr {
                [props] => {
                    let active_id = host.active_tab_id().ok_or_else(|| {
                        ApiError::InvalidArguments("no active tab to update".to_string())
                    })?;
                    (active_id, props)
                }
                [Value::Null, props] => {
                    let active_id = host.active_tab_id().ok_or_else(|| {
                        ApiError::InvalidArguments("no active tab to update".to_string())
                    })?;
                    (active_id, props)
                }
                [id_val, props] => {
                    let id = id_val.as_u64().ok_or_else(|| {
                        ApiError::InvalidArguments(
                            "tabs.update tabId must be an integer".to_string(),
                        )
                    })?;
                    (id, props)
                }
                _ => {
                    return Err(ApiError::InvalidArguments(
                        "tabs.update expects (updateProperties) or (tabId, updateProperties)"
                            .to_string(),
                    ));
                }
            };
            let props = props_val.as_object().ok_or_else(|| {
                ApiError::InvalidArguments("tabs.update properties must be an object".to_string())
            })?;
            let url = match props.get("url") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let s = v.as_str().ok_or_else(|| {
                        ApiError::InvalidArguments("tabs.update 'url' must be a string".to_string())
                    })?;
                    Some(validate_navigation_url(ext_id, s)?)
                }
            };
            let navigated = url.is_some();
            let active = parse_opt_bool(props, "active", "tabs.update")?;
            let pinned = parse_opt_bool(props, "pinned", "tabs.update")?;

            let updated = host.update_tab(
                tab_id,
                TabUpdateOptions {
                    url,
                    active,
                    pinned,
                },
            )?;
            let val = serde_json::to_value(redact_tab(permissions, updated))
                .map_err(|e| ApiError::InvalidArguments(format!("serialize tab: {e}")))?;
            let mutation = if navigated {
                Some(TabMutation::Navigated(tab_id))
            } else {
                None
            };
            Ok((val, Vec::new(), mutation))
        }
        "remove" => {
            let tab_ids = match arr.first() {
                Some(v) if v.is_u64() => {
                    let id = v.as_u64().ok_or_else(|| {
                        ApiError::InvalidArguments(
                            "tabs.remove tabId must be an integer".to_string(),
                        )
                    })?;
                    vec![id]
                }
                Some(Value::Array(items)) => {
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        let id = item.as_u64().ok_or_else(|| {
                            ApiError::InvalidArguments(
                                "tabs.remove tabIds array must contain integers".to_string(),
                            )
                        })?;
                        out.push(id);
                    }
                    out
                }
                _ => {
                    return Err(ApiError::InvalidArguments(
                        "tabs.remove expects tabId or tabId[]".to_string(),
                    ));
                }
            };
            host.remove_tabs(&tab_ids)?;
            Ok((Value::Null, Vec::new(), Some(TabMutation::Removed(tab_ids))))
        }
        "sendMessage" => {
            let tab_id = arr.first().and_then(Value::as_u64).ok_or_else(|| {
                ApiError::InvalidArguments("tabs.sendMessage requires integer tabId".to_string())
            })?;
            let message = arr.get(1).cloned().ok_or_else(|| {
                ApiError::InvalidArguments("tabs.sendMessage requires message payload".to_string())
            })?;
            if host.get_tab(tab_id).is_none() {
                return Err(ApiError::InvalidArguments(format!(
                    "no tab with id {tab_id}"
                )));
            }
            let sender = json!({
                "id": ext_id,
                "contextId": ctx_id,
                "tabId": tab_id,
            });
            let event = ExtensionEvent {
                ext_id: ext_id.to_string(),
                event_name: "tabs.onMessage".to_string(),
                args: vec![json!(tab_id), message, sender],
            };
            Ok((Value::Null, vec![event], None))
        }
        _ => Err(ApiError::UnknownApi(format!("tabs.{method}"))),
    }
}

fn parse_opt_bool(
    obj: &serde_json::Map<String, Value>,
    field: &str,
    api: &str,
) -> Result<Option<bool>, ApiError> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_bool().map(Some).ok_or_else(|| {
            ApiError::InvalidArguments(format!("{api} '{field}' must be a boolean"))
        }),
    }
}

fn parse_opt_u64(
    obj: &serde_json::Map<String, Value>,
    field: &str,
    api: &str,
) -> Result<Option<u64>, ApiError> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            ApiError::InvalidArguments(format!("{api} '{field}' must be an integer"))
        }),
    }
}

fn parse_url_filter_patterns(
    obj: &serde_json::Map<String, Value>,
) -> Result<Option<Vec<MatchPattern>>, ApiError> {
    match obj.get("url") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let pat = MatchPattern::parse(s).map_err(|e| {
                ApiError::InvalidArguments(format!("invalid tabs.query url pattern '{s}': {e}"))
            })?;
            Ok(Some(vec![pat]))
        }
        Some(Value::Array(arr)) => {
            let mut pats = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    ApiError::InvalidArguments(
                        "tabs.query 'url' array must contain strings".to_string(),
                    )
                })?;
                let pat = MatchPattern::parse(s).map_err(|e| {
                    ApiError::InvalidArguments(format!("invalid tabs.query url pattern '{s}': {e}"))
                })?;
                pats.push(pat);
            }
            Ok(Some(pats))
        }
        _ => Err(ApiError::InvalidArguments(
            "tabs.query 'url' must be a match pattern string or array".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ml_ext::parse_manifest;

    fn gate_with(perms_json: &str, hosts_json: &str) -> PermissionGate {
        let raw = format!(
            r#"{{
                "manifest_version": 3,
                "name": "Tabs Test",
                "version": "1.0.0",
                "permissions": {perms_json},
                "host_permissions": {hosts_json}
            }}"#
        );
        let manifest = parse_manifest(&raw).expect("valid manifest");
        PermissionGate::from_manifest(&manifest).expect("build gate")
    }

    #[test]
    fn test_privacy_redaction_and_url_query_anti_probing() {
        let mut host = InMemoryTabsHost::new();
        let t1 = host.push_tab("https://secret.example/bank", "Bank", true);
        let _t2 = host.push_tab("https://public.example/docs", "Docs", false);
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        // Extension with NO tabs permission and only public.example host permission
        let gate = gate_with("[]", r#"["https://public.example/*"]"#);

        // tabs.get on secret.example must redact url & title
        let (got, _, _) =
            handle_tabs_call(ext_id, 1, &gate, &mut host, "get", &json!([t1])).expect("tabs.get");
        assert_eq!(got["id"], json!(t1));
        assert!(got.get("url").is_none());
        assert!(got.get("title").is_none());

        // Probing secret.example via tabs.query({ url }) must return empty array
        let (probed, _, _) = handle_tabs_call(
            ext_id,
            1,
            &gate,
            &mut host,
            "query",
            &json!([{ "url": "*://secret.example/*" }]),
        )
        .expect("probe query");
        assert_eq!(probed, json!([]));

        // Querying public.example succeeds and exposes url/title
        let (visible, _, _) = handle_tabs_call(
            ext_id,
            1,
            &gate,
            &mut host,
            "query",
            &json!([{ "url": "*://public.example/*" }]),
        )
        .expect("public query");
        assert_eq!(visible.as_array().expect("array").len(), 1);
        assert_eq!(visible[0]["url"], json!("https://public.example/docs"));
        assert_eq!(visible[0]["title"], json!("Docs"));

        // Extension WITH "tabs" permission sees everything
        let full_gate = gate_with(r#"["tabs"]"#, "[]");
        let (full_got, _, _) =
            handle_tabs_call(ext_id, 1, &full_gate, &mut host, "get", &json!([t1]))
                .expect("tabs.get with tabs perm");
        assert_eq!(full_got["url"], json!("https://secret.example/bank"));
        assert_eq!(full_got["title"], json!("Bank"));
    }

    #[test]
    fn test_tabs_create_update_remove_send_message_and_query_filters() {
        let mut host = InMemoryTabsHost::new();
        let t1 = host.push_tab("https://one.example/", "One", true);
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let gate = gate_with(r#"["tabs"]"#, "[]");

        // Create pinned inactive tab
        let (created, _, _) = handle_tabs_call(
            ext_id,
            1,
            &gate,
            &mut host,
            "create",
            &json!([{ "url": "https://two.example/", "active": false, "pinned": true }]),
        )
        .expect("tabs.create");
        let t2 = created["id"].as_u64().expect("tab id");
        assert_eq!(created["pinned"], json!(true));
        assert_eq!(created["active"], json!(false));

        // Non-URL query filters (pinned, active, windowId, status)
        let (pinned_tabs, _, _) = handle_tabs_call(
            ext_id,
            1,
            &gate,
            &mut host,
            "query",
            &json!([{ "pinned": true, "active": false, "windowId": 1, "status": "complete" }]),
        )
        .expect("tabs.query filters");
        assert_eq!(pinned_tabs.as_array().expect("arr").len(), 1);
        assert_eq!(pinned_tabs[0]["id"], json!(t2));

        // Update missing tab with active:true must NOT clobber existing active tab
        assert!(matches!(
            handle_tabs_call(
                ext_id,
                1,
                &gate,
                &mut host,
                "update",
                &json!([9999, { "active": true }])
            ),
            Err(ApiError::InvalidArguments(_))
        ));
        assert_eq!(host.active_tab_id(), Some(t1));

        // Update active tab URL via 1-arg update(props)
        let (updated, _, mutation) = handle_tabs_call(
            ext_id,
            1,
            &gate,
            &mut host,
            "update",
            &json!([{ "url": "https://updated.example/" }]),
        )
        .expect("tabs.update active");
        assert_eq!(updated["url"], json!("https://updated.example/"));
        assert_eq!(mutation, Some(TabMutation::Navigated(t1)));

        // sendMessage emits tabs.onMessage with Rust-authored sender
        let (_, msg_events, _) = handle_tabs_call(
            ext_id,
            9,
            &gate,
            &mut host,
            "sendMessage",
            &json!([t2, { "hello": "tab" }]),
        )
        .expect("tabs.sendMessage");
        assert_eq!(msg_events.len(), 1);
        assert_eq!(msg_events[0].event_name, "tabs.onMessage");
        assert_eq!(msg_events[0].args[0], json!(t2));
        assert_eq!(msg_events[0].args[1], json!({ "hello": "tab" }));
        assert_eq!(
            msg_events[0].args[2],
            json!({ "id": ext_id, "contextId": 9, "tabId": t2 })
        );

        // Remove tab returns Removed mutation and reindexes
        let (_, _, rm_mut) = handle_tabs_call(ext_id, 1, &gate, &mut host, "remove", &json!([t1]))
            .expect("tabs.remove");
        assert_eq!(rm_mut, Some(TabMutation::Removed(vec![t1])));
        assert_eq!(host.list_tabs().len(), 1);
        assert_eq!(host.list_tabs()[0].index, 0);
    }

    #[test]
    fn test_navigation_url_validation_blocks_dangerous_schemes() {
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(
            validate_navigation_url(ext_id, "https://example.com/page").expect("https"),
            "https://example.com/page"
        );
        assert_eq!(
            validate_navigation_url(ext_id, "options.html").expect("relative ext page"),
            format!("chrome-extension://{ext_id}/options.html")
        );
        assert_eq!(
            validate_navigation_url(ext_id, &format!("chrome-extension://{ext_id}/popup.html"))
                .expect("own ext url"),
            format!("chrome-extension://{ext_id}/popup.html")
        );
        assert_eq!(
            validate_navigation_url(ext_id, "about:blank").expect("about:blank"),
            "about:blank"
        );

        let blocked = [
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "file:///etc/passwd",
            "moonlight://settings",
            "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/secret.html",
            "chrome-extension://user:pass@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/popup.html",
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:8080/popup.html",
            "../escape.html",
        ];
        for bad in blocked {
            assert!(
                matches!(
                    validate_navigation_url(ext_id, bad),
                    Err(ApiError::InvalidArguments(_))
                ),
                "URL '{bad}' must be rejected"
            );
        }
    }
}
