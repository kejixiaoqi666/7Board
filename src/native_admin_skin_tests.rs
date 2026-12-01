//! Preview contracts. Ignored tests use the existing disposable PostgreSQL fixture.
//! Run ignored HTTP tests serially: the shared server guard changes process env.
use super::admin_plugin_tests::{
    ADMIN_PATH, http_get, http_request, route, start_server, with_plugin_env,
};
use super::{PgPool, Row, admin_skin, db_query};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower::ServiceExt;

const SOURCE: &str = include_str!("../web/admin-skin/SOURCE.md");
const ADAPTER: &[u8] = include_bytes!("../web/admin-skin-adapter/adapter.js");
// Pinned to the delivered adapter bytes; update explicitly after any revision.
const ADAPTER_SHA256: &str = "754a09f069ec2de852e9899cdefaf415169ec3379785518134ef283841d77fa5";
const ICONS: &[u8] = include_bytes!("../web/admin-skin-adapter/icons.json");
const ICONS_SHA256: &str = "17059f730a88c7d43ab296bea9a9dcfbb6b791c5d215169f73420250b3762f00";
const PREVIEW_ONLY: &[(&str, &[u8], &str)] = &[
    ("adapter.js", ADAPTER, "text/javascript; charset=utf-8"),
    ("icons.json", ICONS, "application/json"),
];
const ORIGINAL_INDEX: &[u8] = include_bytes!("../web/admin-skin/index.html");
const ASSETS: &[(&str, &[u8], &str)] = &[
    (
        "assets/index.js",
        include_bytes!("../web/admin-skin/assets/index.js"),
        "text/javascript; charset=utf-8",
    ),
    (
        "assets/vendor.js",
        include_bytes!("../web/admin-skin/assets/vendor.js"),
        "text/javascript; charset=utf-8",
    ),
    (
        "assets/index.css",
        include_bytes!("../web/admin-skin/assets/index.css"),
        "text/css; charset=utf-8",
    ),
    (
        "assets/vendor.css",
        include_bytes!("../web/admin-skin/assets/vendor.css"),
        "text/css; charset=utf-8",
    ),
    (
        "assets/codicon.ttf",
        include_bytes!("../web/admin-skin/assets/codicon.ttf"),
        "font/ttf",
    ),
    (
        "locales/en-US.js",
        include_bytes!("../web/admin-skin/locales/en-US.js"),
        "text/javascript; charset=utf-8",
    ),
    (
        "locales/zh-CN.js",
        include_bytes!("../web/admin-skin/locales/zh-CN.js"),
        "text/javascript; charset=utf-8",
    ),
    (
        "locales/ko-KR.js",
        include_bytes!("../web/admin-skin/locales/ko-KR.js"),
        "text/javascript; charset=utf-8",
    ),
];

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn source_manifest() -> BTreeMap<String, (usize, String)> {
    assert!(SOURCE.contains("来源版本/许可未确认"));
    let mut rows = BTreeMap::new();
    for line in SOURCE.lines().filter(|line| line.starts_with("| `")) {
        let columns: Vec<_> = line.split('|').map(str::trim).collect();
        assert_eq!(columns.len(), 5, "three SOURCE columns required");
        let path = columns[1]
            .strip_prefix('`')
            .unwrap()
            .strip_suffix('`')
            .unwrap();
        let decimal = columns[2];
        assert!(!decimal.is_empty() && decimal.bytes().all(|b| b.is_ascii_digit()));
        let bytes: usize = decimal.parse().unwrap();
        let digest = columns[3]
            .strip_prefix('`')
            .unwrap()
            .strip_suffix('`')
            .unwrap();
        assert_eq!(digest.len(), 64);
        assert!(
            digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_eq!(line, format!("| `{path}` | {bytes} | `{digest}` |"));
        assert!(
            rows.insert(path.to_owned(), (bytes, digest.to_owned()))
                .is_none(),
            "duplicate SOURCE path"
        );
    }
    assert_eq!(rows.len(), 9, "all nine originals must be recorded");
    rows
}

fn assert_manifest_bytes(manifest: &BTreeMap<String, (usize, String)>, path: &str, bytes: &[u8]) {
    let (size, digest) = manifest.get(path).expect("asset missing from SOURCE");
    assert_eq!(*size, bytes.len(), "SOURCE size mismatch: {path}");
    assert_eq!(*digest, sha256(bytes), "SOURCE hash mismatch: {path}");
}

fn header<'a>(headers: &'a str, name: &str) -> &'a str {
    let values: Vec<_> = headers
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
        .collect();
    assert_eq!(values.len(), 1, "one {name} header required");
    values[0]
}

