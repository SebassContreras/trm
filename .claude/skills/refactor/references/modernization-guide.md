# Rust Edition 2024 Modernization Guide (`trm`)

Read when choosing what to refactor or how to measure and document it in `trm`.

## Signals worth acting on
- **Mixed-responsibility monoliths:** modules over ~400–500 lines mixing wire dispatch, state mutation, OS/subprocess I/O or GPUI rendering (e.g., `serve.rs`, `session.rs`, `client.rs`, `centre.rs`).
- **Missing service / adapter boundary:** `gpui` views performing transport/state choreography directly, or `serve.rs` containing SQLite/git/FS logic instead of delegating to focused modules.
- **Over-abstraction (YAGNI violation):** generic traits with one impl and no test-double need, wrapper structs that only forward calls, or extra indirection layers for a single use case.
- **Primitive obsession:** raw `String`, `u64`, or `PathBuf` where a domain newtype (`ProjectId`, `PaneId`, validated project-relative path) makes invalid states unrepresentable.
- **Edition 2024 opportunities:**
  - `let` chains (`if let Some(x) = a && let Some(y) = b && x.valid()`) to flatten nested guards.
  - Native async closures (`async || {}`) where applicable instead of manual async-block boilerplate.
  - Precise RPIT lifetime capturing (`use<...>`) where needed for cleaner return types.
- **Hand-written code an installed crate already provides:** custom JSON/wire helpers instead of `serde`/`postcard`, manual timestamps instead of `jiff`, ad-hoc CLI parsing instead of `clap`, manual error formatting instead of `thiserror 2`.
- **Workspace hygiene:** unused dependencies detected by `cargo machete`, unnecessary `pub` visibility (prefer `pub(crate)` or private), wildcard imports (`use foo::*`).
- **Slow paths with evidence:** PTY output stalls, allocations in hot 6 ms batching or `alacritty_terminal` render loops, redundant SQLite queries or full-table scans.

Not signals: personal style, reformatting unrelated code, or rewriting working idiomatic code with no gain.

## Recommended Rust architecture tools (optional, check if installed)
- **`cargo clippy`:** enforced with `-D warnings` and workspace lints (`unwrap_used = "deny"`, `expect_used = "deny"`). Consider suggesting `wildcard_imports`, `uninlined_format_args` and `cast_lossless` in `[workspace.lints.clippy]` only when approved.
- **`cargo machete`:** fast dead-dependency check across the workspace.
- **`cargo-modules`:** visualizes module trees and catches accidental `pub` visibility leaks.
- **`cargo-deny`:** audits advisories (RustSec), duplicate crate versions, licenses and sources via `deny.toml`.
- **`cargo-bylaw`:** ArchUnit-style automated workspace/module dependency boundary checks in CI or integration tests.

## Choosing the path
1. List candidate splits or simplifications with risk (affected callers/crates) and value.
2. Order them: internal pure helpers and `pub(crate)` splits first; cross-crate or `trm-proto` changes last and only with explicit approval.
3. Preserve zero ConPTY, bounded PTY backpressure, and project-root FS confinement invariants at every step.

## Optimization protocol
1. Define the metric and budget (e.g., frame time vs 8.33 ms / 120 FPS, PTY batch latency vs 4–8 ms window, SQLite query time, binary size).
2. Measure before with a repeatable command or test timing and keep the baseline number.
3. Change one thing, measure again, keep only if it improves and tests stay green.
4. Report before and after numbers.

## Documentation standard
- **Module docs (`//!`):** one-line responsibility statement and what the module depends on (or must never depend on).
- **Public API docs (`///`):** purpose, invariants, and error conditions on `pub` items whose intent is not obvious from the signature.
- **Decisions:** update `ARCHITECTURE.md` only when a crate boundary, protocol invariant, or major ownership decision changes.
- **Migration note:** note moved symbols and updated callers in the final summary.
