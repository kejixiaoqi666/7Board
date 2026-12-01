use super::*;
use axum::{extract::{Query, State}, http::{HeaderMap, HeaderValue, StatusCode, header::AUTHORIZATION}};
use http_body_util::BodyExt;
use serde_json::json;

async fn config_admin_state_and_headers(pool: &PgPool) -> (AppState, HeaderMap, i64) {
    let email = format!("admin-{}@example.invalid", Uuid::new_v4());
    let admin: i64 = db_query("INSERT INTO admin_users(email,email_normalized,password_hash,roles,tenant_id) VALUES($1,$1,'x',$2,sevenboard_tenant_or_null()) RETURNING id")
        .bind(&email).bind(json!(["owner"])).fetch_one(pool).await.unwrap().get(0);
    let token = format!("admin-token-{}", Uuid::new_v4());
    db_query("INSERT INTO admin_sessions(id,admin_user_id,token_hash,expires_at,tenant_id) VALUES($1,$2,$3,now()+interval '1 hour',sevenboard_tenant_or_null())")
        .bind(Uuid::new_v4()).bind(admin).bind(Sha256::digest(token.as_bytes()).to_vec()).execute(pool).await.unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    headers.insert(axum::http::header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    (AppState { pool: Some(pool.clone()), build_id: Arc::from("admin-config-tests"), db_error: None, migration_applied: true }, headers, admin)
}

async fn config_response_bytes(response: Response) -> (StatusCode, Vec<u8>) {
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes)
}