fn settings(html: &str) -> (Value, &str) {
    assert_eq!(html.matches("window.settings").count(), 1);
    let assignment = html.split_once("window.settings").unwrap().1;
    let expression = assignment.split_once('=').unwrap().1.trim_start();
    let inline = expression.split_once("</script>").unwrap().0;
    let value = serde_json::Deserializer::from_str(inline)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap();
    let object = value.as_object().unwrap();
    assert_eq!(object.len(), 5, "only the reviewed settings allowlist");
    for key in ["base_url", "title", "version", "logo", "secure_path"] {
        assert!(
            object.get(key).is_some_and(Value::is_string),
            "settings field: {key}"
        );
    }
    assert_eq!(value["base_url"], "", "same-origin API base");
    assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));
    let logo = value["logo"].as_str().unwrap();
    assert!(
        logo.is_empty()
            || (logo.starts_with('/') && !logo.starts_with("//"))
            || logo.starts_with("./")
    );
    (value, inline)
}

fn assert_no_credential_material(html: &str) {
    let lower = html.to_ascii_lowercase();
    for forbidden in [
        "postgres://",
        "postgresql://",
        "mysql://",
        "redis://",
        "-----begin private key-----",
        "-----begin rsa private key-----",
        "authorization: bearer ",
        "sevenboard_database_url",
        "jwt_secret",
        "skin_fixture_smtp_secret_not_real",
        "skin_fixture_api_secret_not_real",
    ] {
        assert!(
            !lower.contains(forbidden),
            "credential marker must not reach preview: {forbidden}"
        );
    }
}

