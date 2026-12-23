## Outcome (Observable Behavior)
<what the user can do or see when this is merged>

## Module Boundary
- Primary module(s): `<paths>`
- Autonomy: `<HITL|AFK>` (<reason when HITL>)

## Current state
- `<file:line>`: <what it does today>

## Vertical Layers
- **DB / Storage:** <change to `SCHEMA`, or "None">
- **Protocol:** <`trm-proto` messages, or "None">
- **Backend / Core:** <daemon behavior, limits, typed errors>
- **UI / CLI:** <panel, states, keyboard; or `trm` command>
- **E2E Verification:** `<test file>`: <cases, including the failure ones>

## Questions to answer
<spikes only: numbered questions, and what happens if the answer is no>

## Trade-offs and mitigations
- <risk and how it is handled>

## Definition of Done
- [ ] Only the listed layers changed
- [ ] E2E: `cargo test -p <trm-daemon|trm-ctl> --test <name>`
- [ ] Linux: `cargo test -p trm-proto -p trm-daemon -p trm-ctl` and `cargo clippy -p trm-proto -p trm-daemon -p trm-ctl --all-targets -- -D warnings`
- [ ] Windows, if `trm-ui` or `trm-proto` changed: `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'` and `cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings`
- [ ] `review` run on the diff; `ARCHITECTURE.md` updated if a decision changed
- [ ] Owner-approved visual review (HITL only)
- [ ] Verified with fresh output after the last change
