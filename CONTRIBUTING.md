# Contributing to trm

Thank you for your interest in contributing to `trm`. All changes go through **Issues** and **Pull Requests** targeting `main`.

## Workflow

1. **Open an issue first** for bugs or feature proposals using the repository issue templates, so we can align on scope and architecture before code is written.
2. **Fork and create a branch** from `main`. Direct pushes to `main` are restricted.
3. **Enable the local git hooks** once per clone:
   ```bash
   git config core.hooksPath .githooks
   ```
4. **Follow [Conventional Commits](https://www.conventionalcommits.org/)** (e.g., `feat(daemon): ...`, `fix(ui): ...`, `docs: ...`). CI enforces this on every PR, and AI attribution trailers (`Co-Authored-By`, `Generated with ...`) are rejected.
5. **Open a Pull Request** referencing the related issue (e.g., `Closes #123`).

## Development & Verification

Read [ARCHITECTURE.md](./ARCHITECTURE.md) and [AGENTS.md](./AGENTS.md) for crate boundaries and engineering invariants before editing code.

### WSL2 / Linux crates (`trm-proto`, `trm-daemon`, `trm-ctl`)

```bash
cargo test -p trm-proto -p trm-daemon -p trm-ctl
cargo clippy -p trm-proto -p trm-daemon -p trm-ctl --all-targets -- -D warnings
```

If you add or change any CLI command or flag, regenerate the CLI docs and verify they match:

```bash
TRM_UPDATE_DOCS=1 cargo test -p trm-ctl --test cli_docs
cargo test -p trm-ctl --test cli_docs
```

### Windows UI (`trm-ui`)

Never share `target/` between WSL `cargo` and Windows `cargo.exe`:

```bash
cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'
cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings
```

## License

By contributing, you agree that your contributions will be licensed under the [Apache License, Version 2.0](./LICENSE).