/// Independent full-policy assertion catches weakening of the shared theme CSP.
fn assert_shell(headers: &str, html: &str) -> String {
    assert_eq!(header(headers, "content-type"), "text/html; charset=utf-8");
    assert_eq!(header(headers, "cache-control"), "no-store");
    assert_eq!(header(headers, "x-content-type-options"), "nosniff");
    assert_eq!(header(headers, "referrer-policy"), "no-referrer");
    let csp = header(headers, "content-security-policy");
    assert_eq!(csp.matches("'nonce-").count(), 1);
    let nonce = csp
        .split_once("'nonce-")
        .unwrap()
        .1
        .split('\'')
        .next()
        .unwrap();
    assert_eq!(nonce.len(), 32);
    assert!(
        nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    let expected = format!(
        "default-src 'self'; script-src 'self' 'nonce-{nonce}'; \
         style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
         font-src 'self' data:; connect-src 'self'; object-src 'none'; \
         base-uri 'self'; form-action 'self'; frame-ancestors 'self'"
    );
    assert_eq!(csp, expected, "unchanged complete theme CSP");
    let mut inline_count = 0;
    for tail in html.split("<script").skip(1) {
        let (opening, body) = tail.split_once('>').unwrap();
        if !opening.contains("src=") {
            inline_count += 1;
            assert_eq!(opening.matches("nonce=").count(), 1);
            assert!(opening.contains(&format!("nonce=\"{nonce}\"")));
            assert!(body.contains("window.settings"));
        }
    }
    assert_eq!(inline_count, 1, "only the fixed settings inline script");
    for path in [
        "./adapter.js",
        "./locales/en-US.js",
        "./locales/zh-CN.js",
        "./locales/ko-KR.js",
        "./assets/index.js",
    ] {
        assert!(
            html.contains(&format!("src=\"{path}\"")),
            "missing original script: {path}"
        );
    }
    let adapter_tag = "<script src=\"./adapter.js\"></script>";
    assert_eq!(
        html.matches(adapter_tag).count(),
        1,
        "one classic synchronous adapter"
    );
    let settings_position = html.find("window.settings").unwrap();
    let adapter_position = html.find(adapter_tag).unwrap();
    let module_position = html
        .find("<script type=\"module\" crossorigin src=\"./assets/index.js\">")
        .unwrap();
    assert!(settings_position < adapter_position && adapter_position < module_position);
    assert_eq!(
        html.matches("<script").count(),
        6,
        "no unreviewed script injection"
    );
    for attribute in ["src=\"", "href=\""] {
        for tail in html.split(attribute).skip(1) {
            let url = tail.split('"').next().unwrap();
            assert!(
                url.starts_with("./") || (url.starts_with('/') && !url.starts_with("//")),
                "shell assets must be same-origin"
            );
        }
    }
    settings(html);
    assert_no_credential_material(html);
    nonce.to_owned()
}

async fn rendered(response: Response) -> (StatusCode, String, String) {
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .map(|(key, value)| format!("{}: {}\r\n", key.as_str(), value.to_str().unwrap()))
        .collect();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
}

#[test]
fn admin_skin_source_records_exactly_nine_unmodified_originals() {
    let manifest = source_manifest();
    assert_manifest_bytes(&manifest, "index.html", ORIGINAL_INDEX);
    for &(path, bytes, _) in ASSETS {
        assert_manifest_bytes(&manifest, path, bytes);
    }
}

#[test]
fn admin_skin_adapter_has_a_fixed_hash_separate_from_the_nine_originals() {
    assert!(!ADAPTER.is_empty());
    assert_eq!(
        sha256(ADAPTER),
        ADAPTER_SHA256,
        "adapter hash must be reviewed and pinned"
    );
    assert!(SOURCE.contains(&format!("Adapter SHA-256: `{ADAPTER_SHA256}`")));
    assert!(SOURCE.contains("../admin-skin-adapter/adapter.js"));
    assert!(!source_manifest().contains_key("adapter.js"));
}

#[test]
fn admin_skin_icons_match_reviewed_subset_and_digest() {
    assert_eq!(sha256(ICONS), ICONS_SHA256);
    assert!(SOURCE.contains(ICONS_SHA256));
    let data: Value = serde_json::from_slice(ICONS).unwrap();
    for (prefix, names) in [
        (
            "ion",
            &["add", "key-outline", "refresh-outline", "trash-outline"][..],
        ),
        ("ph", &["info", "info-light", "lock-simple"][..]),
        ("tabler", &["arrows-right"][..]),
    ] {
        let set = &data[prefix];
        assert_eq!(set["prefix"], prefix);
        assert_eq!(set["icons"].as_object().unwrap().len(), names.len());
        for name in names {
            assert!(
                set["icons"][*name]["body"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
            );
        }
    }
}

fn preview_router() -> axum::Router {
    admin_skin::router("skin-fixture").with_state(super::AppState {
        pool: None,
        build_id: "skin-route-test".into(),
        db_error: None,
        migration_applied: false,
    })
}

#[tokio::test]
async fn admin_skin_router_serves_only_embedded_assets_with_etag_head_and_304() {
    let app = preview_router();
    let assets = ASSETS.iter().chain(PREVIEW_ONLY).copied();
    for (path, expected, mime) in assets {
        let uri = format!("/skin-fixture/skin-preview/{path}");
        let response = app
            .clone()
            .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "asset: {path}");
        assert_eq!(response.headers()["content-type"], mime);
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert_eq!(
            response.headers()["cache-control"],
            "public, max-age=3600, must-revalidate"
        );
        let etag = response.headers()["etag"].clone();
        assert_eq!(etag.to_str().unwrap(), format!("\"{}\"", sha256(expected)));
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.as_ref(), expected, "exact embedded bytes: {path}");
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("HEAD")
                    .uri(&uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], mime);
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert_eq!(response.headers()["etag"], etag);
        assert!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .header("if-none-match", etag.clone())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(response.headers()["etag"], etag);
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert_eq!(
            response.headers()["cache-control"],
            "public, max-age=3600, must-revalidate"
        );
        assert!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .header("if-none-match", "\"stale\"")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["etag"], etag);
    }
}

