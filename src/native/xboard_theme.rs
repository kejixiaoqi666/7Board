//! 用户端主题的页面渲染与静态资源（只有 ez-theme 一个主题，官方 Xboard 主题已移除）。
//!
//! All assets are explicitly embedded at compile time; no request can load a
//! package, Blade template or arbitrary filesystem path. The page is rendered from
//! tenant-owned `site.*` rows in `tenant_settings` (RLS-scoped). Nothing here is
//! admin surface: the admin console assets are served elsewhere.
//!
//! The bridge script is guarded by a per-response CSP nonce. Its JSON is escaped so
//! a tenant value can never close the `<script>` element: `<`, `>`, `&` and the JS
//! line separators U+2028/U+2029 become `\uXXXX`. `<title>` is escaped independently
//! as HTML. No stored markup (`custom_html`) is ever read or rendered.
use super::*;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use std::sync::OnceLock;

pub(crate) const THEME_ACTIVE_KEY: &str = "theme.active";
pub(crate) const DEFAULT_ACTIVE_THEME: &str = "ez-theme";

/// Closed registry: only compile-time embedded packages are executable themes.
/// Tenant uploads can never supply a renderer or a filesystem path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RegisteredTheme {
    pub(crate) name: &'static str,
    pub(crate) renderable: bool,
}

pub(crate) const THEME_REGISTRY: [RegisteredTheme; 1] = [RegisteredTheme {
    name: "ez-theme",
    renderable: true,
}];

pub(crate) fn registered_theme(name: &str) -> Option<RegisteredTheme> {
    THEME_REGISTRY
        .iter()
        .copied()
        .find(|theme| theme.name == name)
}

/// Missing setting uses the configured default; malformed/unknown settings fall
/// back to the default theme rather than being interpreted as paths or package names.
/// 官方 Xboard 主题已移除，库里残留的 "Xboard" 也回落到 ez-theme。
pub(crate) fn configured_theme(value: Option<&Value>) -> &'static str {
    value
        .and_then(Value::as_str)
        .and_then(registered_theme)
        .map(|theme| theme.name)
        .unwrap_or(DEFAULT_ACTIVE_THEME)
}

pub(crate) fn effective_theme(name: &str) -> &'static str {
    registered_theme(name)
        .filter(|theme| theme.renderable)
        .map(|theme| theme.name)
        .unwrap_or(DEFAULT_ACTIVE_THEME)
}

pub(crate) async fn active_theme(pool: &PgPool) -> Result<&'static str, ()> {
    let value = db_query(
        "SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key=$1",
    )
    .bind(THEME_ACTIVE_KEY)
    .fetch_optional(pool)
    .await
    .map_err(|_| ())?
    .map(|row| row.get::<Value, _>("value"));
    Ok(configured_theme(value.as_ref()))
}

const HTML_CONTENT_TYPE: &str = "text/html; charset=utf-8";
const JS_CONTENT_TYPE: &str = "text/javascript; charset=utf-8";
const SVG_CONTENT_TYPE: &str = "image/svg+xml";

/// Tenant setting keys the theme reads. Missing rows fall back to a code default
/// (never to another tenant's rows) and the whole page 503s if the settings query
/// itself fails, rather than rendering a fabricated "configured" page.
const SITE_APP_NAME: &str = "site.app_name";
const SITE_APP_DESCRIPTION: &str = "site.app_description";

/// Defaults used when a key is absent or holds a non-string value.
const DEFAULT_APP_NAME: &str = "7Board";

/// An explicit compile-time registry, never a directory walk or runtime path.
struct EzAsset {
    path: &'static str,
    bytes: &'static [u8],
    content_type: &'static str,
    etag: OnceLock<String>,
}

macro_rules! ez_asset {
    ($path:literal, $content_type:expr) => {
        EzAsset {
            path: $path,
            bytes: include_bytes!(concat!("../../web/ez-theme/", $path)),
            content_type: $content_type,
            etag: OnceLock::new(),
        }
    };
}

