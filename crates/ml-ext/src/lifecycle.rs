//! MV3 `EventRouter` and hidden offscreen service worker lifecycle manager (hook H6).
//!
//! Security-sensitive lifecycle module: zero `unwrap()` / `expect()` on untrusted input paths.
//! Keeps `crates/ml-ext` strictly free of `servo` by abstracting hidden offscreen WebView
//! management behind [`OffscreenWorkerHost`].

use crate::ManifestV3;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use thiserror::Error;

/// Default MV3 service worker idle shutdown timeout in milliseconds (30 seconds).
pub const SERVICE_WORKER_IDLE_TIMEOUT_MS: u64 = 30_000;

/// Maximum time a service worker may remain in `Starting` before being terminated as stuck (15 seconds).
pub const SERVICE_WORKER_STARTUP_TIMEOUT_MS: u64 = 15_000;

/// Maximum number of pending events buffered while a service worker is starting.
pub const MAX_PENDING_EVENTS_PER_EXT: usize = 256;

/// Errors returned by [`EventRouter`] and [`OffscreenWorkerHost`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LifecycleError {
    #[error("extension '{0}' is not registered in EventRouter")]
    ExtensionNotRegistered(String),
    #[error("context {0} is not registered in EventRouter")]
    ContextNotRegistered(u64),
    #[error("context {ctx_id} does not belong to extension '{ext_id}'")]
    ContextOwnerMismatch { ext_id: String, ctx_id: u64 },
    #[error("invalid extension id: '{0}'")]
    InvalidExtensionId(String),
    #[error("invalid background.service_worker script path: '{0}'")]
    InvalidWorkerScript(String),
    #[error("invalid event name: '{0}'")]
    InvalidEventName(String),
    #[error("service worker contexts are managed exclusively by EventRouter")]
    ManagedContextKind,
    #[error(
        "pending event queue for extension '{0}' is full (limit {MAX_PENDING_EVENTS_PER_EXT})"
    )]
    PendingQueueFull(String),
    #[error("offscreen worker host error: {0}")]
    HostError(String),
}

/// Kind of live execution context belonging to an extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextKind {
    ServiceWorker,
    ExtensionPage,
    ContentScript,
}

/// Reason reported in `chrome.runtime.onInstalled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallReason {
    Install,
    Update,
    BrowserUpdate,
}

impl InstallReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::BrowserUpdate => "browser_update",
        }
    }
}

/// An event buffered while an extension's service worker is starting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedEvent {
    pub event_name: String,
    pub args: Vec<Value>,
}

/// Observable lifecycle state of an extension's MV3 background service worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceWorkerStatus {
    /// Extension manifest does not declare `background.service_worker`.
    NotConfigured,
    /// Service worker is shut down and consuming zero WebView memory.
    Stopped,
    /// Hidden offscreen WebView has been spawned and is booting.
    Starting {
        ctx_id: u64,
        started_at_ms: u64,
        pending_count: usize,
    },
    /// Service worker is active and handling events.
    Running { ctx_id: u64, last_activity_ms: u64 },
}

/// Engine-agnostic abstraction for Hook H6 (hidden/offscreen WebView service worker host).
///
/// Implemented by `ml-engine-servo` using `OffscreenRenderingContext` in production,
/// and by [`InMemoryWorkerHost`] in unit/integration tests.
pub trait OffscreenWorkerHost {
    /// Spawn a hidden WebView for `ext_id` loading `script_url` (`chrome-extension://<id>/<path>`),
    /// returning a unique context ID.
    fn spawn_worker(&mut self, ext_id: &str, script_url: &str) -> Result<u64, LifecycleError>;

    /// Deliver an extension event over the H5 bridge to the live context `ctx_id`.
    fn deliver_event(
        &mut self,
        ctx_id: u64,
        event_name: &str,
        args: &[Value],
    ) -> Result<(), LifecycleError>;

    /// Terminate the hidden WebView for `ctx_id` (30 s idle timeout, startup timeout, or unload).
    fn terminate_worker(&mut self, ctx_id: u64) -> Result<(), LifecycleError>;
}

