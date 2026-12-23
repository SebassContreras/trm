**What changed:** split `crates/trm-daemon/src/git.rs` (864 lines) into `git/mod.rs` (RPC entrypoints), `git/command.rs` (subprocess runner and typed error mapping), and `git/status.rs` (status/diff parsing). Narrowed internal helpers to `pub(crate)`. Behavior unchanged.

**Moved or renamed:** `run_git` → `crates/trm-daemon/src/git/command.rs`; `parse_status` → `crates/trm-daemon/src/git/status.rs`; imports in `crates/trm-daemon/src/serve.rs` updated.

**Verification:** baseline `cargo test -p trm-proto -p trm-daemon -p trm-ctl` passed; after the last step `cargo test -p trm-proto -p trm-daemon -p trm-ctl` passed, `cargo clippy -p trm-proto -p trm-daemon -p trm-ctl --all-targets -- -D warnings` clean, `cargo machete` clean.

**Docs updated:** module-level `//!` docs in `crates/trm-daemon/src/git/mod.rs`.

**Left for later:** `crates/trm-daemon/src/serve.rs` (1235 lines) still handles multiple RPC groups inline; suggested follow-up split after verifying handler coverage.