static EZ_ASSETS: [EzAsset; 97] = [
    ez_asset!("images/background.jpg", "image/jpeg"),
    ez_asset!("images/logo.png", "image/png"),
    ez_asset!("static/css/1095.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/1310.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/1488.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/1671.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/1742.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/1828.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/2067.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/231.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/2999.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/3016.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/3472.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/3562.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/4.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/4105.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/4197.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/4376.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/5034.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/5205.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/6288.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/680.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/6882.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/8062.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/8069.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/8105.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/9197.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/9206.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/9350.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/9412.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/965.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/css/9662.db485585.css", "text/css; charset=utf-8"),
    ez_asset!("static/img/CN.f8a94f6c.svg", SVG_CONTENT_TYPE),
    ez_asset!("static/img/GB.38a1cd9c.svg", SVG_CONTENT_TYPE),
    ez_asset!("static/img/HK.15528c7b.svg", SVG_CONTENT_TYPE),
    ez_asset!("static/img/IR.588d8d18.svg", SVG_CONTENT_TYPE),
    ez_asset!("static/img/JP.a123fd50.svg", SVG_CONTENT_TYPE),
    ez_asset!("static/img/KR.0b581cf6.svg", SVG_CONTENT_TYPE),
    ez_asset!("static/img/RU.0a9f4dad.svg", SVG_CONTENT_TYPE),
    ez_asset!("static/img/VN.b43e7880.svg", SVG_CONTENT_TYPE),
    ez_asset!("static/img/clashmeta.acea167c.png", "image/png"),
    ez_asset!("static/img/clashmetax.70f26afe.png", "image/png"),
    ez_asset!("static/img/clashverge.e313ed48.png", "image/png"),
    ez_asset!("static/img/flclash.3609ca20.png", "image/png"),
    ez_asset!("static/img/nekobox.14ae1c59.png", "image/png"),
    ez_asset!("static/img/nekoray.14ae1c59.png", "image/png"),
    ez_asset!("static/js/1095.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/1310.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/1488.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/1671.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/1742.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/1828.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/1900.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/2067.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/2284.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/231.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/2335.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/2525.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/2816.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/2999.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/3016.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/3101.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/3472.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/3562.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/3744.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/3800.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/4.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/4105.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/4197.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/4376.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/444.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/4642.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/5034.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/5205.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/5442.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/5678.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/6015.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/6288.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/6432.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/680.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/6882.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/7018.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/7121.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/7300.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/8062.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/8069.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/8105.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/8153.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/8488.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/9197.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/9206.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/9350.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/9412.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/965.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/9662.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/chunk-vendors.db485585.js", JS_CONTENT_TYPE),
    ez_asset!("static/js/index.db485585.js", JS_CONTENT_TYPE),
];

fn ez_theme_asset(path: &str, headers: &HeaderMap) -> Response {
    let Some(asset) = EZ_ASSETS.iter().find(|asset| asset.path == path) else {
        return error_response(StatusCode::NOT_FOUND, "theme_asset_not_found");
    };
    let etag = cached_etag(&asset.etag, asset.bytes);
    let mut response = static_asset(headers, asset.bytes, asset.content_type, etag);
    response
        .headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

/// The tenant-owned values the page renders. Every field is already resolved to
/// its default, so rendering never needs to know whether a row existed.
struct ThemeValues {
    app_name: String,
    app_description: String,
}

fn service_unavailable() -> Response {
    error_response(StatusCode::SERVICE_UNAVAILABLE, "theme_unavailable")
}

/// `SELECT` one text setting. A missing row, a non-string value and the empty
/// string all resolve to `None` so the caller applies its default.
async fn setting_text(pool: &PgPool, key: &str) -> Result<Option<String>, ()> {
    let row = db_query("SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|_| ())?;
    Ok(row
        .and_then(|row| row.try_get::<Value, _>("value").ok())
        .and_then(|value| value.as_str().map(str::to_owned))
        .filter(|value| !value.is_empty()))
}

/// HTML-escapes text destined for element content or a quoted attribute.
pub(super) fn escape_html(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            _ => output.push(ch),
        }
    }
    output
}

/// Escapes a JSON document so it cannot terminate the surrounding `<script>`.
/// `<`, `>`, `&` and U+2028/U+2029 become `\uXXXX`. JSON only ever emits these
/// characters inside string literals (its structural characters are
/// `{}[],:` plus digits), so the replacement is always a valid JSON/JS escape and
/// preserves the parsed value.
pub(super) fn escape_json_for_script(json: &str) -> String {
    let mut output = String::with_capacity(json.len());
    for ch in json.chars() {
        match ch {
            '<' => output.push_str("\\u003c"),
            '>' => output.push_str("\\u003e"),
            '&' => output.push_str("\\u0026"),
            '\u{2028}' => output.push_str("\\u2028"),
            '\u{2029}' => output.push_str("\\u2029"),
            _ => output.push(ch),
        }
    }
    output
}

/// The bridge is deliberately a struct, not an arbitrary settings map: no API,
/// asset path, environment or tenant-provided markup can enter the executable config.
#[derive(Serialize)]
struct EzThemeBridge<'a> {
    title: &'a str,
    description: &'a str,
    logo: &'static str,
    version: &'a str,
    theme_color: &'static str,
}