/// A recorded event delivery captured by [`InMemoryWorkerHost`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredEvent {
    pub ctx_id: u64,
    pub event_name: String,
    pub args: Vec<Value>,
}

/// Deterministic in-memory [`OffscreenWorkerHost`] for tests and headless harnesses.
#[derive(Debug, Default)]
pub struct InMemoryWorkerHost {
    next_ctx_id: u64,
    pub spawned: Vec<(u64, String, String)>,
    pub delivered: Vec<DeliveredEvent>,
    pub terminated: Vec<u64>,
}

impl InMemoryWorkerHost {
    pub fn new() -> Self {
        Self {
            next_ctx_id: 100,
            spawned: Vec::new(),
            delivered: Vec::new(),
            terminated: Vec::new(),
        }
    }
}

impl OffscreenWorkerHost for InMemoryWorkerHost {
    fn spawn_worker(&mut self, ext_id: &str, script_url: &str) -> Result<u64, LifecycleError> {
        let id = self.next_ctx_id;
        self.next_ctx_id = self.next_ctx_id.saturating_add(1);
        self.spawned
            .push((id, ext_id.to_string(), script_url.to_string()));
        Ok(id)
    }

    fn deliver_event(
        &mut self,
        ctx_id: u64,
        event_name: &str,
        args: &[Value],
    ) -> Result<(), LifecycleError> {
        self.delivered.push(DeliveredEvent {
            ctx_id,
            event_name: event_name.to_string(),
            args: args.to_vec(),
        });
        Ok(())
    }

    fn terminate_worker(&mut self, ctx_id: u64) -> Result<(), LifecycleError> {
        self.terminated.push(ctx_id);
        Ok(())
    }
}

/// Validate `ext_id` and `manifest.background.service_worker`, returning a normalized
/// `chrome-extension://<ext_id>/<path>` URL.
pub fn validate_worker_script_url(
    ext_id: &str,
    raw_script: &str,
) -> Result<String, LifecycleError> {
    if ext_id.is_empty()
        || !ext_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(LifecycleError::InvalidExtensionId(ext_id.to_string()));
    }

    if raw_script.is_empty()
        || raw_script.chars().any(char::is_control)
        || raw_script.contains('\\')
        || raw_script.contains(':')
        || raw_script.contains('?')
        || raw_script.contains('#')
    {
        return Err(LifecycleError::InvalidWorkerScript(raw_script.to_string()));
    }

    let lower = raw_script.to_ascii_lowercase();
    if lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
    {
        return Err(LifecycleError::InvalidWorkerScript(raw_script.to_string()));
    }

    let mut segments: Vec<&str> = Vec::new();
    for seg in raw_script.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(LifecycleError::InvalidWorkerScript(raw_script.to_string()));
        }
        segments.push(seg);
    }

    if segments.is_empty() {
        return Err(LifecycleError::InvalidWorkerScript(raw_script.to_string()));
    }

    Ok(format!(
        "chrome-extension://{ext_id}/{}",
        segments.join("/")
    ))
}

fn validate_event_name(event_name: &str) -> Result<(), LifecycleError> {
    if event_name.is_empty()
        || event_name.chars().any(char::is_control)
        || event_name.chars().any(char::is_whitespace)
    {
        return Err(LifecycleError::InvalidEventName(event_name.to_string()));
    }
    Ok(())
}

fn is_default_wake_event(event_name: &str) -> bool {
    matches!(
        event_name,
        "runtime.onInstalled"
            | "runtime.onStartup"
            | "alarms.onAlarm"
            | "action.onClicked"
            | "storage.onChanged"
            | "runtime.onMessage"
            | "tabs.onMessage"
    )
}

#[derive(Debug)]
enum WorkerSlot {
    NotConfigured,
    Stopped,
    Starting {
        ctx_id: u64,
        started_at_ms: u64,
        pending_events: VecDeque<QueuedEvent>,
    },
    Running {
        ctx_id: u64,
        last_activity_ms: u64,
    },
}