fn config_admin_json(value: Value) -> axum::body::Bytes { axum::body::Bytes::from(serde_json::to_vec(&value).unwrap()) }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_config_fetch_groups_and_key_filter() {
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, _) = config_admin_state_and_headers(&pool).await;
    let response = xboard_admin_config_fetch(State(state.clone()), headers.clone(), Query(AdminConfigQuery { key: Some("site".into()) })).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = config_response_bytes(response).await.1;
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert!(value["data"]["site"].is_object());
    assert!(value["data"].get("invite").is_none());
    assert!(xboard_admin_config_fetch(State(state), headers, Query(AdminConfigQuery { key: Some("unknown".into()) })).await.status() == StatusCode::OK);
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_config_fetch_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = commerce_tests::domain_env().await;
            let admin = commerce_tests::seed_admin(&pool).await;
            let owner = super::admin_notice_tests::session(
                &pool,
                admin,
                "config-http-owner",
                json!(["settings.manage"]),
            )
            .await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let (status, payload) = super::admin_plugin_tests::http_get(
                port,
                "/api/v2/plugintest/config/fetch?key=site",
                &owner,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{payload}");
            assert!(payload["data"]["site"]["app_name"].is_string(), "{payload}");
            drop(server);
            commerce_tests::drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_config_get_email_template_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = commerce_tests::domain_env().await;
            let admin = commerce_tests::seed_admin(&pool).await;
            let owner = super::admin_notice_tests::session(
                &pool,
                admin,
                "email-template-http-owner",
                json!(["settings.manage"]),
            )
            .await;
            let viewer = super::admin_notice_tests::session(
                &pool,
                super::admin_notice_tests::second_admin(
                    &pool,
                    "email-template-http-viewer@example.invalid",
                )
                .await,
                "email-template-http-viewer",
                json!(["plans"]),
            )
            .await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/config/getEmailTemplate";

            let (status, payload) =
                super::admin_plugin_tests::http_get(port, path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{payload}");
            assert_eq!(payload["data"], json!(["default"]), "{payload}");

            let (status, denied) =
                super::admin_plugin_tests::http_get(port, path, &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");

            drop(server);
            commerce_tests::drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_config_get_theme_template_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = commerce_tests::domain_env().await;
            let admin = commerce_tests::seed_admin(&pool).await;
            let owner = super::admin_notice_tests::session(
                &pool,
                admin,
                "theme-template-http-owner",
                json!(["settings.manage"]),
            )
            .await;
            let viewer = super::admin_notice_tests::session(
                &pool,
                super::admin_notice_tests::second_admin(
                    &pool,
                    "theme-template-http-viewer@example.invalid",
                )
                .await,
                "theme-template-http-viewer",
                json!(["plans"]),
            )
            .await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/config/getThemeTemplate";

            let (status, payload) =
                super::admin_plugin_tests::http_get(port, path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{payload}");
            assert_eq!(payload["data"], json!(["ez-theme"]), "{payload}");

            let (status, denied) =
                super::admin_plugin_tests::http_get(port, path, &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");

            drop(server);
            commerce_tests::drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_config_save_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = commerce_tests::domain_env().await;
            let admin = commerce_tests::seed_admin(&pool).await;
            let owner = super::admin_notice_tests::session(
                &pool,
                admin,
                "config-save-http-owner",
                json!(["settings.manage"]),
            )
            .await;
            let viewer = super::admin_notice_tests::session(
                &pool,
                super::admin_notice_tests::second_admin(
                    &pool,
                    "config-save-http-viewer@example.invalid",
                )
                .await,
                "config-save-http-viewer",
                json!(["plans"]),
            )
            .await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/config/save";
            let (status, payload) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"app_name":"HTTP租户A","invite_commission":27})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{payload}");
            assert_eq!(payload["data"], true, "{payload}");

            let stored: Value = db_query(
                "SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key='site.app_name'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            assert_eq!(stored, json!("HTTP租户A"));
            let commission: Value = db_query(
                "SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key='invite.commission'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            assert_eq!(commission, json!(27));
            let audit: i64 = db_query(
                "SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND action='config.save' AND actor_admin_id=$1",
            )
            .bind(admin)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            assert_eq!(audit, 1);

            let (status, denied) = super::admin_plugin_tests::http_request(
                port,
                path,
                &viewer,
                Some(json!({"app_name":"unauthorized"})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");

            drop(server);
            commerce_tests::drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}


#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_config_test_send_mail_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = commerce_tests::domain_env().await;
            let admin = commerce_tests::seed_admin(&pool).await;
            let owner = super::admin_notice_tests::session(
                &pool,
                admin,
                "test-send-mail-http-owner",
                json!(["settings.manage"]),
            )
            .await;
            let viewer = super::admin_notice_tests::session(
                &pool,
                super::admin_notice_tests::second_admin(
                    &pool,
                    "test-send-mail-http-viewer@example.invalid",
                )
                .await,
                "test-send-mail-http-viewer",
                json!(["plans"]),
            )
            .await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/config/testSendMail";

            // No SMTP is configured in the disposable fixture: the route must return
            // the upstream-safe result without attempting external delivery.
            let (status, payload) =
                super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::OK, "{payload}");
            assert_eq!(payload["data"]["template_name"], "notify", "{payload}");
            assert!(payload["data"]["email"].is_string(), "{payload}");
            assert!(
                payload["data"]["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("smtp_not_configured")),
                "{payload}"
            );
            assert!(payload["data"].get("config").is_none(), "{payload}");

            let audit: i64 = db_query(
                "SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND action='config.test_send_mail' AND actor_admin_id=$1",
            )
            .bind(admin)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            assert_eq!(audit, 1);

            let (status, denied) =
                super::admin_plugin_tests::http_request(port, path, &viewer, Some(json!({}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");

            drop(server);
            commerce_tests::drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_config_set_telegram_webhook_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = commerce_tests::domain_env().await;
            let admin = commerce_tests::seed_admin(&pool).await;
            let owner = super::admin_notice_tests::session(
                &pool,
                admin,
                "telegram-webhook-http-owner",
                json!(["settings.manage"]),
            )
            .await;
            let viewer = super::admin_notice_tests::session(
                &pool,
                super::admin_notice_tests::second_admin(
                    &pool,
                    "telegram-webhook-http-viewer@example.invalid",
                )
                .await,
                "telegram-webhook-http-viewer",
                json!(["plans"]),
            )
            .await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/config/setTelegramWebhook";

            let (status, payload) =
                super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
            assert!(payload.to_string().contains("Telegram Webhook"), "{payload}");

            let (status, denied) =
                super::admin_plugin_tests::http_request(port, path, &viewer, Some(json!({}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");

            drop(server);
            commerce_tests::drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_config_save_runtime_key_and_tenant_isolation() {
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, _) = config_admin_state_and_headers(&pool).await;
    let response = xboard_admin_config_save(State(state.clone()), headers.clone(), config_admin_json(json!({"app_name":"租户A","invite_commission":23,"email_verify":true}))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value: Value = db_query("SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key='site.app_name'").fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(value, json!("租户A"));
    assert!(db_query("SELECT 1 FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key='app_name'").fetch_optional(&pool).await.unwrap().is_none());
    let (other_state, other_headers, _) = config_admin_state_and_headers(&other).await;
    let (_, other_bytes) = config_response_bytes(xboard_admin_config_fetch(State(other_state), other_headers, Query(AdminConfigQuery { key: Some("site".into()) })).await).await;
    let other_body: Value = serde_json::from_slice(&other_bytes).unwrap();
    assert_ne!(other_body["data"]["site"]["app_name"], json!("租户A"));
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

#[test]
fn postgres_admin_config_field_boundaries() {
    for (field, value) in [("invite_commission",json!(101)),("invite_gen_limit",json!(-1)),("secure_path",json!("short")),("secure_path",json!("bad/path")),("app_url",json!("file:///tmp/a")),("email_verify",json!(2)),("frontend_theme_color",json!("red"))] {
        assert!(validate(field, &value).is_err(), "{field} accepted invalid value");
    }
    for field in ["commission_distribution_l1", "commission_distribution_l2", "commission_distribution_l3"] {
        assert_eq!(validate(field, &Value::Null).unwrap(), Value::Null);
    }
}