async fn load_ez_theme_values(pool: &PgPool) -> Result<ThemeValues, ()> {
    // ez's package declares no theme configs. Do not fetch other settings or
    // entire site/theme prefixes just to discard unsafe/custom values later.
    Ok(ThemeValues {
        app_name: setting_text(pool, SITE_APP_NAME)
            .await?
            .unwrap_or_else(|| DEFAULT_APP_NAME.to_owned()),
        app_description: setting_text(pool, SITE_APP_DESCRIPTION)
            .await?
            .unwrap_or_default(),
    })
}

/// Fixed native equivalent of dashboard.blade.php. Third-party font requests
/// are deliberately omitted under the existing self-only CSP. No Blade or stored
/// HTML is interpreted. vendors executes before index (both classic defer).
fn render_ez_theme_page(
    values: &ThemeValues,
    version: &str,
    nonce: &str,
) -> Result<String, serde_json::Error> {
    let bridge = escape_json_for_script(&serde_json::to_string(&EzThemeBridge {
        title: &values.app_name,
        description: &values.app_description,
        logo: "/theme/ez-theme/images/logo.png",
        version,
        theme_color: "#355cc2",
    })?);
    Ok(format!(
        r#"<!doctype html>
<html lang="zh-CN"><head>
<base href="/theme/ez-theme/">
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<meta http-equiv="X-UA-Compatible" content="ie=edge">
<link rel="icon" href="/theme/ez-theme/images/logo.png">
<title>{title}</title>
<style nonce="{nonce}">@media (min-width: 769px) {{
            html, body, div, main, section, article, aside, nav {{
                scrollbar-width: none !important;
                -ms-overflow-style: none !important;
            }}

            ::-webkit-scrollbar, ::-webkit-scrollbar-button, ::-webkit-scrollbar-track, ::-webkit-scrollbar-track-piece, ::-webkit-scrollbar-thumb, ::-webkit-scrollbar-corner, ::-webkit-resizer {{
                display: none !important;
                width: 0 !important;
                height: 0 !important;
                background: transparent !important;
            }}
        }}

        html, body {{
            width: 100%;
            height: 100%;
        }}

        @media (min-width: 769px) {{
            * {{
                scrollbar-width: none !important;
                -ms-overflow-style: none !important;
            }}
        }}

        html, body {{
            margin: 0;
            padding: 0;
            width: 100%;
            height: 100%;
            overflow-x: hidden;
        }}

        #app {{
            width: 100%;
            height: 100%;
        }}

        html.preloader-active, body.preloader-active {{
            overflow: hidden !important;
        }}</style>
<style nonce="{nonce}">.app-version {{
            position: fixed;
            left: 6px;
            bottom: 4px;
            font-size: 9px;
            color: rgba(0, 0, 0, 0.35);
            user-select: none;
            pointer-events: none;
            z-index: 5;
        }}</style>
<script nonce="{nonce}">window.__EZ_THEME_BRIDGE__ = Object.freeze({bridge});</script>
<script nonce="{nonce}" defer src="/theme/ez-theme/static/js/chunk-vendors.db485585.js"></script>
<script nonce="{nonce}" defer src="/theme/ez-theme/static/js/index.db485585.js"></script>
</head><body><div id="app"></div><div class="app-version">v0.3.8</div></body></html>
"#,
        title = escape_html(&values.app_name),
        nonce = escape_html(nonce),
    ))
}

/// CSP for the page. `script-src` is `'self'` (the module bundle) plus the
/// per-response nonce (the settings block): no `unsafe-inline`, and deliberately
/// no `unsafe-eval`. `style-src` permits `'unsafe-inline'` because the bundle
/// injects its CSS at runtime. The served derivative interprets translation ASTs;
/// runtime code generation remains blocked.
pub(super) fn content_security_policy(nonce: &str) -> String {
    format!(
        "default-src 'self'; \
         script-src 'self' 'nonce-{nonce}'; \
         style-src 'self' 'unsafe-inline'; \
         img-src 'self' data:; \
         font-src 'self' data:; \
         connect-src 'self'; \
         object-src 'none'; \
         base-uri 'self'; \
         form-action 'self'; \
         frame-ancestors 'self'"
    )
}

pub(super) fn settings_nonce() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    random_fill(&mut bytes)?;
    Ok(hex_encode(&bytes))
}