#[derive(Debug)]
struct ExtensionLifecycle {
    worker_script_url: Option<String>,
    worker: WorkerSlot,
    /// Persistent event names registered by the service worker so stopped workers wake on delivery.
    persistent_worker_events: BTreeSet<String>,
}

#[derive(Debug)]
struct ContextRecord {
    ext_id: String,
    kind: ContextKind,
    listeners: BTreeSet<String>,
}

/// Routes extension events to live contexts and manages MV3 service worker wake/idle lifecycle.
#[derive(Debug)]
pub struct EventRouter {
    extensions: BTreeMap<String, ExtensionLifecycle>,
    contexts: HashMap<u64, ContextRecord>,
    idle_timeout_ms: u64,
    startup_timeout_ms: u64,
}

impl Default for EventRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl EventRouter {
    /// Create a new [`EventRouter`] with Chrome MV3 defaults (30 s idle timeout, 15 s startup timeout).
    pub fn new() -> Self {
        Self {
            extensions: BTreeMap::new(),
            contexts: HashMap::new(),
            idle_timeout_ms: SERVICE_WORKER_IDLE_TIMEOUT_MS,
            startup_timeout_ms: SERVICE_WORKER_STARTUP_TIMEOUT_MS,
        }
    }

    /// Register an extension from its parsed [`ManifestV3`], validating any declared
    /// `background.service_worker` path before accepting registration.
    pub fn register_extension(
        &mut self,
        ext_id: impl Into<String>,
        manifest: &ManifestV3,
    ) -> Result<(), LifecycleError> {
        let ext_id = ext_id.into();
        if ext_id.is_empty()
            || !ext_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(LifecycleError::InvalidExtensionId(ext_id));
        }

        let (worker_script_url, worker) = match &manifest.background {
            Some(bg) => {
                let url = validate_worker_script_url(&ext_id, &bg.service_worker)?;
                (Some(url), WorkerSlot::Stopped)
            }
            None => (None, WorkerSlot::NotConfigured),
        };

