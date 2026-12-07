//! Multi-agent orchestration: one root pane directs up to sixteen worker
//! panes. It runs inside the session server ([`server_host`]), as in
//! notherdr; the app and `notmux tui` only show its panes (the app's
//! `orchestration::app_host` puts a run's state on its terminal). No GPUI:
//! the `notmux` CLI binary carries the session server.
//!
//! * [`model`] is the pure state machine. It enforces every rule (root-only
//!   spawn, worker leaf rule, capacity, budget, one active assignment per
//!   worker, immutable results, group-scoped messaging) and never touches
//!   disk, processes, or GPUI.
//! * [`store`] serializes mutations through one writer thread, persists the
//!   document atomically under `<config dir>/orchestration/`, and updates
//!   memory only after the write succeeded.
//! * [`migrate`] lifts the version-2 document of the earlier prototype into
//!   the current layout.
//!
//! The wire contract lives in `notmux_core::orchestration`.

pub mod automation;
pub mod board;
pub mod bootstrap;
pub mod harness;
pub mod layouts;
pub mod migrate;
pub mod path_actions;
pub mod project_ops;
pub mod remote_projects;
pub mod model;
pub mod runtime;
pub mod server_host;
pub mod store;

use notmux_core::orchestration::AgentRequest;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

static RUNTIME: OnceLock<runtime::Runtime> = OnceLock::new();

/// Open the process-wide runtime once, when the session server starts: runs
/// whose terminal `still_running` confirms survived (an upgrade handed them
/// over) keep running; the others are interrupted. Returns the reason when
/// the store cannot be opened; every request then answers `storage_failed`.
pub fn install_keeping(still_running: &dyn Fn(&str) -> bool) -> Result<runtime::Runtime, String> {
    if let Some(existing) = RUNTIME.get() {
        return Ok(existing.clone());
    }
    let vendor = harness::VendorPaths::from_env().map_err(|e| e.to_string())?;
    let (rt, opened) = runtime::Runtime::open_keeping(
        &orchestration_dir(),
        vendor,
        harness::default_search_path(),
        still_running,
    )
    .map_err(|e| e.to_string())?;
    log::info!("orchestration: store opened ({opened:?})");
    let _ = RUNTIME.set(rt.clone());
    Ok(rt)
}

/// `<config dir>/orchestration`: the store, task documents, and per-run
/// files.
pub fn orchestration_dir() -> PathBuf {
    notmux_config::persistence::config_dir().join("orchestration")
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A fresh lowercase UUID, the only ID form the contract accepts.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Key under which a mutating request is remembered: `<caller>/<op>/<id>`.
/// `None` for requests without a request ID.
pub fn request_key(caller_run_id: &str, request: &AgentRequest) -> Option<String> {
    request
        .request_id()
        .map(|id| format!("{caller_run_id}/{}/{id}", request.op()))
}

/// SHA-256 over the serialized request. Two retries with the same ID must
/// carry the same payload; anything else is a conflict, not a retry.
pub fn request_digest(request: &AgentRequest) -> String {
    let bytes = serde_json::to_vec(request).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}
