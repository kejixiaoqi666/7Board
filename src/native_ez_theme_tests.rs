//! 内置 ez-theme 主题：注册表、旧选择回落、路由安全与租户 HTTP 回归（官方 Xboard 主题已移除）。
use super::super::admin_plugin_tests::{
    http_get, http_raw_get, http_request, route, start_server, with_plugin_env,
};
use super::*;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use tower::ServiceExt;

#[test]
fn ez_registry_is_a_closed_exact_case_whitelist() {
    assert_eq!(THEME_REGISTRY.map(|theme| theme.name), ["ez-theme"]);
    assert!(registered_theme("ez-theme").is_some());
    // 官方 Xboard 主题已移除，但名字仍保留，不能被上传包占用。
    for name in ["Xboard", "ez-theme"] {
        assert!(
            super::super::xboard_admin_theme::normalize_manifest(
                &json!({"name": name, "version": "1.0.0"})
            )
            .is_err(),
            "reserved name must not be uploadable"
        );
    }
    for name in [
        "",
        "Xboard",
        "xboard",
        "EZ-THEME",
        "neon",
        "../ez-theme",
        "/ez-theme",
        r"..\ez-theme",
        "%2e%2e",
        "ez-theme\0",
    ] {
        assert!(registered_theme(name).is_none(), "{name:?}");
    }
}

#[test]
fn ez_default_unknown_and_unavailable_fallback() {
    assert_eq!(configured_theme(None), "ez-theme");
    assert_eq!(configured_theme(Some(&json!("ez-theme"))), "ez-theme");
    // 库里残留的旧选择 "Xboard" 回落到 ez-theme。
    for value in [
        json!("Xboard"),
        Value::Null,
        json!(1),
        json!({}),
        json!(""),
        json!("ghost"),
        json!("../ez-theme"),
    ] {
        assert_eq!(configured_theme(Some(&value)), "ez-theme");
    }
    assert_eq!(effective_theme("ez-theme"), "ez-theme");
    assert!(registered_theme("ez-theme").unwrap().renderable);
    assert_eq!(effective_theme("ghost"), "ez-theme");
    assert_eq!(effective_theme("Xboard"), "ez-theme");
}

