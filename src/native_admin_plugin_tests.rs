//! Admin plugin API (`/api/v2/{admin}/plugin/*`) HTTP contract against a disposable PostgreSQL.
//!
//! The admin router is assembled inside `run()`, so this test starts the real server on a
//! loopback port (pool bound to the disposable schema via libpq `options`) and speaks raw
//! HTTP/1.1 to it. A control route (`theme/getThemes`) proves the server is wired; the
//! plugin routes must then answer 200 rather than the router's 404.
//! Upstream reference: V2/Admin/PluginController::{types,index} and AdminRoute `plugin` prefix.
use super::admin_notice_tests::{audit_count, second_admin, session};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::xboard_admin_package::zip_fixture::multipart;
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub(super) const ADMIN_PATH: &str = "plugintest";

pub(super) async fn http_get(port: u16, path: &str, headers: &HeaderMap) -> (StatusCode, Value) {
    http_request(port, path, headers, None).await
}

pub(super) async fn http_raw_get(
    port: u16,
    path: &str,
    headers: &HeaderMap,
) -> (StatusCode, String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if let Some(auth) = headers.get("authorization") {
        req.push_str(&format!("Authorization: {}\r\n", auth.to_str().unwrap()));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, payload) = text.split_once("\r\n\r\n").unwrap_or((&*text, ""));
    let code: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .expect("http status line");
    (
        StatusCode::from_u16(code).unwrap(),
        head.to_owned(),
        payload.to_owned(),
    )
}

pub(super) async fn http_request(
    port: u16,
    path: &str,
    headers: &HeaderMap,
    body: Option<Value>,
) -> (StatusCode, Value) {
    match body {
        Some(value) => {
            http_send(
                port,
                path,
                headers,
                "POST",
                "application/json",
                &value.to_string(),
            )
            .await
        }
        None => http_send(port, path, headers, "GET", "application/json", "").await,
    }
}

/// Laravel form arrays (`ids[]=…`) never arrive as JSON, so the sort contract needs the real
/// `application/x-www-form-urlencoded` encoding over loopback HTTP.
pub(super) async fn http_form_request(
    port: u16,
    path: &str,
    headers: &HeaderMap,
    form: String,
) -> (StatusCode, Value) {
    http_send(
        port,
        path,
        headers,
        "POST",
        "application/x-www-form-urlencoded",
        &form,
    )
    .await
}

/// `plugin/upload` and `theme/upload` take `multipart/form-data`, which JSON helpers cannot
/// express; the raw bytes go over loopback so the real extractor is exercised.
pub(super) async fn http_multipart(
    port: u16,
    path: &str,
    headers: &HeaderMap,
    content_type: &str,
    body: &[u8],
) -> (StatusCode, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(auth) = headers.get("authorization") {
        req.push_str(&format!("Authorization: {}\r\n", auth.to_str().unwrap()));
    }
    req.push_str("\r\n");
    let mut raw = req.into_bytes();
    raw.extend_from_slice(body);
    stream.write_all(&raw).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8_lossy(&response);
    let (head, payload) = text.split_once("\r\n\r\n").unwrap_or((&*text, ""));
    let code: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .expect("http status line");
    (
        StatusCode::from_u16(code).unwrap(),
        serde_json::from_str(payload).unwrap_or(Value::Null),
    )
}

async fn http_send(
    port: u16,
    path: &str,
    headers: &HeaderMap,
    method: &str,
    content_type: &str,
    data: &str,
) -> (StatusCode, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        data.len()
    );
    if let Some(auth) = headers.get("authorization") {
        req.push_str(&format!("Authorization: {}\r\n", auth.to_str().unwrap()));
    }
    req.push_str("\r\n");
    req.push_str(data);
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, payload) = text.split_once("\r\n\r\n").unwrap_or((&*text, ""));
    let code: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .expect("http status line");
    (
        StatusCode::from_u16(code).unwrap(),
        serde_json::from_str(payload).unwrap_or(Value::Null),
    )
}

pub(super) struct ServerGuard {
    task: tokio::task::JoinHandle<()>,
    environment: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.task.abort();
        // This ignored test must run alone with --exact --test-threads=1.
        for (name, original) in &self.environment {
            unsafe {
                match original {
                    Some(value) => env::set_var(name, value),
                    None => env::remove_var(name),
                }
            }
        }
    }
}

/// Starts `run()` on a free loopback port against the disposable schema (tenant A).
pub(super) async fn start_server(schema: &str) -> (u16, ServerGuard) {
    start_server_for_tenant(schema, DEFAULT_TENANT_ID).await
}

pub(super) async fn start_server_for_tenant(schema: &str, tenant_id: &str) -> (u16, ServerGuard) {
    let base = env::var("SEVENBOARD_TEST_DATABASE_URL").expect("explicit test URL required");
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    // SAFETY: run this test alone (exact filter); these variables are read only by `run()`.
    let environment = [
        "SEVENBOARD_DATABASE_URL",
        "SEVENBOARD_TENANT_ID",
        "SEVENBOARD_ADMIN_PATH",
        "SEVENBOARD_DB_MIGRATE",
        "SEVENBOARD_BIND",
        "SEVENBOARD_ALLOW_INCOMPLETE_CONFIG",
    ]
    .into_iter()
    .map(|name| (name, env::var_os(name)))
    .collect();
    unsafe {
        env::set_var(
            "SEVENBOARD_DATABASE_URL",
            format!("{base}?options=-c%20search_path%3D{schema}"),
        );
        env::set_var("SEVENBOARD_TENANT_ID", tenant_id);
        env::set_var("SEVENBOARD_ADMIN_PATH", ADMIN_PATH);
        env::set_var("SEVENBOARD_DB_MIGRATE", "false");
        env::set_var("SEVENBOARD_BIND", format!("127.0.0.1:{port}"));
        // 回环测试不配订阅密钥和公开基址，显式放行启动期配置校验。
        env::set_var("SEVENBOARD_ALLOW_INCOMPLETE_CONFIG", "true");
    }
    let handle = ServerGuard {
        task: tokio::task::spawn_local(async {
            run().await.expect("native server failed");
        }),
        environment,
    };
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return (port, handle);
        }
        assert!(!handle.task.is_finished(), "native server exited early");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("native server did not listen on 127.0.0.1:{port}");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_http_types_list_defaults_and_permission() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = domain_env().await;
            let result = tokio::task::spawn_local(plugin_contract(
                schema.clone(),
                pool.clone(),
                other.clone(),
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(
                result.is_ok(),
                "plugin contract failed after fixture cleanup: {result:?}"
            );
        })
        .await;
}

