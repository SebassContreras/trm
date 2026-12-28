## Related Issue

Closes #

## Summary

- What changed and why.

## Verification

- [ ] `cargo test -p trm-proto -p trm-daemon -p trm-ctl`
- [ ] `cargo clippy -p trm-proto -p trm-daemon -p trm-ctl --all-targets -- -D warnings`
- [ ] `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'` (if UI changed)
- [ ] `cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings` (if UI changed)
- [ ] `cargo test -p trm-ctl --test cli_docs` (if CLI changed)

## Checklist

- [ ] Commits follow Conventional Commits and contain no AI attribution trailers
- [ ] No secrets, tokens, or personal paths included
- [ ] Respects crate boundaries in `ARCHITECTURE.md`
