---
name: testing-qa
description: >-
  Designs, writes, and verifies unit, integration, and end-to-end test suites
  using the project's native test runner. Use when asked to "write tests",
  "add test coverage", "verify with QA", or "write a failing test for a known
  bug". Do not use for root-causing why an existing test or bug fails (use
  systematic-debugging), static architecture/module boundary or test-structure
  reviews (use engineering-guard), or security audits (use security-review).
---

# Testing & QA

Writes behavior-focused, isolated tests in the target project's native test framework and verifies suite execution.

## Stack Detection

Before writing tests, inspect the project root (`package.json`, `pyproject.toml`, `Cargo.toml`, `go.mod`, `Makefile`, etc.) and existing test files to match:
- Test runner & assertion library (Vitest, Jest, Playwright, pytest, `go test`, `cargo test`, etc.)
- File naming, directory layout, and fixture/factory helpers

Never introduce a new test framework unless the project has none and the user approves.

## Modes

### Mode 1: Write or Expand Tests
1. **Identify critical paths:** Cover happy path, boundary values, invalid inputs, error propagation, and state transitions.
2. **Test behavior, not implementation:** Assert public outputs, side effects, and contracts rather than private methods or exact call counts.
3. **Isolate tests:** Each test must own its setup/teardown (fresh temp dirs, rolled-back transactions, isolated ports/stores) so tests pass in any order or in parallel.
4. **Mock at boundaries only:** Mock external HTTP/3rd-party SDKs or clocks; avoid mocking internal modules under test when real execution is fast and deterministic.

### Mode 2: Bug Reproduction & Strict TDD (Red → Green → Refactor)
1. Write a minimal failing test that reproduces the reported bug or specifies the new behavior.
2. Run it and confirm it fails for the expected reason *before* writing implementation code.
3. Only if the caller explicitly asked for implementation, write the minimal production code to make the test pass (otherwise stop and hand off to `systematic-debugging` or `planning-execution`)—never weaken or relax assertions to force a pass.
4. Refactor if needed while keeping tests green, then re-run the affected suite.

### Mode 3: QA Verification
1. Run the targeted test command, then the broader suite/typecheck if available.
2. Report exact commands run, pass/fail/skip counts, and any flaky or uncovered edge cases. Never claim tests pass without running them after the final edit.
