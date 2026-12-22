**Task contrast** (#42)
- Reject `../` escapes in `files.rs` RPCs: met (`crates/trm-daemon/src/files.rs:58`)
- Remove old cron command format without legacy fallback: unmet

**Findings**
- critical: `crates/trm-ui/src/cron.rs:238` — [rules] kept a legacy fallback branch parsing the removed `--permission-mode bypassPermissions` format → delete the legacy branch and update callers/tests to the new format only
- major: `crates/trm-daemon/src/serve.rs:290` — [rules] SQLite write logic runs inline inside the socket dispatch loop instead of calling `storage.rs` → move the query into a focused method on `Storage`
- minor: `crates/trm-ui/src/workbench/git_panel.rs:64` — [rules] hardcoded `0x2c2c32` border color bypasses `cx.theme()` tokens → read the semantic border token from `cx.theme()`

**Verdict:** REQUEST_CHANGES

**Hand-offs:** move hardcoded colors and icon updates to `ui-ux`; split `serve.rs` dispatch helpers via `refactor`.
