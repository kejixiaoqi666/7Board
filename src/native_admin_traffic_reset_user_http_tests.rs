//! Loopback HTTP contracts for admin routes 211--215.
use super::admin_plugin_tests::{http_get, http_request, start_server, ServerGuard};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::admin_orders_tests::session;
use super::*;

const ADMIN_PATH: &str = "plugintest";

async fn fixture(token: &str) -> (PgPool, String, PgPool, PgPool, u16, HeaderMap, Uuid, i64, ServerGuard) {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let headers = session(&pool, admin, token, json!(["users.manage"])).await;
    let user = seed_user(&pool, 0).await;
    let compat: i64 = db_query("SELECT compat_user_id FROM users WHERE id=$1")
        .bind(user).fetch_one(&pool).await.unwrap().get(0);
    let (port, server) = start_server(&schema).await;
    (admin_pool, schema, pool, other, port, headers, user, compat, server)
}

fn path(suffix: &str) -> String { format!("/api/v2/{ADMIN_PATH}/{suffix}") }

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_route_211_traffic_reset_logs_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(postgres_admin_route_211_traffic_reset_logs_real_loopback_http_contract_impl()).await;
}

async fn postgres_admin_route_211_traffic_reset_logs_real_loopback_http_contract_impl() {
    let (admin, schema, pool, other, port, headers, user, _, server) = fixture("route211").await;
    db_query("INSERT INTO traffic_reset_logs(user_id,previous_used_bytes,previous_up_bytes,previous_down_bytes,source,reset_type) VALUES($1,100,40,60,'admin','manual')")
        .bind(user).execute(&pool).await.unwrap();
    let (status, value) = http_get(port, &path("traffic-reset/logs?per_page=10"), &headers).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["pagination"]["total"], 1);
    assert_eq!(value["data"][0]["trigger_source"], "manual");
    drop(server);
    drop_env(admin, schema, vec![pool, other]).await;
}



#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_route_212_traffic_reset_reset_user_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(postgres_admin_route_212_traffic_reset_reset_user_real_loopback_http_contract_impl()).await;
}

async fn postgres_admin_route_212_traffic_reset_reset_user_real_loopback_http_contract_impl() {
    let (admin, schema, pool, other, port, headers, user, compat, server) = fixture("route212").await;
    let plan = seed_plan(&pool, "route212-plan", 10_000, &[("monthly", 100)]).await;
    db_query("UPDATE users SET current_plan_id=$2,traffic_used_bytes=90,traffic_up_bytes=30,traffic_down_bytes=60 WHERE id=$1")
        .bind(user).bind(plan).execute(&pool).await.unwrap();
    let (status, value) = http_request(port, &path("traffic-reset/reset-user"), &headers, Some(json!({"user_id":compat,"reason":"契约测试"}))).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["data"]["user_id"], compat);
    let used: i64 = db_query("SELECT traffic_used_bytes FROM users WHERE id=$1").bind(user).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(used, 0);
    drop(server);
    drop_env(admin, schema, vec![pool, other]).await;
}



#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_route_213_traffic_reset_stats_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(postgres_admin_route_213_traffic_reset_stats_real_loopback_http_contract_impl()).await;
}

async fn postgres_admin_route_213_traffic_reset_stats_real_loopback_http_contract_impl() {
    let (admin, schema, pool, other, port, headers, user, _, server) = fixture("route213").await;
    db_query("INSERT INTO traffic_reset_logs(user_id,previous_used_bytes,source,reset_type) VALUES($1,1,'admin','manual'),($1,2,'schedule','monthly')")
        .bind(user).execute(&pool).await.unwrap();
    let (status, value) = http_get(port, &path("traffic-reset/stats?days=30"), &headers).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["data"]["total_resets"], 2);
    assert_eq!(value["data"]["manual_resets"], 1);
    assert_eq!(value["data"]["cron_resets"], 1);
    drop(server);
    drop_env(admin, schema, vec![pool, other]).await;
}



#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_route_214_traffic_reset_history_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(postgres_admin_route_214_traffic_reset_history_real_loopback_http_contract_impl()).await;
}

async fn postgres_admin_route_214_traffic_reset_history_real_loopback_http_contract_impl() {
    let (admin, schema, pool, other, port, headers, user, compat, server) = fixture("route214").await;
    db_query("INSERT INTO traffic_reset_logs(user_id,previous_used_bytes,source,reset_type) VALUES($1,7,'admin','manual')")
        .bind(user).execute(&pool).await.unwrap();
    let (status, value) = http_get(port, &path(&format!("traffic-reset/user/{compat}/history?limit=10")), &headers).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["data"]["user"]["id"], compat);
    assert_eq!(value["data"]["history"].as_array().unwrap().len(), 1);
    drop(server);
    drop_env(admin, schema, vec![pool, other]).await;
}



#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_route_215_user_ban_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(postgres_admin_route_215_user_ban_real_loopback_http_contract_impl()).await;
}

async fn postgres_admin_route_215_user_ban_real_loopback_http_contract_impl() {
    let (admin, schema, pool, other, port, headers, user, compat, server) = fixture("route215").await;
    let (status, value) = http_request(port, &path("user/ban"), &headers, Some(json!({"scope":"selected","user_ids":[compat]}))).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["data"]["updated"], 1);
    let banned: i16 = db_query("SELECT status FROM users WHERE id=$1").bind(user).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(banned, 0);
    drop(server);
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_user_ban_without_selection_never_widens_to_tenant() {
    tokio::task::LocalSet::new().run_until(postgres_admin_user_ban_without_selection_never_widens_to_tenant_impl()).await;
}

async fn postgres_admin_user_ban_without_selection_never_widens_to_tenant_impl() {
    let (admin, schema, pool, other, port, headers, user, compat, server) = fixture("banscope").await;
    let bystander = seed_user(&pool, 1).await;
    for route in ["user/ban", "user/resetTraffic"] {
        let (status, value) = http_request(port, &path(route), &headers, Some(json!({"id":compat}))).await;
        assert!(!status.is_success(), "{route} with only id must be rejected: {value}");
    }
    let banned: Vec<i16> = db_query("SELECT status FROM users WHERE id=ANY($1)").bind(vec![user, bystander]).fetch_all(&pool).await.unwrap().iter().map(|r| r.get(0)).collect();
    assert_eq!(banned, vec![1, 1], "rejected requests must not ban anyone");
    let (status, value) = http_request(port, &path("user/ban"), &headers, Some(json!({"scope":"selected","user_ids":[compat]}))).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["data"]["updated"], 1, "{value}");
    let after: Vec<(Uuid, i16)> = db_query("SELECT id,status FROM users WHERE id=ANY($1)").bind(vec![user, bystander]).fetch_all(&pool).await.unwrap().iter().map(|r| (r.get(0), r.get(1))).collect();
    for (id, status) in after {
        assert_eq!(status, if id == user { 0 } else { 1 }, "only the selected user may be banned");
    }
    drop(server);
    drop_env(admin, schema, vec![pool, other]).await;
}


