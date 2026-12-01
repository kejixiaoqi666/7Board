//! Isolated admin skin preview with a separately embedded authentication adapter.
//! No theme lookup, filesystem serving or changes to shared API contracts.
//! The stored upstream HTML is provenance only: settings always come from this
//! fixed template, never from the downloaded index or tenant-controlled markup.
use super::*;
use axum::http::header::X_CONTENT_TYPE_OPTIONS;
use axum::{extract::OriginalUri, response::Redirect};
use std::sync::OnceLock;

struct Asset {
    path: &'static str,
    bytes: &'static [u8],
    content_type: &'static str,
    etag: OnceLock<String>,
}

macro_rules! asset {
    ($path:literal, $content_type:literal) => {
        Asset {
            path: $path,
            bytes: include_bytes!(concat!("../../web/admin-skin/", $path)),
            content_type: $content_type,
            etag: OnceLock::new(),
        }
    };
}

// Closed, case-sensitive registry. index.html is deliberately never served.
static ASSETS: [Asset; 10] = [
    Asset {
        path: "adapter.js",
        bytes: include_bytes!("../../web/admin-skin-adapter/adapter.js"),
        content_type: "text/javascript; charset=utf-8",
        etag: OnceLock::new(),
    },
    Asset {
        path: "icons.json",
        bytes: include_bytes!("../../web/admin-skin-adapter/icons.json"),
        content_type: "application/json",
        etag: OnceLock::new(),
    },
    asset!("assets/index.js", "text/javascript; charset=utf-8"),
    asset!("assets/vendor.js", "text/javascript; charset=utf-8"),
    asset!("assets/index.css", "text/css; charset=utf-8"),
    asset!("assets/vendor.css", "text/css; charset=utf-8"),
    asset!("assets/codicon.ttf", "font/ttf"),
    asset!("locales/en-US.js", "text/javascript; charset=utf-8"),
    asset!("locales/zh-CN.js", "text/javascript; charset=utf-8"),
    asset!("locales/ko-KR.js", "text/javascript; charset=utf-8"),
];

/// Build an isolated router using the startup-validated admin path. Tests can
/// mount this same production router without a database or environment changes.
pub(crate) fn router(admin_path: &str) -> Router<AppState> {
    let root = format!("/{admin_path}/skin-preview");
    let with_slash = format!("{root}/");
    let wildcard = format!("{root}/{{*path}}");
    let admin_path = Arc::<str>::from(admin_path);
    let handler = move |OriginalUri(uri): OriginalUri, headers: HeaderMap| {
        let admin_path = Arc::clone(&admin_path);
        async move { preview_request(&admin_path, uri.path(), &headers) }
    };
    Router::new()
        .route(&root, get(handler.clone()))
        .route(&with_slash, get(handler.clone()))
        .route(&wildcard, get(handler))
}

fn not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "admin_skin_asset_not_found")
}

fn safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['%', '\\'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Match the original (not percent-decoded) URI. Axum Path extraction would
/// otherwise make encoded spellings indistinguishable from registry entries.
fn preview_request(admin_path: &str, raw_path: &str, headers: &HeaderMap) -> Response {
    let root = format!("/{admin_path}/skin-preview");
    if raw_path == root {
        return Redirect::temporary(&format!("{root}/")).into_response();
    }
    let prefix = format!("{root}/");
    let Some(path) = raw_path.strip_prefix(&prefix) else {
        return not_found();
    };
    if path.is_empty() {
        return render_preview("7Board", admin_path);
    }
    if !safe_relative_path(path) {
        return not_found();
    }
    let Some(asset) = ASSETS.iter().find(|asset| asset.path == path) else {
        return not_found();
    };
    let etag = xboard_theme::cached_etag(&asset.etag, asset.bytes);
    let mut response = xboard_theme::static_asset(headers, asset.bytes, asset.content_type, etag);
    response
        .headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

/// Fixed shell with safe settings and a fresh per-response nonce. This function
/// intentionally ignores installed theme selection and all stored settings.
pub(crate) fn render_preview(title: &str, admin_path: &str) -> Response {
    let nonce = match xboard_theme::settings_nonce() {
        Ok(nonce) => nonce,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "admin_skin_unavailable"),
    };
    let settings = xboard_theme::escape_json_for_script(
        &json!({
            "base_url": "",
            "title": title,
            "version": env!("CARGO_PKG_VERSION"),
            "logo": "",
            "secure_path": admin_path,
        })
        .to_string(),
    );
    let title = xboard_theme::escape_html(title);
    // Match the upstream mounting element, locale order and module/CSS links.
    // The classic external adapter is parser-blocking: it runs after settings and
    // before the upstream module without inline code or a weaker CSP.
    // Omit unbundled favicon URLs so the preview has no unrelated asset routes.
    let page = format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>{title}</title>
  <meta name="description" content="Admin Dashboard UI built with Shadcn and Vite.">
  <script nonce="{nonce}">window.settings = {settings};</script>
  <script src="./adapter.js"></script>
  <script src="./locales/en-US.js"></script>
  <script src="./locales/zh-CN.js"></script>
  <script src="./locales/ko-KR.js"></script>
  <script type="module" crossorigin src="./assets/index.js"></script>
  <link rel="stylesheet" crossorigin href="./assets/index.css">
  <link rel="stylesheet" crossorigin href="./assets/vendor.css">
</head>
<body>
  <div id="root"></div>
</body>
</html>
"#
    );
    xboard_theme::secured_html_response(page, &nonce)
}
