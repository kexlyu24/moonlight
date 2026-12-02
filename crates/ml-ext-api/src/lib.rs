//! Rust-side `chrome.*` API dispatcher and namespace handlers.
//!
//! Security-sensitive crate: every `chrome.*` call carries an `ext_id` populated
//! by the Rust host (never trusted from JS) and is permission-checked through
//! [`ml_ext::PermissionGate`] before executing any namespace handler.

pub mod action;
pub mod alarms;
pub mod runtime;
pub mod storage;
pub mod tabs;

pub use action::{parse_badge_color, ActionState, BadgeColor};
pub use alarms::{
    Alarm, AlarmManager, MAX_ALARMS_PER_EXTENSION, MIN_ALARM_DELAY_MS, MIN_ALARM_PERIOD_MINUTES,
};
pub use runtime::normalize_extension_url;
pub use storage::{
    ExtensionStorage, StorageArea, LOCAL_QUOTA_BYTES, SESSION_QUOTA_BYTES, SYNC_QUOTA_BYTES,
    SYNC_QUOTA_BYTES_PER_ITEM,
};
pub use tabs::{
    can_inspect_tab, redact_tab, validate_navigation_url, InMemoryTabsHost, TabCreateOptions,
    TabInfo, TabUpdateOptions, TabsHost,
};

use ml_ext::{ManifestV3, PermissionDenied, PermissionGate};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use url::Url;

/// Errors returned by `chrome.*` API dispatch and namespace handlers.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ApiError {
    #[error("permission denied: {0}")]
    PermissionDenied(#[from] PermissionDenied),
    #[error("unknown or unsupported chrome.* API: '{0}'")]
    UnknownApi(String),
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("quota exceeded: {0}")]
    QuotaExceeded(String),
    #[error("extension storage error: {0}")]
    Storage(String),
    #[error("extension '{0}' is not registered in ApiDispatcher")]
    ExtensionNotRegistered(String),
    #[error("browser host capability unavailable: {0}")]
    HostUnavailable(String),
}

/// A single `chrome.*` API invocation forwarded over the H5 JS <-> Rust bridge.
///
/// `ext_id` and `ctx_id` MUST be populated by the trusted Rust host from the
/// sending WebView/realm, never from untrusted JS payload fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiCall {
    pub ext_id: String,
    pub ctx_id: u64,
    pub api: String,
    pub args: Value,
    pub call_id: u64,
}

/// An asynchronous event emitted by a `chrome.*` handler for broadcast to an extension's live contexts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionEvent {
    pub ext_id: String,
    pub event_name: String,
    pub args: Vec<Value>,
}

/// Outcome of dispatching an [`ApiCall`], pairing the response with any emitted events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiDispatchOutput {
    pub call_id: u64,
    pub result: Result<Value, ApiError>,
    pub events: Vec<ExtensionEvent>,
}

/// Per-extension runtime state managed by [`ApiDispatcher`].
pub struct ExtensionContext {
    ext_id: String,
    manifest: ManifestV3,
    permissions: PermissionGate,
    storage: ExtensionStorage,
    action: Option<ActionState>,
    alarms: AlarmManager,
}

impl ExtensionContext {
    /// Construct a new [`ExtensionContext`] and initialize its [`PermissionGate`], [`ActionState`],
    /// and [`AlarmManager`] from `manifest`.
    pub fn new(
        ext_id: impl Into<String>,
        manifest: ManifestV3,
        storage: ExtensionStorage,
    ) -> Result<Self, ApiError> {
        let ext_id = ext_id.into();
        let permissions = PermissionGate::from_manifest(&manifest).map_err(|e| {
            ApiError::InvalidArguments(format!("invalid manifest match pattern: {e}"))
        })?;
        let action = ActionState::from_manifest(&ext_id, &manifest)?;
        Ok(Self {
            ext_id,
            manifest,
            permissions,
            storage,
            action,
            alarms: AlarmManager::new(),
        })
    }

    pub fn ext_id(&self) -> &str {
        &self.ext_id
    }

    pub fn manifest(&self) -> &ManifestV3 {
        &self.manifest
    }

    pub fn permissions(&self) -> &PermissionGate {
        &self.permissions
    }