        self.extensions.insert(
            ext_id,
            ExtensionLifecycle {
                worker_script_url,
                worker,
                persistent_worker_events: BTreeSet::new(),
            },
        );
        Ok(())
    }

    /// Unregister an extension, terminating any active service worker and clearing all its contexts.
    pub fn unregister_extension(
        &mut self,
        ext_id: &str,
        host: &mut dyn OffscreenWorkerHost,
    ) -> Result<bool, LifecycleError> {
        let Some(entry) = self.extensions.remove(ext_id) else {
            return Ok(false);
        };

        let active_worker_ctx = match entry.worker {
            WorkerSlot::Starting { ctx_id, .. } | WorkerSlot::Running { ctx_id, .. } => {
                Some(ctx_id)
            }
            WorkerSlot::NotConfigured | WorkerSlot::Stopped => None,
        };

        self.contexts.retain(|_, rec| rec.ext_id != ext_id);

        if let Some(ctx_id) = active_worker_ctx {
            host.terminate_worker(ctx_id)?;
        }
        Ok(true)
    }

    /// Query the current service worker lifecycle status for `ext_id`.
    pub fn worker_status(&self, ext_id: &str) -> Result<ServiceWorkerStatus, LifecycleError> {
        let entry = self
            .extensions
            .get(ext_id)
            .ok_or_else(|| LifecycleError::ExtensionNotRegistered(ext_id.to_string()))?;
        Ok(match &entry.worker {
            WorkerSlot::NotConfigured => ServiceWorkerStatus::NotConfigured,
            WorkerSlot::Stopped => ServiceWorkerStatus::Stopped,
            WorkerSlot::Starting {
                ctx_id,
                started_at_ms,
                pending_events,
            } => ServiceWorkerStatus::Starting {
                ctx_id: *ctx_id,
                started_at_ms: *started_at_ms,
                pending_count: pending_events.len(),
            },
            WorkerSlot::Running {
                ctx_id,
                last_activity_ms,
            } => ServiceWorkerStatus::Running {
                ctx_id: *ctx_id,
                last_activity_ms: *last_activity_ms,
            },
        })
    }

    /// Register a non-worker context (popup, options page, tab page, or content script).
    pub fn register_context(
        &mut self,
        ext_id: &str,
        ctx_id: u64,
        kind: ContextKind,
    ) -> Result<(), LifecycleError> {
        if kind == ContextKind::ServiceWorker {
            return Err(LifecycleError::ManagedContextKind);
        }
        if !self.extensions.contains_key(ext_id) {
            return Err(LifecycleError::ExtensionNotRegistered(ext_id.to_string()));
        }
        if self.contexts.contains_key(&ctx_id) {
            return Err(LifecycleError::ContextOwnerMismatch {
                ext_id: ext_id.to_string(),
                ctx_id,
            });
        }
        self.contexts.insert(
            ctx_id,
            ContextRecord {
                ext_id: ext_id.to_string(),
                kind,
                listeners: BTreeSet::new(),
            },
        );
        Ok(())
    }

    /// Unregister a live context when its WebView/page closes.
    pub fn unregister_context(&mut self, ext_id: &str, ctx_id: u64) -> Result<(), LifecycleError> {
        let Some(rec) = self.contexts.get(&ctx_id) else {
            return Err(LifecycleError::ContextNotRegistered(ctx_id));
        };
        if rec.ext_id != ext_id {
            return Err(LifecycleError::ContextOwnerMismatch {
                ext_id: ext_id.to_string(),
                ctx_id,
            });
        }
        let removed = self.contexts.remove(&ctx_id);
        if let Some(record) = removed {
            if record.kind == ContextKind::ServiceWorker {
                if let Some(entry) = self.extensions.get_mut(ext_id) {
                    if matches!(
                        entry.worker,
                        WorkerSlot::Starting { ctx_id: id, .. }
                            | WorkerSlot::Running { ctx_id: id, .. }
                            if id == ctx_id
                    ) {
                        entry.worker = WorkerSlot::Stopped;
                    }
                }
            }
        }
        Ok(())
    }

    /// Register an event listener for `(ext_id, ctx_id)`.
    /// Listeners registered by a `ServiceWorker` are persisted so future events wake the worker.
    pub fn register_listener(
        &mut self,
        ext_id: &str,
        ctx_id: u64,
        event_name: &str,
    ) -> Result<(), LifecycleError> {
        validate_event_name(event_name)?;
        let Some(rec) = self.contexts.get_mut(&ctx_id) else {
            return Err(LifecycleError::ContextNotRegistered(ctx_id));
        };
        if rec.ext_id != ext_id {
            return Err(LifecycleError::ContextOwnerMismatch {
                ext_id: ext_id.to_string(),
                ctx_id,
            });
        }
        rec.listeners.insert(event_name.to_string());
        if rec.kind == ContextKind::ServiceWorker {
            if let Some(entry) = self.extensions.get_mut(ext_id) {
                entry
                    .persistent_worker_events
                    .insert(event_name.to_string());
            }
        }
        Ok(())
    }

    /// Remove an event listener for `(ext_id, ctx_id)`.
    pub fn unregister_listener(
        &mut self,
        ext_id: &str,
        ctx_id: u64,
        event_name: &str,
    ) -> Result<(), LifecycleError> {
        let Some(rec) = self.contexts.get_mut(&ctx_id) else {
            return Err(LifecycleError::ContextNotRegistered(ctx_id));
        };
        if rec.ext_id != ext_id {
            return Err(LifecycleError::ContextOwnerMismatch {
                ext_id: ext_id.to_string(),
                ctx_id,
            });
        }
        rec.listeners.remove(event_name);
        if rec.kind == ContextKind::ServiceWorker {
            if let Some(entry) = self.extensions.get_mut(ext_id) {
                entry.persistent_worker_events.remove(event_name);
            }
        }
        Ok(())
    }

    /// Transition a `Starting` service worker to `Running` and flush all buffered events FIFO.
    /// Returns the number of queued events delivered.
    pub fn mark_worker_ready(
        &mut self,
        ext_id: &str,
        ctx_id: u64,
        now_ms: u64,
        host: &mut dyn OffscreenWorkerHost,
    ) -> Result<usize, LifecycleError> {
        let entry = self
            .extensions
            .get_mut(ext_id)
            .ok_or_else(|| LifecycleError::ExtensionNotRegistered(ext_id.to_string()))?;

        let pending = match &mut entry.worker {
            WorkerSlot::Starting {
                ctx_id: starting_id,
                pending_events,
                ..
            } if *starting_id == ctx_id => std::mem::take(pending_events),
            _ => {
                return Err(LifecycleError::ContextOwnerMismatch {
                    ext_id: ext_id.to_string(),
                    ctx_id,
                });
            }
        };

        entry.worker = WorkerSlot::Running {
            ctx_id,
            last_activity_ms: now_ms,
        };

        let mut delivered_count = 0usize;
        for ev in pending {
            host.deliver_event(ctx_id, &ev.event_name, &ev.args)?;
            delivered_count = delivered_count.saturating_add(1);
        }
        Ok(delivered_count)
    }

    /// Record extension activity (e.g. an incoming `chrome.*` API call) to reset the 30 s idle timer.
    pub fn record_activity(&mut self, ext_id: &str, now_ms: u64) -> Result<(), LifecycleError> {
        let entry = self
            .extensions
            .get_mut(ext_id)
            .ok_or_else(|| LifecycleError::ExtensionNotRegistered(ext_id.to_string()))?;
        if let WorkerSlot::Running {
            last_activity_ms, ..
        } = &mut entry.worker
        {
            *last_activity_ms = (*last_activity_ms).max(now_ms);
        }
        Ok(())
    }

    /// Dispatch an event to all matching live contexts of `ext_id`, waking its service worker
    /// via `host` if stopped and eligible.
    pub fn dispatch_event(
        &mut self,
        ext_id: &str,
        event_name: &str,
        args: Vec<Value>,
        now_ms: u64,
        host: &mut dyn OffscreenWorkerHost,
    ) -> Result<(), LifecycleError> {
        validate_event_name(event_name)?;
        if !self.extensions.contains_key(ext_id) {
            return Err(LifecycleError::ExtensionNotRegistered(ext_id.to_string()));
        }

        // 1. Deliver immediately to live non-worker contexts (popups, options, content scripts).
        let mut page_targets: Vec<u64> = self
            .contexts
            .iter()
            .filter_map(|(&ctx_id, rec)| {
                if rec.ext_id == ext_id
                    && rec.kind != ContextKind::ServiceWorker
                    && rec.listeners.contains(event_name)
                {
                    Some(ctx_id)
                } else {
                    None
                }
            })
            .collect();
        page_targets.sort_unstable();
        for ctx_id in page_targets {
            host.deliver_event(ctx_id, event_name, &args)?;
        }

        // 2. Route to service worker (deliver if running, queue if starting, spawn if stopped).
        let Some(entry) = self.extensions.get_mut(ext_id) else {
            return Ok(());
        };
        let Some(script_url) = entry.worker_script_url.clone() else {
            return Ok(());
        };

        let interested = is_default_wake_event(event_name)
            || entry.persistent_worker_events.contains(event_name);

        match &mut entry.worker {
            WorkerSlot::NotConfigured => {}
            WorkerSlot::Running {
                ctx_id,
                last_activity_ms,
            } => {
                let worker_ctx = *ctx_id;
                let has_live_listener = self
                    .contexts
                    .get(&worker_ctx)
                    .is_some_and(|c| c.listeners.contains(event_name));
                if interested || has_live_listener {
                    *last_activity_ms = (*last_activity_ms).max(now_ms);
                    host.deliver_event(worker_ctx, event_name, &args)?;
                }
            }
            WorkerSlot::Starting { pending_events, .. } => {
                if interested {
                    if pending_events.len() >= MAX_PENDING_EVENTS_PER_EXT {
                        return Err(LifecycleError::PendingQueueFull(ext_id.to_string()));
                    }
                    pending_events.push_back(QueuedEvent {
                        event_name: event_name.to_string(),
                        args,
                    });
                }
            }
            WorkerSlot::Stopped => {
                if interested {
                    let ctx_id = host.spawn_worker(ext_id, &script_url)?;
                    if self.contexts.contains_key(&ctx_id) {
                        let _ = host.terminate_worker(ctx_id);
                        return Err(LifecycleError::HostError(format!(
                            "host returned duplicate context id {ctx_id}"
                        )));
                    }
                    self.contexts.insert(
                        ctx_id,
                        ContextRecord {
                            ext_id: ext_id.to_string(),
                            kind: ContextKind::ServiceWorker,
                            listeners: BTreeSet::new(),
                        },
                    );
                    let mut pending_events = VecDeque::new();
                    pending_events.push_back(QueuedEvent {
                        event_name: event_name.to_string(),
                        args,
                    });
                    entry.worker = WorkerSlot::Starting {
                        ctx_id,
                        started_at_ms: now_ms,
                        pending_events,
                    };
                }
            }
        }

        Ok(())
    }

    /// Emit `chrome.runtime.onInstalled` for `ext_id`.
    pub fn emit_installed(
        &mut self,
        ext_id: &str,
        reason: InstallReason,
        previous_version: Option<&str>,
        now_ms: u64,
        host: &mut dyn OffscreenWorkerHost,
    ) -> Result<(), LifecycleError> {
        let mut details = serde_json::Map::new();
        details.insert(
            "reason".to_string(),
            Value::String(reason.as_str().to_string()),
        );
        if let Some(prev) = previous_version {
            details.insert(
                "previousVersion".to_string(),
                Value::String(prev.to_string()),
            );
        }
        self.dispatch_event(
            ext_id,
            "runtime.onInstalled",
            vec![Value::Object(details)],
            now_ms,
            host,
        )
    }

    /// Emit `chrome.runtime.onStartup` for `ext_id`.
    pub fn emit_startup(
        &mut self,
        ext_id: &str,
        now_ms: u64,
        host: &mut dyn OffscreenWorkerHost,
    ) -> Result<(), LifecycleError> {
        self.dispatch_event(ext_id, "runtime.onStartup", Vec::new(), now_ms, host)
    }

    /// Terminate service workers that have been idle for >= 30 s (or stuck in `Starting` >= 15 s).
    /// Returns the list of extension IDs whose workers were terminated.
    pub fn tick_idle(
        &mut self,
        now_ms: u64,
        host: &mut dyn OffscreenWorkerHost,
    ) -> Result<Vec<String>, LifecycleError> {
        let mut to_terminate: Vec<(String, u64)> = Vec::new();
        for (ext_id, entry) in &self.extensions {
            match entry.worker {
                WorkerSlot::Running {
                    ctx_id,
                    last_activity_ms,
                } if now_ms.saturating_sub(last_activity_ms) >= self.idle_timeout_ms => {
                    to_terminate.push((ext_id.clone(), ctx_id));
                }
                WorkerSlot::Starting {
                    ctx_id,
                    started_at_ms,
                    ..
                } if now_ms.saturating_sub(started_at_ms) >= self.startup_timeout_ms => {
                    to_terminate.push((ext_id.clone(), ctx_id));
                }
                _ => {}
            }
        }

        let mut terminated = Vec::with_capacity(to_terminate.len());
        let mut first_err: Option<LifecycleError> = None;

        for (ext_id, ctx_id) in to_terminate {
            self.contexts.remove(&ctx_id);
            if let Some(entry) = self.extensions.get_mut(&ext_id) {
                entry.worker = WorkerSlot::Stopped;
            }
            match host.terminate_worker(ctx_id) {
                Ok(()) => terminated.push(ext_id),
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }

        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(terminated)
    }

    /// Build a standard `runtime.onStartup` detail payload helper for callers.
    pub fn startup_event_payload() -> Value {
        json!([])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_manifest;

    fn worker_manifest(script: &str) -> ManifestV3 {
        let raw = format!(
            r#"{{
                "manifest_version": 3,
                "name": "Worker Ext",
                "version": "1.0.0",
                "background": {{ "service_worker": "{script}" }}
            }}"#
        );
        parse_manifest(&raw).expect("valid MV3 JSON")
    }

    #[test]
    fn test_worker_script_validation_rejects_unsafe_paths() {
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(
            validate_worker_script_url(ext_id, "bg/worker.js").expect("valid"),
            format!("chrome-extension://{ext_id}/bg/worker.js")
        );
        assert_eq!(
            validate_worker_script_url(ext_id, "/sw.js").expect("leading slash"),
            format!("chrome-extension://{ext_id}/sw.js")
        );

        let bad_scripts = [
            "",
            "../escape.js",
            "a/../../escape.js",
            "https://evil.example/sw.js",
            "bg\\sw.js",
            "sw\t.js",
            "sw.js?x=1",
            "%2e%2e/sw.js",
        ];
        let mut router = EventRouter::new();
        for bad in bad_scripts {
            let manifest = worker_manifest(bad);
            assert!(
                matches!(
                    router.register_extension(ext_id, &manifest),
                    Err(LifecycleError::InvalidWorkerScript(_))
                ),
                "worker script '{bad}' must be rejected"
            );
        }
    }

    #[test]
    fn test_wake_queue_flush_activity_reset_and_30s_idle_shutdown() {
        let mut router = EventRouter::new();
        let mut host = InMemoryWorkerHost::new();
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        router
            .register_extension(ext_id, &worker_manifest("sw.js"))
            .expect("register");

        assert_eq!(
            router.worker_status(ext_id).expect("status"),
            ServiceWorkerStatus::Stopped
        );

        // Emit runtime.onInstalled -> spawns hidden worker and buffers event
        router
            .emit_installed(ext_id, InstallReason::Install, None, 1_000, &mut host)
            .expect("emit_installed");
        let worker_ctx = match router.worker_status(ext_id).expect("starting status") {
            ServiceWorkerStatus::Starting {
                ctx_id,
                pending_count,
                ..
            } => {
                assert_eq!(pending_count, 1);
                ctx_id
            }
            other => panic!("expected Starting, got {other:?}"),
        };
        assert_eq!(host.spawned.len(), 1);
        assert!(host.delivered.is_empty());

        // Second event while Starting queues behind first
        router
            .dispatch_event(
                ext_id,
                "alarms.onAlarm",
                vec![json!({"name": "a1"})],
                1_200,
                &mut host,
            )
            .expect("queue alarm");

        // Mark worker ready -> flushes both events in FIFO order
        let flushed = router
            .mark_worker_ready(ext_id, worker_ctx, 1_500, &mut host)
            .expect("mark ready");
        assert_eq!(flushed, 2);
        assert_eq!(host.delivered.len(), 2);
        assert_eq!(host.delivered[0].event_name, "runtime.onInstalled");
        assert_eq!(host.delivered[0].args[0]["reason"], json!("install"));
        assert_eq!(host.delivered[1].event_name, "alarms.onAlarm");

        // Activity at 20s keeps worker alive at 45s (only 25s idle)
        router.record_activity(ext_id, 20_000).expect("activity");
        assert!(router
            .tick_idle(45_000, &mut host)
            .expect("tick 45s")
            .is_empty());

        // At 50s (30s since last activity at 20s), worker shuts down
        let stopped = router.tick_idle(50_000, &mut host).expect("tick 50s");
        assert_eq!(stopped, vec![ext_id.to_string()]);
        assert_eq!(host.terminated, vec![worker_ctx]);
        assert_eq!(
            router.worker_status(ext_id).expect("status after idle"),
            ServiceWorkerStatus::Stopped
        );

        // Subsequent event cleanly wakes a new worker
        router
            .emit_startup(ext_id, 60_000, &mut host)
            .expect("re-wake on startup");
        assert_eq!(host.spawned.len(), 2);
        assert!(matches!(
            router.worker_status(ext_id).expect("re-starting"),
            ServiceWorkerStatus::Starting { .. }
        ));
    }

    #[test]
    fn test_cross_extension_isolation_and_extension_page_delivery() {
        let mut router = EventRouter::new();
        let mut host = InMemoryWorkerHost::new();
        let ext_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let ext_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        router
            .register_extension(ext_a, &worker_manifest("sw.js"))
            .expect("register A");
        router
            .register_extension(ext_b, &worker_manifest("sw.js"))
            .expect("register B");

        // Register popup page context for ext_a
        router
            .register_context(ext_a, 10, ContextKind::ExtensionPage)
            .expect("register popup");
        router
            .register_listener(ext_a, 10, "storage.onChanged")
            .expect("register listener");

        // ext_b cannot hijack ext_a's context 10
        assert!(matches!(
            router.register_listener(ext_b, 10, "storage.onChanged"),
            Err(LifecycleError::ContextOwnerMismatch { .. })
        ));
        assert!(matches!(
            router.unregister_context(ext_b, 10),
            Err(LifecycleError::ContextOwnerMismatch { .. })
        ));

        // Dispatching storage.onChanged on ext_a delivers to popup 10 and wakes ext_a's worker only
        router
            .dispatch_event(
                ext_a,
                "storage.onChanged",
                vec![json!({"k": {"newValue": 1}}), json!("local")],
                1_000,
                &mut host,
            )
            .expect("dispatch");
        assert_eq!(host.delivered.len(), 1);
        assert_eq!(host.delivered[0].ctx_id, 10);
        assert_eq!(
            router.worker_status(ext_b).expect("ext_b untouched"),
            ServiceWorkerStatus::Stopped
        );
    }

    #[test]
    fn test_pending_queue_cap_stuck_startup_and_unregister_cleanup() {
        let mut router = EventRouter::new();
        let mut host = InMemoryWorkerHost::new();
        let ext_id = "cccccccccccccccccccccccccccccccc";
        router
            .register_extension(ext_id, &worker_manifest("sw.js"))
            .expect("register");

        // Fill pending queue to MAX_PENDING_EVENTS_PER_EXT while worker stays Starting
        for i in 0..MAX_PENDING_EVENTS_PER_EXT {
            router
                .dispatch_event(
                    ext_id,
                    "alarms.onAlarm",
                    vec![json!({"i": i})],
                    1_000,
                    &mut host,
                )
                .expect("within pending cap");
        }
        assert!(matches!(
            router.dispatch_event(ext_id, "alarms.onAlarm", vec![json!({})], 1_000, &mut host),
            Err(LifecycleError::PendingQueueFull(_))
        ));

        // Stuck Starting worker past 15s startup timeout is terminated on tick_idle
        let timed_out = router
            .tick_idle(1_000 + SERVICE_WORKER_STARTUP_TIMEOUT_MS, &mut host)
            .expect("startup timeout");
        assert_eq!(timed_out, vec![ext_id.to_string()]);
        assert_eq!(
            router.worker_status(ext_id).expect("reset to stopped"),
            ServiceWorkerStatus::Stopped
        );

        // Wake again and unregister -> terminates active worker cleanly
        router
            .emit_startup(ext_id, 50_000, &mut host)
            .expect("wake before unregister");
        let active_ctx = match router.worker_status(ext_id).expect("status") {
            ServiceWorkerStatus::Starting { ctx_id, .. } => ctx_id,
            other => panic!("expected Starting, got {other:?}"),
        };
        assert!(router
            .unregister_extension(ext_id, &mut host)
            .expect("unregister"));
        assert!(host.terminated.contains(&active_ctx));
        assert!(matches!(
            router.worker_status(ext_id),
            Err(LifecycleError::ExtensionNotRegistered(_))
        ));
    }
}
