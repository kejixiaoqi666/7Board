//! Admin coupon HTTP API (`/api/v2/{admin}/coupon/*`) against a disposable PostgreSQL.
//!
//! Drives the handlers the admin page uses: generate (single + batch CSV),
//! fetch with filter, show toggle, update, drop guard, audit, permission and
//! tenant isolation. Asserts rows in `coupons`/`audit_events`.
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::commerce::{CreateOrder, create_order};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;
use axum::body::{Bytes, to_bytes};

fn b(v: Value) -> Bytes {
    Bytes::from(v.to_string())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_coupon_generate_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(
                &pool,
                admin,
                "coupon-generate-http-owner",
                json!(["coupons.manage"]),
            )
            .await;
            let other_admin = seed_admin(&other).await;
            let other_owner = session(
                &other,
                other_admin,
                "coupon-generate-http-other",
                json!(["coupons.manage"]),
            )
            .await;
            let viewer_admin = seed_admin_named(&pool).await;
            let viewer = session(
                &pool,
                viewer_admin,
                "coupon-generate-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/coupon/generate";
            let coupon = json!({
                "name": "Loopback generate",
                "code": "LOOPBACK-GENERATE-A",
                "type": 1,
                "value": 100,
                "started_at": 1,
                "ended_at": 4102444800_i64
            });
            let (status, response) =
                super::admin_plugin_tests::http_request(port, path, &owner, Some(coupon.clone()))
                    .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["data"], true, "{response}");

            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"name": "invalid"})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");

            let (status, denied) =
                super::admin_plugin_tests::http_request(port, path, &viewer, Some(coupon.clone()))
                    .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            drop(server);

            let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
                &schema,
                &other_tenant.to_string(),
            )
            .await;
            let mut other_coupon = coupon;
            other_coupon["code"] = json!("LOOPBACK-GENERATE-B");
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &other_owner,
                Some(other_coupon),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");

            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &other_owner,
                Some(json!({"name": "invalid"})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");

            let owner_rows: i64 = db_query("SELECT count(*)::bigint FROM coupons")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            let other_rows: i64 = db_query("SELECT count(*)::bigint FROM coupons")
                .fetch_one(&other)
                .await
                .unwrap()
                .get(0);
            assert_eq!(owner_rows, 1);
            assert_eq!(other_rows, 1);
            let owner_code: String = db_query("SELECT code FROM coupons")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            assert_eq!(owner_code, "LOOPBACK-GENERATE-A");
            drop(server);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_coupon_drop_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(
                &pool,
                admin,
                "coupon-drop-http-owner",
                json!(["coupons.manage"]),
            )
            .await;
            let viewer_admin = seed_admin_named(&pool).await;
            let viewer = session(
                &pool,
                viewer_admin,
                "coupon-drop-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let (status, _) = body(
                xboard_admin_coupon_generate(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({
                        "name": "Loopback drop",
                        "code": "LOOPBACK-DROP",
                        "type": 1,
                        "value": 100,
                        "started_at": 1,
                        "ended_at": 4102444800_i64
                    })),
                )
                .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let id: i64 =
                db_query("SELECT compat_coupon_id FROM coupons WHERE code='LOOPBACK-DROP'")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get(0);

            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/coupon/drop";
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"id": id})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["data"], true, "{response}");
            let left: i64 =
                db_query("SELECT count(*)::bigint FROM coupons WHERE compat_coupon_id=$1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get(0);
            assert_eq!(left, 0);

            let (status, denied) = super::admin_plugin_tests::http_request(
                port,
                path,
                &viewer,
                Some(json!({"id": id})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            drop(server);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_coupon_fetch_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(
                &pool,
                admin,
                "coupon-fetch-http-owner",
                json!(["coupons.manage"]),
            )
            .await;
            let other_admin = seed_admin(&other).await;
            let other_owner = session(
                &other,
                other_admin,
                "coupon-fetch-http-other",
                json!(["coupons.manage"]),
            )
            .await;
            let coupon = json!({
                "name": "Loopback fetch",
                "code": "LOOPBACK-FETCH-A",
                "type": 1,
                "value": 100,
                "started_at": 1,
                "ended_at": 4102444800_i64
            });
            let (status, response) = body(
                xboard_admin_coupon_generate(State(state(&pool)), owner.clone(), b(coupon.clone()))
                    .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            let mut other_coupon = coupon;
            other_coupon["code"] = json!("LOOPBACK-FETCH-B");
            let (status, response) = body(
                xboard_admin_coupon_generate(State(state(&other)), other_owner, b(other_coupon))
                    .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");

            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/coupon/fetch";
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({
                    "current": 1,
                    "pageSize": 10,
                    "filter": [{"id": "name", "value": "Loopback fetch"}]
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["pagination"]["total"], 1, "{response}");
            assert_eq!(response["data"].as_array().unwrap().len(), 1);
            assert_eq!(response["data"][0]["code"], "LOOPBACK-FETCH-A");

            let (status, response) = super::admin_plugin_tests::http_get(port, path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["pagination"]["total"], 1, "{response}");

            let viewer_admin = seed_admin_named(&pool).await;
            let viewer = session(
                &pool,
                viewer_admin,
                "coupon-fetch-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let (status, denied) = super::admin_plugin_tests::http_get(port, path, &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");

            let owner_rows: i64 = db_query(
                "SELECT count(*)::bigint FROM coupons WHERE tenant_id=sevenboard_tenant_or_null()",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            let other_rows: i64 = db_query(
                "SELECT count(*)::bigint FROM coupons WHERE tenant_id=sevenboard_tenant_or_null()",
            )
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            assert_eq!(owner_rows, 1);
            assert_eq!(other_rows, 1);
            drop(server);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_coupon_show_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(
                &pool,
                admin,
                "coupon-show-http-owner",
                json!(["coupons.manage"]),
            )
            .await;
            let viewer_admin = seed_admin_named(&pool).await;
            let viewer = session(
                &pool,
                viewer_admin,
                "coupon-show-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let (status, response) = body(
                xboard_admin_coupon_generate(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({
                        "name": "Loopback show",
                        "code": "LOOPBACK-SHOW-A",
                        "type": 1,
                        "value": 100,
                        "started_at": 1,
                        "ended_at": 4102444800_i64
                    })),
                )
                .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            let id: i64 = db_query("SELECT compat_coupon_id FROM coupons WHERE code='LOOPBACK-SHOW-A'")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);

            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/coupon/show";
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"id": id, "show": 0})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["data"], true, "{response}");
            let active: bool = db_query("SELECT is_active FROM coupons WHERE compat_coupon_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            assert!(!active);

            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"id": id, "show": 2})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");

            let (status, denied) = super::admin_plugin_tests::http_request(
                port,
                path,
                &viewer,
                Some(json!({"id": id, "show": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            drop(server);

            let other_admin = seed_admin(&other).await;
            let other_owner = session(
                &other,
                other_admin,
                "coupon-show-http-other",
                json!(["coupons.manage"]),
            )
            .await;
            let (status, response) = body(
                xboard_admin_coupon_generate(
                    State(state(&other)),
                    other_owner.clone(),
                    b(json!({
                        "name": "Other show",
                        "code": "LOOPBACK-SHOW-B",
                        "type": 1,
                        "value": 100,
                        "started_at": 1,
                        "ended_at": 4102444800_i64
                    })),
                )
                .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            let other_id: i64 = db_query("SELECT compat_coupon_id FROM coupons WHERE code='LOOPBACK-SHOW-B'")
                .fetch_one(&other)
                .await
                .unwrap()
                .get(0);
            let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
                &schema,
                &other_tenant.to_string(),
            )
            .await;
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &other_owner,
                Some(json!({"id": other_id, "show": 0})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            let other_active: bool = db_query("SELECT is_active FROM coupons WHERE compat_coupon_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(other_id)
                .fetch_one(&other)
                .await
                .unwrap()
                .get(0);
            assert!(!other_active);
            let owner_active: bool = db_query("SELECT is_active FROM coupons WHERE compat_coupon_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            assert!(!owner_active);
            drop(server);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_coupons_generate_batch_toggle_update_drop_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "coupons-owner", json!(["coupons.manage"])).await;
    let st = || State(state(&pool));

    // Single generate with an explicit code.
    let single = json!({"name":"Spring","code":"SPRING10","type":2,"value":10,"started_at":1,"ended_at":4102444800_i64,"limit_use":5,"limit_use_with_user":1,"limit_period":["month_price"]});
    let (status, r) =
        body(xboard_admin_coupon_generate(st(), owner.clone(), b(single.clone())).await).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    let row = db_query("SELECT kind,value,max_redemptions,per_user_limit,allowed_periods,is_active FROM coupons WHERE code='SPRING10'")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<String, _>(0), "percent");
    assert_eq!(row.get::<i64, _>(1), 10);
    assert_eq!(row.get::<Option<i32>, _>(2), Some(5));
    assert_eq!(row.get::<Option<i32>, _>(3), Some(1));
    assert_eq!(row.get::<Vec<String>, _>(4), vec!["monthly".to_owned()]);
    assert!(row.get::<bool, _>(5));

    // Validation: percent > 100 rejected, nothing written.
    let (status, _) = body(
        xboard_admin_coupon_generate(
            st(),
            owner.clone(),
            b(json!({"name":"Bad","type":2,"value":150,"started_at":1,"ended_at":2})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Batch generate returns CSV with N unique codes.
    let resp = xboard_admin_coupon_generate(st(), owner.clone(), b(json!({"name":"Batch","type":1,"value":500,"started_at":1,"ended_at":4102444800_i64,"generate_count":3}))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    let csv =
        String::from_utf8(to_bytes(resp.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
    assert_eq!(csv.lines().count(), 4, "{csv}");
    let n: i64 = db_query("SELECT count(DISTINCT code)::bigint FROM coupons WHERE name='Batch'")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(n, 3);

    // Fetch with filter.
    let (status, list) = body(
        xboard_admin_coupon_fetch_post(
            st(),
            owner.clone(),
            b(json!({"current":1,"pageSize":10,"filter":[{"id":"name","value":"Spring"}]})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["pagination"]["total"], 1);
    let id = list["data"][0]["id"].as_i64().unwrap();
    assert_eq!(list["data"][0]["code"], "SPRING10");
    assert_eq!(list["data"][0]["limit_period"], json!(["month_price"]));
    let (_, all) = body(
        xboard_admin_coupon_fetch_post(st(), owner.clone(), b(json!({"current":1,"pageSize":10})))
            .await,
    )
    .await;
    assert_eq!(all["pagination"]["total"], 4);

    // Show toggles is_active; update with explicit show sets it.
    let (status, _) =
        body(xboard_admin_coupon_show(st(), owner.clone(), b(json!({"id": id}))).await).await;
    assert_eq!(status, StatusCode::OK);
    let active: bool = db_query("SELECT is_active FROM coupons WHERE code='SPRING10'")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert!(!active);
    let (status, _) = body(
        xboard_admin_coupon_update(st(), owner.clone(), b(json!({"id": id, "show": 1}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let active: bool = db_query("SELECT is_active FROM coupons WHERE code='SPRING10'")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert!(active);

    // Edit via generate with id (XBoard save path).
    let mut edit = single.as_object().unwrap().clone();
    edit.insert("id".into(), json!(id));
    edit.insert("name".into(), json!("Spring v2"));
    edit.insert("value".into(), json!(20));
    let (status, r) =
        body(xboard_admin_coupon_generate(st(), owner.clone(), b(Value::Object(edit))).await).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    let row = db_query("SELECT name,value FROM coupons WHERE code='SPRING10'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>(0), "Spring v2");
    assert_eq!(row.get::<i64, _>(1), 20);

    // Drop removes the row.
    let (status, _) =
        body(xboard_admin_coupon_drop(st(), owner.clone(), b(json!({"id": id}))).await).await;
    assert_eq!(status, StatusCode::OK);
    let left: i64 = db_query("SELECT count(*)::bigint FROM coupons WHERE code='SPRING10'")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
    let (status, _) =
        body(xboard_admin_coupon_drop(st(), owner.clone(), b(json!({"id": id}))).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Audit trail for every committed mutation.
    let audits: Vec<String> = db_query("SELECT action FROM audit_events WHERE actor_admin_id=$1 AND resource_type='coupon' ORDER BY id")
        .bind(admin).fetch_all(&pool).await.unwrap().iter().map(|r| r.get(0)).collect();
    assert_eq!(
        audits,
        vec![
            "coupon.generate",
            "coupon.generate",
            "coupon.show",
            "coupon.update",
            "coupon.update",
            "coupon.drop"
        ]
    );

    // Permission and tenant isolation.
    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "coupons-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (status, _) =
        body(xboard_admin_coupon_fetch_post(st(), viewer.clone(), b(json!({}))).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) =
        body(xboard_admin_coupon_generate(st(), viewer.clone(), b(single.clone())).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_coupon_fetch_post(State(state(&other)), owner.clone(), b(json!({}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other_rows: i64 = db_query("SELECT count(*)::bigint FROM coupons")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(other_rows, 0);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_coupon_update_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(
                &pool,
                admin,
                "coupon-update-http-owner",
                json!(["coupons.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                seed_admin_named(&pool).await,
                "coupon-update-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/coupon/update";
            let initial = json!({
                "name": "Loopback update original",
                "code": "LOOPBACK-UPDATE-A",
                "type": 1,
                "value": 100,
                "started_at": 1,
                "ended_at": 4102444800_i64
            });
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                "/api/v2/plugintest/coupon/generate",
                &owner,
                Some(initial),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            let id: i64 = db_query(
                "SELECT compat_coupon_id FROM coupons WHERE code='LOOPBACK-UPDATE-A' AND tenant_id=sevenboard_tenant_or_null()",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);

            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({
                    "id": id,
                    "name": "Loopback update invalid",
                    "code": "LOOPBACK-UPDATE-A",
                    "type": 1,
                    "value": 100,
                    "started_at": 1,
                    "ended_at": 1_i64
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");

            let update = json!({
                "id": id,
                "name": "Loopback update changed",
                "code": "LOOPBACK-UPDATE-A",
                "type": 1,
                "value": 250,
                "started_at": 1,
                "ended_at": 4102444800_i64,
                "show": 0
            });
            let (status, response) =
                super::admin_plugin_tests::http_request(port, path, &owner, Some(update)).await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["data"], true, "{response}");
            let row = db_query(
                "SELECT name,value,is_active FROM coupons WHERE compat_coupon_id=$1 AND tenant_id=sevenboard_tenant_or_null()",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(row.get::<String, _>("name"), "Loopback update changed");
            assert_eq!(row.get::<i64, _>("value"), 250);
            assert!(!row.get::<bool, _>("is_active"));

            let plan = seed_plan(&pool, "coupon-update-http-plan", 1000, &[("monthly", 1000)]).await;
            let user = seed_user(&pool, 0).await;
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"id": id, "show": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            create_order(
                &pool,
                CreateOrder {
                    user_id: user,
                    plan_id: plan,
                    period: "monthly".into(),
                    coupon_code: Some("LOOPBACK-UPDATE-A".into()),
                    idempotency_key: "coupon-update-http-used".into(),
                },
            )
            .await
            .unwrap();
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({
                    "id": id,
                    "name": "Loopback update used",
                    "code": "LOOPBACK-UPDATE-A",
                    "type": 1,
                    "value": 300,
                    "started_at": 1,
                    "ended_at": 4102444800_i64
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
            assert!(response["message"].as_str().unwrap_or_default().contains("金额"));

            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &viewer,
                Some(json!({"id": id, "show": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{response}");

            let other_admin = seed_admin(&other).await;
            let other_owner = session(
                &other,
                other_admin,
                "coupon-update-http-other",
                json!(["coupons.manage"]),
            )
            .await;
            let (other_port, other_server) =
                super::admin_plugin_tests::start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let (status, response) = super::admin_plugin_tests::http_request(
                other_port,
                path,
                &other_owner,
                Some(json!({"id": id, "show": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");

            drop(other_server);
            drop(server);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

// Raw transport preserves numeric JSON spelling and exercises CSV response headers/body.
async fn coupon_raw_http(
    port: u16,
    action: &str,
    h: &HeaderMap,
    data: &str,
) -> (StatusCode, String, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let mut request = format!(
        "POST /api/v2/plugintest/coupon/{action} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        data.len()
    );
    if let Some(auth) = h.get("authorization") {
        request.push_str(&format!("Authorization: {}\r\n", auth.to_str().unwrap()));
    }
    request.push_str("\r\n");
    request.push_str(data);
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    socket.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status =
        StatusCode::from_u16(head.split_whitespace().nth(1).unwrap().parse().unwrap()).unwrap();
    (status, head.to_owned(), body.to_owned())
}

async fn coupon_db_snapshot(pool: &PgPool, id: i64) -> Value {
    db_query("SELECT to_jsonb(c)-'updated_at' AS snapshot FROM coupons c WHERE compat_coupon_id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        .get("snapshot")
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_coupon_skin_exact_sparse_atomic_real_http() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, _) = domain_env().await;
        let owner = session(&pool, seed_admin(&pool).await, "coupon-c3-owner", json!(["coupons.manage"])).await;
        let viewer = session(&pool, seed_admin_named(&pool).await, "coupon-c3-viewer", json!(["plans.manage"])).await;
        let plan = seed_plan(&pool, "coupon-c3-plan", 1000, &[("monthly",1000)]).await;
        let compat: i64 = db_query("SELECT compat_plan_id FROM plans WHERE id=$1").bind(plan).fetch_one(&pool).await.unwrap().get(0);
        let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
        let initial = json!({"name":"C3 exact","code":"C3-EXACT","type":1,"value":1201,"started_at":1,"ended_at":4102444800_i64,"limit_use":7,"limit_use_with_user":2,"limit_plan_ids":[compat.to_string()],"limit_period":["month_price","yearly"]});
        let (status,_,_) = coupon_raw_http(port,"generate",&owner,&initial.to_string()).await;
        assert_eq!(status,StatusCode::OK);
        let id: i64 = db_query("SELECT compat_coupon_id FROM coupons WHERE code='C3-EXACT'").fetch_one(&pool).await.unwrap().get(0);
        // Simulate reserved uses and a fractional timestamp; unchanged form saves must not widen or truncate.
        db_query("UPDATE coupons SET redeemed_count=3, starts_at=to_timestamp(1.123456) WHERE compat_coupon_id=$1").bind(id).execute(&pool).await.unwrap();
        let before = coupon_db_snapshot(&pool,id).await;
        let (status,_,payload) = coupon_raw_http(port,"fetch",&owner,"{\"current\":1,\"pageSize\":1}").await;
        assert_eq!(status,StatusCode::OK);
        let list: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(list["total"],1); assert_eq!(list["pagination"]["total"],1);
        let fetched = &list["data"][0];
        assert_eq!(fetched["value"],1201); assert_eq!(fetched["limit_use"],4);
        assert_eq!(fetched["limit_use_maximum"],7); assert_eq!(fetched["redeemed_count"],3);
        assert_eq!(fetched["limit_period"],json!(["month_price","year_price"]));
        assert_eq!(fetched["skin_limit_period"],json!(["monthly","yearly"]));
        assert_eq!(fetched["skin_editable"],true);
        let (status,_,_) = coupon_raw_http(port,"generate",&owner,&fetched.to_string()).await;
        assert_eq!(status,StatusCode::OK); assert_eq!(coupon_db_snapshot(&pool,id).await,before);
        // Sparse rename retains all restrictions, counters and timestamps.
        let rename=json!({"id":id,"name":"C3 renamed"});
        let (status,_,_) = coupon_raw_http(port,"update",&owner,&rename.to_string()).await;
        assert_eq!(status,StatusCode::OK);
        let mut renamed=before.clone(); renamed["name"]=json!("C3 renamed"); renamed["metadata"]["name"]=json!("C3 renamed");
        assert_eq!(coupon_db_snapshot(&pool,id).await,renamed);
        // Legacy update has always returned 400 for invalid dates; generate form validation is 422.
        for (action, expected) in [("update", StatusCode::BAD_REQUEST), ("generate", StatusCode::UNPROCESSABLE_ENTITY)] {
            let dates=json!({"id":id,"name":"bad dates","started_at":1,"ended_at":1});
            let (status,_,_)=coupon_raw_http(port,action,&owner,&dates.to_string()).await;
            assert_eq!(status,expected);
            assert_eq!(coupon_db_snapshot(&pool,id).await,renamed);
        }
        // New non-integral raw JSON shapes are rejected as 422 even on legacy update.
        let fractional=format!(r#"{{"id":{id},"name":"bad precision","value":1201.00000000000000001}}"#);
        let (status,_,_)=coupon_raw_http(port,"update",&owner,&fractional).await;
        assert_eq!(status,StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(coupon_db_snapshot(&pool,id).await,renamed);
        // All malformed edits reject with 422 and no partial name/status/restriction writes.
        let bads = [
            format!(r#"{{"id":{id},"name":"bad","show":false,"value":1201.00000000000000001}}"#),
            format!(r#"{{"id":{id},"name":"bad","value":1e3}}"#),
            format!(r#"{{"id":{id},"value":"12.01"}}"#),
            format!(r#"{{"id":{id},"value":-1}}"#),
            format!(r#"{{"id":{id},"value":9223372036854775808}}"#),
            format!(r#"{{"id":{id},"type":2,"value":10.5}}"#),
            format!(r#"{{"id":{id},"type":2,"value":101}}"#),
            format!(r#"{{"id":{id},"limit_period":["weekly"],"show":false}}"#),
            format!(r#"{{"id":{id},"limit_plan_ids":[99999999],"show":false}}"#),
            format!(r#"{{"id":{id},"limit_use_with_user":0}}"#),
            format!(r#"{{"id":{id},"code":null}}"#),
            format!(r#"{{"id":{id},"value":1,"value":2}}"#),
        ];
        for bad in bads {
            let (status,_,_) = coupon_raw_http(port,"generate",&owner,&bad).await;
            assert_eq!(status,StatusCode::UNPROCESSABLE_ENTITY,"malformed edit accepted");
            assert_eq!(coupon_db_snapshot(&pool,id).await,renamed);
        }
        let (status,_,_) = coupon_raw_http(port,"update",&owner,&json!({"id":id,"limit_use":null,"limit_use_with_user":null,"limit_plan_ids":[],"limit_period":[]}).to_string()).await;
        assert_eq!(status,StatusCode::OK);
        let cleared=coupon_db_snapshot(&pool,id).await;
        assert!(cleared["max_redemptions"].is_null()); assert!(cleared["per_user_limit"].is_null());
        assert_eq!(cleared["allowed_plan_ids"],json!([])); assert_eq!(cleared["allowed_periods"],json!([])); assert_eq!(cleared["redeemed_count"],3);
        // NULL timestamps and precise timestamps survive full fetched-row submission.
        db_query("UPDATE coupons SET starts_at=NULL, ends_at=NULL WHERE compat_coupon_id=$1").bind(id).execute(&pool).await.unwrap();
        let null_dates=coupon_db_snapshot(&pool,id).await;
        let (_,_,payload)=coupon_raw_http(port,"fetch",&owner,"{}").await;
        let list:Value=serde_json::from_str(&payload).unwrap();
        let (status,_,_)=coupon_raw_http(port,"generate",&owner,&list["data"][0].to_string()).await;
        assert_eq!(status,StatusCode::OK); assert_eq!(coupon_db_snapshot(&pool,id).await,null_dates);
        // Missing plan UUID and unknown native period are not projected as editable unrestricted sets.
        for (plans,periods) in [(vec![Uuid::new_v4()],vec!["monthly".to_owned()]),(Vec::new(),vec!["weekly".to_owned()])] {
            db_query("UPDATE coupons SET allowed_plan_ids=$2,allowed_periods=$3 WHERE compat_coupon_id=$1").bind(id).bind(plans).bind(periods).execute(&pool).await.unwrap();
            let restricted=coupon_db_snapshot(&pool,id).await;
            let (_,_,payload)=coupon_raw_http(port,"fetch",&owner,"{}").await;
            let list:Value=serde_json::from_str(&payload).unwrap();
            assert_eq!(list["data"][0]["skin_editable"],false);
            let (status,_,_)=coupon_raw_http(port,"generate",&owner,&list["data"][0].to_string()).await;
            assert_eq!(status,StatusCode::UNPROCESSABLE_ENTITY); assert_eq!(coupon_db_snapshot(&pool,id).await,restricted);
        }
        for headers in [&viewer,&HeaderMap::new()] {
            let (status,_,_)=coupon_raw_http(port,"generate",headers,&initial.to_string()).await;
            assert_eq!(status,StatusCode::FORBIDDEN);
        }
        // Legacy form names/aliases and integer minor units still work without adapter-only fields.
        let form = "name=Legacy+form&code=C3-FORM&type=1&value=99&started_at=1&ended_at=4102444800".to_owned();
        let (status,_)=super::admin_plugin_tests::http_form_request(port,"/api/v2/plugintest/coupon/generate",&owner,form).await;
        assert_eq!(status,StatusCode::OK);
        let row=db_query("SELECT value,allowed_periods FROM coupons WHERE code='C3-FORM'").fetch_one(&pool).await.unwrap();
        assert_eq!(row.get::<i64,_>(0),99); assert!(row.get::<Vec<String>,_>(1).is_empty());
        // Harmless formula-looking names are inert in CSV; BOM/header layout and HTTP metadata remain stable.
        for name in ["=1","+1","-1","@note"] {
            let batch=json!({"name":name,"type":1,"value":1,"started_at":1,"ended_at":4102444800_i64,"generate_count":1});
            let (status,head,csv)=coupon_raw_http(port,"generate",&owner,&batch.to_string()).await;
            assert_eq!(status,StatusCode::OK);
            assert!(head.to_ascii_lowercase().contains("content-type: text/csv; charset=utf-8"));
            assert!(head.to_ascii_lowercase().contains("cache-control: no-store"));
            assert!(csv.starts_with("\u{feff}名称,类型,金额或比例,开始时间,结束时间,可用次数,可用于订阅,券码,生成时间\r\n"));
            assert!(csv.contains(&format!("\"'{name}\""))); assert_eq!(csv.lines().count(),2);
        }
        drop(server); drop_env(admin_pool,schema,vec![pool,other]).await;
    }).await;
}