    pub fn permissions_mut(&mut self) -> &mut PermissionGate {
        &mut self.permissions
    }

    pub fn storage(&self) -> &ExtensionStorage {
        &self.storage
    }

    pub fn storage_mut(&mut self) -> &mut ExtensionStorage {
        &mut self.storage
    }

    pub fn action(&self) -> Option<&ActionState> {
        self.action.as_ref()
    }

    pub fn action_mut(&mut self) -> Option<&mut ActionState> {
        self.action.as_mut()
    }

    pub fn alarms(&self) -> &AlarmManager {
        &self.alarms
    }

    pub fn alarms_mut(&mut self) -> &mut AlarmManager {
        &mut self.alarms
    }
}

/// Central Rust dispatcher enforcing [`PermissionGate`] checks before routing `chrome.*` calls.
#[derive(Default)]
pub struct ApiDispatcher {
    extensions: HashMap<String, ExtensionContext>,
    tabs_host: Option<Box<dyn TabsHost>>,
    fixed_clock_ms: Option<u64>,
}

impl ApiDispatcher {
    /// Create an empty [`ApiDispatcher`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a [`TabsHost`] implementation to serve `chrome.tabs` calls and action clicks.
    pub fn set_tabs_host(&mut self, host: Box<dyn TabsHost>) {
        self.tabs_host = Some(host);
    }

    /// Override the dispatcher's wall clock (epoch milliseconds) for deterministic alarm tests.
    pub fn set_clock_ms(&mut self, now_ms: Option<u64>) {
        self.fixed_clock_ms = now_ms;
    }

