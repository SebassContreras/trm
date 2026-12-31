//! Serves the compiled Vite PWA assets embedded into the `trm-web` binary at build time.

use axum::{
    http::{HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

const FALLBACK_HTML: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>trm</title></head><body><main><h1>trm web assets not built</h1><p>Run <code>npm run build</code> inside <code>web/</code> and rebuild <code>trm-web</code>.</p></main></body></html>";

/// Serves an exact static asset match, or `/index.html` for client-side SPA routes.
pub async fn serve_asset(uri: Uri) -> Response {
    let path = uri.path();
    if let Some(asset) = find_asset(path) {
        return asset_response(asset);
    }
    if path == "/" || !path.contains('.') {
        if let Some(index) = find_asset("/index.html") {
            return asset_response(index);
        }
        return (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            )],
            FALLBACK_HTML,
        )
            .into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

fn find_asset(route: &str) -> Option<&'static EmbeddedAsset> {
    ASSETS.iter().find(|a| a.route == route)
}

fn asset_response(asset: &'static EmbeddedAsset) -> Response {
    let cache = if asset.immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(asset.content_type)),
            (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
        ],
        asset.bytes,
    )
        .into_response()
}
