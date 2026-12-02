//! Rust-side `chrome.*` API dispatcher and namespace handlers.
//!
//! Security-sensitive crate: every `chrome.*` call carries an `ext_id` populated
//! by the Rust host (never trusted from JS) and is permission-checked through
//! [`ml_ext::PermissionGate`] before executing any namespace handler.

pub mod runtime;
pub mod storage;

pub use runtime::normalize_extension_url;
pub use storage::{
    ExtensionStorage, StorageArea, LOCAL_QUOTA_BYTES, SESSION_QUOTA_BYTES, SYNC_QUOTA_BYTES,
    SYNC_QUOTA_BYTES_PER_ITEM,
};

use ml_ext::{ManifestV3, MatchPatternError, PermissionDenied, PermissionGate};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use thiserror::Error;

/// Errors returned by `chrome.*` API dispatch and namespace handlers.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ApiError {
    #[error("permission denied: {0}")]
    PermissionDenied(#[from] PermissionDenied),
    #[error("unknown or unsupported chrome.* API: '{0}'")]
    UnknownApi(String),
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("storage quota exceeded: {0}")]
    QuotaExceeded(String),
    #[error("extension storage error: {0}")]
    Storage(String),
    #[error("extension '{0}' is not registered in ApiDispatcher")]
    ExtensionNotRegistered(String),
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
}

impl ExtensionContext {
    /// Construct a new [`ExtensionContext`] and build its [`PermissionGate`] from `manifest`.
    pub fn new(
        ext_id: impl Into<String>,
        manifest: ManifestV3,
        storage: ExtensionStorage,
    ) -> Result<Self, MatchPatternError> {
        let permissions = PermissionGate::from_manifest(&manifest)?;
        Ok(Self {
            ext_id: ext_id.into(),
            manifest,
            permissions,
            storage,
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
}

/// Central Rust dispatcher enforcing [`PermissionGate`] checks before routing `chrome.*` calls.
#[derive(Default)]
pub struct ApiDispatcher {
    extensions: HashMap<String, ExtensionContext>,
}

impl ApiDispatcher {
    /// Create an empty [`ApiDispatcher`].
    pub fn new() -> Self {
        Self::default()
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
}
