//! Secure Tailscale-authenticated HTTP/SSE web bridge and embedded mobile PWA for `trm`.
//!
//! Depends only on `trm-proto` (never `trm-daemon` or `trm-ui`) so rebuilding or restarting
//! `trm-web` never ends running terminal sessions.

pub mod api;
pub mod assets;
pub mod daemon;
pub mod security;
pub mod server;
pub mod ts_gen;
