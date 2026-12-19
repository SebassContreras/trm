---
name: security-review
description: >-
  Audits application code, diffs, auth flows, input boundaries, secrets
  handling, and dependencies for security vulnerabilities (OWASP Top 10 and
  supply-chain risks). Use when asked to "run a security review", "audit for
  vulnerabilities", "check auth/permissions", or "scan for secrets". Do not use
  for general diff/PR logic reviews (use code-review), architecture reviews
  (use engineering-guard), or configuring
  hooks/guardrails (use hooks-guardrails).
---

# Security Review

Performs a focused, read-only security audit of codebases, modules, or diffs.

## Audit Checklist

Inspect relevant entry points, handlers, auth middleware, data access, config, and dependency manifests across these 5 areas:

1. **Auth & Access Control**
   - Missing authentication on protected routes or server actions.
   - Broken object/function-level authorization (IDOR/BOLA): verify ownership/tenant checks on every resource read/write/delete.
   - Weak session/token handling: missing JWT signature/expiry/issuer checks, `alg=none`, insecure cookie flags (`HttpOnly`, `Secure`, `SameSite`).
2. **Injection & Input Boundaries**
   - SQL/NoSQL/LDAP/command/template injection from unsanitized user input (string concatenation in queries, `shell=True`, `exec`/`eval`).
   - XSS via raw HTML sinks (`innerHTML`, `dangerouslySetInnerHTML`, unescaped template blocks).
   - Path traversal (`../` in file paths), SSRF (unvalidated user URLs fetched server-side), unsafe deserialization, prototype pollution, and open redirects.
3. **Secrets & Sensitive Data**
   - Hardcoded API keys, tokens, private keys, or default passwords in source/config/tests.
   - Sensitive fields (passwords, tokens, PII) leaked in logs, stack traces, error payloads, or client-side bundles.
4. **Configuration & Transport**
   - Overly permissive CORS (`*` with credentials), missing CSRF protection on cookie-authenticated mutations, `debug=true` or verbose errors in production configs, and dev/test auth bypasses reachable in production.
5. **Dependencies**
   - Flag unpinned/deprecated security-sensitive packages or known vulnerable patterns in manifests/lockfiles (`package.json`, `requirements.txt`, `go.mod`, `Cargo.toml`).

## Output Contract

Report concrete, verified findings only (no speculative noise):
- `file[:line] — [severity: critical|high|medium|low] issue → concrete remediation`
- Return `PASS` if no vulnerabilities are found in the inspected scope.
