//! MV3 `EventRouter` and hidden offscreen service worker lifecycle manager (hook H6).
//!
//! Security-sensitive lifecycle module: zero `unwrap()` / `expect()` on untrusted input paths.
//! Keeps `crates/ml-ext` strictly free of `servo` by abstracting hidden offscreen WebView
//! management behind [`OffscreenWorkerHost`].

use crate::ManifestV3;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use thiserror::Error;
use url::Url;

/// Default MV3 service worker idle shutdown timeout in milliseconds (30 seconds).
pub const SERVICE_WORKER_IDLE_TIMEOUT_MS: u64 = 30_000;

/// Maximum time a service worker may remain in `Starting` before being terminated as stuck (15 seconds).
pub const SERVICE_WORKER_STARTUP_TIMEOUT_MS: u64 = 15_000;

/// Maximum number of pending events buffered while a service worker is starting.
pub const MAX_PENDING_EVENTS_PER_EXT: usize = 256;

/// Maximum number of distinct event listeners per context (and persistent worker set).
pub const MAX_LISTENERS_PER_CONTEXT: usize = 128;

/// Maximum allowed byte length of an extension event name.
pub const MAX_EVENT_NAME_LEN: usize = 128;

/// Errors returned by [`EventRouter`] and [`OffscreenWorkerHost`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LifecycleError {
    #[error("extension '{0}' is not registered in EventRouter")]
    ExtensionNotRegistered(String),
    #[error("extension '{0}' is already registered; unregister it before re-registering")]
    ExtensionAlreadyRegistered(String),
    #[error("context {0} is not registered in EventRouter")]
    ContextNotRegistered(u64),
    #[error("context {0} is already registered")]
    ContextAlreadyRegistered(u64),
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
    #[error("listener limit exceeded for '{0}' (limit {MAX_LISTENERS_PER_CONTEXT})")]
    ListenerLimitExceeded(String),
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

fn validate_extension_id(ext_id: &str) -> Result<(), LifecycleError> {
    if ext_id.is_empty()
        || !ext_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(LifecycleError::InvalidExtensionId(ext_id.to_string()));
    }
    Ok(())
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or("");
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validate `ext_id` and `manifest.background.service_worker`, returning a normalized
/// `chrome-extension://<ext_id>/<path>` URL verified with [`url::Url::parse`].
pub fn validate_worker_script_url(
    ext_id: &str,
    raw_script: &str,
) -> Result<String, LifecycleError> {
    validate_extension_id(ext_id)?;

    if raw_script.is_empty()
        || raw_script.chars().any(char::is_control)
        || raw_script.contains('\\')
        || raw_script.contains(':')
        || raw_script.contains('?')
        || raw_script.contains('#')
        || raw_script.contains('%')
    {
        return Err(LifecycleError::InvalidWorkerScript(raw_script.to_string()));
    }

    let mut segments: Vec<&str> = Vec::new();
    for seg in raw_script.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".."
            || seg.trim().is_empty()
            || seg.ends_with('.')
            || seg.ends_with(' ')
            || seg.starts_with(' ')
            || is_windows_reserved_name(seg)
        {
            return Err(LifecycleError::InvalidWorkerScript(raw_script.to_string()));
        }
        segments.push(seg);
    }

    if segments.is_empty() {
        return Err(LifecycleError::InvalidWorkerScript(raw_script.to_string()));
    }

    let candidate = format!("chrome-extension://{ext_id}/{}", segments.join("/"));
    let parsed = Url::parse(&candidate)
        .map_err(|_| LifecycleError::InvalidWorkerScript(raw_script.to_string()))?;
    if parsed.scheme() != "chrome-extension"
        || !parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(ext_id))
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(LifecycleError::InvalidWorkerScript(raw_script.to_string()));
    }

    Ok(parsed.to_string())
}