    fn current_time_ms(&self) -> u64 {
        if let Some(fixed) = self.fixed_clock_ms {
            return fixed;
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }

    /// Register or replace an extension context.
    pub fn register_extension(&mut self, ctx: ExtensionContext) {
        self.extensions.insert(ctx.ext_id.clone(), ctx);
    }

    /// Unregister an extension by ID, returning `true` if it was present.
    pub fn unregister_extension(&mut self, ext_id: &str) -> bool {
        self.extensions.remove(ext_id).is_some()
    }

    /// Borrow a registered extension context.
    pub fn get_extension(&self, ext_id: &str) -> Option<&ExtensionContext> {
        self.extensions.get(ext_id)
    }

    /// Mutably borrow a registered extension context.
    pub fn get_extension_mut(&mut self, ext_id: &str) -> Option<&mut ExtensionContext> {
        self.extensions.get_mut(ext_id)
    }

    /// Notify the dispatcher that `tab_id` navigated to a new URL, clearing temporary `activeTab` grants.
    pub fn notify_tab_navigated(&mut self, tab_id: u64) {
        for ctx in self.extensions.values_mut() {
            ctx.permissions.clear_active_tab(tab_id);
        }
    }

    /// Notify the dispatcher that `tab_id` closed, clearing temporary `activeTab` grants and
    /// per-tab `chrome.action` overrides across all registered extensions.
    pub fn notify_tab_closed(&mut self, tab_id: u64) {
        for ctx in self.extensions.values_mut() {
            ctx.permissions.clear_active_tab(tab_id);
            if let Some(action) = ctx.action.as_mut() {
                action.clear_tab(tab_id);
            }
        }
    }

    /// Poll all registered extensions for due `chrome.alarms` and return `alarms.onAlarm` events.
    pub fn poll_due_alarms(&mut self) -> Vec<ExtensionEvent> {
        let now_ms = self.current_time_ms();
        let mut ext_ids: Vec<String> = self.extensions.keys().cloned().collect();
        ext_ids.sort();
        let mut events = Vec::new();
        for ext_id in ext_ids {
            if let Some(ctx) = self.extensions.get_mut(&ext_id) {
                if ctx.permissions.check_api("alarms").is_ok() {
                    events.extend(ctx.alarms.poll_due(&ctx.ext_id, now_ms));
                }
            }
        }
        events
    }

    /// Handle a user click on an extension's toolbar action button for `tab_id`.
    ///
    /// - If the manifest declares `"activeTab"` and the tab holds an HTTP/HTTPS tuple origin,
    ///   grants temporary `activeTab` host access for that tab's origin on [`PermissionGate`].
    ///   Opaque origins (`about:blank`, `moonlight://`, `file://`, `data:`, `chrome-extension://`)
    ///   never receive `activeTab` grants.
    /// - Returns `Ok(None)` if the action is disabled or has a popup configured for `tab_id`
    ///   (in Chrome MV3, popups suppress `action.onClicked`).
    /// - Otherwise returns `Ok(Some(ExtensionEvent))` for `action.onClicked` with the redacted tab.
    pub fn trigger_action_click(
        &mut self,
        ext_id: &str,
        tab_id: u64,
    ) -> Result<Option<ExtensionEvent>, ApiError> {
        let tab = self
            .tabs_host
            .as_ref()
            .ok_or_else(|| ApiError::HostUnavailable("tabs host not attached".to_string()))?
            .get_tab(tab_id)
            .ok_or_else(|| ApiError::InvalidArguments(format!("no tab with id {tab_id}")))?;

        let ctx = self
            .extensions
            .get_mut(ext_id)
            .ok_or_else(|| ApiError::ExtensionNotRegistered(ext_id.to_string()))?;

        let action = ctx
            .action
            .as_ref()
            .ok_or_else(|| PermissionDenied::ApiNotGranted("action".to_string()))?;

        if !action.is_enabled(Some(tab_id)) {
            return Ok(None);
        }

        if ctx.permissions.check_api("activeTab").is_ok() {
            if let Some(raw_url) = tab.url.as_deref() {
                if let Ok(parsed) = Url::parse(raw_url) {
                    if matches!(parsed.scheme(), "http" | "https") && parsed.origin().is_tuple() {
                        ctx.permissions
                            .grant_active_tab(tab_id, parsed.origin().ascii_serialization());
                    }
                }
            }
        }

        if !action.effective_popup(Some(tab_id)).is_empty() {
            return Ok(None);
        }

        let redacted = redact_tab(&ctx.permissions, tab);
        let tab_json = serde_json::to_value(redacted)
            .map_err(|e| ApiError::InvalidArguments(format!("serialize tab: {e}")))?;

        Ok(Some(ExtensionEvent {
            ext_id: ctx.ext_id.clone(),
            event_name: "action.onClicked".to_string(),
            args: vec![tab_json],
        }))
    }

    /// Dispatch a `chrome.*` API call with mandatory Rust-side permission verification.
    pub fn dispatch(&mut self, call: &ApiCall) -> ApiDispatchOutput {
        let outcome = self.dispatch_inner(call);
        match outcome {
            Ok((value, events)) => ApiDispatchOutput {
                call_id: call.call_id,
                result: Ok(value),
                events,
            },
            Err(err) => ApiDispatchOutput {
                call_id: call.call_id,
                result: Err(err),
                events: Vec::new(),
            },
        }
    }

    fn dispatch_inner(&mut self, call: &ApiCall) -> Result<(Value, Vec<ExtensionEvent>), ApiError> {
        let now_ms = self.current_time_ms();

        if let Some(method) = call.api.strip_prefix("tabs.") {
            let (val, events, mutation) = {
                let ctx = self
                    .extensions
                    .get(&call.ext_id)
                    .ok_or_else(|| ApiError::ExtensionNotRegistered(call.ext_id.clone()))?;
                let host = self.tabs_host.as_deref_mut().ok_or_else(|| {
                    ApiError::HostUnavailable("tabs host not attached".to_string())
                })?;
                tabs::handle_tabs_call(
                    &ctx.ext_id,
                    call.ctx_id,
                    &ctx.permissions,
                    host,
                    method,
                    &call.args,
                )?
            };
            match mutation {
                Some(tabs::TabMutation::Navigated(tab_id)) => self.notify_tab_navigated(tab_id),
                Some(tabs::TabMutation::Removed(tab_ids)) => {
                    for tab_id in tab_ids {
                        self.notify_tab_closed(tab_id);
                    }
                }
                None => {}
            }
            return Ok((val, events));
        }

        let ctx = self
            .extensions
            .get_mut(&call.ext_id)
            .ok_or_else(|| ApiError::ExtensionNotRegistered(call.ext_id.clone()))?;

        if let Some(method) = call.api.strip_prefix("runtime.") {
            return runtime::handle_runtime_call(
                &ctx.ext_id,
                call.ctx_id,
                &ctx.manifest,
                method,
                &call.args,
            );
        }

        if let Some(rest) = call.api.strip_prefix("storage.") {
            // Mandatory Rust-side permission gate before any storage parsing or I/O.
            ctx.permissions.check_api("storage")?;
            let (area_name, method) = rest
                .split_once('.')
                .ok_or_else(|| ApiError::UnknownApi(call.api.clone()))?;
            return storage::handle_storage_call(
                &ctx.ext_id,
                &mut ctx.storage,
                area_name,
                method,
                &call.args,
            );
        }

        if let Some(method) = call.api.strip_prefix("action.") {
            let action = ctx
                .action
                .as_mut()
                .ok_or_else(|| PermissionDenied::ApiNotGranted("action".to_string()))?;
            let val = action::handle_action_call(&ctx.ext_id, action, method, &call.args)?;
            return Ok((val, Vec::new()));
        }

        if let Some(method) = call.api.strip_prefix("alarms.") {
            // Mandatory Rust-side permission gate before any alarm scheduling or lookup.
            ctx.permissions.check_api("alarms")?;
            let val = alarms::handle_alarms_call(&mut ctx.alarms, method, &call.args, now_ms)?;
            return Ok((val, Vec::new()));
        }

        Err(ApiError::UnknownApi(call.api.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ml_ext::parse_manifest;
    use serde_json::json;

    fn make_context(ext_id: &str, permissions_json: &str) -> ExtensionContext {
        let manifest_raw = format!(
            r#"{{
                "manifest_version": 3,
                "name": "Ext {ext_id}",
                "version": "1.0.0",
                "permissions": {permissions_json}
            }}"#
        );
        let manifest = parse_manifest(&manifest_raw).expect("valid MV3 manifest");
        let storage = ExtensionStorage::open_in_memory().expect("in-memory storage");
        ExtensionContext::new(ext_id, manifest, storage).expect("build context")
    }

    #[test]
    fn test_storage_permission_gate_blocks_unauthorized_extension() {
        let mut dispatcher = ApiDispatcher::new();
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        dispatcher.register_extension(make_context(ext_id, "[]"));

        for api in [
            "storage.local.set",
            "storage.local.get",
            "storage.sync.set",
            "storage.session.get",
            "storage.local.clear",
        ] {
            let out = dispatcher.dispatch(&ApiCall {
                ext_id: ext_id.to_string(),
                ctx_id: 1,
                api: api.to_string(),
                args: json!([{ "k": "v" }]),
                call_id: 10,
            });
            assert_eq!(out.call_id, 10);
            assert!(
                matches!(
                    out.result,
                    Err(ApiError::PermissionDenied(PermissionDenied::ApiNotGranted(
                        ref perm
                    ))) if perm == "storage"
                ),
                "{api} must fail with PermissionDenied('storage')"
            );
            assert!(out.events.is_empty());
        }

        // runtime.* remains accessible without special permissions
        let runtime_out = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "runtime.getURL".to_string(),
            args: json!(["popup.html"]),
            call_id: 11,
        });
        assert_eq!(
            runtime_out.result,
            Ok(json!(format!("chrome-extension://{ext_id}/popup.html")))
        );
    }

