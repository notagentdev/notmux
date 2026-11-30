//! Orchestration lives in `notmux-orchestration` (no GPUI): the `notmux` CLI
//! binary runs it in the session server. Only [`app_host`] is app code.

pub mod app_host;
