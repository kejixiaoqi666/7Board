//! Theme admin routes (#203 `theme/delete`, #204 `theme/getThemeConfig`, #205 `theme/getThemes`)
//! real loopback HTTP contracts.
//!
//! The assembled admin router runs on a loopback port against a disposable PostgreSQL schema, so
//! routing, envelope, permission gate, tenant isolation and the authoritative rows are exercised
//! together. Upstream reference (commit 4f48e61a): `V2/Admin/ThemeController::{getThemes,
//! getThemeConfig,delete}` with `App\Services\ThemeService`.
//!
//! Recorded deliberate divergences (see also the handler module):
//!   * Themes live in `theme_packages` + `tenant_settings` instead of the filesystem; only the
//!     only the built-in ez-theme is renderable and the default (official Xboard theme removed).
//!   * `getThemeConfig` answers `404 主题不存在` for an unknown theme where upstream answers
//!     `success(null)`; `delete` answers `403 系统主题不能删除` / `404 主题不存在` where upstream
//!     throws a 400 ApiException with English text.
//!   * Missing `default_value` yields `""` like upstream `initConfig` (`default_value ?? ''`).
use super::admin_notice_tests::audit_count;
use super::admin_plugin_tests::{
    http_get, http_multipart, http_request, route, start_server, with_plugin_env,
};
use super::xboard_admin_package::zip_fixture::{build, multipart};
use super::*;
use sha2::{Digest, Sha256};

fn assert_refused(value: &Value, message: &str) {
    assert_eq!(value["status"], json!("fail"), "{value}");
    assert_eq!(value["message"], json!(message), "{value}");
    assert_eq!(value["data"], Value::Null, "{value}");
    assert_eq!(value["error"], Value::Null, "{value}");
    assert_eq!(value.as_object().unwrap().len(), 4, "{value}");
}

fn manifest(name: &str, version: &str, configs: Value) -> Value {
    json!({
        "name": name, "description": format!("{name} theme"), "version": version,
        "images": "", "configs": configs,
    })
}