/// Serves the theme shell at `/`. Answers 503 when the pool is unavailable or the
/// settings query fails, so a broken database is never masked as a rendered page.
/// 只剩 ez-theme 一个主题，根路径与 `/theme/ez-theme` 渲染同一页面。
pub(crate) async fn ez_theme_page(State(state): State<AppState>) -> Response {
    let Some(pool) = &state.pool else {
        return service_unavailable();
    };
    if active_theme(pool).await.is_err() {
        return service_unavailable();
    }
    let values = match load_ez_theme_values(pool).await {
        Ok(values) => values,
        Err(()) => return service_unavailable(),
    };
    let nonce = match settings_nonce() {
        Ok(nonce) => nonce,
        Err(_) => return service_unavailable(),
    };
    match render_ez_theme_page(&values, state.build_id.as_ref(), &nonce) {
        Ok(page) => secured_html_response(page, &nonce),
        Err(_) => service_unavailable(),
    }
}

/// Shared HTML headers: admin preview and user themes must use the same policy.
pub(super) fn secured_html_response(page: String, nonce: &str) -> Response {
    let csp = content_security_policy(nonce);
    let Ok(csp) = csp.parse::<HeaderValue>() else {
        return service_unavailable();
    };
    let mut response = (StatusCode::OK, [(CONTENT_TYPE, HTML_CONTENT_TYPE)], page).into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(CONTENT_SECURITY_POLICY, csp);
    response
}

/// Quoted strong ETag: `"<sha256 hex>"`.
fn compute_etag(body: &[u8]) -> String {
    format!("\"{}\"", hex_encode(&Sha256::digest(body)))
}

pub(super) fn cached_etag(cell: &'static OnceLock<String>, body: &[u8]) -> &'static str {
    cell.get_or_init(|| compute_etag(body))
}

/// Shared static-asset path: `If-None-Match` yields 304, otherwise the embedded
/// bytes are returned with an ETag and a revalidating one-hour cache window.
pub(super) fn static_asset(
    headers: &HeaderMap,
    body: &'static [u8],
    content_type: &'static str,
    etag: &str,
) -> Response {
    let cache_control = HeaderValue::from_static("public, max-age=3600, must-revalidate");
    if headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == etag)
    {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        let headers = response.headers_mut();
        headers.insert(CACHE_CONTROL, cache_control);
        if let Ok(value) = etag.parse::<HeaderValue>() {
            headers.insert(ETAG, value);
        }
        return response;
    }
    let mut response = (StatusCode::OK, [(CONTENT_TYPE, content_type)], body).into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, cache_control);
    if let Ok(value) = etag.parse::<HeaderValue>() {
        headers.insert(ETAG, value);
    }
    response
}

/// Validate decoded route segments before dispatch. No user-controlled path is
/// ever joined to disk, and percent signs are rejected to prevent double decode.
fn safe_theme_asset_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}

pub(crate) async fn registered_theme_asset(
    Path((name, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if registered_theme(&name).is_none() || !safe_theme_asset_path(&path) {
        return error_response(StatusCode::NOT_FOUND, "theme_asset_not_found");
    }
    ez_theme_asset(&path, &headers)
}

#[cfg(test)]
#[path = "../native_ez_theme_tests.rs"]
mod ez_theme_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_escape_neutralises_markup() {
        assert_eq!(
            escape_html("</title><script>&\"'"),
            "&lt;/title&gt;&lt;script&gt;&amp;&quot;&#39;"
        );
    }

    #[test]
    fn json_escape_removes_all_tag_and_separator_breakouts() {
        let escaped = escape_json_for_script("</script><script>&");
        assert_eq!(escaped, "\\u003c/script\\u003e\\u003cscript\\u003e\\u0026");
        assert!(!escaped.contains('<'));
        assert!(!escaped.contains('>'));
        assert!(!escaped.contains('&'));
        assert_eq!(escape_json_for_script("\u{2028}\u{2029}"), "\\u2028\\u2029");
    }

    #[test]
    fn csp_allows_bundle_and_nonce_but_no_eval_or_inline_script() {
        let csp = content_security_policy("deadbeefdeadbeef");
        assert!(csp.contains("script-src 'self' 'nonce-deadbeefdeadbeef'"));
        assert!(csp.contains("style-src 'self' 'unsafe-inline'"));
        assert!(!csp.contains("unsafe-eval"));
        assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
        assert!(csp.contains("object-src 'none'"));
    }

    #[test]
    fn nonce_is_128_bits_of_lowercase_hex() {
        let nonce = settings_nonce().unwrap();
        assert_eq!(nonce.len(), 32);
        assert!(
            nonce
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
        );
    }

    #[test]
    fn etag_is_quoted_sha256_and_deterministic() {
        // sha256("abc") is a fixed value; the ETag must be its quoted hex.
        assert_eq!(
            compute_etag(b"abc"),
            "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\""
        );
        assert_eq!(compute_etag(b"abc"), compute_etag(b"abc"));
    }
}