#[tokio::test]
async fn admin_skin_router_adapter_is_preview_scoped_and_rejects_aliases_and_post() {
    let app = preview_router();
    let (status, headers, html) = rendered(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/skin-fixture/skin-preview/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_shell(&headers, &html);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/skin-fixture/skin-preview")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        response.headers()["location"],
        "/skin-fixture/skin-preview/"
    );
    for path in [
        "/icons.json",
        "/skin-fixture/icons.json",
        "/wrong-admin/skin-preview/icons.json",
        "/skin-fixture/skin-preview/Icons.json",
        "/skin-fixture/skin-preview/icons%2ejson",
        "/skin-fixture/skin-preview/icons.json/",
        "/skin-fixture/skin-preview/licenses/ion.LICENSE",
        "/adapter.js",
        "/admin-skin-adapter/adapter.js",
        "/theme/adapter.js",
        "/skin-fixture/adapter.js",
        "/wrong-admin/skin-preview/adapter.js",
        "/skin-fixture/Skin-preview/adapter.js",
        "/skin-fixture/skin-preview/Adapter.js",
        "/skin-fixture/skin-preview/adapter.js/",
        "/skin-fixture/skin-preview/adapter.js.map",
        "/skin-fixture/skin-preview/adapter.js/extra",
        "/skin-fixture/skin-preview//adapter.js",
        "/skin-fixture/skin-preview/./adapter.js",
        "/skin-fixture/skin-preview/assets/../adapter.js",
        "/skin-fixture/skin-preview/%61dapter.js",
        "/skin-fixture/skin-preview/adapter%2ejs",
        "/skin-fixture/skin-preview/%2e%2e/adapter.js",
        "/skin-fixture/skin-preview/../adapter.js",
        "/skin-fixture/skin-preview/..%2fadapter.js",
        "/skin-fixture/skin-preview/adapter%5c.js",
        "/skin-fixture/skin-preview/index.html",
        "/skin-fixture/skin-preview/SOURCE.md",
        "/skin-fixture/skin-preview/admin-skin-adapter/adapter.js",
    ] {
        let (status, _, body) = rendered(
            app.clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "closed path: {path}");
        assert!(!body.contains("window.settings"), "no SPA fallback: {path}");
    }
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/skin-fixture/skin-preview/adapter.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty()
    );
}

#[tokio::test]
async fn admin_skin_adapter_is_absent_from_the_default_admin_response() {
    let (_, _, html) = rendered(super::admin_page().await.into_response()).await;
    assert_eq!(html, super::ADMIN_HTML);
    assert!(!html.contains("adapter.js"));
    assert!(!html.contains("admin-skin-adapter"));
    assert!(!html.contains("icons.json"));
}

#[tokio::test]
async fn admin_skin_render_has_complete_security_headers_and_fresh_nonce() {
    let mut nonces = HashSet::new();
    let mut canonical = None;
    for _ in 0..4 {
        let (status, headers, html) =
            rendered(admin_skin::render_preview("7Board", "skin-fixture")).await;
        assert_eq!(status, StatusCode::OK);
        let nonce = assert_shell(&headers, &html);
        assert!(
            nonces.insert(nonce.clone()),
            "nonce reused across responses"
        );
        assert_eq!(settings(&html).0["title"], "7Board");
        assert_eq!(settings(&html).0["secure_path"], "skin-fixture");
        let normalized = html.replace(&nonce, "RESPONSE_NONCE");
        if let Some(expected) = &canonical {
            assert_eq!(&normalized, expected, "only nonce varies");
        } else {
            canonical = Some(normalized);
        }
    }
}

