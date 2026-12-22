# Security checklist

Read when the change touches auth, input handling, queries, files, outbound URLs, config or dependencies. Report only concrete, verified issues.

## 1. Auth and access control
- Missing authentication on routes, server actions or jobs that need it.
- Missing ownership or tenant check on read, update or delete of a resource (IDOR/BOLA); check every object id that comes from the client.
- Role checks done only in the UI.
- Tokens and sessions: no signature, expiry or issuer check, `alg=none`, cookies without `HttpOnly`, `Secure`, `SameSite`.

## 2. Injection and input boundaries
- SQL, NoSQL, command or template injection: string-built queries, `shell=True`, `exec`, `eval`.
- XSS sinks: `innerHTML`, `dangerouslySetInnerHTML`, unescaped template output.
- Path traversal (`../` in file paths), SSRF (server fetches a user URL), unsafe deserialization, prototype pollution, open redirects.
- Uploads without type, size or path limits.
- Input validated only on the client.

## 3. Secrets and sensitive data
- Keys, tokens, private keys, default passwords in source, config, tests or fixtures.
- Passwords, tokens or personal data in logs, stack traces, error bodies, analytics events or client bundles.
- Real production data copied into tests or fixtures.
- Secrets passed in URLs or query strings.

## 4. Configuration and transport
- CORS `*` with credentials; no CSRF protection on cookie-authenticated mutations.
- Debug mode or verbose errors in production config.
- Test or dev auth bypasses reachable in production.
- Missing rate limit on login, reset or other costly endpoints.

## 5. Dependencies
- New or changed packages that are unpinned, abandoned or known vulnerable (`package.json`, `pyproject.toml`, `requirements*.txt`, `go.mod`, `Cargo.toml`, lockfiles).
- Install scripts or postinstall hooks from unknown packages.
- A lockfile change with no manifest change, or the reverse.

## Severity
- `critical`: exploitable without special access, or a live secret committed.
- `high`: exploitable by an authenticated user, or personal data exposed.
- `medium`: needs an unlikely precondition.
- `low`: hardening.