async fn plugin_contract(schema: String, pool: PgPool, other: PgPool) {
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "plugin-owner", json!(["owner"])).await;
    let viewer = session(
        &pool,
        second_admin(&pool, "plugin-viewer@example.invalid").await,
        "plugin-viewer",
        json!(["plans"]),
    )
    .await;
    // Another tenant installs telegram; tenant A must keep the registry default.
    db_query(
        "INSERT INTO plugin_states(code,installed,enabled,version) VALUES('telegram',true,false,'1.0.1')",
    )
    .execute(&other)
    .await
    .unwrap();

    let (port, server) = start_server(&schema).await;
    let api = |p: &str| format!("/api/v2/{ADMIN_PATH}/{p}");

    // Control: the server is wired to this schema and the owner session is valid.
    let (status, themes) = http_get(port, &api("theme/getThemes"), &owner).await;
    assert_eq!(status, StatusCode::OK, "control route: {themes}");

    // GET plugin/types — upstream PluginController::types (feature, payment).
    let (status, types) = http_get(port, &api("plugin/types"), &owner).await;
    assert_eq!(status, StatusCode::OK, "plugin/types: {types}");
    let values: Vec<&str> = types["data"]
        .as_array()
        .expect("types data array")
        .iter()
        .filter_map(|t| t["value"].as_str())
        .collect();
    assert_eq!(values, ["feature", "payment"]);
    assert_eq!(types["data"][1]["label"], "支付方式");

    // GET plugin/getPlugins — builtin registry with installDefaultPlugins defaults.
    let (status, list) = http_get(port, &api("plugin/getPlugins"), &owner).await;
    assert_eq!(status, StatusCode::OK, "plugin/getPlugins: {list}");
    let plugins = list["data"].as_array().expect("plugins data array");
    assert_eq!(plugins.len(), 7, "{list}");
    let find = |code: &str| {
        plugins
            .iter()
            .find(|p| p["code"] == code)
            .unwrap_or_else(|| panic!("plugin {code} missing: {list}"))
            .clone()
    };
    let epay = find("epay");
    assert_eq!(epay["type"], "payment");
    assert_eq!(epay["is_installed"], true);
    assert_eq!(epay["is_enabled"], true);
    assert_eq!(epay["is_protected"], true);
    assert_eq!(epay["can_be_deleted"], false);
    let telegram = find("telegram");
    assert_eq!(telegram["type"], "feature");
    assert_eq!(
        telegram["is_installed"], false,
        "tenant isolation: {telegram}"
    );
    assert_eq!(telegram["is_enabled"], false);
    assert_eq!(telegram["need_upgrade"], false);
    assert!(telegram["config"].get("enable_ticket_notify").is_some());

    // ?type= filter (upstream byType).
    let (status, payment) = http_get(port, &api("plugin/getPlugins?type=payment"), &owner).await;
    assert_eq!(status, StatusCode::OK, "{payment}");
    let payment = payment["data"].as_array().expect("filtered array");
    assert_eq!(payment.len(), 6);
    assert!(payment.iter().all(|p| p["type"] == "payment"));

    // Permission: no settings.manage role and no session are both refused.
    let (status, denied) = http_get(port, &api("plugin/getPlugins"), &viewer).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewer getPlugins: {denied}");
    assert!(!denied.to_string().contains("epay"));
    let (status, _) = http_get(port, &api("plugin/types"), &viewer).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewer types");
    let (status, _) = http_get(port, &api("plugin/getPlugins"), &HeaderMap::new()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "anonymous getPlugins");

    // First write slice: install an inert plugin, audit it, reject repeats and foreign writes.
    let (status, installed) = http_request(
        port,
        &api("plugin/install"),
        &owner,
        Some(json!({"code":"telegram"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "plugin/install: {installed}");
    let count: i64 = db_query("SELECT count(*)::bigint AS n FROM plugin_states WHERE tenant_id=sevenboard_tenant_or_null() AND code='telegram' AND installed AND NOT enabled")
        .fetch_one(&pool).await.unwrap().get("n");
    assert_eq!(
        count, 1,
        "installation must persist without enabling a missing runtime"
    );
    let events: i64 = db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND resource_type='plugin' AND resource_id='telegram' AND outcome='success'")
        .fetch_one(&pool).await.unwrap().get("n");
    assert_eq!(events, 1, "install audit must be atomic with plugin state");
    let (status, _) = http_request(
        port,
        &api("plugin/install"),
        &owner,
        Some(json!({"code":"telegram"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "duplicate install must not succeed"
    );
    let (status, _) = http_request(
        port,
        &api("plugin/install"),
        &viewer,
        Some(json!({"code":"btcpay"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewer install");

    // Configuration is allowlisted and its values never leak into the audit log.
    let (status, saved) = http_request(port, &api("plugin/config"), &owner,
        Some(json!({"code":"telegram","config":{"enable_ticket_notify":false,"help_text":"private-test-marker","unknown":"must-not-persist"}}))).await;
    assert_eq!(status, StatusCode::OK, "plugin/config save: {saved}");
    let (status, config) = http_get(port, &api("plugin/config?code=telegram"), &owner).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(config["data"]["enable_ticket_notify"]["value"], false);
    assert_eq!(config["data"]["help_text"]["value"], "private-test-marker");
    assert!(config["data"].get("unknown").is_none());
    let stored: Value = db_query("SELECT config FROM plugin_states WHERE tenant_id=sevenboard_tenant_or_null() AND code='telegram'")
        .fetch_one(&pool).await.unwrap().get("config");
    assert!(stored.get("unknown").is_none());
    let leaks: i64 = db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND resource_type='plugin' AND details::text LIKE '%private-test-marker%'")
        .fetch_one(&pool).await.unwrap().get("n");
    assert_eq!(
        leaks, 0,
        "audit must contain field names, never config values"
    );
    let (status, _) = http_request(
        port,
        &api("plugin/config"),
        &viewer,
        Some(json!({"code":"telegram","config":{"help_text":"denied"}})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Lifecycle: refuse unimplemented runtimes and require disable before uninstall.
    let (status, _) = http_request(
        port,
        &api("plugin/enable"),
        &owner,
        Some(json!({"code":"telegram"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "missing native runtime must not enable"
    );
    let (status, _) = http_request(
        port,
        &api("plugin/uninstall"),
        &owner,
        Some(json!({"code":"epay"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "enabled epay uninstall guard"
    );
    for (action, expected) in [
        ("disable", StatusCode::OK),
        ("uninstall", StatusCode::OK),
        ("enable", StatusCode::BAD_REQUEST),
        ("install", StatusCode::OK),
        ("enable", StatusCode::OK),
    ] {
        let (status, response) = http_request(
            port,
            &api(&format!("plugin/{action}")),
            &owner,
            Some(json!({"code":"epay"})),
        )
        .await;
        assert_eq!(status, expected, "epay {action}: {response}");
    }
    let row = db_query("SELECT installed,enabled FROM plugin_states WHERE tenant_id=sevenboard_tenant_or_null() AND code='epay'")
        .fetch_one(&pool).await.unwrap();
    assert!(row.get::<bool, _>("installed") && row.get::<bool, _>("enabled"));
    let (status, _) = http_request(
        port,
        &api("plugin/disable"),
        &viewer,
        Some(json!({"code":"epay"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Compiled-in upgrades update version atomically; external PHP code is never executed.
    db_query("UPDATE plugin_states SET version='0.9.0' WHERE tenant_id=sevenboard_tenant_or_null() AND code='telegram'")
        .execute(&pool).await.unwrap();
    let (status, upgraded) = http_request(
        port,
        &api("plugin/upgrade"),
        &owner,
        Some(json!({"code":"telegram"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "upgrade: {upgraded}");
    let version: String = db_query("SELECT version FROM plugin_states WHERE tenant_id=sevenboard_tenant_or_null() AND code='telegram'")
        .fetch_one(&pool).await.unwrap().get("version");
    assert_eq!(version, "1.0.1");
    let (status, _) = http_request(
        port,
        &api("plugin/upgrade"),
        &owner,
        Some(json!({"code":"telegram"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "already current");
    let (status, _) = http_request(
        port,
        &api("plugin/delete"),
        &owner,
        Some(json!({"code":"telegram"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "core plugins are protected");
    // Upstream validates `file => required|file|mimes:zip|max:10240` first, so a JSON body is a
    // 422 validation failure rather than the "no third-party PHP" refusal.
    let (status, upload) = http_request(
        port,
        &api("plugin/upload"),
        &owner,
        Some(json!({"file":"not-executable"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{upload}");
    assert_eq!(upload["message"], "请选择插件包文件");
    let (status, _) = http_request(
        port,
        &api("plugin/upgrade"),
        &viewer,
        Some(json!({"code":"telegram"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // All mutators must participate in the same tenant/plugin transaction lock.
    for (action, code, payload) in [
        (
            "config",
            "telegram",
            json!({"code":"telegram","config":{"help_text":"serialized"}}),
        ),
        ("install", "btcpay", json!({"code":"btcpay"})),
    ] {
        let mut guard = pool.begin().await.unwrap();
        db_query("SELECT pg_advisory_xact_lock(hashtextextended(sevenboard_tenant_or_null()::text || ':' || $1, 0))")
            .bind(code).execute(&mut *guard).await.unwrap();
        let request_path = api(&format!("plugin/{action}"));
        let request_headers = owner.clone();
        let pending = tokio::task::spawn_local(async move {
            http_request(port, &request_path, &request_headers, Some(payload)).await
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !pending.is_finished(),
            "{action} bypassed the common plugin transaction lock"
        );
        guard.rollback().await.unwrap();
        assert_eq!(pending.await.unwrap().0, StatusCode::OK);
    }

    let upgrade_details: Value = db_query("SELECT details FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND action='plugin.upgrade' ORDER BY id DESC LIMIT 1")
        .fetch_one(&pool).await.unwrap().get("details");
    assert!(
        upgrade_details["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| field == "version"),
        "upgrade audit must record the changed version field"
    );

    let (status, _) = http_request(
        port,
        &api("plugin/config"),
        &owner,
        Some(json!({"code":"telegram","config":{"enable_ticket_notify":{"unexpected":true}}})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "boolean config rejects structured values"
    );
    let (status, _) = http_request(
        port,
        &api("plugin/config"),
        &owner,
        Some(json!({"code":"telegram","config":{"help_text":["not text"]}})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "text config rejects arrays"
    );

    drop(server);
}

// ---------------------------------------------------------------------------------------------
// Per-route loopback contracts for the plugin config/lifecycle routes
// (#152 GET config, #153 POST config, #154 delete, #155 disable).
// ---------------------------------------------------------------------------------------------
pub(super) fn route(path: &str) -> String {
    format!("/api/v2/{ADMIN_PATH}/{path}")
}

/// Owner holds `settings.manage` (role `owner`); viewer deliberately holds only `plans`.
/// Shared owner/viewer + disposable-schema fixture; also used by `server/group/*` contracts.
pub(super) async fn with_plugin_env<F, Fut>(name: &'static str, body: F)
where
    F: FnOnce(String, PgPool, PgPool, Uuid, HeaderMap, HeaderMap) -> Fut + 'static,
    Fut: std::future::Future<Output = ()> + 'static,
{
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                &format!("{name}-owner"),
                json!(["owner"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, &format!("{name}-viewer@example.invalid")).await,
                &format!("{name}-viewer"),
                json!(["plans"]),
            )
            .await;
            let result = tokio::task::spawn_local(body(
                schema.clone(),
                pool.clone(),
                other.clone(),
                tenant_b,
                owner,
                viewer,
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(result.is_ok(), "{name} contract task failed: {result:?}");
        })
        .await;
}

/// `(installed, enabled, version, config)` of the current tenant's row, if any.
pub(super) async fn plugin_row(pool: &PgPool, code: &str) -> Option<(bool, bool, String, Value)> {
    db_query(
        "SELECT installed,enabled,version,config FROM plugin_states \
         WHERE tenant_id=sevenboard_tenant_or_null() AND code=$1",
    )
    .bind(code)
    .fetch_optional(pool)
    .await
    .unwrap()
    .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
}

/// Fields recorded by the newest audit row for `action`.
pub(super) async fn audit_fields(pool: &PgPool, action: &str) -> Vec<String> {
    let details: Value =
        db_query("SELECT details FROM audit_events WHERE action=$1 ORDER BY id DESC LIMIT 1")
            .bind(action)
            .fetch_one(pool)
            .await
            .unwrap()
            .get("details");
    details["fields"]
        .as_array()
        .map(|fields| {
            fields
                .iter()
                .filter_map(|field| field.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

// #152 GET plugin/config
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_config_get_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-config-get",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            // Tenant B stores a value that must never surface in tenant A's read.
            db_query(
                "INSERT INTO plugin_states(code,installed,enabled,version,config) \
                 VALUES('telegram',true,true,'1.0.1',$1)",
            )
            .bind(json!({"help_text":"tenant-b-secret"}))
            .execute(&other)
            .await
            .unwrap();
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/config");

            // 控制路由证明服务端与令牌有效。
            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 缺 code：必须是 JSON 包络（上游 `code|required` 语义），不是 axum 的纯文本拒绝。
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件代码不能为空");
            assert_eq!(out["data"], Value::Null);

            // 未知 code。
            let (status, out) = http_get(port, &format!("{path}?code=not_a_plugin"), &owner).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件不存在");
            assert_eq!(out["data"], Value::Null);

            // 未安装时返回编译器内置的 config.json 视图，值取各字段 default。
            let (status, out) = http_get(port, &format!("{path}?code=telegram"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let data = out["data"].as_object().expect("config object");
            assert_eq!(data.len(), 9, "{out}");
            assert_eq!(out["data"]["enable_ticket_notify"]["type"], "boolean");
            assert_eq!(out["data"]["enable_ticket_notify"]["value"], true);
            assert_eq!(out["data"]["enable_payment_notify"]["value"], true);
            assert_eq!(out["data"]["help_text"]["type"], "text");
            assert!(
                out["data"]["help_text"]["label"]
                    .as_str()
                    .unwrap()
                    .contains("帮助"),
                "{out}"
            );
            assert!(
                out["data"]["help_text"]["value"]
                    .as_str()
                    .unwrap()
                    .contains("/bind"),
                "default must come from the built-in config: {out}"
            );
            assert!(
                !out.to_string().contains("tenant-b-secret"),
                "cross tenant leak: {out}"
            );
            assert_eq!(
                audit_count(&pool, "plugin.config").await,
                0,
                "reads must not audit"
            );

            // 安装后保存的值可回读，未提交字段回落到 default。
            db_query(
                "INSERT INTO plugin_states(code,installed,enabled,version) \
                 VALUES('telegram',true,false,'1.0.1')",
            )
            .execute(&pool)
            .await
            .unwrap();
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"telegram","config":{"help_text":"tenant-a-value"}})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "save: {out}");
            let (status, out) = http_get(port, &format!("{path}?code=telegram"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"]["help_text"]["value"], "tenant-a-value");
            assert_eq!(
                out["data"]["enable_ticket_notify"]["value"], true,
                "unstored fields keep their default: {out}"
            );
            assert!(
                out["data"]["help_text"].get("default").is_none(),
                "config view exposes value, not a second default key: {out}"
            );

            // 无 settings.manage → 403 data=null；匿名同样拒绝。
            let (status, out) = http_get(port, &format!("{path}?code=telegram"), &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) =
                http_get(port, &format!("{path}?code=telegram"), &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);

            // 本租户写入没有波及另一租户。
            let theirs = plugin_row(&other, "telegram").await.expect("tenant b row");
            assert_eq!(theirs.3["help_text"], "tenant-b-secret");
        },
    )
    .await;
}

// #153 POST plugin/config
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_config_save_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-config-save",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/config");

            // 缺 code / 未知 code。
            let (status, out) = http_request(port, &path, &owner, Some(json!({"config":{}}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件代码不能为空");
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"not_a_plugin","config":{}})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件不存在");

            // 未安装的插件不能存配置，也不留行/审计。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"telegram","config":{"help_text":"blocked"}})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "配置更新失败：插件未安装");
            assert_eq!(out["data"], Value::Null);
            assert!(plugin_row(&pool, "telegram").await.is_none());
            assert_eq!(audit_count(&pool, "plugin.config").await, 0);

            // 安装（内置注册表）后写配置：白名单过滤 + 字段名审计。
            let (status, out) = http_request(
                port,
                &route("plugin/install"),
                &owner,
                Some(json!({"code":"telegram"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "install: {out}");
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"telegram","config":{
                    "enable_ticket_notify": false,
                    "help_text": "save-marker",
                    "unknown": "must-not-persist"
                }})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "save: {out}");
            assert_eq!(out["data"], json!(true));
            let (installed, enabled, version, config) =
                plugin_row(&pool, "telegram").await.expect("row");
            assert!(installed && !enabled, "save must not enable");
            assert_eq!(version, "1.0.1");
            assert_eq!(config["enable_ticket_notify"], false);
            assert_eq!(config["help_text"], "save-marker");
            assert!(config.get("unknown").is_none(), "{config}");
            assert_eq!(audit_count(&pool, "plugin.config").await, 1);
            assert_eq!(
                audit_fields(&pool, "plugin.config").await,
                vec![
                    "enable_ticket_notify".to_owned(),
                    "help_text".to_owned()
                ],
                "audit records field names only"
            );
            let leaks: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM audit_events \
                 WHERE action='plugin.config' AND details::text LIKE '%save-marker%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(leaks, 0, "config values never reach the audit log");

            // 类型与结构校验。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"telegram","config":{"enable_ticket_notify":"no"}})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "配置字段类型无效");
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"telegram","config":{"help_text":["not","text"]}})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "配置字段类型无效");
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"telegram","config":"not-an-object"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "配置参数无效");
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"btcpay","config":{"merchant":"x"}})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "配置更新失败：插件配置结构不存在");
            assert_eq!(
                plugin_row(&pool, "telegram").await.unwrap().3["help_text"],
                "save-marker",
                "rejected writes must not mutate stored config"
            );
            assert_eq!(audit_count(&pool, "plugin.config").await, 1);

            // 无 settings.manage → 403 data=null。
            let (status, out) = http_request(
                port,
                &path,
                &viewer,
                Some(json!({"code":"telegram","config":{"help_text":"denied"}})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert_eq!(
                plugin_row(&pool, "telegram").await.unwrap().3["help_text"],
                "save-marker"
            );
            drop(server);

            // 跨租户：另一租户保存同一插件代码的配置，只改自己的行。
            db_query(
                "INSERT INTO plugin_states(code,installed,enabled,version,config) \
                 VALUES('telegram',true,false,'1.0.1',$1)",
            )
            .bind(json!({"help_text":"tenant-b-secret"}))
            .execute(&other)
            .await
            .unwrap();
            let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "plugin-config-save-other",
                json!(["owner"]),
            )
            .await;
            let (status, out) = http_request(
                port_b,
                &path,
                &other_owner,
                Some(json!({"code":"telegram","config":{"help_text":"tenant-b-own"}})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "cross tenant save: {out}");
            assert_eq!(
                plugin_row(&other, "telegram").await.unwrap().3["help_text"],
                "tenant-b-own",
                "other tenant saves its own row"
            );
            assert_eq!(
                plugin_row(&pool, "telegram").await.unwrap().3["help_text"],
                "save-marker",
                "cross tenant save must not touch this tenant"
            );
            drop(server_b);
        },
    )
    .await;
}

// #154 POST plugin/delete
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_delete_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-delete",
        |schema, pool, _other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/delete");

            // 缺 code / 未知 code。
            let (status, out) = http_request(port, &path, &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件代码不能为空");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"not_a_plugin"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件不存在");
            assert_eq!(out["data"], Value::Null);

            // 注册表里的七个插件全部是编译内置核心插件 → 403（上游 isCorePlugin 分支）。
            for code in [
                "alipay_f2f",
                "btcpay",
                "coinbase",
                "coin_payments",
                "epay",
                "mgate",
                "telegram",
            ] {
                let (status, out) =
                    http_request(port, &path, &owner, Some(json!({"code": code}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{code}: {out}");
                assert_eq!(out["message"], "该插件为系统核心插件，不允许删除");
                assert_eq!(out["data"], Value::Null);
            }
            assert!(
                plugin_row(&pool, "epay").await.is_none(),
                "protected delete must not create or delete rows"
            );
            assert_eq!(
                audit_count(&pool, "plugin.delete").await,
                0,
                "refused deletes must not audit a success"
            );

            // 无 settings.manage → 403 data=null。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"code":"telegram"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);
        },
    )
    .await;
}

// #155 POST plugin/disable
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_disable_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-disable",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/disable");

            // 缺 code / 未知 code。
            let (status, out) = http_request(port, &path, &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件代码不能为空");
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code":"not_a_plugin"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件不存在");

            // 未安装（默认行）→ disable 成功但保持未安装，随后 enable 被拒。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code":"telegram"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let (installed, enabled, _, _) = plugin_row(&pool, "telegram").await.expect("row");
            assert!(!installed && !enabled, "disable must not install");
            assert_eq!(audit_count(&pool, "plugin.disable").await, 1);
            let (status, out) = http_request(
                port,
                &route("plugin/enable"),
                &owner,
                Some(json!({"code":"telegram"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件启用失败：插件未安装");

            // 有原生运行时的 epay 默认启用 → disable 落库并审计 enabled 字段。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code":"epay"}))).await;
            assert_eq!(status, StatusCode::OK, "epay: {out}");
            let (installed, enabled, version, _) = plugin_row(&pool, "epay").await.expect("row");
            assert!(installed, "epay keeps its installed default");
            assert!(!enabled, "disable must clear enabled");
            assert_eq!(version, "1.0.0");
            assert_eq!(audit_count(&pool, "plugin.disable").await, 2);
            assert_eq!(
                audit_fields(&pool, "plugin.disable").await,
                vec!["enabled".to_owned()],
                "only the changed field is audited"
            );

            // 重复 disable 是幂等成功，且不再记录字段变化。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code":"epay"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert!(audit_fields(&pool, "plugin.disable").await.is_empty());
            assert!(!plugin_row(&pool, "epay").await.unwrap().1);

            // 无 settings.manage → 403 data=null，行不动。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"code":"epay"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert!(!plugin_row(&pool, "epay").await.unwrap().1);
            assert_eq!(audit_count(&pool, "plugin.disable").await, 3);
            drop(server);

            // 跨租户：另一租户的 epay 默认状态不受本租户 disable 影响（没有新行）。
            assert!(
                plugin_row(&other, "epay").await.is_none(),
                "cross tenant row must not be written"
            );
        },
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// Per-route loopback contracts for the plugin read/install/enable/uninstall routes
// (#156 POST enable, #157 GET getPlugins, #158 POST install, #159 GET types, #160 POST uninstall).
// 上游对照：V2/Admin/PluginController::{enable,index,install,types,uninstall} 与
// Services/Plugin/PluginManager::{enable,install,uninstall}。
// ---------------------------------------------------------------------------------------------

// #156 POST plugin/enable
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_enable_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-enable",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/enable");

            // 控制路由证明服务端与令牌有效。
            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 缺 code / 空 code / 未知 code：上游 `code => required|string`，都是 400 且 data=null。
            for body in [json!({}), json!({"code": ""})] {
                let (status, out) = http_request(port, &path, &owner, Some(body)).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
                assert_eq!(out["message"], "插件代码不能为空");
                assert_eq!(out["data"], Value::Null);
            }
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code": "not_a_plugin"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件不存在");
            assert_eq!(out["data"], Value::Null);

            // 默认未安装的支付插件：400，且不留行、不审计。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "alipay_f2f"}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件启用失败：插件未安装");
            assert_eq!(out["data"], Value::Null);
            assert!(plugin_row(&pool, "alipay_f2f").await.is_none());
            assert_eq!(audit_count(&pool, "plugin.enable").await, 0);

            // 安装了但没有原生运行时的插件明确拒绝启用，不假装生效。
            let (status, out) = http_request(
                port,
                &route("plugin/install"),
                &owner,
                Some(json!({"code": "telegram"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "install: {out}");
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "telegram"}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件启用失败：无原生运行时");
            let (installed, enabled, _, _) = plugin_row(&pool, "telegram").await.expect("row");
            assert!(installed && !enabled, "rejected enable must not flip state");
            assert_eq!(audit_count(&pool, "plugin.enable").await, 0);

            // epay 有原生运行时：disable 后 enable 落库并只审计 enabled 字段。
            let (status, out) = http_request(
                port,
                &route("plugin/disable"),
                &owner,
                Some(json!({"code": "epay"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "disable: {out}");
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let (installed, enabled, version, _) = plugin_row(&pool, "epay").await.expect("row");
            assert!(installed && enabled, "enable must persist installed+enabled");
            assert_eq!(version, "1.0.0");
            assert_eq!(audit_count(&pool, "plugin.enable").await, 1);
            assert_eq!(
                audit_fields(&pool, "plugin.enable").await,
                vec!["enabled".to_owned()],
                "only the changed field is audited"
            );

            // 重复 enable 幂等成功，且不再记录字段变化。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert!(audit_fields(&pool, "plugin.enable").await.is_empty());
            assert_eq!(audit_count(&pool, "plugin.enable").await, 2);

            // 无 settings.manage → 403 data=null，且被拒请求不改状态、不审计。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) =
                http_request(port, &path, &HeaderMap::new(), Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert_eq!(audit_count(&pool, "plugin.enable").await, 2);
            assert!(plugin_row(&pool, "epay").await.unwrap().1);
            drop(server);

            // 跨租户：本租户的启停没有给另一租户留下任何行。
            assert!(
                plugin_row(&other, "epay").await.is_none(),
                "cross tenant writes must not create rows"
            );
        },
    )
    .await;
}

// #157 GET plugin/getPlugins
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_list_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-list",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            // 另一租户安装并启用了 telegram，并保存了只属于自己的配置值。
            db_query(
                "INSERT INTO plugin_states(code,installed,enabled,version,config) \
                 VALUES('telegram',true,true,'1.0.0',$1)",
            )
            .bind(json!({"help_text": "tenant-b-secret"}))
            .execute(&other)
            .await
            .unwrap();
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/getPlugins");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 全量：编译内置注册表 7 个插件，顺序与上游 plugins-core 一致。
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let plugins = out["data"].as_array().expect("plugins array");
            assert_eq!(plugins.len(), 7, "{out}");
            let codes: Vec<&str> = plugins
                .iter()
                .filter_map(|plugin| plugin["code"].as_str())
                .collect();
            assert_eq!(
                codes,
                [
                    "alipay_f2f",
                    "btcpay",
                    "coinbase",
                    "coin_payments",
                    "epay",
                    "mgate",
                    "telegram"
                ]
            );
            let find = |code: &str| {
                plugins
                    .iter()
                    .find(|plugin| plugin["code"] == code)
                    .unwrap_or_else(|| panic!("plugin {code} missing: {out}"))
                    .clone()
            };

            // epay 缺行按 installDefaultPlugins 的解释：已安装且已启用。
            let epay = find("epay");
            assert_eq!(epay["name"], "EPay");
            assert_eq!(epay["type"], "payment");
            assert_eq!(epay["version"], "1.0.0");
            assert_eq!(epay["author"], "XBoard Team");
            assert_eq!(epay["is_installed"], true);
            assert_eq!(epay["is_enabled"], true);
            assert_eq!(epay["is_protected"], true);
            assert_eq!(epay["can_be_deleted"], false);
            assert_eq!(epay["runtime"], true);
            assert_eq!(epay["payment_driver"], "EPay");
            assert_eq!(epay["installed_version"], "1.0.0");
            assert_eq!(epay["need_upgrade"], false);
            assert_eq!(epay["readme"], "");
            assert_eq!(epay["admin_menus"], Value::Null);
            assert_eq!(epay["config"].as_object().expect("config object").len(), 0);

            // telegram 未安装：配置只回默认值，且不含另一租户保存的内容。
            let telegram = find("telegram");
            assert_eq!(telegram["type"], "feature");
            assert_eq!(telegram["version"], "1.0.1");
            assert_eq!(telegram["is_installed"], false, "tenant isolation: {telegram}");
            assert_eq!(telegram["is_enabled"], false);
            assert_eq!(telegram["runtime"], false);
            assert_eq!(telegram["payment_driver"], Value::Null);
            assert_eq!(telegram["installed_version"], Value::Null);
            assert_eq!(telegram["need_upgrade"], false);
            let config = telegram["config"].as_object().expect("telegram config");
            assert_eq!(config.len(), 9, "{telegram}");
            assert_eq!(telegram["config"]["enable_ticket_notify"]["value"], true);
            assert_eq!(telegram["config"]["help_text"]["type"], "text");
            assert!(
                !out.to_string().contains("tenant-b-secret"),
                "cross tenant leak: {out}"
            );

            // ?type 过滤（上游 byType / directory type 分支）。
            let (status, out) = http_get(port, &format!("{path}?type=payment"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let payment = out["data"].as_array().expect("payment array");
            assert_eq!(payment.len(), 6);
            assert!(payment.iter().all(|plugin| plugin["type"] == "payment"));
            let (status, out) = http_get(port, &format!("{path}?type=feature"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let feature = out["data"].as_array().expect("feature array");
            assert_eq!(feature.len(), 1);
            assert_eq!(feature[0]["code"], "telegram");
            // 空 type 等于不过滤；未知 type 返回空列表，不报错。
            let (status, out) = http_get(port, &format!("{path}?type="), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"].as_array().expect("all array").len(), 7);
            let (status, out) = http_get(port, &format!("{path}?type=unknown"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert!(out["data"].as_array().expect("empty array").is_empty());

            // 列表读取不落库、不审计。
            let audits: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM audit_events WHERE resource_type='plugin'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(audits, 0, "reads must not audit");
            assert!(plugin_row(&pool, "telegram").await.is_none());

            // 无 settings.manage / 匿名 → 403 data=null。
            let (status, out) = http_get(port, &path, &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_get(port, &path, &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);

            // 跨租户读取：另一租户看到的是自己的已安装/已启用状态与自己的配置值。
            let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "plugin-list-other",
                json!(["owner"]),
            )
            .await;
            let (status, out) = http_get(port_b, &path, &other_owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let theirs = out["data"]
                .as_array()
                .expect("tenant b array")
                .iter()
                .find(|plugin| plugin["code"] == "telegram")
                .expect("tenant b telegram")
                .clone();
            assert_eq!(theirs["is_installed"], true, "{theirs}");
            assert_eq!(theirs["is_enabled"], true);
            assert_eq!(theirs["config"]["help_text"]["value"], "tenant-b-secret");
            let their_epay = out["data"]
                .as_array()
                .expect("tenant b array")
                .iter()
                .find(|plugin| plugin["code"] == "epay")
                .expect("tenant b epay")
                .clone();
            assert_eq!(their_epay["is_enabled"], true, "absent row keeps defaults");
            // 另一租户的读取没有在本租户留下行，也没有改它的行。
            assert!(plugin_row(&pool, "telegram").await.is_none());
            let theirs_row = plugin_row(&other, "telegram").await.expect("b row");
            assert!(theirs_row.0 && theirs_row.1);
            drop(server_b);
        },
    )
    .await;
}

// #158 POST plugin/install
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_install_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-install",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/install");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 缺 code / 空 code / 未知 code。
            for body in [json!({}), json!({"code": ""})] {
                let (status, out) = http_request(port, &path, &owner, Some(body)).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
                assert_eq!(out["message"], "插件代码不能为空");
                assert_eq!(out["data"], Value::Null);
            }
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code": "not_a_plugin"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件不存在");

            // 缺行即「默认已安装」的 epay 不能再安装，且不留行、不审计。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件安装失败：Plugin already installed");
            assert_eq!(out["data"], Value::Null);
            assert!(plugin_row(&pool, "epay").await.is_none());
            assert_eq!(audit_count(&pool, "plugin.install").await, 0);

            // 安装未安装的插件：落库为 installed 且 NOT enabled，带 installed_at 与空配置。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "telegram"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let (installed, enabled, version, config) =
                plugin_row(&pool, "telegram").await.expect("row");
            assert!(installed && !enabled, "install must not enable");
            assert_eq!(version, "1.0.1");
            assert_eq!(config, json!({}));
            let stamped: bool = db_query(
                "SELECT installed_at IS NOT NULL AS stamped FROM plugin_states \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND code='telegram'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("stamped");
            assert!(stamped, "install must stamp installed_at");
            assert_eq!(audit_count(&pool, "plugin.install").await, 1);
            assert_eq!(
                audit_fields(&pool, "plugin.install").await,
                vec![
                    "installed".to_owned(),
                    "enabled".to_owned(),
                    "version".to_owned(),
                    "config".to_owned()
                ]
            );

            // 重复安装 → 400，状态与审计都不再变化。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "telegram"}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件安装失败：Plugin already installed");
            assert_eq!(audit_count(&pool, "plugin.install").await, 1);
            assert_eq!(plugin_row(&pool, "telegram").await.unwrap().2, "1.0.1");

            // 无 settings.manage → 403 data=null，不安装。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"code": "btcpay"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) =
                http_request(port, &path, &HeaderMap::new(), Some(json!({"code": "btcpay"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert!(plugin_row(&pool, "btcpay").await.is_none());
            assert_eq!(audit_count(&pool, "plugin.install").await, 1);
            drop(server);

            // 跨租户：本租户的安装不给另一租户建行。
            assert!(
                plugin_row(&other, "telegram").await.is_none(),
                "install must stay inside the tenant"
            );
        },
    )
    .await;
}

// #159 GET plugin/types
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_types_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-types",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/types");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 PluginController::types：固定两项（feature/payment），带描述与图标。
            for query in ["", "?type=payment"] {
                let (status, out) = http_get(port, &format!("{path}{query}"), &owner).await;
                assert_eq!(status, StatusCode::OK, "{out}");
                let types = out["data"].as_array().expect("types array");
                assert_eq!(types.len(), 2, "{out}");
                assert_eq!(types[0]["value"], "feature");
                assert_eq!(types[0]["label"], "功能");
                assert_eq!(types[0]["icon"], "🔧");
                assert_eq!(
                    types[0]["description"],
                    "提供功能扩展的插件，如Telegram登录、邮件通知等"
                );
                assert_eq!(types[1]["value"], "payment");
                assert_eq!(types[1]["label"], "支付方式");
                assert_eq!(types[1]["icon"], "💳");
                assert_eq!(
                    types[1]["description"],
                    "提供支付接口的插件，如支付宝、微信支付等"
                );
            }

            // 常量读取：不写库、不审计。
            let audits: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM audit_events WHERE resource_type='plugin'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(audits, 0, "types is a constant response");
            assert!(plugin_row(&pool, "epay").await.is_none());

            // 无 settings.manage / 匿名 → 403 data=null。
            let (status, out) = http_get(port, &path, &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_get(port, &path, &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);

            assert!(plugin_row(&other, "epay").await.is_none());
        },
    )
    .await;
}

// #160 POST plugin/uninstall
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_uninstall_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-uninstall",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/uninstall");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 缺 code / 空 code / 未知 code。
            for body in [json!({}), json!({"code": ""})] {
                let (status, out) = http_request(port, &path, &owner, Some(body)).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
                assert_eq!(out["message"], "插件代码不能为空");
                assert_eq!(out["data"], Value::Null);
            }
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"code": "not_a_plugin"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件不存在");

            // 启用中的 epay 必须先禁用：上游 `if ($plugin && $plugin->is_enabled)` 分支。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "请先禁用插件后再卸载");
            assert_eq!(out["data"], Value::Null);
            assert!(plugin_row(&pool, "epay").await.is_none());
            assert_eq!(audit_count(&pool, "plugin.uninstall").await, 0);

            // 禁用后卸载：清 installed/enabled/config 与 installed_at。
            let (status, out) = http_request(
                port,
                &route("plugin/disable"),
                &owner,
                Some(json!({"code": "epay"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "disable: {out}");
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let (installed, enabled, version, config) =
                plugin_row(&pool, "epay").await.expect("row");
            assert!(!installed && !enabled, "uninstall keeps an inert row");
            assert_eq!(version, "1.0.0", "uninstall does not rewrite the version");
            assert_eq!(config, json!({}));
            let cleared: bool = db_query(
                "SELECT installed_at IS NULL AS cleared FROM plugin_states \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND code='epay'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("cleared");
            assert!(cleared, "uninstall must clear installed_at");
            assert_eq!(audit_count(&pool, "plugin.uninstall").await, 1);
            assert_eq!(
                audit_fields(&pool, "plugin.uninstall").await,
                vec!["installed".to_owned(), "installed_at".to_owned()],
                "unchanged config is not reported"
            );

            // 列表回读：卸载后按未安装呈现，但仍是编译内置、有原生运行时。
            let (status, out) = http_get(port, &route("plugin/getPlugins"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let epay = out["data"]
                .as_array()
                .expect("plugins array")
                .iter()
                .find(|plugin| plugin["code"] == "epay")
                .expect("epay")
                .clone();
            assert_eq!(epay["is_installed"], false, "{epay}");
            assert_eq!(epay["is_enabled"], false);
            assert_eq!(epay["installed_version"], Value::Null);
            assert_eq!(epay["runtime"], true);

            // 已卸载的插件再次卸载是幂等成功，没有字段变化与额外审计计数错误。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert!(audit_fields(&pool, "plugin.uninstall").await.is_empty());
            assert_eq!(audit_count(&pool, "plugin.uninstall").await, 2);

            // 已保存的配置在卸载时被清空：安装 telegram → 存配置 → 禁用 → 卸载。
            for (action, payload, expected) in [
                ("install", json!({"code": "telegram"}), StatusCode::OK),
                (
                    "config",
                    json!({"code": "telegram", "config": {"help_text": "uninstall-marker"}}),
                    StatusCode::OK,
                ),
                ("disable", json!({"code": "telegram"}), StatusCode::OK),
                ("uninstall", json!({"code": "telegram"}), StatusCode::OK),
            ] {
                let (status, out) =
                    http_request(port, &route(&format!("plugin/{action}")), &owner, Some(payload))
                        .await;
                assert_eq!(status, expected, "telegram {action}: {out}");
            }
            let (installed, _, _, config) = plugin_row(&pool, "telegram").await.expect("row");
            assert!(!installed);
            assert_eq!(config, json!({}), "uninstall clears stored config");
            assert!(
                audit_fields(&pool, "plugin.uninstall").await.contains(&"config".to_owned()),
                "config clearance is audited by field name"
            );

            // 无 settings.manage / 匿名 → 403 data=null，状态不动。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) =
                http_request(port, &path, &HeaderMap::new(), Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert!(!plugin_row(&pool, "epay").await.unwrap().0);
            drop(server);

            // 跨租户：另一租户没有行，因此仍按默认已安装/已启用呈现。
            assert!(plugin_row(&other, "epay").await.is_none());
            assert!(plugin_row(&other, "telegram").await.is_none());
        },
    )
    .await;
}

// #161 POST plugin/upgrade
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_upgrade_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-upgrade",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/upgrade");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `code => required|string`：缺失/空 code 与未知 code 分别报错。
            for body in [json!({}), json!({"code": ""})] {
                let (status, out) = http_request(port, &path, &owner, Some(body)).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
                assert_eq!(out["message"], "插件代码不能为空");
                assert_eq!(out["data"], Value::Null);
            }
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "not_a_plugin"}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件不存在");

            // 未安装：上游 `PluginManager::update` 先查行，报 Plugin not installed，不是「已最新」。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "telegram"}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(
                out["message"],
                "插件升级失败：Plugin not installed: telegram"
            );
            assert_eq!(out["data"], Value::Null);
            assert!(plugin_row(&pool, "telegram").await.is_none());
            assert_eq!(audit_count(&pool, "plugin.upgrade").await, 0);

            // 已安装且已是最新（epay 缺行默认 1.0.0 == 编译内置 1.0.0）：400，且不落行不审计。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "插件升级失败：Plugin is already up to date");
            assert_eq!(out["data"], Value::Null);
            assert!(plugin_row(&pool, "epay").await.is_none());
            assert_eq!(audit_count(&pool, "plugin.upgrade").await, 0);

            // 落后版本可升级：version 前进到编译内置版本，只审计 version 字段。
            let (status, out) = http_request(
                port,
                &route("plugin/install"),
                &owner,
                Some(json!({"code": "telegram"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "install: {out}");
            db_query("UPDATE plugin_states SET version='0.9.0' WHERE tenant_id=sevenboard_tenant_or_null() AND code='telegram'")
                .execute(&pool)
                .await
                .unwrap();
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "telegram"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let (installed, enabled, version, _) =
                plugin_row(&pool, "telegram").await.expect("row");
            assert!(installed && !enabled, "upgrade must not enable");
            assert_eq!(version, "1.0.1");
            assert_eq!(audit_count(&pool, "plugin.upgrade").await, 1);
            assert_eq!(
                audit_fields(&pool, "plugin.upgrade").await,
                vec!["version".to_owned()]
            );

            // 有意差异：上游 upgrade 内部 disable→enable 会把已关闭的插件重新启用；
            // 7Board 只前进版本，enabled 保持关闭（无运行时插件也不假装启用）。
            let (status, out) = http_request(
                port,
                &route("plugin/disable"),
                &owner,
                Some(json!({"code": "epay"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "disable: {out}");
            db_query("UPDATE plugin_states SET version='0.9.0' WHERE tenant_id=sevenboard_tenant_or_null() AND code='epay'")
                .execute(&pool)
                .await
                .unwrap();
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"code": "epay"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let (installed, enabled, version, _) = plugin_row(&pool, "epay").await.expect("row");
            assert!(installed, "epay stays installed");
            assert!(!enabled, "upgrade must not re-enable a disabled plugin");
            assert_eq!(version, "1.0.0");
            assert_eq!(audit_count(&pool, "plugin.upgrade").await, 2);

            // 权限：无 settings.manage / 匿名 → 403 data=null，版本不动。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"code": "telegram"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) =
                http_request(port, &path, &HeaderMap::new(), Some(json!({"code": "telegram"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert_eq!(plugin_row(&pool, "telegram").await.unwrap().2, "1.0.1");
            drop(server);

            // 跨租户：另一租户没有行，也没有升级审计。
            assert!(plugin_row(&other, "epay").await.is_none());
            assert!(plugin_row(&other, "telegram").await.is_none());
        },
    )
    .await;
}

// #162 POST plugin/upload
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plugin_upload_real_loopback_http_contract() {
    with_plugin_env(
        "plugin-upload",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("plugin/upload");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `file => required|file|mimes:zip|max:10240` 先于 PluginManager::upload：
            // 非 multipart 请求体等价于「没传文件」。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"file": "not-executable"}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "请选择插件包文件");
            assert_eq!(out["data"], Value::Null);

            let (ct, body) = multipart("file", "plugin.tar", b"PK\x03\x04zip");
            let (status, out) = http_multipart(port, &path, &owner, &ct, &body).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "插件包必须是zip格式");

            let (ct, body) = multipart("file", "plugin.zip", b"");
            let (status, out) = http_multipart(port, &path, &owner, &ct, &body).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "请选择插件包文件");

            // 合法 ZIP 才走到有意差异：不执行第三方 PHP，明确 400 拒绝。
            let (ct, body) = multipart("file", "plugin.zip", b"PK\x03\x04compiled-in-only");
            let (status, out) = http_multipart(port, &path, &owner, &ct, &body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(
                out["message"],
                "插件上传失败：仅支持编译内置的原生插件，不执行第三方 PHP"
            );
            assert_eq!(out["data"], Value::Null);

            // 上传从不写插件状态、不写审计：插件集合只来自编译注册表。
            let rows: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM plugin_states WHERE tenant_id=sevenboard_tenant_or_null()",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(rows, 0, "upload must not create plugin state");
            let audits: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM audit_events WHERE resource_type='plugin'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(audits, 0, "upload must not audit");

            // 权限：无 settings.manage / 匿名 → 403 data=null。
            let (ct, body) = multipart("file", "plugin.zip", b"PK\x03\x04compiled-in-only");
            let (status, out) = http_multipart(port, &path, &viewer, &ct, &body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_multipart(port, &path, &HeaderMap::new(), &ct, &body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);

            assert!(plugin_row(&other, "epay").await.is_none());
        },
    )
    .await;
}