#[tokio::test]
async fn admin_skin_settings_round_trip_hostile_title_and_admin_path_without_script_breakout() {
    let (_, _, baseline) = rendered(admin_skin::render_preview("7Board", "skin-fixture")).await;
    for (title, admin_path) in [
        (
            "</title></script><script>SKIN_TITLE_XSS</script>&\"'\u{2028}\u{2029}",
            "safe-admin",
        ),
        (
            "7Board",
            "</script><img src=x onerror=SKIN_PATH_XSS>&\"'\\\u{2028}\u{2029}",
        ),
        ("<>&\u{2028}\u{2029}", "<>&\u{2028}\u{2029}"),
    ] {
        let (status, headers, html) = rendered(admin_skin::render_preview(title, admin_path)).await;
        assert_eq!(status, StatusCode::OK);
        assert_shell(&headers, &html);
        let (value, inline) = settings(&html);
        assert_eq!(value["title"], title);
        assert_eq!(value["secure_path"], admin_path);
        let escaped_title = title
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;");
        assert!(
            html.contains(&format!("<title>{escaped_title}</title>")),
            "HTML title must be escaped independently of JSON"
        );
        for dangerous in ['<', '>', '&', '\u{2028}', '\u{2029}'] {
            assert!(
                !inline.contains(dangerous),
                "unsafe literal in inline settings JSON"
            );
        }
        for escape in ["\\u003c", "\\u003e", "\\u0026", "\\u2028", "\\u2029"] {
            assert!(
                inline.to_ascii_lowercase().contains(escape),
                "missing JSON escape: {escape}"
            );
        }
        assert_eq!(
            html.matches("<script").count(),
            baseline.matches("<script").count()
        );
        assert_eq!(
            html.matches("</script>").count(),
            baseline.matches("</script>").count()
        );
        assert!(!html.contains("<script>SKIN_TITLE_XSS"));
        assert!(!html.contains("<img src=x onerror=SKIN_PATH_XSS>"));
    }
}

/// Preserve TTF bytes and the raw request target (no client dot normalization).
async fn loopback_get(port: u16, path: &str) -> (StatusCode, String, Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        const LIMIT: u64 = 16 * 1024 * 1024;
        let mut raw = Vec::new();
        stream.take(LIMIT).read_to_end(&mut raw).await.unwrap();
        assert!(raw.len() < LIMIT as usize, "bounded fixture response");
        let end = raw
            .windows(4)
            .position(|part| part == b"\r\n\r\n")
            .expect("HTTP header terminator");
        let headers = String::from_utf8(raw[..end].to_vec()).unwrap();
        let code: u16 = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = &raw[end + 4..];
        let body = if headers
            .lines()
            .any(|line| line.eq_ignore_ascii_case("transfer-encoding: chunked"))
        {
            decode_chunks(body)
        } else {
            if headers
                .lines()
                .any(|line| line.to_ascii_lowercase().starts_with("content-length:"))
            {
                assert_eq!(
                    header(&headers, "content-length").parse::<usize>().unwrap(),
                    body.len()
                );
            }
            body.to_vec()
        };
        (StatusCode::from_u16(code).unwrap(), headers, body)
    })
    .await
    .expect("loopback request timeout")
}

fn decode_chunks(mut raw: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::new();
    loop {
        let end = raw
            .windows(2)
            .position(|part| part == b"\r\n")
            .expect("chunk size terminator");
        let size = std::str::from_utf8(&raw[..end])
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let size = usize::from_str_radix(size, 16).unwrap();
        raw = &raw[end + 2..];
        if size == 0 {
            break;
        }
        assert!(size <= raw.len().saturating_sub(2), "complete chunk");
        decoded.extend_from_slice(&raw[..size]);
        assert_eq!(&raw[size..size + 2], b"\r\n");
        raw = &raw[size + 2..];
    }
    decoded
}

async fn seed_setting(pool: &PgPool, key: &str, value: Value) {
    db_query("INSERT INTO tenant_settings(tenant_id,key,value) VALUES(sevenboard_tenant_or_null(),$1,$2) ON CONFLICT(tenant_id,key) DO UPDATE SET value=EXCLUDED.value WHERE tenant_settings.tenant_id=sevenboard_tenant_or_null()")
        .bind(key).bind(value).execute(pool).await.unwrap();
}

