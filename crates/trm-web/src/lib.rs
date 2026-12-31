//! Secure Tailscale-authenticated HTTP/SSE web bridge and embedded mobile PWA for `trm`.
//!
//! Depends only on `trm-proto` (never `trm-daemon` or `trm-ui`) so rebuilding or restarting
//! `trm-web` never ends running terminal sessions.

pub mod api;
pub mod assets;
mod command_runs;
pub mod daemon;
pub mod push;
mod routes_mob;
pub mod security;
pub mod server;
pub mod snippets;
pub mod ts_gen;