    #[test]
    fn test_cross_extension_storage_isolation_and_roundtrip() {
        let mut dispatcher = ApiDispatcher::new();
        let ext_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let ext_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        dispatcher.register_extension(make_context(ext_a, r#"["storage"]"#));
        dispatcher.register_extension(make_context(ext_b, r#"["storage"]"#));

        let set_out = dispatcher.dispatch(&ApiCall {
            ext_id: ext_a.to_string(),
            ctx_id: 1,
            api: "storage.local.set".to_string(),
            args: json!([{ "secret": "only-for-a" }]),
            call_id: 1,
        });
        assert_eq!(set_out.result, Ok(Value::Null));
        assert_eq!(set_out.events.len(), 1);
        assert_eq!(set_out.events[0].ext_id, ext_a);

        // Extension B cannot see Extension A's stored key
        let get_b = dispatcher.dispatch(&ApiCall {
            ext_id: ext_b.to_string(),
            ctx_id: 2,
            api: "storage.local.get".to_string(),
            args: json!(["secret"]),
            call_id: 2,
        });
        assert_eq!(get_b.result, Ok(json!({})));

        // Extension A reads its own key back
        let get_a = dispatcher.dispatch(&ApiCall {
            ext_id: ext_a.to_string(),
            ctx_id: 1,
            api: "storage.local.get".to_string(),
            args: json!(["secret"]),
            call_id: 3,
        });
        assert_eq!(get_a.result, Ok(json!({ "secret": "only-for-a" })));
    }

    #[test]
    fn test_unregistered_extension_and_unknown_api_errors() {
        let mut dispatcher = ApiDispatcher::new();
        let out = dispatcher.dispatch(&ApiCall {
            ext_id: "missing".to_string(),
            ctx_id: 1,
            api: "runtime.getId".to_string(),
            args: json!([]),
            call_id: 99,
        });
        assert_eq!(
            out.result,
            Err(ApiError::ExtensionNotRegistered("missing".to_string()))
        );

        let ext_id = "cccccccccccccccccccccccccccccccc";
        dispatcher.register_extension(make_context(ext_id, r#"["storage"]"#));
        let unknown = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "fontSettings.getFont".to_string(),
            args: json!([]),
            call_id: 100,
        });
        assert_eq!(
            unknown.result,
            Err(ApiError::UnknownApi("fontSettings.getFont".to_string()))
        );

        // Unregistering extension revokes dispatch access
        assert!(dispatcher.unregister_extension(ext_id));
        assert!(!dispatcher.unregister_extension(ext_id));
        let after_unreg = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "runtime.getId".to_string(),
            args: json!([]),
            call_id: 101,
        });
        assert_eq!(
            after_unreg.result,
            Err(ApiError::ExtensionNotRegistered(ext_id.to_string()))
        );
    }

    #[test]
    fn test_optional_storage_permission_grant_unlocks_storage() {
        let manifest_raw = r#"{
            "manifest_version": 3,
            "name": "Optional Storage Ext",
            "version": "1.0.0",
            "permissions": [],
            "optional_permissions": ["storage"]
        }"#;
        let manifest = parse_manifest(manifest_raw).expect("valid MV3 manifest");
        let storage = ExtensionStorage::open_in_memory().expect("in-memory storage");
        let ext_id = "dddddddddddddddddddddddddddddddd";
        let ctx = ExtensionContext::new(ext_id, manifest, storage).expect("build context");

        let mut dispatcher = ApiDispatcher::new();
        dispatcher.register_extension(ctx);

        // Denied before optional grant
        let denied = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "storage.local.set".to_string(),
            args: json!([{ "k": 1 }]),
            call_id: 20,
        });
        assert!(matches!(denied.result, Err(ApiError::PermissionDenied(_))));