/// Validate an extension event name as a bounded dotted ASCII identifier
/// (e.g. `storage.onChanged`, `runtime.onInstalled`), rejecting JS punctuation and control chars.
fn validate_event_name(event_name: &str) -> Result<(), LifecycleError> {
    if event_name.is_empty() || event_name.len() > MAX_EVENT_NAME_LEN {
        return Err(LifecycleError::InvalidEventName(event_name.to_string()));
    }
    let mut parts = event_name.split('.');
    let mut count = 0usize;
    for part in &mut parts {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(LifecycleError::InvalidEventName(event_name.to_string()));
        }
        count = count.saturating_add(1);
    }
    if count < 2 {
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
    ///
    /// Rejects duplicate registration (`ExtensionAlreadyRegistered`) so active service workers
    /// cannot be orphaned without first calling [`Self::unregister_extension`].
    pub fn register_extension(
        &mut self,
        ext_id: impl Into<String>,
        manifest: &ManifestV3,
    ) -> Result<(), LifecycleError> {
        let ext_id = ext_id.into();
        validate_extension_id(&ext_id)?;

        if self.extensions.contains_key(&ext_id) {
            return Err(LifecycleError::ExtensionAlreadyRegistered(ext_id));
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
        if let Some(existing) = self.contexts.get(&ctx_id) {
            if existing.ext_id == ext_id {
                return Err(LifecycleError::ContextAlreadyRegistered(ctx_id));
            }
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
    /// Listeners registered by a `ServiceWorker` are persisted (up to [`MAX_LISTENERS_PER_CONTEXT`])
    /// so future events wake the worker even after 30 s idle shutdown.
    pub fn register_listener(
        &mut self,
        ext_id: &str,
        ctx_id: u64,
        event_name: &str,
    ) -> Result<(), LifecycleError> {
        validate_event_name(event_name)?;
        let Some(rec) = self.contexts.get(&ctx_id) else {
            return Err(LifecycleError::ContextNotRegistered(ctx_id));
        };
        if rec.ext_id != ext_id {
            return Err(LifecycleError::ContextOwnerMismatch {
                ext_id: ext_id.to_string(),
                ctx_id,
            });
        }
        if !rec.listeners.contains(event_name) && rec.listeners.len() >= MAX_LISTENERS_PER_CONTEXT {
            return Err(LifecycleError::ListenerLimitExceeded(format!(
                "context {ctx_id}"
            )));
        }
        let is_worker = rec.kind == ContextKind::ServiceWorker;
        if is_worker {
            if let Some(entry) = self.extensions.get(ext_id) {
                if !entry.persistent_worker_events.contains(event_name)
                    && entry.persistent_worker_events.len() >= MAX_LISTENERS_PER_CONTEXT
                {
                    return Err(LifecycleError::ListenerLimitExceeded(ext_id.to_string()));
                }
            }
        }

        if let Some(rec_mut) = self.contexts.get_mut(&ctx_id) {
            rec_mut.listeners.insert(event_name.to_string());
        }
        if is_worker {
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
        rec.listeners.remove(event_name);
        if rec.kind == ContextKind::ServiceWorker {
            if let Some(entry) = self.extensions.get_mut(ext_id) {
                entry.persistent_worker_events.remove(event_name);
            }
        }
        Ok(())
    }

    /// Transition a `Starting` service worker to `Running` and flush all buffered events FIFO.
    /// Delivers all remaining queued events best-effort even if one delivery fails, returning
    /// the first host error if any delivery failed, or the delivered count on full success.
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
        let mut first_err: Option<LifecycleError> = None;
        for ev in pending {
            match host.deliver_event(ctx_id, &ev.event_name, &ev.args) {
                Ok(()) => delivered_count = delivered_count.saturating_add(1),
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
    ///
    /// A delivery failure to one stale page context does not prevent delivery to remaining
    /// contexts or waking the service worker; the first host error (if any) is returned after
    /// all targets are attempted.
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

        let mut first_err: Option<LifecycleError> = None;

        // 1. Deliver best-effort to all live non-worker contexts (popups, options, content scripts).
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
            if let Err(err) = host.deliver_event(ctx_id, event_name, &args) {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }

        // 2. Route to service worker (deliver if running, queue if starting, spawn if stopped).
        if let Some(entry) = self.extensions.get_mut(ext_id) {
            if let Some(script_url) = entry.worker_script_url.clone() {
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
                            match host.deliver_event(worker_ctx, event_name, &args) {
                                Ok(()) => {
                                    *last_activity_ms = (*last_activity_ms).max(now_ms);
                                }
                                Err(err) => {
                                    if first_err.is_none() {
                                        first_err = Some(err);
                                    }
                                }
                            }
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
                                // Do NOT terminate `ctx_id`: it belongs to an already-live context.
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
            }
        }

        if let Some(err) = first_err {
            return Err(err);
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_manifest;
    use serde_json::json;

    fn worker_manifest(script: &str) -> ManifestV3 {
        let raw = json!({
            "manifest_version": 3,
            "name": "Worker Ext",
            "version": "1.0.0",
            "background": { "service_worker": script }
        })
        .to_string();
        parse_manifest(&raw).expect("valid MV3 JSON")
    }

    fn page_only_manifest() -> ManifestV3 {
        let raw = json!({
            "manifest_version": 3,
            "name": "Page Only Ext",
            "version": "1.0.0"
        })
        .to_string();
        parse_manifest(&raw).expect("valid MV3 JSON")
    }

    #[test]
    fn test_worker_script_and_id_and_event_name_validation() {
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
            "sw.js%3fx=1",
            "%2e%2e/sw.js",
            "sw.js.",
            "CON.js",
            "   ",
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

        // Invalid extension IDs rejected
        for bad_id in ["", "good@evil.com", "a/b", "bad\nid"] {
            assert!(matches!(
                router.register_extension(bad_id, &page_only_manifest()),
                Err(LifecycleError::InvalidExtensionId(_))
            ));
        }

        // Invalid event names rejected (JS injection punctuation, single segment, empty)
        router
            .register_extension(ext_id, &page_only_manifest())
            .expect("register");
        router
            .register_context(ext_id, 1, ContextKind::ExtensionPage)
            .expect("ctx");
        for bad_ev in [
            "",
            "noDot",
            "runtime.onMessage();alert(1)",
            "runtime.'quote'",
            "a..b",
        ] {
            assert!(
                matches!(
                    router.register_listener(ext_id, 1, bad_ev),
                    Err(LifecycleError::InvalidEventName(_))
                ),
                "event name '{bad_ev}' must be rejected"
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

        // Duplicate registration must fail so active workers are never orphaned
        assert_eq!(
            router.register_extension(ext_id, &worker_manifest("sw.js")),
            Err(LifecycleError::ExtensionAlreadyRegistered(
                ext_id.to_string()
            ))
        );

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

        // Register persistent custom listener on the service worker
        router
            .register_listener(ext_id, worker_ctx, "tabs.onUpdated")
            .expect("register persistent worker listener");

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

        // Non-registered custom event does NOT wake stopped worker
        router
            .dispatch_event(ext_id, "tabs.onRemoved", vec![json!(1)], 55_000, &mut host)
            .expect("unsubscribed event");
        assert_eq!(host.spawned.len(), 1);

        // Persistent custom listener ("tabs.onUpdated") DOES wake stopped worker
        router
            .dispatch_event(ext_id, "tabs.onUpdated", vec![json!(1)], 60_000, &mut host)
            .expect("wake on persistent listener");
        assert_eq!(host.spawned.len(), 2);
        let worker_ctx_2 = match router.worker_status(ext_id).expect("re-starting") {
            ServiceWorkerStatus::Starting { ctx_id, .. } => ctx_id,
            other => panic!("expected Starting, got {other:?}"),
        };

        // Unregistering persistent listener stops future wakes after worker stops
        router
            .mark_worker_ready(ext_id, worker_ctx_2, 61_000, &mut host)
            .expect("ready 2");
        router
            .unregister_listener(ext_id, worker_ctx_2, "tabs.onUpdated")
            .expect("unregister listener");
        router
            .unregister_context(ext_id, worker_ctx_2)
            .expect("unregister worker ctx");
        assert_eq!(
            router.worker_status(ext_id).expect("stopped on ctx close"),
            ServiceWorkerStatus::Stopped
        );
        router
            .dispatch_event(ext_id, "tabs.onUpdated", vec![json!(2)], 62_000, &mut host)
            .expect("no wake after unregister");
        assert_eq!(host.spawned.len(), 2);
    }

    #[test]
    fn test_cross_extension_isolation_page_only_and_mark_ready_guard() {
        let mut router = EventRouter::new();
        let mut host = InMemoryWorkerHost::new();
        let ext_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let ext_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let ext_page_only = "dddddddddddddddddddddddddddddddd";
        router
            .register_extension(ext_a, &worker_manifest("sw.js"))
            .expect("register A");
        router
            .register_extension(ext_b, &worker_manifest("sw.js"))
            .expect("register B");
        router
            .register_extension(ext_page_only, &page_only_manifest())
            .expect("register page-only");

        assert_eq!(
            router.worker_status(ext_page_only).expect("status"),
            ServiceWorkerStatus::NotConfigured
        );

        // Register popup page context for ext_a & ext_page_only
        router
            .register_context(ext_a, 10, ContextKind::ExtensionPage)
            .expect("register popup");
        assert_eq!(
            router.register_context(ext_a, 10, ContextKind::ExtensionPage),
            Err(LifecycleError::ContextAlreadyRegistered(10))
        );
        router
            .register_listener(ext_a, 10, "storage.onChanged")
            .expect("register listener");

        router
            .register_context(ext_page_only, 20, ContextKind::ExtensionPage)
            .expect("register page-only popup");
        router
            .register_listener(ext_page_only, 20, "storage.onChanged")
            .expect("register page-only listener");

        // ext_b cannot hijack ext_a's context 10
        assert!(matches!(
            router.register_listener(ext_b, 10, "storage.onChanged"),
            Err(LifecycleError::ContextOwnerMismatch { .. })
        ));
        assert!(matches!(
            router.unregister_context(ext_b, 10),
            Err(LifecycleError::ContextOwnerMismatch { .. })
        ));

        // Dispatching storage.onChanged on ext_a wakes ext_a's worker only
        router
            .dispatch_event(
                ext_a,
                "storage.onChanged",
                vec![json!({"k": {"newValue": 1}}), json!("local")],
                1_000,
                &mut host,
            )
            .expect("dispatch");
        let worker_a = match router.worker_status(ext_a).expect("status") {
            ServiceWorkerStatus::Starting { ctx_id, .. } => ctx_id,
            other => panic!("expected Starting, got {other:?}"),
        };

        // ext_b cannot call mark_worker_ready with ext_a's ctx_id
        assert!(matches!(
            router.mark_worker_ready(ext_b, worker_a, 1_100, &mut host),
            Err(LifecycleError::ContextOwnerMismatch { .. })
        ));

        // Page-only extension delivers to context 20 without spawning any worker
        let spawned_before = host.spawned.len();
        router
            .dispatch_event(
                ext_page_only,
                "storage.onChanged",
                vec![json!({}), json!("local")],
                1_200,
                &mut host,
            )
            .expect("dispatch page-only");
        assert_eq!(host.spawned.len(), spawned_before);
        assert!(host.delivered.iter().any(|d| d.ctx_id == 20));
    }

    #[test]
    fn test_caps_partial_delivery_resilience_stuck_startup_and_unregister() {
        let mut router = EventRouter::new();
        let mut host = InMemoryWorkerHost::new();
        let ext_id = "cccccccccccccccccccccccccccccccc";
        router
            .register_extension(ext_id, &worker_manifest("sw.js"))
            .expect("register");

        // Enforce listener limit per context
        router
            .register_context(ext_id, 5, ContextKind::ExtensionPage)
            .expect("ctx");
        for i in 0..MAX_LISTENERS_PER_CONTEXT {
            router
                .register_listener(ext_id, 5, &format!("custom.event_{i}"))
                .expect("within listener cap");
        }
        assert!(matches!(
            router.register_listener(ext_id, 5, "custom.overflow"),
            Err(LifecycleError::ListenerLimitExceeded(_))
        ));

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

        // Failing delivery to a stale page context must STILL wake the service worker
        struct FailingPageHost {
            inner: InMemoryWorkerHost,
            fail_ctx: u64,
        }
        impl OffscreenWorkerHost for FailingPageHost {
            fn spawn_worker(
                &mut self,
                ext_id: &str,
                script_url: &str,
            ) -> Result<u64, LifecycleError> {
                self.inner.spawn_worker(ext_id, script_url)
            }
            fn deliver_event(
                &mut self,
                ctx_id: u64,
                event_name: &str,
                args: &[Value],
            ) -> Result<(), LifecycleError> {
                if ctx_id == self.fail_ctx {
                    return Err(LifecycleError::HostError("stale popup closed".to_string()));
                }
                self.inner.deliver_event(ctx_id, event_name, args)
            }
            fn terminate_worker(&mut self, ctx_id: u64) -> Result<(), LifecycleError> {
                self.inner.terminate_worker(ctx_id)
            }
        }

        router
            .register_context(ext_id, 6, ContextKind::ExtensionPage)
            .expect("stale popup");
        router
            .register_listener(ext_id, 6, "runtime.onStartup")
            .expect("stale popup listener");
        let mut flaky = FailingPageHost {
            inner: InMemoryWorkerHost::new(),
            fail_ctx: 6,
        };
        let err = router.emit_startup(ext_id, 50_000, &mut flaky);
        assert!(matches!(err, Err(LifecycleError::HostError(_))));
        // Worker MUST still have spawned despite stale popup error
        let active_ctx = match router.worker_status(ext_id).expect("status") {
            ServiceWorkerStatus::Starting { ctx_id, .. } => ctx_id,
            other => panic!("expected Starting despite stale popup, got {other:?}"),
        };

        // Unregister terminates active worker cleanly
        assert!(router
            .unregister_extension(ext_id, &mut flaky)
            .expect("unregister"));
        assert!(flaky.inner.terminated.contains(&active_ctx));
        assert!(matches!(
            router.worker_status(ext_id),
            Err(LifecycleError::ExtensionNotRegistered(_))
        ));
    }
}