async fn read_active(pool: &PgPool) -> Option<Value> {
    db_query("SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key='theme.active'")
        .fetch_optional(pool).await.unwrap().map(|row| row.get("value"))
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run serially"]
async fn postgres_admin_skin_real_router_entry_redirect_assets_hashes_and_closed_paths() {
    with_plugin_env("admin-skin-http", |schema, _, _, _, _, _| async move {
        let (port, server) = start_server(&schema).await;
        let prefix = format!("/{ADMIN_PATH}/skin-preview/");
        let (status, headers, body) = loopback_get(port, &prefix).await;
        assert_eq!(status, StatusCode::OK);
        let html = String::from_utf8(body).unwrap();
        assert_shell(&headers, &html);
        assert_eq!(settings(&html).0["title"], "7Board");
        assert_eq!(settings(&html).0["secure_path"], ADMIN_PATH);
        let (status, headers, _) = loopback_get(port, prefix.trim_end_matches('/')).await;
        assert!(matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ));
        assert_eq!(header(&headers, "location"), prefix);
        let (status, _, body) = loopback_get(port, &format!("/{ADMIN_PATH}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.as_slice() == super::ADMIN_HTML.as_bytes(),
            "default admin must remain the exact native shell"
        );
        let manifest = source_manifest();
        for (path, original, mime) in ASSETS.iter().chain(PREVIEW_ONLY).copied() {
            let uri = format!("{prefix}{path}");
            let (status, headers, body) = loopback_get(port, &uri).await;
            assert_eq!(status, StatusCode::OK, "asset: {path}");
            assert_eq!(header(&headers, "content-type"), mime, "asset: {path}");
            assert_eq!(header(&headers, "x-content-type-options"), "nosniff");
            let etag = header(&headers, "etag").to_owned();
            assert!(
                etag.starts_with('"') && etag.ends_with('"') && etag.len() > 2,
                "quoted nonempty ETag"
            );
            if path == "adapter.js" {
                assert_eq!(sha256(&body), ADAPTER_SHA256);
            } else if path == "icons.json" {
                assert_eq!(sha256(&body), ICONS_SHA256);
            } else {
                assert_manifest_bytes(&manifest, path, &body);
            }
            assert!(
                body.as_slice() == original,
                "asset differs from embedded original: {path}"
            );
            let (again, repeated_headers, repeated_body) = loopback_get(port, &uri).await;
            assert_eq!(again, StatusCode::OK);
            assert_eq!(
                header(&repeated_headers, "etag"),
                etag,
                "stable ETag: {path}"
            );
            assert_eq!(sha256(&repeated_body), sha256(&body));
        }
        for path in [
            "index.html",
            "SOURCE.md",
            "config.json",
            "config.js",
            "unknown.js",
            "assets/unknown.js",
            "assets/index.js.map",
            "assets/INDEX.js",
            "Assets/index.js",
            "locales/en-us.js",
            "locales/ZH-CN.js",
            "locales/unknown.js",
            "assets/CODICON.TTF",
            "assets//index.js",
            "/assets/index.js",
            "assets/index.js/",
            "assets/./index.js",
            "assets/../assets/index.js",
            "../assets/index.js",
            "../../index.html",
            "%2e%2e/assets/index.js",
            "assets/%2e%2e/index.js",
            "assets/%69ndex.js",
            "assets/index%2ejs",
            "assets%2findex.js",
            "assets/%252e%252e/index.js",
            "assets/%00index.js",
            "assets/%index.js",
            "assets%5cindex.js",
            r"assets\index.js",
            r"assets\..\assets\index.js",
            "locales//en-US.js",
        ] {
            let (status, _, body) = loopback_get(port, &format!("{prefix}{path}")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "closed path: {path}");
            assert!(
                !String::from_utf8_lossy(&body).contains("window.settings"),
                "no HTML fallback: {path}"
            );
        }
        for path in [
            format!("/{ADMIN_PATH}/Skin-preview/"),
            "/wrong-admin/skin-preview/".to_owned(),
        ] {
            let (status, _, _) = loopback_get(port, &path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "non-entry: {path}");
        }
        drop(server);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run serially"]
async fn postgres_admin_skin_preview_is_independent_of_real_theme_switch_and_stored_settings() {
    with_plugin_env(
        "admin-skin-switch",
        |schema, pool, other, _, owner, _| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("/{ADMIN_PATH}/skin-preview/");
            let initial = read_active(&pool).await;
            let mut nonces = HashSet::new();
            let (status, headers, bytes) = loopback_get(port, &path).await;
            assert_eq!(status, StatusCode::OK);
            let html = String::from_utf8(bytes).unwrap();
            let nonce = assert_shell(&headers, &html);
            nonces.insert(nonce.clone());
            let expected = html.replace(&nonce, "RESPONSE_NONCE");
            assert_eq!(
                read_active(&pool).await,
                initial,
                "preview GET must not write theme selection"
            );
            for (key, value) in [
                ("site.app_name", "SKIN_STORED_TITLE_NOT_USED"),
                (
                    "custom_html",
                    "</script><script>SKIN_STORED_HTML_NOT_USED</script>",
                ),
                ("site.smtp_password", "SKIN_FIXTURE_SMTP_SECRET_NOT_REAL"),
                ("site.api_token", "SKIN_FIXTURE_API_SECRET_NOT_REAL"),
            ] {
                seed_setting(&pool, key, json!(value)).await;
            }
            seed_setting(
                &other,
                "site.app_name",
                json!("SKIN_FOREIGN_TITLE_NOT_USED"),
            )
            .await;
            seed_setting(&other, "theme.active", json!("Xboard")).await;
            for selection in ["ez-theme"] {
                let (status, result) = http_request(
                    port,
                    &route("theme/switchTheme"),
                    &owner,
                    Some(json!({"name":selection})),
                )
                .await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(result["data"], true);
                assert_eq!(read_active(&pool).await, Some(json!(selection)));
                let (status, list) = http_get(port, &route("theme/getThemes"), &owner).await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(list["data"]["active"], selection);
                for user_path in ["/", "/theme/ez-theme", "/theme/ez-theme/"] {
                    let (status, headers, bytes) = loopback_get(port, user_path).await;
                    assert_eq!(
                        status,
                        StatusCode::OK,
                        "user theme: {selection} {user_path}"
                    );
                    assert_eq!(header(&headers, "content-type"), "text/html; charset=utf-8");
                    let html = String::from_utf8(bytes).unwrap();
                    assert!(
                        !html.contains("adapter.js"),
                        "adapter leaked into user theme"
                    );
                    assert!(!html.contains("admin-skin-adapter"));
                    assert!(!html.contains("icons.json"));
                    let expected_script = "/theme/ez-theme/static/js/";
                    assert!(
                        html.contains(expected_script),
                        "selected user theme must actually render"
                    );
                }
                for _ in 0..2 {
                    let (status, headers, bytes) = loopback_get(port, &path).await;
                    assert_eq!(status, StatusCode::OK);
                    let html = String::from_utf8(bytes).unwrap();
                    let nonce = assert_shell(&headers, &html);
                    assert!(
                        nonces.insert(nonce.clone()),
                        "fresh nonce through theme switches"
                    );
                    assert_eq!(
                        html.replace(&nonce, "RESPONSE_NONCE"),
                        expected,
                        "preview must not follow theme.active"
                    );
                    assert_eq!(settings(&html).0["title"], "7Board");
                    assert!(!html.contains("SKIN_STORED_") && !html.contains("SKIN_FOREIGN_"));
                }
                assert_eq!(
                    read_active(&pool).await,
                    Some(json!(selection)),
                    "preview GET must not modify theme.active"
                );
                let (status, _, body) = loopback_get(port, &format!("/{ADMIN_PATH}")).await;
                assert_eq!(status, StatusCode::OK);
                assert!(
                    body.as_slice() == super::ADMIN_HTML.as_bytes(),
                    "native default unchanged after switch"
                );
            }
            assert_eq!(
                read_active(&other).await,
                Some(json!("Xboard")),
                "foreign selection unchanged"
            );
            drop(server);
        },
    )
    .await;
}
