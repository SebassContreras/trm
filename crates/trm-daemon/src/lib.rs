//! Headless Linux daemon behind `trm-ui`: Unix socket server plus the stdio `connect` bridge.

pub mod agents;
pub mod connect;
pub mod cron;
pub mod error;
pub mod files;
pub mod git;
pub mod paths;
pub mod reaper;
pub mod serve;
pub mod session;
pub mod snapshot;
pub mod storage;
pub mod usage;

pub use agents::opencode;