        // Grant optional "storage" permission via Rust PermissionGate
        let granted = dispatcher
            .get_extension_mut(ext_id)
            .expect("registered context")
            .permissions_mut()
            .grant_optional_api("storage");
        assert!(granted);

        // Now allowed
        let allowed = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "storage.local.set".to_string(),
            args: json!([{ "k": 1 }]),
            call_id: 21,
        });
        assert_eq!(allowed.result, Ok(Value::Null));
        assert_eq!(allowed.events.len(), 1);
    }

    #[test]
    fn test_alarms_permission_gate_and_dispatcher_polling() {
        let mut dispatcher = ApiDispatcher::new();
        dispatcher.set_clock_ms(Some(500_000));
        let no_perm_id = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
        let perm_id = "ffffffffffffffffffffffffffffffff";
        dispatcher.register_extension(make_context(no_perm_id, "[]"));
        dispatcher.register_extension(make_context(perm_id, r#"["alarms"]"#));

        // Denied without "alarms" permission
        let denied = dispatcher.dispatch(&ApiCall {
            ext_id: no_perm_id.to_string(),
            ctx_id: 1,
            api: "alarms.create".to_string(),
            args: json!(["sync", { "delayInMinutes": 1.0 }]),
            call_id: 1,
        });
        assert!(matches!(
            denied.result,
            Err(ApiError::PermissionDenied(PermissionDenied::ApiNotGranted(ref p))) if p == "alarms"
        ));

        // Allowed with "alarms" permission and fires on clock advance
        let created = dispatcher.dispatch(&ApiCall {
            ext_id: perm_id.to_string(),
            ctx_id: 1,
            api: "alarms.create".to_string(),
            args: json!(["sync", { "delayInMinutes": 1.0 }]),
            call_id: 2,
        });
        assert_eq!(created.result, Ok(Value::Null));

        assert!(dispatcher.poll_due_alarms().is_empty());
        dispatcher.set_clock_ms(Some(560_000));
        let fired = dispatcher.poll_due_alarms();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].ext_id, perm_id);
        assert_eq!(fired[0].event_name, "alarms.onAlarm");
        assert_eq!(fired[0].args[0]["name"], json!("sync"));
    }

    #[test]
    fn test_action_click_active_tab_unlock_and_popup_suppression() {
        let manifest_raw = r#"{
            "manifest_version": 3,
            "name": "ActiveTab Action Ext",
            "version": "1.0.0",
            "permissions": ["activeTab"],
            "action": {
                "default_title": "Run on click"
            }
        }"#;
        let manifest = parse_manifest(manifest_raw).expect("valid MV3 manifest");
        let ext_id = "abababababababababababababababab";
        let ctx = ExtensionContext::new(
            ext_id,
            manifest,
            ExtensionStorage::open_in_memory().expect("storage"),
        )
        .expect("context");

        let mut host = InMemoryTabsHost::new();
        let tab_id = host.push_tab("https://example.org/dashboard", "Dashboard", true);

        let mut dispatcher = ApiDispatcher::new();
        dispatcher.set_tabs_host(Box::new(host));
        dispatcher.register_extension(ctx);

        // Before click, tabs.get redacts URL & title
        let before = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "tabs.get".to_string(),
            args: json!([tab_id]),
            call_id: 1,
        });
        assert!(before.result.expect("tabs.get").get("url").is_none());

        // Clicking action grants activeTab for tab_id's origin and emits action.onClicked with full tab info
        let click_event = dispatcher
            .trigger_action_click(ext_id, tab_id)
            .expect("trigger click")
            .expect("no popup -> emits onClicked");
        assert_eq!(click_event.event_name, "action.onClicked");
        assert_eq!(
            click_event.args[0]["url"],
            json!("https://example.org/dashboard")
        );
        assert_eq!(click_event.args[0]["title"], json!("Dashboard"));

        // Setting a popup suppresses action.onClicked on subsequent clicks
        let set_popup = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "action.setPopup".to_string(),
            args: json!([{ "popup": "popup.html", "tabId": tab_id }]),
            call_id: 2,
        });
        assert_eq!(set_popup.result, Ok(Value::Null));
        assert_eq!(
            dispatcher
                .trigger_action_click(ext_id, tab_id)
                .expect("click with popup"),
            None
        );

        // Extension without manifest.action is denied action.* calls
        let no_action_id = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
        dispatcher.register_extension(make_context(no_action_id, "[]"));
        let denied = dispatcher.dispatch(&ApiCall {
            ext_id: no_action_id.to_string(),
            ctx_id: 1,
            api: "action.getTitle".to_string(),
            args: json!([{}]),
            call_id: 3,
        });
        assert!(matches!(
            denied.result,
            Err(ApiError::PermissionDenied(PermissionDenied::ApiNotGranted(ref p))) if p == "action"
        ));
    }

    #[test]
    fn test_active_tab_never_grants_opaque_origins_and_clears_on_navigation_or_close() {
        let manifest_raw = r#"{
            "manifest_version": 3,
            "name": "Opaque Guard Ext",
            "version": "1.0.0",
            "permissions": ["activeTab"],
            "action": { "default_title": "Test" }
        }"#;
        let manifest = parse_manifest(manifest_raw).expect("valid MV3 manifest");
        let ext_id = "abababababababababababababababab";
        let ctx = ExtensionContext::new(
            ext_id,
            manifest,
            ExtensionStorage::open_in_memory().expect("storage"),
        )
        .expect("context");

        let mut host = InMemoryTabsHost::new();
        let opaque_tab = host.push_tab("moonlight://settings", "Settings", false);
        let http_tab = host.push_tab("https://example.org/app", "App", true);

        let mut dispatcher = ApiDispatcher::new();
        dispatcher.set_tabs_host(Box::new(host));
        dispatcher.register_extension(ctx);

        // Clicking on opaque-origin tab MUST NOT grant activeTab ("null") origin
        let opaque_click = dispatcher
            .trigger_action_click(ext_id, opaque_tab)
            .expect("trigger opaque click")
            .expect("emits onClicked");
        assert!(opaque_click.args[0].get("url").is_none());
        assert!(dispatcher
            .get_extension(ext_id)
            .expect("ctx")
            .permissions()
            .active_tab_grants()
            .is_empty());

        // Clicking on https tab grants activeTab; navigating via tabs.update clears the grant
        dispatcher
            .trigger_action_click(ext_id, http_tab)
            .expect("trigger https click");
        assert!(!dispatcher
            .get_extension(ext_id)
            .expect("ctx")
            .permissions()
            .active_tab_grants()
            .is_empty());

        // Set per-tab badge override before navigating & closing
        dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "action.setBadgeText".to_string(),
            args: json!([{ "text": "9", "tabId": http_tab }]),
            call_id: 10,
        });

        let nav = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "tabs.update".to_string(),
            args: json!([http_tab, { "url": "https://other.example/" }]),
            call_id: 11,
        });
        assert!(nav.result.is_ok());
        assert!(dispatcher
            .get_extension(ext_id)
            .expect("ctx")
            .permissions()
            .active_tab_grants()
            .is_empty());

        // Re-grant then close via tabs.remove -> clears both activeTab and per-tab badge override
        dispatcher
            .trigger_action_click(ext_id, http_tab)
            .expect("re-grant");
        let rm = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "tabs.remove".to_string(),
            args: json!([http_tab]),
            call_id: 12,
        });
        assert_eq!(rm.result, Ok(Value::Null));
        let ext = dispatcher.get_extension(ext_id).expect("ctx");
        assert!(ext.permissions().active_tab_grants().is_empty());
        assert_eq!(
            ext.action()
                .expect("action")
                .effective_badge_text(Some(http_tab)),
            ""
        );
    }

    #[test]
    fn test_invalid_manifest_popup_rejected_and_tabs_host_unavailable() {
        let bad_manifest_raw = r#"{
            "manifest_version": 3,
            "name": "Bad Popup Ext",
            "version": "1.0.0",
            "action": { "default_popup": "../escape.html" }
        }"#;
        let bad_manifest = parse_manifest(bad_manifest_raw).expect("valid MV3 JSON");
        let res = ExtensionContext::new(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            bad_manifest,
            ExtensionStorage::open_in_memory().expect("storage"),
        );
        assert!(matches!(res, Err(ApiError::InvalidArguments(_))));

        // Tabs call without attached TabsHost returns HostUnavailable
        let mut dispatcher = ApiDispatcher::new();
        let ext_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        dispatcher.register_extension(make_context(ext_id, r#"["tabs","alarms"]"#));
        let out = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "tabs.query".to_string(),
            args: json!([{}]),
            call_id: 1,
        });
        assert!(matches!(out.result, Err(ApiError::HostUnavailable(_))));

        // Exercise alarms.get, getAll, clear, clearAll via ApiDispatcher
        dispatcher.set_clock_ms(Some(1_000_000));
        dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "alarms.create".to_string(),
            args: json!(["a1", { "delayInMinutes": 1.0 }]),
            call_id: 2,
        });
        let got = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "alarms.get".to_string(),
            args: json!(["a1"]),
            call_id: 3,
        });
        assert_eq!(got.result.expect("alarms.get")["name"], json!("a1"));
        let all = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "alarms.getAll".to_string(),
            args: json!([]),
            call_id: 4,
        });
        assert_eq!(
            all.result
                .expect("alarms.getAll")
                .as_array()
                .expect("arr")
                .len(),
            1
        );
        let cleared = dispatcher.dispatch(&ApiCall {
            ext_id: ext_id.to_string(),
            ctx_id: 1,
            api: "alarms.clear".to_string(),
            args: json!(["a1"]),
            call_id: 5,
        });
        assert_eq!(cleared.result, Ok(json!(true)));
    }
}