/// Seeds one tenant's `theme_packages` row and returns its `package_sha256` hex.
async fn seed_theme(
    pool: &PgPool,
    name: &str,
    version: &str,
    manifest: Value,
    bytes: i64,
) -> String {
    let digest = Sha256::digest(format!("{name}:{version}").as_bytes()).to_vec();
    db_query(
        "INSERT INTO theme_packages(name,version,description,manifest,package_sha256,package_bytes,entry_count) \
         VALUES($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(name)
    .bind(version)
    .bind(format!("{name} theme"))
    .bind(&manifest)
    .bind(&digest)
    .bind(bytes)
    .bind(3_i32)
    .execute(pool)
    .await
    .unwrap();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

async fn seed_setting(pool: &PgPool, key: &str, value: Value) {
    db_query(
        "INSERT INTO tenant_settings(tenant_id,key,value) \
         VALUES(sevenboard_tenant_or_null(),$1,$2) \
         ON CONFLICT(tenant_id,key) DO UPDATE SET value=EXCLUDED.value",
    )
    .bind(key)
    .bind(value)
    .execute(pool)
    .await
    .unwrap();
}

async fn setting(pool: &PgPool, key: &str) -> Option<Value> {
    db_query("SELECT value FROM tenant_settings WHERE key=$1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .unwrap()
        .map(|r| r.get(0))
}

fn user_configs() -> Value {
    json!([
        {"label": "主色", "placeholder": "", "field_name": "accent", "field_type": "input", "default_value": "#ffffff"},
        {"label": "Logo", "placeholder": "", "field_name": "logo", "field_type": "input"}
    ])
}

// #206 POST theme/saveThemeConfig
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_theme_save_config_real_loopback_http_contract() {
    with_plugin_env(
        "theme-save-config",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("theme/saveThemeConfig");
            // ez-theme 没有可配置项：返回空对象且不写任何键；已移除的 Xboard 是 404。
            let (status, out) = http_request(
                port, &path, &owner,
                Some(json!({"name":"ez-theme","config":{"theme_color":"darkblue","ignored":"x"}})),
            ).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!({}), "{out}");
            let written: i64 = db_query("SELECT count(*) FROM tenant_settings WHERE key LIKE 'theme.ez-theme.%'")
                .fetch_one(&pool).await.unwrap().get(0);
            assert_eq!(written, 0);
            let (status, out) = http_request(port, &path, &owner,
                Some(json!({"name":"Xboard","config":{"theme_color":"darkblue"}}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{out}");
            assert_refused(&out, "主题不存在");
            db_query("INSERT INTO tenant_settings(tenant_id,key,value) VALUES(sevenboard_tenant_or_null(),$1,$2)")
                .bind("theme.ez-theme.theme_color").bind(json!("foreign")) .execute(&other).await.unwrap();
            let (status, denied) = http_request(port, &path, &viewer, Some(json!({"name":"ez-theme","config":{"theme_color":"red"}}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            assert_refused(&denied, "无权访问");
            drop(server);
        },
    ).await;
}

// #207 POST theme/upload
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_theme_upload_real_loopback_http_contract() {
    with_plugin_env(
        "theme-upload-http",
        |schema, pool, _other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("theme/upload");
            let data = build(&[
                (
                    "Upload/config.json",
                    br#"{"name":"Upload","version":"1.0.0","description":"x","configs":[]}"#,
                ),
                ("Upload/dashboard.blade.php", b"x"),
            ]);
            let (ct, body) = multipart("file", "upload.zip", &data);
            let (status, out) = http_multipart(port, &path, &owner, &ct, &body).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], true, "{out}");
            let count: i64 =
                db_query("SELECT count(*)::bigint FROM theme_packages WHERE name='Upload'")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get(0);
            assert_eq!(count, 1);
            let (ct, body) = multipart("file", "bad.tar", &data);
            let (status, refused) = http_multipart(port, &path, &owner, &ct, &body).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
            let (ct, body) = multipart("file", "viewer.zip", &data);
            let (status, denied) = http_multipart(port, &path, &viewer, &ct, &body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            assert_refused(&denied, "无权访问");
            drop(server);
        },
    )
    .await;
}

// #203 POST theme/delete
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_theme_delete_real_loopback_http_contract() {
    with_plugin_env(
        "theme-delete",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("theme/delete");

            seed_theme(
                &pool,
                "neon",
                "1.2.0",
                manifest("neon", "1.2.0", user_configs()),
                4096,
            )
            .await;
            seed_theme(
                &pool,
                "aurora",
                "1.0.0",
                manifest("aurora", "1.0.0", user_configs()),
                2048,
            )
            .await;
            seed_setting(&pool, "theme.neon.accent", json!("#ff0000")).await;
            seed_setting(&pool, "theme.aurora.accent", json!("#00ff00")).await;
            // Tenant B keeps its own `neon` package with its own settings.
            seed_theme(
                &other,
                "neon",
                "9.9.9",
                manifest("neon", "9.9.9", user_configs()),
                1024,
            )
            .await;
            seed_setting(&other, "theme.neon.accent", json!("#0000ff")).await;

            // System themes and unknown names are refused without touching rows.
            for name in ["ez-theme", "Xboard", "V2BOARD"] {
                let (status, out) =
                    http_request(port, &path, &owner, Some(json!({"name": name}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_refused(&out, "系统主题不能删除");
            }
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "ghost"}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{out}");
            assert_refused(&out, "主题不存在");
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "../neon"}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{out}");
            let (status, out) = http_request(port, &path, &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_refused(&out, "主题名称不能为空");

            // A real delete removes the manifest row and every `theme.neon.*` setting, audits it,
            // and leaves the sibling theme untouched.
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "neon"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], json!("success"), "{out}");
            assert_eq!(out["data"], json!(true), "{out}");
            let left: i64 = db_query("SELECT count(*) FROM theme_packages WHERE name='neon'")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            assert_eq!(left, 0, "neon row must be gone");
            assert_eq!(setting(&pool, "theme.neon.accent").await, None);
            assert_eq!(
                setting(&pool, "theme.aurora.accent").await,
                Some(json!("#00ff00"))
            );
            let audit = db_query(
                "SELECT resource_type,resource_id,outcome FROM audit_events \
                 WHERE action='theme.delete' ORDER BY id DESC LIMIT 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(audit.get::<String, _>(0), "theme");
            assert_eq!(audit.get::<String, _>(1), "neon");
            assert_eq!(audit.get::<String, _>(2), "success");

            // Deleting twice is a plain 404; tenant B's identically named theme survives.
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "neon"}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{out}");
            let foreign: i64 = db_query("SELECT count(*) FROM theme_packages WHERE name='neon'")
                .fetch_one(&other)
                .await
                .unwrap()
                .get(0);
            assert_eq!(foreign, 1, "tenant B's neon must survive");
            assert_eq!(
                setting(&other, "theme.neon.accent").await,
                Some(json!("#0000ff"))
            );

            // Read-only admin cannot delete.
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"name": "aurora"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_refused(&out, "无权访问");
            let (status, out) = http_request(
                port,
                &path,
                &HeaderMap::new(),
                Some(json!({"name": "aurora"})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(
                db_query("SELECT count(*) FROM theme_packages WHERE name='aurora'")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                1
            );
            assert_eq!(audit_count(&pool, "theme.delete").await, 1);
            drop(server);
        },
    )
    .await;
}

// #204 POST theme/getThemeConfig
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_theme_config_real_loopback_http_contract() {
    with_plugin_env(
        "theme-config",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("theme/getThemeConfig");

            // 内置 ez-theme 没有可配置项；已移除的 Xboard 是 404，旧键残留也不会被读出。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "ez-theme"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], json!("success"), "{out}");
            assert_eq!(out["data"], json!({}), "{out}");
            assert_eq!(out.as_object().unwrap().len(), 4, "{out}");
            seed_setting(&pool, "theme.Xboard.theme_color", json!("blue")).await;
            seed_setting(&other, "theme.ez-theme.theme_color", json!("black")).await;
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "Xboard"}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{out}");
            assert_refused(&out, "主题不存在");
            let (_, out) =
                http_request(port, &path, &owner, Some(json!({"name": "ez-theme"}))).await;
            assert_eq!(out["data"], json!({}), "{out}");

            // Uploaded theme: manifest defaults for declared fields, "" when no default_value.
            seed_theme(
                &pool,
                "neon",
                "1.0.0",
                manifest("neon", "1.0.0", user_configs()),
                2048,
            )
            .await;
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "neon"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(
                out["data"],
                json!({"accent": "#ffffff", "logo": ""}),
                "{out}"
            );

            // Unknown / invalid / missing names are refused: 404 for unknown, 422 for blank.
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "ghost"}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{out}");
            assert_refused(&out, "主题不存在");
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "no such"}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{out}");
            assert_refused(&out, "主题不存在");

            let (status, out) = http_request(port, &path, &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_refused(&out, "主题名称不能为空");

            // Read-only and anonymous admins cannot read theme configuration.
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"name": "ez-theme"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_refused(&out, "无权访问");
            let (status, out) = http_request(
                port,
                &path,
                &HeaderMap::new(),
                Some(json!({"name": "ez-theme"})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            drop(server);
        },
    )
    .await;
}

// #205 GET theme/getThemes
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_theme_list_real_loopback_http_contract() {
    with_plugin_env(
        "theme-list",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("theme/getThemes");

            // The registry default is the embedded, renderable ez-theme.
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"]["active"], json!("ez-theme"), "{out}");
            assert_eq!(out["data"]["effective"], json!("ez-theme"), "{out}");
            assert_eq!(out["data"]["themes"]["ez-theme"]["renderable"], true);
            let themes = out["data"]["themes"].as_object().unwrap();
            assert_eq!(themes.len(), 1, "{out}");
            assert!(
                themes.get("Xboard").is_none(),
                "official theme removed: {out}"
            );
            let builtin = &themes["ez-theme"];
            assert_eq!(builtin["name"], json!("ez-theme"));
            assert_eq!(builtin["is_system"], json!(true));
            assert_eq!(builtin["can_delete"], json!(false));
            assert_eq!(builtin["renderable"], json!(true));
            assert_eq!(builtin["version"], json!("1.0.0"));
            assert_eq!(builtin["configs"], json!([]), "{builtin}");
            assert!(!out.to_string().contains("custom_html"), "{out}");

            // An uploaded tenant theme is listed with its manifest and self-proving metadata.
            let sha = seed_theme(
                &pool,
                "neon",
                "1.2.0",
                manifest("neon", "1.2.0", user_configs()),
                4096,
            )
            .await;
            // A same-named tenant B package must never appear in tenant A's list.
            seed_theme(
                &other,
                "foreign",
                "2.0.0",
                manifest("foreign", "2.0.0", user_configs()),
                512,
            )
            .await;

            let (_, out) = http_get(port, &path, &owner).await;
            let themes = out["data"]["themes"].as_object().unwrap();
            assert_eq!(themes.len(), 2, "{out}");
            assert!(themes.get("foreign").is_none(), "tenant B leaked: {out}");
            let neon = &themes["neon"];
            assert_eq!(neon["name"], json!("neon"));
            assert_eq!(neon["version"], json!("1.2.0"));
            assert_eq!(neon["is_system"], json!(false));
            assert_eq!(neon["can_delete"], json!(true));
            assert_eq!(neon["renderable"], json!(false));
            assert_eq!(neon["package_bytes"], json!(4096));
            assert_eq!(neon["package_sha256"], json!(sha));
            assert!(neon["updated_at"].as_i64().is_some(), "{neon}");
            assert_eq!(neon["configs"].as_array().unwrap().len(), 2);

            // Read-only and anonymous admins cannot enumerate themes.
            let (status, out) = http_get(port, &path, &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_refused(&out, "无权访问");
            let (status, out) = http_get(port, &path, &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            drop(server);
        },
    )
    .await;
}
