//! Admin theme API (`/api/v2/{admin}/theme/*`) against a disposable PostgreSQL. Proves:
//! built-in ez-theme is listed with no configurable fields (official Xboard theme removed),
//! uploads are validated in memory (size/name/type/path/manifest) and recorded as manifest
//! rows, version upgrades only move forward, delete refuses the system theme and cleans
//! settings, every write is audited, and permission/tenant isolation hold.
use super::admin_notice_tests::{audit_count, body, json_body, second_admin, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::xboard_admin_package::zip_fixture::{build, multipart};
use super::*;
use axum::body::Bytes;

fn upload_headers(base: &HeaderMap, ct: &str) -> HeaderMap {
    let mut h = base.clone();
    h.insert("content-type", ct.parse().unwrap());
    h
}

fn theme_zip(name: &str, version: &str) -> Vec<u8> {
    let config = json!({"name": name, "version": version, "description": "测试主题",
        "configs": [{"label": "颜色", "field_name": "color", "field_type": "select", "select_options": {"a": "A", "b": "B"}, "default_value": "a"},
                    {"label": "页脚", "field_name": "footer", "field_type": "textarea"}]})
    .to_string();
    build(&[
        (&format!("{name}/config.json"), config.as_bytes()),
        (&format!("{name}/dashboard.blade.php"), b"<html></html>"),
        (&format!("{name}/assets/app.js"), b"1"),
    ])
}

async fn upload(st: &AppState, h: &HeaderMap, filename: &str, data: &[u8]) -> (StatusCode, Value) {
    let (ct, payload) = multipart("file", filename, data);
    body(
        xboard_admin_theme_upload(
            State(st.clone()),
            upload_headers(h, &ct),
            Bytes::from(payload),
        )
        .await,
    )
    .await
}

async fn setting(pool: &PgPool, key: &str) -> Option<Value> {
    db_query("SELECT value FROM tenant_settings WHERE key=$1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .unwrap()
        .map(|r| r.get(0))
}

#[test]
fn theme_zip_inspection_rejects_unsafe_packages() {
    assert!(inspect_theme_zip(&theme_zip("Mine", "1.0.0")).is_ok());
    assert!(inspect_theme_zip(b"not a zip").is_err());
    let traversal = build(&[("../config.json", b"{}"), ("dashboard.blade.php", b"x")]);
    assert_eq!(
        inspect_theme_zip(&traversal).unwrap_err(),
        "ZIP 包含不安全的路径"
    );
    let no_blade = build(&[("t/config.json", br#"{"name":"t"}"#)]);
    assert!(
        inspect_theme_zip(&no_blade)
            .unwrap_err()
            .contains("dashboard.blade.php")
    );
    let system = build(&[
        ("config.json", br#"{"name":"Xboard"}"#),
        ("dashboard.blade.php", b"x"),
    ]);
    assert!(inspect_theme_zip(&system).unwrap_err().contains("系统主题"));
    let bad_field = build(&[
        (
            "config.json",
            br#"{"name":"t","configs":[{"field_name":"a b"}]}"#,
        ),
        ("dashboard.blade.php", b"x"),
    ]);
    assert!(inspect_theme_zip(&bad_field).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_theme_upload_config_delete_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "theme-owner", json!(["owner"])).await;
    let st = state(&pool);

    // Registry default is the embedded, renderable ez-theme.
    let (status, list) =
        body(xboard_admin_theme_list(State(st.clone()), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["data"]["active"], "ez-theme");
    assert_eq!(list["data"]["effective"], "ez-theme");
    assert_eq!(list["data"]["themes"]["ez-theme"]["renderable"], true);
    assert_eq!(list["data"]["themes"].as_object().unwrap().len(), 1);
    assert_eq!(list["data"]["themes"]["ez-theme"]["can_delete"], false);
    assert!(list["data"]["themes"].get("Xboard").is_none());
    assert!(!list.to_string().contains("custom_html"));

    // ez-theme 没有可配置项：读到空对象，保存只审计、不写任何键；已移除的 Xboard 是 404。
    let (_, cfg) = body(
        xboard_admin_theme_config(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "ez-theme"})),
        )
        .await,
    )
    .await;
    assert_eq!(cfg["data"], json!({}));
    let (status, saved) = body(
        xboard_admin_theme_save_config(
            State(st.clone()),
            owner.clone(),
            json_body(
                json!({"name": "ez-theme", "config": {"theme_color": "darkblue", "evil": "x"}}),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["data"], json!({}));
    assert_eq!(setting(&pool, "theme.ez-theme.theme_color").await, None);
    assert_eq!(setting(&pool, "theme.ez-theme.evil").await, None);
    for request in [
        xboard_admin_theme_config(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "Xboard"})),
        )
        .await,
        xboard_admin_theme_save_config(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "Xboard", "config": {"theme_color": "darkblue"}})),
        )
        .await,
    ] {
        let (status, _) = body(request).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    assert_eq!(setting(&pool, "theme.Xboard.theme_color").await, None);
    assert_eq!(audit_count(&pool, "theme.config.save").await, 1);

    // Upload validation: bad filename, non-zip, unsafe zip — nothing stored.
    assert_eq!(
        upload(&st, &owner, "我的.zip", &theme_zip("Mine", "1.0.0"))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        upload(&st, &owner, "mine.tar", &theme_zip("Mine", "1.0.0"))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        upload(&st, &owner, "mine.zip", b"PK\x03\x04garbage")
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let evil = build(&[("/etc/config.json", br#"{"name":"x"}"#)]);
    assert_eq!(
        upload(&st, &owner, "evil.zip", &evil).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let none: i64 = db_query("SELECT count(*)::bigint FROM theme_packages")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(none, 0);

    // Valid upload, same version refused, newer version upgrades.
    let (status, up) = upload(&st, &owner, "mine-1.0.0.zip", &theme_zip("Mine", "1.0.0")).await;
    assert_eq!(status, StatusCode::OK, "{up}");
    assert_eq!(
        upload(&st, &owner, "mine.zip", &theme_zip("Mine", "1.0.0"))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        upload(&st, &owner, "mine.zip", &theme_zip("Mine", "1.1"))
            .await
            .0,
        StatusCode::OK
    );
    let row =
        db_query("SELECT version,entry_count,package_bytes FROM theme_packages WHERE name='Mine'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row.get::<String, _>(0), "1.1");
    assert_eq!(row.get::<i32, _>(1), 3);
    assert_eq!(audit_count(&pool, "theme.upload").await, 1);
    assert_eq!(audit_count(&pool, "theme.upgrade").await, 1);
    let (_, list) = body(xboard_admin_theme_list(State(st.clone()), owner.clone()).await).await;
    assert_eq!(list["data"]["themes"]["Mine"]["can_delete"], true);
    assert_eq!(list["data"]["themes"]["Mine"]["renderable"], false);
    assert_eq!(
        list["data"]["themes"]["Mine"]["configs"][1]["field_type"],
        "textarea"
    );

    // Uploaded theme config uses its manifest.
    let (status, _) = body(
        xboard_admin_theme_save_config(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "Mine", "config": {"color": "b", "footer": "hi"}})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(setting(&pool, "theme.Mine.color").await, Some(json!("b")));

    // Permission and tenant isolation.
    let viewer = session(
        &pool,
        second_admin(&pool, "theme-viewer@example.invalid").await,
        "theme-viewer",
        json!(["plans"]),
    )
    .await;
    assert_eq!(
        upload(&st, &viewer, "x.zip", &theme_zip("Other", "1.0.0"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, _) = body(
        xboard_admin_theme_delete(
            State(st.clone()),
            viewer,
            json_body(json!({"name": "Mine"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other_admin = seed_admin(&other).await;
    let other_owner = session(&other, other_admin, "theme-other", json!(["owner"])).await;
    let (_, olist) =
        body(xboard_admin_theme_list(State(state(&other)), other_owner.clone()).await).await;
    assert!(olist["data"]["themes"].get("Mine").is_none());
    let (status, _) = body(
        xboard_admin_theme_delete(
            State(state(&other)),
            other_owner.clone(),
            json_body(json!({"name": "Mine"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, ocfg) = body(
        xboard_admin_theme_config(
            State(state(&other)),
            other_owner,
            json_body(json!({"name": "ez-theme"})),
        )
        .await,
    )
    .await;
    assert_eq!(ocfg["data"], json!({}));

    // Delete: system refused; uploaded removed with its settings.
    let (status, _) = body(
        xboard_admin_theme_delete(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "Xboard"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_theme_delete(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "Mine"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(setting(&pool, "theme.Mine.color").await, None);
    assert_eq!(audit_count(&pool, "theme.delete").await, 1);
    let (status, _) = body(
        xboard_admin_theme_delete(State(st.clone()), owner, json_body(json!({"name": "Mine"})))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}