#[tokio::test]
async fn ez_assets_fallback_and_path_traversal_are_checked_by_router() {
    let app = Router::new().route("/theme/{name}/{*path}", get(registered_theme_asset));
    for path in [
        "/theme/Xboard/assets/umi.csp.js",
        "/theme/Xboard/assets/images/background.svg",
        "/theme/Xboard/icons/mdi.json?icons=home",
        "/theme/ghost/assets/umi.csp.js",
        "/theme/xboard/assets/umi.csp.js",
        "/theme/ez-theme/../static/js/index.db485585.js",
        "/theme/ez-theme/%2e%2e/static/js/index.db485585.js",
        "/theme/ez-theme/static/%2e%2e/js/index.db485585.js",
        "/theme/ez-theme/static%5cjs/index.db485585.js",
        "/theme/ez-theme/%252e%252e/static/js/index.db485585.js",
        "/theme/%2e%2e/static/js/index.db485585.js",
        "/theme/ez-theme//static/js/index.db485585.js",
        "/theme/ez-theme/static/js/unknown.js",
        "/theme/ez-theme/config.json",
        "/theme/ez-theme/assets/%00umi.csp.js",
    ] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[test]
fn ez_rendering_and_security_regression() {
    let values = ThemeValues {
        app_name: "7Board <test></script>".into(),
        app_description: "</script><script>alert(1)</script>".into(),
    };
    let html = render_ez_theme_page(&values, "v</script>", "0123456789abcdef").unwrap();
    assert!(html.contains("<title>7Board &lt;test&gt;&lt;/script&gt;</title>"));
    assert!(html.contains("\\u003c/script\\u003e"));
    // 只有模板自己的三个 </script>（桥接脚本 + 两个外链脚本）。
    assert_eq!(html.matches("</script>").count(), 3);
    assert!(!html.contains("<script>alert"));
    for script in html.split("<script").skip(1) {
        assert!(
            script
                .split_once('>')
                .unwrap()
                .0
                .contains("nonce=\"0123456789abcdef\"")
        );
    }
    assert!(!html.contains("/theme/Xboard/"));
    assert!(!content_security_policy("0123456789abcdef").contains("unsafe-eval"));
}

async fn seed_active(pool: &PgPool, value: Value) {
    db_query("INSERT INTO tenant_settings(tenant_id,key,value) VALUES(sevenboard_tenant_or_null(),$1,$2) ON CONFLICT(tenant_id,key) DO UPDATE SET value=EXCLUDED.value WHERE tenant_settings.tenant_id=sevenboard_tenant_or_null()")
        .bind(THEME_ACTIVE_KEY).bind(value).execute(pool).await.unwrap();
}

async fn read_active(pool: &PgPool) -> Option<Value> {
    db_query(
        "SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key=$1",
    )
    .bind(THEME_ACTIVE_KEY)
    .fetch_optional(pool)
    .await
    .unwrap()
    .map(|row| row.get("value"))
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_ez_theme_switch_audit_tenant_fallback_http() {
    with_plugin_env("ez-theme-switch", |schema, pool, other, _, owner, viewer| async move {
        let (port, server) = start_server(&schema).await;
        let list_path = route("theme/getThemes");
        let switch_path = route("theme/switchTheme");
        let (status, list) = http_get(port, &list_path, &owner).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list["data"]["active"], "ez-theme");
        assert_eq!(list["data"]["effective"], "ez-theme");
        assert_eq!(list["data"]["themes"].as_object().unwrap().len(), 1);
        assert_eq!(list["data"]["themes"]["ez-theme"]["renderable"], true);
        assert_eq!(list["data"]["themes"]["ez-theme"]["can_delete"], false);
        assert_eq!(read_active(&pool).await, None, "reading defaults must not write");
        let (status, headers, html) = http_raw_get(port, "/", &HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers.to_ascii_lowercase().contains("content-security-policy:"));
        assert!(html.contains("/theme/ez-theme/static/js/index.db485585.js"));
        assert!(html.contains("window.__EZ_THEME_BRIDGE__"));
        seed_active(&other, json!("ez-theme")).await;
        for credentials in [&viewer, &HeaderMap::new()] {
            let (status, _) = http_get(port, &list_path, credentials).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            let (status, _) = http_request(port, &switch_path, credentials, Some(json!({"name":"ez-theme"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
        for name in ["Xboard", "ghost", "neon", "../ez-theme", r"..\ez-theme", "%2e%2e", "xboard"] {
            let (status, _) = http_request(port, &switch_path, &owner, Some(json!({"name":name}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        }
        assert_eq!(read_active(&pool).await, None);
        let count: i64 = db_query("SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND action='theme.switch'")
            .fetch_one(&pool).await.unwrap().get(0);
        assert_eq!(count, 0, "denied and invalid writes must not audit success");
        let (status, out) = http_request(port, &switch_path, &owner, Some(json!({"name":"ez-theme"}))).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["data"], true);
        assert_eq!(read_active(&pool).await, Some(json!("ez-theme")));
        let (_, list) = http_get(port, &list_path, &owner).await;
        assert_eq!(list["data"]["active"], "ez-theme");
        assert_eq!(list["data"]["effective"], "ez-theme");
        assert_eq!(read_active(&other).await, Some(json!("ez-theme")));
        let audits = db_query("SELECT actor_admin_id,resource_type,resource_id,outcome,details FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND action='theme.switch' ORDER BY id")
            .fetch_all(&pool).await.unwrap();
        assert_eq!(audits.len(), 1);
        assert!(audits[0].get::<i64, _>("actor_admin_id") > 0);
        assert_eq!(audits[0].get::<String, _>("resource_type"), "theme");
        assert_eq!(audits[0].get::<String, _>("resource_id"), "ez-theme");
        assert_eq!(audits[0].get::<String, _>("outcome"), "success");
        assert_eq!(audits[0].get::<Value, _>("details"), json!({"from":"ez-theme","to":"ez-theme","effective":"ez-theme"}));
        let foreign_count: i64 = db_query("SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND action='theme.switch'")
            .fetch_one(&other).await.unwrap().get(0);
        assert_eq!(foreign_count, 0);
        // 库里残留的旧 Xboard 选择与无效值都回落到 ez-theme。
        for invalid in [json!("Xboard"), json!("ghost"), json!("../ez-theme"), Value::Null] {
            seed_active(&pool, invalid).await;
            let (_, list) = http_get(port, &list_path, &owner).await;
            assert_eq!(list["data"]["active"], "ez-theme");
            assert_eq!(list["data"]["effective"], "ez-theme");
            let (status, _, html) = http_raw_get(port, "/", &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK);
            assert!(html.contains("/theme/ez-theme/static/js/index.db485585.js"));
            assert!(!html.contains("/theme/Xboard/"));
        }
        drop(server);
    }).await;
}

/// Inspect every tag, including external scripts, not only the first inline block.
fn assert_ez_nonce_and_headers(headers: &str, html: &str) -> String {
    let header = |name: &str| -> String {
        let values: Vec<_> = headers
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
            .collect();
        assert_eq!(values.len(), 1, "one {name} header required");
        values[0].to_owned()
    };
    assert_eq!(header("content-type"), "text/html; charset=utf-8");
    assert_eq!(header("cache-control"), "no-store");
    assert_eq!(header("x-content-type-options"), "nosniff");
    assert_eq!(header("referrer-policy"), "no-referrer");
    let csp = header("content-security-policy");
    let nonce = csp
        .split("'nonce-")
        .nth(1)
        .unwrap()
        .split('\'')
        .next()
        .unwrap();
    assert_eq!(nonce.len(), 32);
    assert!(
        nonce
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    );
    let directive = |name: &str| -> &str {
        csp.split(';')
            .map(str::trim)
            .find(|part| part.starts_with(&format!("{name} ")))
            .unwrap()
    };
    assert!(directive("script-src").contains(&format!("'nonce-{nonce}'")));
    assert!(!directive("script-src").contains("'unsafe-inline'"));
    assert!(!csp.contains("'unsafe-eval'"));
    // Existing runtime CSS injection retains its own style-src policy. Every
    // HTML style tag must still carry this response's nonce, checked below.
    assert_eq!(directive("connect-src"), "connect-src 'self'");
    assert_eq!(directive("object-src"), "object-src 'none'");
    for (tag, minimum) in [("script", 3), ("style", 2)] {
        let openings: Vec<_> = html.split(&format!("<{tag}")).skip(1).collect();
        assert!(openings.len() >= minimum, "missing {tag} blocks");
        for tail in &openings {
            let opening = tail.split_once('>').expect("complete opening tag").0;
            assert_eq!(
                opening.matches("nonce=").count(),
                1,
                "{tag} nonce must be unique"
            );
            assert!(
                opening.contains(&format!("nonce=\"{nonce}\"")),
                "{tag} nonce disagrees with header"
            );
        }
        assert_eq!(html.matches(&format!("</{tag}>")).count(), openings.len());
    }
    nonce.to_owned()
}

fn ez_bridge(html: &str) -> Value {
    let assignment = html
        .split("window.__EZ_THEME_BRIDGE__")
        .nth(1)
        .expect("controlled bridge");
    let expression = assignment.split_once('=').unwrap().1.trim_start();
    let json = expression
        .strip_prefix("Object.freeze(")
        .unwrap_or(expression);
    // Stream parser consumes exactly the object and ignores the JS semicolon.
    let value = serde_json::Deserializer::from_str(json)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap();
    let object = value.as_object().unwrap();
    assert_eq!(
        object.len(),
        5,
        "bridge must not grow arbitrary tenant config"
    );
    for key in ["title", "description", "logo", "version", "theme_color"] {
        assert!(object[key].is_string(), "{key}");
    }
    value
}

fn assert_ez_same_origin_shell(html: &str) {
    assert!(html.contains("<base href=\"/theme/ez-theme/\""));
    assert!(html.contains("/theme/ez-theme/static/js/chunk-vendors.db485585.js"));
    assert!(html.contains("/theme/ez-theme/static/js/index.db485585.js"));
    assert!(!html.contains("/theme/Xboard/"));
    for tail in html.split("src=\"").skip(1) {
        let url = tail.split('"').next().unwrap();
        assert!(
            url.starts_with("/theme/ez-theme/") && !url.starts_with("//"),
            "non-local asset src"
        );
    }
    for tail in html.split("href=\"").skip(1) {
        let url = tail.split('"').next().unwrap();
        // Original Google Fonts may remain; no other remote static host is allowed.
        assert!(
            url.starts_with("/theme/ez-theme/")
                || url == "./images/logo.png"
                || (url == "https://fonts.googleapis.com"
                    || url.starts_with("https://fonts.googleapis.com/"))
                || url == "https://fonts.gstatic.com",
            "unexpected href"
        );
    }
    for forbidden in [
        "config.js",
        "config.json",
        "apiHost",
        "API_BASE_URL",
        "baseURL",
        "custom_html",
    ] {
        assert!(
            !html.contains(forbidden),
            "unexpected shell config: {forbidden}"
        );
    }
    ez_bridge(html);
}

#[tokio::test]
async fn ez_embedded_assets_are_distinct_cached_and_unknown_files_are_404() {
    use axum::http::header::CACHE_CONTROL;
    let app = Router::new().route("/theme/{name}/{*path}", get(registered_theme_asset));
    for (path, bytes, content_type) in [
        (
            "static/js/index.db485585.js",
            &include_bytes!("../web/ez-theme/static/js/index.db485585.js")[..],
            JS_CONTENT_TYPE,
        ),
        (
            "static/js/5678.db485585.js",
            &include_bytes!("../web/ez-theme/static/js/5678.db485585.js")[..],
            JS_CONTENT_TYPE,
        ),
        (
            "static/js/6432.db485585.js",
            &include_bytes!("../web/ez-theme/static/js/6432.db485585.js")[..],
            JS_CONTENT_TYPE,
        ),
        (
            "static/js/chunk-vendors.db485585.js",
            &include_bytes!("../web/ez-theme/static/js/chunk-vendors.db485585.js")[..],
            JS_CONTENT_TYPE,
        ),
        (
            "static/css/6882.db485585.css",
            &include_bytes!("../web/ez-theme/static/css/6882.db485585.css")[..],
            "text/css; charset=utf-8",
        ),
        (
            "images/logo.png",
            &include_bytes!("../web/ez-theme/images/logo.png")[..],
            "image/png",
        ),
        (
            "images/background.jpg",
            &include_bytes!("../web/ez-theme/images/background.jpg")[..],
            "image/jpeg",
        ),
    ] {
        let uri = format!("/theme/ez-theme/{path}");
        let response = app
            .clone()
            .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[CONTENT_TYPE], content_type);
        assert_eq!(
            response.headers()[CACHE_CONTROL],
            "public, max-age=3600, must-revalidate"
        );
        let etag = response.headers()[ETAG].clone();
        assert_eq!(etag.to_str().unwrap(), compute_etag(bytes));
        let actual = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&actual[..], bytes);
        let cached = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .header(IF_NONE_MATCH, &etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(cached.headers()[ETAG], etag);
        assert_eq!(
            cached.headers()[CACHE_CONTROL],
            "public, max-age=3600, must-revalidate"
        );
        assert!(
            cached
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
        let stale = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .header(IF_NONE_MATCH, "\"0000000000000000\"")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            stale.status(),
            StatusCode::OK,
            "stale ETag must not validate ez bytes"
        );
    }
    for path in [
        "/theme/ez-theme/assets/umi.csp.js",
        "/theme/ez-theme/assets/images/background.svg",
        "/theme/ez-theme/config.js",
        "/theme/ez-theme/config.json",
        "/theme/ez-theme/dashboard.blade.php",
        "/theme/ez-theme/static/js/unknown.js",
        "/theme/ez-theme/../static/js/index.db485585.js",
        "/theme/ez-theme/%2e%2e/static/js/index.db485585.js",
        "/theme/ez-theme/static/%2e%2e/js/index.db485585.js",
        "/theme/ez-theme/static%5cjs/index.db485585.js",
        "/theme/ez-theme/%252e%252e/static/js/index.db485585.js",
        "/theme/ez-theme//static/js/index.db485585.js",
        "/theme/ez-theme/static/js/%00index.db485585.js",
        "/theme/ez-theme/static/js/index.db485585.js.map",
        "/theme/Xboard/static/js/index.db485585.js",
    ] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(
            !response
                .headers()
                .get(CONTENT_TYPE)
                .is_some_and(|v| v.to_str().unwrap().contains("text/html")),
            "must not serve SPA HTML as an asset: {path}"
        );
    }
}

async fn seed_ez_setting(pool: &PgPool, key: &str, value: Value) {
    db_query("INSERT INTO tenant_settings(tenant_id,key,value) VALUES(sevenboard_tenant_or_null(),$1,$2) ON CONFLICT(tenant_id,key) DO UPDATE SET value=EXCLUDED.value WHERE tenant_settings.tenant_id=sevenboard_tenant_or_null()")
        .bind(key).bind(value).execute(pool).await.unwrap();
}

/// Included automatically by realdb-gate.sh's `cargo test -- --ignored`.
/// Existing disposable-role/schema fixture and real assembled HTTP router;
/// no mock response, external request or additional database pool.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_ez_theme_nonce_stored_xss_assets_and_legacy_fallback_http() {
    with_plugin_env("ez-shell-security", |schema, pool, other, _, owner, _| async move {
        let (port, server) = start_server(&schema).await;
        assert_eq!(read_active(&pool).await, None);
        let (status, list) = http_get(port, &route("theme/getThemes"), &owner).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["data"]["active"], "ez-theme");
        assert_eq!(list["data"]["effective"], "ez-theme");
        assert_eq!(list["data"]["themes"]["ez-theme"]["renderable"], true);
        let anonymous = HeaderMap::new();
        let mut nonces = std::collections::HashSet::new();
        for _ in 0..3 {
            let (status, headers, html) = http_raw_get(port, "/", &anonymous).await;
            assert_eq!(status, StatusCode::OK);
            assert_ez_same_origin_shell(&html);
            assert!(nonces.insert(assert_ez_nonce_and_headers(&headers, &html)), "nonce reused across requests");
        }
        assert_eq!(read_active(&pool).await, None, "default GET must not write selection");
        for (index, key) in ["custom_html", "site.custom_html", "theme.custom_html", "theme.Xboard.custom_html", "theme.ez-theme.custom_html"].into_iter().enumerate() {
            seed_ez_setting(&pool, key, json!(format!("</script><script>EZ_CUSTOM_HTML_{index}</script><img src=x onerror=alert({index})>"))).await;
        }
        for key in ["site.logo", "site.app_url", "theme.ez-theme.logo", "theme.ez-theme.theme_color", "theme.ez-theme.api_url", "theme.ez-theme.API_CONFIG", "theme.ez-theme.assets_path"] {
            seed_ez_setting(&pool, key, json!("https://ez-attacker.invalid/INJECTED_CONFIG")).await;
        }
        let hostile_name = "</title><script>EZ_NAME_XSS</script>&\"'";
        let hostile_description = "</script><script>EZ_DESCRIPTION_XSS</script>&\u{2028}\u{2029}";
        seed_ez_setting(&pool, "site.app_name", json!(hostile_name)).await;
        seed_ez_setting(&pool, "site.app_description", json!(hostile_description)).await;
        seed_ez_setting(&other, "site.app_name", json!("EZ_FOREIGN_TENANT")).await;
        let (status, headers, html) = http_raw_get(port, "/", &anonymous).await;
        assert_eq!(status, StatusCode::OK);
        assert!(nonces.insert(assert_ez_nonce_and_headers(&headers, &html)));
        assert_ez_same_origin_shell(&html);
        assert_eq!(ez_bridge(&html)["title"], hostile_name);
        assert_eq!(ez_bridge(&html)["description"], hostile_description);
        assert_eq!(ez_bridge(&html)["logo"], "/theme/ez-theme/images/logo.png");
        assert_eq!(ez_bridge(&html)["theme_color"], "#355cc2");
        assert!(!html.contains("INJECTED_CONFIG"));
        assert!(html.contains("\\u2028") && html.contains("\\u2029"));
        assert!(html.contains("<title>&lt;/title&gt;&lt;script&gt;EZ_NAME_XSS&lt;/script&gt;&amp;&quot;&#39;</title>"));
        assert!(html.contains("\\u003c/script\\u003e\\u003cscript\\u003eEZ_DESCRIPTION_XSS"));
        assert!(!html.contains(hostile_name) && !html.contains(hostile_description));
        assert!(!html.contains("EZ_FOREIGN_TENANT"));
        for index in 0..5 {
            assert!(!html.contains(&format!("EZ_CUSTOM_HTML_{index}")), "custom_html must not be emitted even escaped");
        }

        for path in ["/theme/ez-theme/static/js/index.db485585.js", "/theme/ez-theme/static/js/chunk-vendors.db485585.js", "/theme/ez-theme/images/logo.png"] {
            let (status, headers, body) = http_raw_get(port, path, &anonymous).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(headers.to_ascii_lowercase().contains("etag:"));
            assert!(!body.is_empty());
            assert!(!body.starts_with("<!doctype html>"));
        }
        let (status, _, config_chunk) = http_raw_get(port, "/theme/ez-theme/static/js/4642.db485585.js", &anonymous).await;
        assert_eq!(status, StatusCode::OK);
        assert!(config_chunk.contains("API_CONFIG:{urlMode:\"static\",showCheckBackend:!1,staticBaseUrl:[\"/api/v1\"]"));
        assert!(config_chunk.contains("apiPath:\"/api/v1\""));
        assert!(config_chunk.contains("window.__EZ_THEME_BRIDGE__"));
        assert!(config_chunk.contains("window.EZ_CONFIG="));
        assert!(!config_chunk.contains("INJECTED_CONFIG"));
        for path in ["/theme/ez-theme/config.js", "/theme/ez-theme/config.json", "/theme/ez-theme/static/js/missing.js", "/theme/ez-theme/%2e%2e/config.json", "/theme/ez-theme/static%5cjs/index.db485585.js", "/theme/ez-theme/%252e%252e/config.json"] {
            let (status, _, _) = http_raw_get(port, path, &anonymous).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
        // 官方 Xboard 主题已移除：不能再切换过去，库里残留的旧选择仍渲染 ez-theme。
        let (status, _) = http_request(port, &route("theme/switchTheme"), &owner, Some(json!({"name":"Xboard"}))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(read_active(&pool).await, None);
        for selection in [json!("Xboard"), json!("unknown-stored-theme")] {
            seed_active(&pool, selection).await;
            let (status, headers, html) = http_raw_get(port, "/", &anonymous).await;
            assert_eq!(status, StatusCode::OK);
            assert!(nonces.insert(assert_ez_nonce_and_headers(&headers, &html)));
            assert_ez_same_origin_shell(&html);
            assert!(!html.contains("window.settings"));
            assert!(!html.contains("EZ_CUSTOM_HTML_"));
            assert!(!html.contains(hostile_name) && !html.contains(hostile_description));
            let (_, list) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(list["data"]["active"], "ez-theme");
            assert_eq!(list["data"]["effective"], "ez-theme");
        }
        drop(server);
    }).await;
}

/// The ignored-test discovery used by realdb-gate includes this real `run()` HTTP
/// regression. On the old router the first alias GET is 404 (expected 200), so
/// the test cannot pass by testing only a separately assembled toy router.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_ez_theme_exact_entry_routes_share_root_shell_http() {
    with_plugin_env(
        "ez-exact-entry",
        |schema, pool, other, _, _, _| async move {
            seed_ez_setting(&pool, "site.app_name", json!("EZ_ENTRY_OWN_TENANT")).await;
            seed_ez_setting(&other, "site.app_name", json!("EZ_ENTRY_FOREIGN_TENANT")).await;
            seed_active(&other, json!("Xboard")).await;
            let (port, server) = start_server(&schema).await;
            let anonymous = HeaderMap::new();
            let entries = ["/theme/ez-theme", "/theme/ez-theme/"];
            let mut nonces = std::collections::HashSet::new();
            // Missing selection and explicit EZ must both work without writing
            // a default or borrowing the other tenant's Xboard selection.
            for selection in [None, Some(json!("ez-theme"))] {
                if let Some(value) = selection.as_ref() {
                    seed_active(&pool, value.clone()).await;
                }
                let (status, headers, root) = http_raw_get(port, "/", &anonymous).await;
                assert_eq!(status, StatusCode::OK);
                let root_nonce = assert_ez_nonce_and_headers(&headers, &root);
                assert!(nonces.insert(root_nonce.clone()));
                let expected = root.replace(&root_nonce, "RESPONSE_NONCE");
                for path in entries {
                    let (status, headers, html) = http_raw_get(port, path, &anonymous).await;
                    assert_eq!(
                        status,
                        StatusCode::OK,
                        "exact entry {path}; old router returns 404"
                    );
                    let nonce = assert_ez_nonce_and_headers(&headers, &html);
                    assert!(nonces.insert(nonce.clone()), "nonce reused for {path}");
                    assert_ez_same_origin_shell(&html);
                    assert_eq!(ez_bridge(&html)["title"], "EZ_ENTRY_OWN_TENANT");
                    assert!(!html.contains("EZ_ENTRY_FOREIGN_TENANT"));
                    assert_eq!(
                        html.replace(&nonce, "RESPONSE_NONCE"),
                        expected,
                        "same root template at {path}"
                    );
                    let csp = headers
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-security-policy")
                                .then(|| value.trim())
                        })
                        .unwrap();
                    assert_eq!(csp, content_security_policy(&nonce), "unchanged full CSP");
                    // A GET entry must not accidentally register a POST handler.
                    let (status, _) = http_request(port, path, &anonymous, Some(json!({}))).await;
                    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
                }
                assert_eq!(
                    read_active(&pool).await,
                    selection,
                    "entry GET must not write theme.active"
                );
            }
            for path in [
                "/theme/EZ-THEME",
                "/theme/EZ-THEME/",
                "/theme/ez-theme//",
                "/theme/ez-theme/login",
                "/theme/ez-theme/index.html",
                "/theme/ez-theme/config.js",
                "/theme/ez-theme/config.json",
                "/theme/ez-theme/static/js/missing.js",
                "/theme/ez-theme/dashboard.blade.php",
                "/theme/ez-theme/%2e%2e/config.json",
                "/theme/ez-theme/%252e%252e/config.json",
                "/theme/ez-theme/static%5cjs/index.db485585.js",
                "/theme/Xboard",
                "/theme/Xboard/",
                "/theme/ghost",
                "/theme/ghost/",
            ] {
                let (status, _, body) = http_raw_get(port, path, &anonymous).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "non-entry {path}");
                assert!(
                    !body.contains("window.__EZ_THEME_BRIDGE__"),
                    "no HTML fallback: {path}"
                );
            }
            // 本租户残留旧 Xboard 或无效选择时，根路径和入口都仍是 ez-theme。
            seed_active(&other, json!("ez-theme")).await;
            for selection in [
                json!("Xboard"),
                json!("unknown-stored-theme"),
                Value::Null,
                json!({}),
            ] {
                seed_active(&pool, selection.clone()).await;
                for path in ["/", "/theme/ez-theme", "/theme/ez-theme/"] {
                    let (status, headers, html) = http_raw_get(port, path, &anonymous).await;
                    assert_eq!(status, StatusCode::OK, "selection={selection} path={path}");
                    assert_ez_nonce_and_headers(&headers, &html);
                    assert_ez_same_origin_shell(&html);
                    assert!(!html.contains("window.settings"));
                }
                assert_eq!(read_active(&pool).await, Some(selection));
            }
            assert_eq!(read_active(&other).await, Some(json!("ez-theme")));
            drop(server);
        },
    )
    .await;
}
