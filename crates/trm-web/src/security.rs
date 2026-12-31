//! Security middleware: Tailscale identity verification, Funnel rejection, `Origin` checks on
//! mutating methods, and strict CSP/security headers on every response.

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header, uri::Authority},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::api::ApiErrorBody;

pub const TAILSCALE_USER_LOGIN: &str = "tailscale-user-login";
pub const TAILSCALE_FUNNEL_REQUEST: &str = "tailscale-funnel-request";
const SEC_FETCH_SITE: &str = "sec-fetch-site";
const X_FORWARDED_HOST: &str = "x-forwarded-host";
const X_FORWARDED_PROTO: &str = "x-forwarded-proto";

pub const STRICT_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; manifest-src 'self'; worker-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

#[derive(Debug, thiserror::Error)]
pub enum SecurityError {
    #[error("owner Tailscale login must be non-empty")]
    EmptyOwner,
}

#[derive(Debug, Clone)]
pub struct SecurityConfig {
    /// Expected Tailscale user login (e.g. `alice@example.com`), matched case-insensitively.
    pub owner_login: String,
}

impl SecurityConfig {
    pub fn new(owner_login: impl Into<String>) -> Result<Self, SecurityError> {
        let owner_login = owner_login.into().trim().to_owned();
        if owner_login.is_empty() {
            return Err(SecurityError::EmptyOwner);
        }
        Ok(Self { owner_login })
    }
}

/// Applies strict CSP and browser hardening headers to every response (including 401/403/404).
pub async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(STRICT_CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    res
}

/// Enforces Tailscale identity, rejects Tailscale Funnel, and validates `Origin` on mutations.
pub async fn auth_and_origin_guard(
    State(cfg): State<SecurityConfig>,
    req: Request,
    next: Next,
) -> Response {
    // 1. Fail closed whenever Tailscale-Funnel-Request is present (regardless of value/encoding).
    if req
        .headers()
        .contains_key(HeaderName::from_static(TAILSCALE_FUNNEL_REQUEST))
    {
        return json_error(
            StatusCode::FORBIDDEN,
            "Tailscale Funnel requests are rejected",
        );
    }

    // 2. Require exactly one valid Tailscale-User-Login header matching the configured owner.
    let login = match single_header_str(req.headers(), HeaderName::from_static(TAILSCALE_USER_LOGIN))
    {
        Ok(Some(v)) => v,
        Ok(None) => {
            return json_error(
                StatusCode::UNAUTHORIZED,
                "missing Tailscale-User-Login identity header",
            );
        }
        Err(reason) => return json_error(StatusCode::FORBIDDEN, reason),
    };

    if !login.eq_ignore_ascii_case(&cfg.owner_login) {
        return json_error(
            StatusCode::FORBIDDEN,
            "Tailscale identity does not match the configured owner",
        );
    }

    // 3. Enforce same-origin checks on all mutating HTTP methods.
    if is_mutating(req.method())
        && let Err(reason) = check_origin(req.headers())
    {
        return json_error(StatusCode::FORBIDDEN, reason);
    }

    next.run(req).await
}

fn is_mutating(method: &Method) -> bool {
    !matches!(method, &Method::GET | &Method::HEAD | &Method::OPTIONS)
}

/// Reads a header that must occur at most once with a valid non-empty UTF-8 value.
fn single_header_str(headers: &HeaderMap, name: HeaderName) -> Result<Option<&str>, &'static str> {
    let mut values = headers.get_all(&name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err("duplicate security header rejected");
    }
    let text = first
        .to_str()
        .map_err(|_| "non-UTF-8 security header rejected")?
        .trim();
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(text))
}

fn check_origin(headers: &HeaderMap) -> Result<(), &'static str> {
    if let Some(fetch_site) =
        single_header_str(headers, HeaderName::from_static(SEC_FETCH_SITE))?
        && !fetch_site.eq_ignore_ascii_case("same-origin")
    {
        return Err("non-same-origin mutating request rejected");
    }

    let origin = single_header_str(headers, header::ORIGIN)?
        .ok_or("missing Origin header on mutating request")?;
    let (origin_scheme, origin_authority) =
        parse_origin(origin).ok_or("invalid Origin header on mutating request")?;

    // Compare against `Host` directly; if `X-Forwarded-Host` is present, it must match `Host`
    // (never blindly override `Host` with a spoofable forwarded header).
    let host = single_header_str(headers, header::HOST)?
        .ok_or("missing Host header on mutating request")?;
    if host.contains(',') || host.parse::<Authority>().is_err() {
        return Err("invalid Host header on mutating request");
    }
    if let Some(fwd_host) = single_header_str(headers, HeaderName::from_static(X_FORWARDED_HOST))?
        && !fwd_host.eq_ignore_ascii_case(host)
    {
        return Err("X-Forwarded-Host does not match Host");
    }

    if let Some(fwd_proto) =
        single_header_str(headers, HeaderName::from_static(X_FORWARDED_PROTO))?
        && !fwd_proto.eq_ignore_ascii_case(origin_scheme)
    {
        return Err("Origin scheme does not match X-Forwarded-Proto");
    }

    if !origin_authority.eq_ignore_ascii_case(host) {
        return Err("Origin header does not match Host");
    }
    Ok(())
}

/// Parses an `http://` or `https://` Origin into `(scheme, host[:port])` with strict Authority
/// validation and no path/query/userinfo.
fn parse_origin(origin: &str) -> Option<(&'static str, &str)> {
    let (scheme, rest) = if let Some(rest) = origin.strip_prefix("https://") {
        ("https", rest)
    } else {
        ("http", origin.strip_prefix("http://")?)
    };
    if rest.is_empty()
        || rest.contains('/')
        || rest.contains('?')
        || rest.contains('#')
        || rest.contains('@')
        || rest.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let authority: Authority = rest.parse().ok()?;
    if authority.as_str() != rest {
        return None;
    }
    Some((scheme, rest))
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(ApiErrorBody {
            error: message.to_owned(),
        }),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_origins_and_rejects_malformed_ones() {
        assert_eq!(
            parse_origin("https://trm.tail1234.ts.net"),
            Some(("https", "trm.tail1234.ts.net"))
        );
        assert_eq!(
            parse_origin("http://localhost:8080"),
            Some(("http", "localhost:8080"))
        );
        assert_eq!(parse_origin("null"), None);
        assert_eq!(parse_origin("https://evil.com/path"), None);
        assert_eq!(parse_origin("https://user@host"), None);
        assert_eq!(parse_origin("javascript:alert(1)"), None);
    }
}
