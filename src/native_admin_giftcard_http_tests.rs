//! Admin gift-card HTTP API (`/api/v2/{admin}/gift-card/*`) as driven by the admin page:
//! templates CRUD, generate, codes list, toggle/update/delete, usages, statistics,
//! audit, permission and tenant isolation.
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_user};
use super::*;
use axum::body::{Bytes, to_bytes};

fn b(v: Value) -> Bytes {
    Bytes::from(v.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_http_templates_codes_usages_stats_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "gift-owner", json!(["giftcard.manage"])).await;
    let st = || State(state(&pool));

    // Template create/update/list/detail.
    let (status, v) = body(
        xboard_admin_gift_create(
            st(),
            owner.clone(),
            b(json!({"name":"余额卡","type":1,"rewards":{"balance":500},"description":"d"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let tid = v["data"]["id"].as_i64().unwrap();
    let (status, _) = body(
        xboard_admin_gift_create(
            st(),
            owner.clone(),
            b(json!({"name":"","type":1,"rewards":{}})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, v) = body(
        xboard_admin_gift_update(
            st(),
            owner.clone(),
            b(json!({"id":tid,"name":"余额卡 v2","status":false})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let row = db_query("SELECT name,status FROM gift_card_templates WHERE id=$1")
        .bind(tid)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>(0), "余额卡 v2");
    assert!(!row.get::<bool, _>(1));
    body(xboard_admin_gift_update(st(), owner.clone(), b(json!({"id":tid,"status":true}))).await)
        .await;
    let (_, list) = body(
        xboard_admin_gift_templates_post(st(), owner.clone(), b(json!({"page":1,"per_page":10})))
            .await,
    )
    .await;
    assert_eq!(list["pagination"]["total"], 1);
    assert_eq!(list["data"][0]["rewards"]["balance"], 500);

    // Generate codes (JSON) and CSV download.
    let (status, v) = body(
        xboard_admin_gift_generate(
            st(),
            owner.clone(),
            b(json!({"template_id":tid,"count":3,"prefix":"VIP","max_usage":1})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let batch = v["data"]["batch_id"].as_str().unwrap().to_owned();
    let resp = xboard_admin_gift_generate(
        st(),
        owner.clone(),
        b(json!({"template_id":tid,"count":2,"download_csv":true})),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let csv =
        String::from_utf8(to_bytes(resp.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
    assert_eq!(csv.lines().count(), 3);
    let (status, _) = body(
        xboard_admin_gift_generate(
            st(),
            owner.clone(),
            b(json!({"template_id":tid,"count":3,"prefix":"bad!"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (_, codes) = body(
        xboard_admin_gift_codes_post(st(), owner.clone(), b(json!({"batch_id": batch}))).await,
    )
    .await;
    assert_eq!(codes["pagination"]["total"], 3);
    let code_ids: Vec<i64> = codes["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_i64().unwrap())
        .collect();
    assert!(
        codes["data"][0]["code"]
            .as_str()
            .unwrap()
            .starts_with("VIP")
    );

    // Toggle / update / delete.
    let (status, _) = body(
        xboard_admin_gift_toggle(
            st(),
            owner.clone(),
            b(json!({"id":code_ids[0],"action":"disable"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let s: i16 = db_query("SELECT status FROM gift_card_codes WHERE id=$1")
        .bind(code_ids[0])
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(s, 3);
    body(
        xboard_admin_gift_toggle(
            st(),
            owner.clone(),
            b(json!({"id":code_ids[0],"action":"enable"})),
        )
        .await,
    )
    .await;
    let (status, v) = body(
        xboard_admin_gift_update_code(
            st(),
            owner.clone(),
            b(json!({"id":code_ids[1],"max_usage":5,"expires_at":4102444800_i64})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let m: i32 = db_query("SELECT max_usage FROM gift_card_codes WHERE id=$1")
        .bind(code_ids[1])
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(m, 5);
    let (status, _) = body(
        xboard_admin_gift_delete_code(st(), owner.clone(), b(json!({"id":code_ids[2]}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let n: i64 = db_query("SELECT count(*)::bigint FROM gift_card_codes WHERE id=$1")
        .bind(code_ids[2])
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(n, 0);

    // Redeem one, then usages and statistics reflect it.
    let u = seed_user(&pool, 0).await;
    let code: String = db_query("SELECT code FROM gift_card_codes WHERE id=$1")
        .bind(code_ids[0])
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    redeem_gift_card(&pool, u, &code, None).await.unwrap();
    let (status, usages) = body(
        xboard_admin_gift_history_post(st(), owner.clone(), b(json!({"template_id": tid}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{usages}");
    assert_eq!(usages["pagination"]["total"], 1);
    let (status, stats) =
        body(xboard_admin_gift_statistics_post(st(), owner.clone(), b(json!({}))).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["data"]["total_stats"]["usages_count"], 1);
    assert_eq!(stats["data"]["total_stats"]["codes_count"], 4);

    // Template with codes cannot be deleted.
    let (status, _) =
        body(xboard_admin_gift_delete_template(st(), owner.clone(), b(json!({"id":tid}))).await)
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let audits: Vec<String> = db_query("SELECT action FROM audit_events WHERE resource_type='gift_card' AND actor_admin_id=$1 ORDER BY id")
        .bind(admin).fetch_all(&pool).await.unwrap().iter().map(|r| r.get(0)).collect();
    assert_eq!(
        audits,
        vec![
            "gift_card.template.create",
            "gift_card.template.update",
            "gift_card.template.update",
            "gift_card.generate",
            "gift_card.generate",
            "gift_card.code.disable",
            "gift_card.code.enable",
            "gift_card.code.update",
            "gift_card.code.delete",
        ]
    );
    // Audit never stores redeem codes.
    let leaked: i64 = db_query(
        "SELECT count(*)::bigint FROM audit_events WHERE details::text LIKE '%' || $1 || '%'",
    )
    .bind(&code)
    .fetch_one(&pool)
    .await
    .unwrap()
    .get(0);
    assert_eq!(leaked, 0);

    // Permission and tenant isolation.
    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "gift-viewer",
        json!(["coupons.manage"]),
    )
    .await;
    let (status, _) =
        body(xboard_admin_gift_templates_post(st(), viewer.clone(), b(json!({}))).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_gift_templates_post(State(state(&other)), owner.clone(), b(json!({}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let n: i64 = db_query("SELECT count(*)::bigint FROM gift_card_codes")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(n, 0);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_codes_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(
                &pool,
                admin,
                "gift-codes-http-owner",
                json!(["giftcard.manage"]),
            )
            .await;
            let other_admin = seed_admin(&other).await;
            let other_owner = session(
                &other,
                other_admin,
                "gift-codes-http-other",
                json!(["giftcard.manage"]),
            )
            .await;
            let viewer_admin = seed_admin_named(&pool).await;
            let viewer = session(
                &pool,
                viewer_admin,
                "gift-codes-http-viewer",
                json!(["plans.manage"]),
            )
            .await;

            let (status, template) = body(
                xboard_admin_gift_create(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({"name":"Loopback codes","type":1,"rewards":{"balance":100}})),
                )
                .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{template}");
            let template_id = template["data"]["id"].as_i64().unwrap();
            let (status, first_batch) = body(
                xboard_admin_gift_generate(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({"template_id":template_id,"count":3,"prefix":"HTTPA"})),
                )
                .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{first_batch}");
            let batch_id = first_batch["data"]["batch_id"].as_str().unwrap().to_owned();
            let (status, second_batch) = body(
                xboard_admin_gift_generate(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({"template_id":template_id,"count":1,"prefix":"HTTPB"})),
                )
                .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{second_batch}");

            let (other_status, other_template) = body(
                xboard_admin_gift_create(
                    State(state(&other)),
                    other_owner.clone(),
                    b(json!({"name":"Other tenant","type":1,"rewards":{"balance":200}})),
                )
                .await,
            )
            .await;
            assert_eq!(other_status, StatusCode::OK, "{other_template}");
            let other_template_id = other_template["data"]["id"].as_i64().unwrap();
            let (other_status, other_batch) = body(
                xboard_admin_gift_generate(
                    State(state(&other)),
                    other_owner.clone(),
                    b(json!({"template_id":other_template_id,"count":1,"prefix":"HTTPB"})),
                )
                .await,
            )
            .await;
            assert_eq!(other_status, StatusCode::OK, "{other_batch}");

            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/gift-card/codes";
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"page":1,"per_page":2,"batch_id":batch_id})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["pagination"]["current_page"], 1, "{response}");
            assert_eq!(response["pagination"]["per_page"], 2, "{response}");
            assert_eq!(response["pagination"]["total"], 3, "{response}");
            assert_eq!(response["data"].as_array().unwrap().len(), 2);
            for code in response["data"].as_array().unwrap() {
                assert!(code["code"].as_str().unwrap().starts_with("HTTPA"));
            }

            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"page":2,"per_page":2,"batch_id":batch_id})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["pagination"]["last_page"], 2, "{response}");
            assert_eq!(response["data"].as_array().unwrap().len(), 1);

            let (status, denied) = super::admin_plugin_tests::http_request(
                port,
                path,
                &viewer,
                Some(json!({"page":1,"per_page":10})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            drop(server);

            let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
                &schema,
                &other_tenant.to_string(),
            )
            .await;
            let (status, response) =
                super::admin_plugin_tests::http_get(port, path, &other_owner).await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["pagination"]["total"], 1, "{response}");
            assert!(
                response["data"][0]["code"]
                    .as_str()
                    .unwrap()
                    .starts_with("HTTPB")
            );
            drop(server);

            let owner_rows: i64 = db_query("SELECT count(*)::bigint FROM gift_card_codes")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            let other_rows: i64 = db_query("SELECT count(*)::bigint FROM gift_card_codes")
                .fetch_one(&other)
                .await
                .unwrap()
                .get(0);
            assert_eq!(owner_rows, 4);
            assert_eq!(other_rows, 1);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_create_template_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(
                &pool,
                admin,
                "gift-template-http-owner",
                json!(["giftcard.manage"]),
            )
            .await;
            let viewer_admin = seed_admin_named(&pool).await;
            let viewer = session(
                &pool,
                viewer_admin,
                "gift-template-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let other_admin = seed_admin(&other).await;
            let other_owner = session(
                &other,
                other_admin,
                "gift-template-http-other",
                json!(["giftcard.manage"]),
            )
            .await;

            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/gift-card/create-template";
            let payload = json!({
                "name": "Loopback template",
                "type": 1,
                "rewards": {"balance": 12345},
                "description": "authoritative persistence",
                "conditions": {"level": 2},
                "limits": {"per_user": 1},
                "special_config": {"source": "test"},
                "theme_color": "#123abc",
                "sort": 7
            });
            let (status, response) =
                super::admin_plugin_tests::http_request(port, path, &owner, Some(payload)).await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["data"]["name"], "Loopback template");
            assert_eq!(response["data"]["rewards"]["balance"], 12345);
            let template_id = response["data"]["id"].as_i64().unwrap();

            let row = db_query(
                "SELECT name,type,rewards,conditions,limits,special_config,theme_color,sort,admin_id
                 FROM gift_card_templates WHERE id=$1",
            )
            .bind(template_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(row.get::<String, _>("name"), "Loopback template");
            assert_eq!(row.get::<i16, _>("type"), 1);
            assert_eq!(row.get::<Value, _>("rewards")["balance"], 12345);
            assert_eq!(row.get::<Value, _>("conditions")["level"], 2);
            assert_eq!(row.get::<Value, _>("limits")["per_user"], 1);
            assert_eq!(row.get::<Value, _>("special_config")["source"], "test");
            assert_eq!(row.get::<String, _>("theme_color"), "#123abc");
            assert_eq!(row.get::<i32, _>("sort"), 7);
            assert_eq!(row.get::<i64, _>("admin_id"), admin);

            let (status, invalid) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"name":"","type":1,"rewards":{}})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{invalid}");

            let (status, denied) = super::admin_plugin_tests::http_request(
                port,
                path,
                &viewer,
                Some(json!({"name":"denied","type":1,"rewards":{}})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            drop(server);

            let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
                &schema,
                &other_tenant.to_string(),
            )
            .await;
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &other_owner,
                Some(json!({"name":"Other tenant template","type":1,"rewards":{"balance":9}})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            drop(server);

            let owner_rows: i64 = db_query("SELECT count(*)::bigint FROM gift_card_templates")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            let other_rows: i64 = db_query("SELECT count(*)::bigint FROM gift_card_templates")
                .fetch_one(&other)
                .await
                .unwrap()
                .get(0);
            assert_eq!(owner_rows, 1);
            assert_eq!(other_rows, 1);

            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_update_template_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
        let owner = session(
            &pool,
            seed_admin(&pool).await,
            "gift-update-template-http-owner",
            json!(["giftcard.manage"]),
        )
        .await;
        let viewer = session(
            &pool,
            seed_admin_named(&pool).await,
            "gift-update-template-http-viewer",
            json!(["plans.manage"]),
        )
        .await;
        let other_owner = session(
            &other,
            seed_admin(&other).await,
            "gift-update-template-http-other",
            json!(["giftcard.manage"]),
        )
        .await;

        let (status, created) = body(xboard_admin_gift_create(
            State(state(&pool)),
            owner.clone(),
            b(json!({
                "name": "Update before",
                "type": 1,
                "rewards": {"balance": 1},
                "description": "before",
                "conditions": {"level": 1},
                "limits": {"per_user": 1},
                "special_config": {"source": "before"},
                "theme_color": "#123456",
                "sort": 1
            })),
        )
        .await)
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let template_id = created["data"]["id"].as_i64().unwrap();
        let path = "/api/v2/plugintest/gift-card/update-template";
        let (port, server) = super::admin_plugin_tests::start_server(&schema).await;

        let (status, updated) = super::admin_plugin_tests::http_request(
            port,
            path,
            &owner,
            Some(json!({
                "id": template_id,
                "name": "Update after",
                "type": 2,
                "rewards": {"transfer_enable": 2048},
                "description": "after",
                "conditions": {"level": 3},
                "limits": {"per_user": 2},
                "special_config": {"source": "after"},
                "theme_color": "#abcdef",
                "sort": 9
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["data"]["name"], "Update after");
        assert_eq!(updated["data"]["type"], 2);
        assert_eq!(updated["data"]["rewards"]["transfer_enable"], 2048);
        assert_eq!(updated["data"]["theme_color"], "#abcdef");

        let row = db_query(
            "SELECT name,type,rewards,description,conditions,limits,special_config,theme_color,sort
             FROM gift_card_templates WHERE id=$1",
        )
        .bind(template_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.get::<String, _>("name"), "Update after");
        assert_eq!(row.get::<i16, _>("type"), 2);
        assert_eq!(row.get::<Value, _>("rewards")["transfer_enable"], 2048);
        assert_eq!(row.get::<String, _>("description"), "after");
        assert_eq!(row.get::<Value, _>("conditions")["level"], 3);
        assert_eq!(row.get::<Value, _>("limits")["per_user"], 2);
        assert_eq!(row.get::<Value, _>("special_config")["source"], "after");
        assert_eq!(row.get::<String, _>("theme_color"), "#abcdef");
        assert_eq!(row.get::<i32, _>("sort"), 9);

        let (status, invalid) = super::admin_plugin_tests::http_request(
            port,
            path,
            &owner,
            Some(json!({"id": template_id, "name": "", "theme_color": "bad"})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{invalid}");
        let (status, denied) = super::admin_plugin_tests::http_request(
            port,
            path,
            &viewer,
            Some(json!({"id": template_id, "name": "denied"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");

        let (status, other_created) = body(xboard_admin_gift_create(
            State(state(&other)),
            other_owner.clone(),
            b(json!({"name": "Other tenant", "type": 1, "rewards": {"balance": 9}})),
        )
        .await)
        .await;
        assert_eq!(status, StatusCode::OK, "{other_created}");
        let other_id = other_created["data"]["id"].as_i64().unwrap();
        let (status, cross_tenant) = super::admin_plugin_tests::http_request(
            port,
            path,
            &owner,
            Some(json!({"id": other_id, "name": "must not cross"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{cross_tenant}");

        db_query("INSERT INTO gift_card_codes(tenant_id,template_id,code) SELECT sevenboard_tenant_or_null(),$1,'UPDATE-GUARD' WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(template_id)
            .execute(&pool)
            .await
            .unwrap();
        let (status, with_codes) = super::admin_plugin_tests::http_request(
            port,
            path,
            &owner,
            Some(json!({"id": template_id, "name": "Updated with codes"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{with_codes}");
        let name: String = db_query("SELECT name FROM gift_card_templates WHERE id=$1")
            .bind(template_id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
        assert_eq!(name, "Updated with codes");
        drop(server);

        let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
            &schema,
            &other_tenant.to_string(),
        )
        .await;
        let (status, other_updated) = super::admin_plugin_tests::http_request(
            port,
            path,
            &other_owner,
            Some(json!({"id": other_id, "name": "Other updated"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{other_updated}");
        drop(server);

        let owner_rows: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_templates")
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
        let other_rows: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_templates")
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
        assert_eq!(owner_rows, 1);
        assert_eq!(other_rows, 1);
        drop_env(admin_pool, schema, vec![pool, other]).await;
        let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let schemas: i64 = db_query("SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'")
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get(0);
        assert_eq!(schemas, 0);
        cleanup.close().await;
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_delete_template_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
        let owner = session(&pool, seed_admin(&pool).await, "gift-delete-template-http-owner", json!(["giftcard.manage"])).await;
        let viewer = session(&pool, seed_admin_named(&pool).await, "gift-delete-template-http-viewer", json!(["plans.manage"])).await;
        let other_owner = session(&other, seed_admin(&other).await, "gift-delete-template-http-other", json!(["giftcard.manage"])).await;

        let (status, empty) = body(xboard_admin_gift_create(
            State(state(&pool)), owner.clone(), b(json!({"name":"Empty template","type":1,"rewards":{"balance":1}})),
        ).await).await;
        assert_eq!(status, StatusCode::OK, "{empty}");
        let empty_id = empty["data"]["id"].as_i64().unwrap();
        let (status, guarded) = body(xboard_admin_gift_create(
            State(state(&pool)), owner.clone(), b(json!({"name":"Guarded template","type":1,"rewards":{"balance":2}})),
        ).await).await;
        assert_eq!(status, StatusCode::OK, "{guarded}");
        let guarded_id = guarded["data"]["id"].as_i64().unwrap();
        db_query("INSERT INTO gift_card_codes(tenant_id,template_id,code) SELECT sevenboard_tenant_or_null(),$1,'TEMPLATE-GUARD' WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(guarded_id).execute(&pool).await.unwrap();

        let (status, other_template) = body(xboard_admin_gift_create(
            State(state(&other)), other_owner.clone(), b(json!({"name":"Other template","type":1,"rewards":{"balance":3}})),
        ).await).await;
        assert_eq!(status, StatusCode::OK, "{other_template}");
        let other_id = other_template["data"]["id"].as_i64().unwrap();

        let path = "/api/v2/plugintest/gift-card/delete-template";
        let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
        let (status, response) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"id":empty_id}))).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["data"], true, "{response}");
        let (status, denied) = super::admin_plugin_tests::http_request(port, path, &viewer, Some(json!({"id":guarded_id}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        let (status, protected) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"id":guarded_id}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{protected}");
        let (status, cross_tenant) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"id":other_id}))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{cross_tenant}");
        drop(server);

        let owner_remaining: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_templates").fetch_one(&pool).await.unwrap().get(0);
        let other_remaining: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_templates").fetch_one(&other).await.unwrap().get(0);
        assert_eq!(owner_remaining, 1);
        assert_eq!(other_remaining, 1);

        let (port, server) = super::admin_plugin_tests::start_server_for_tenant(&schema, &other_tenant.to_string()).await;
        let (status, response) = super::admin_plugin_tests::http_request(port, path, &other_owner, Some(json!({"id":other_id}))).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        drop(server);
        let other_remaining: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_templates").fetch_one(&other).await.unwrap().get(0);
        assert_eq!(other_remaining, 0);

        drop_env(admin_pool, schema, vec![pool, other]).await;
        let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap()).await.unwrap();
        let schemas: i64 = db_query("SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'").fetch_one(&cleanup).await.unwrap().get(0);
        assert_eq!(schemas, 0);
        cleanup.close().await;
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_delete_code_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
        let admin = seed_admin(&pool).await;
        let owner = session(&pool, admin, "gift-delete-http-owner", json!(["giftcard.manage"])).await;
        let viewer = session(&pool, seed_admin_named(&pool).await, "gift-delete-http-viewer", json!(["plans.manage"])).await;
        let other_owner = session(&other, seed_admin(&other).await, "gift-delete-http-other", json!(["giftcard.manage"])).await;

        let (status, template) = body(xboard_admin_gift_create(
            State(state(&pool)), owner.clone(), b(json!({"name":"Delete contract","type":1,"rewards":{"balance":1}})),
        ).await).await;
        assert_eq!(status, StatusCode::OK, "{template}");
        let template_id = template["data"]["id"].as_i64().unwrap();
        let (status, generated) = body(xboard_admin_gift_generate(
            State(state(&pool)), owner.clone(), b(json!({"template_id":template_id,"count":2,"prefix":"DEL"})),
        ).await).await;
        assert_eq!(status, StatusCode::OK, "{generated}");
        let batch = generated["data"]["batch_id"].as_str().unwrap().to_owned();
        let (_, listed) = body(xboard_admin_gift_codes_post(
            State(state(&pool)), owner.clone(), b(json!({"batch_id":batch})),
        ).await).await;
        let ids: Vec<i64> = listed["data"].as_array().unwrap().iter().map(|r| r["id"].as_i64().unwrap()).collect();
        assert_eq!(ids.len(), 2);

        let (status, other_template) = body(xboard_admin_gift_create(
            State(state(&other)), other_owner.clone(), b(json!({"name":"Other delete contract","type":1,"rewards":{"balance":2}})),
        ).await).await;
        assert_eq!(status, StatusCode::OK, "{other_template}");
        let (status, generated_other) = body(xboard_admin_gift_generate(
            State(state(&other)), other_owner.clone(), b(json!({"template_id":other_template["data"]["id"],"count":1,"prefix":"OTHER"})),
        ).await).await;
        assert_eq!(status, StatusCode::OK, "{generated_other}");
        let other_id: i64 = db_query("SELECT id FROM gift_card_codes ORDER BY id DESC LIMIT 1").fetch_one(&other).await.unwrap().get(0);

        let path = "/api/v2/plugintest/gift-card/delete-code";
        let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
        let (status, response) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"id":ids[0]}))).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["data"]["message"], "删除成功", "{response}");
        let (status, denied) = super::admin_plugin_tests::http_request(port, path, &viewer, Some(json!({"id":ids[1]}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        let (status, cross_tenant) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"id":other_id}))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{cross_tenant}");
        drop(server);
        let remaining: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_codes").fetch_one(&pool).await.unwrap().get(0);
        assert_eq!(remaining, 1);

        let used_user = seed_user(&pool, 0).await;
        let used_code: String = db_query("SELECT code FROM gift_card_codes WHERE id=$1")
            .bind(ids[1])
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
        redeem_gift_card(&pool, used_user, &used_code, None).await.unwrap();
        // Preserve the usage row while restoring active status to exercise the usage-record guard.
        db_query("UPDATE gift_card_codes SET status=0, usage_count=1 WHERE id=$1").bind(ids[1]).execute(&pool).await.unwrap();
        let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
        let (status, used) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"id":ids[1]}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{used}");
        drop(server);
        let used_remaining: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_codes WHERE id=$1").bind(ids[1]).fetch_one(&pool).await.unwrap().get(0);
        assert_eq!(used_remaining, 1);

        let (port, server) = super::admin_plugin_tests::start_server_for_tenant(&schema, &other_tenant.to_string()).await;
        let (status, response) = super::admin_plugin_tests::http_request(port, path, &other_owner, Some(json!({"id":other_id}))).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        drop(server);
        let other_remaining: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_codes").fetch_one(&other).await.unwrap().get(0);
        assert_eq!(other_remaining, 0);

        drop_env(admin_pool, schema, vec![pool, other]).await;
        let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap()).await.unwrap();
        let schemas: i64 = db_query("SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'")
            .fetch_one(&cleanup).await.unwrap().get(0);
        assert_eq!(schemas, 0);
        cleanup.close().await;
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_export_codes_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "gift-export-http-owner",
                json!(["giftcard.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                seed_admin_named(&pool).await,
                "gift-export-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "gift-export-http-other",
                json!(["giftcard.manage"]),
            )
            .await;
            let (_, template) = body(
                xboard_admin_gift_create(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({"name":"Export contract","type":1,"rewards":{"balance":1}})),
                )
                .await,
            )
            .await;
            let template_id = template["data"]["id"].as_i64().unwrap();
            let (_, generated) = body(
                xboard_admin_gift_generate(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({"template_id":template_id,"count":2,"prefix":"EXP"})),
                )
                .await,
            )
            .await;
            let batch = generated["data"]["batch_id"].as_str().unwrap().to_owned();
            let (_, other_template) = body(
                xboard_admin_gift_create(
                    State(state(&other)),
                    other_owner.clone(),
                    b(json!({"name":"Other export","type":1,"rewards":{"balance":2}})),
                )
                .await,
            )
            .await;
            let (_, other_generated) = body(
                xboard_admin_gift_generate(
                    State(state(&other)),
                    other_owner.clone(),
                    b(json!({"template_id":other_template["data"]["id"],"count":1,"prefix":"EXP"})),
                )
                .await,
            )
            .await;
            let other_batch = other_generated["data"]["batch_id"]
                .as_str()
                .unwrap()
                .to_owned();

            let path = format!("/api/v2/plugintest/gift-card/export-codes?batch_id={batch}");
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let (status, headers, text) =
                super::admin_plugin_tests::http_raw_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{text}");
            assert!(headers.contains("content-type: text/plain; charset=utf-8"));
            assert!(
                headers.contains("content-disposition: attachment; filename=\"gift_cards.txt\"")
            );
            let exported: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
            assert_eq!(exported.len(), 2);
            assert!(exported.iter().all(|code| code.starts_with("EXP")));
            assert!(!exported.iter().any(|code| code.contains(&batch)));
            assert!(!exported.iter().any(|code| code.contains("Export contract")));
            let (status, _, _) = super::admin_plugin_tests::http_raw_get(
                port,
                "/api/v2/plugintest/gift-card/export-codes",
                &owner,
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            let (status, _, _) = super::admin_plugin_tests::http_raw_get(
                port,
                &format!("/api/v2/plugintest/gift-card/export-codes?batch_id={other_batch}"),
                &owner,
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            let (status, _, _) =
                super::admin_plugin_tests::http_raw_get(port, &path, &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            drop(server);

            let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
                &schema,
                &other_tenant.to_string(),
            )
            .await;
            let (status, _, text) = super::admin_plugin_tests::http_raw_get(
                port,
                &format!("/api/v2/plugintest/gift-card/export-codes?batch_id={other_batch}"),
                &other_owner,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{text}");
            assert_eq!(text.lines().filter(|line| !line.is_empty()).count(), 1);
            drop(server);

            assert_eq!(
                db_query("SELECT count(*)::bigint FROM gift_card_codes")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                2
            );
            assert_eq!(
                db_query("SELECT count(*)::bigint FROM gift_card_codes")
                    .fetch_one(&other)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                1
            );
            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            assert_eq!(
                db_query(
                    "SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'"
                )
                .fetch_one(&cleanup)
                .await
                .unwrap()
                .get::<i64, _>(0),
                0
            );
            cleanup.close().await;
        })
        .await;
}
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_generate_codes_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let owner = session(&pool, seed_admin(&pool).await, "gift-generate-http-owner", json!(["giftcard.manage"])).await;
            let viewer = session(&pool, seed_admin_named(&pool).await, "gift-generate-http-viewer", json!(["plans.manage"])).await;
            let other_owner = session(&other, seed_admin(&other).await, "gift-generate-http-other", json!(["giftcard.manage"])).await;
            let (_, template) = body(xboard_admin_gift_create(State(state(&pool)), owner.clone(), b(json!({"name":"Generate contract","type":1,"rewards":{"balance":7}}))).await).await;
            let template_id = template["data"]["id"].as_i64().unwrap();
            let (_, other_template) = body(xboard_admin_gift_create(State(state(&other)), other_owner.clone(), b(json!({"name":"Other generate","type":1,"rewards":{"balance":8}}))).await).await;
            let other_template_id = other_template["data"]["id"].as_i64().unwrap();
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/gift-card/generate-codes";
            let (status, generated) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"template_id":template_id,"count":3,"prefix":"GEN","max_usage":2,"expires_hours":24}))).await;
            assert_eq!(status, StatusCode::OK, "{generated}");
            assert_eq!(generated["data"]["count"], 3);
            let batch = generated["data"]["batch_id"].as_str().unwrap().to_owned();
            assert!(batch.starts_with("batch_"));
            let (status, invalid) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"template_id":template_id,"count":0}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{invalid}");
            let (status, invalid) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"template_id":template_id,"count":1,"prefix":"bad!"}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{invalid}");
            let (status, denied) = super::admin_plugin_tests::http_request(port, path, &viewer, Some(json!({"template_id":template_id,"count":1}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            let (status, foreign) = super::admin_plugin_tests::http_request(port, path, &owner, Some(json!({"template_id":other_template_id,"count":1}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{foreign}");
            drop(server);
            let (port, server) = super::admin_plugin_tests::start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let (status, other_generated) = super::admin_plugin_tests::http_request(port, path, &other_owner, Some(json!({"template_id":other_template_id,"count":2,"prefix":"OTH"}))).await;
            assert_eq!(status, StatusCode::OK, "{other_generated}");
            drop(server);
            let owner_row = db_query("SELECT count(*)::bigint AS total, count(*) FILTER (WHERE batch_id=$1)::bigint AS batch_total FROM gift_card_codes").bind(&batch).fetch_one(&pool).await.unwrap();
            assert_eq!(owner_row.get::<i64, _>("total"), 3);
            assert_eq!(owner_row.get::<i64, _>("batch_total"), 3);
            let other_rows: i64 = db_query("SELECT count(*)::bigint FROM gift_card_codes").fetch_one(&other).await.unwrap().get(0);
            assert_eq!(other_rows, 2);
            let max_usage: i32 = db_query("SELECT max_usage FROM gift_card_codes WHERE batch_id=$1 ORDER BY id LIMIT 1").bind(&batch).fetch_one(&pool).await.unwrap().get(0);
            assert_eq!(max_usage, 2);
            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap()).await.unwrap();
            assert_eq!(db_query("SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'").fetch_one(&cleanup).await.unwrap().get::<i64, _>(0), 0);
            cleanup.close().await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_statistics_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "gift-statistics-http-owner",
                json!(["giftcard.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                seed_admin_named(&pool).await,
                "gift-statistics-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "gift-statistics-http-other",
                json!(["giftcard.manage"]),
            )
            .await;

            let (_, template) = body(
                xboard_admin_gift_create(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({"name":"Statistics contract","type":1,"rewards":{"balance":9}})),
                )
                .await,
            )
            .await;
            let template_id = template["data"]["id"].as_i64().unwrap();
            let (_, generated) = body(
                xboard_admin_gift_generate(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({"template_id":template_id,"count":2,"prefix":"STAT"})),
                )
                .await,
            )
            .await;
            let batch = generated["data"]["batch_id"].as_str().unwrap().to_owned();
            let code: String =
                db_query("SELECT code FROM gift_card_codes WHERE batch_id=$1 ORDER BY id LIMIT 1")
                    .bind(&batch)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get(0);
            let user = seed_user(&pool, 0).await;
            redeem_gift_card(&pool, user, &code, None).await.unwrap();

            let (_, other_template) = body(
                xboard_admin_gift_create(
                    State(state(&other)),
                    other_owner.clone(),
                    b(json!({"name":"Other statistics","type":1,"rewards":{"balance":10}})),
                )
                .await,
            )
            .await;
            let other_template_id = other_template["data"]["id"].as_i64().unwrap();
            let (_, other_generated) = body(
                xboard_admin_gift_generate(
                    State(state(&other)),
                    other_owner.clone(),
                    b(json!({"template_id":other_template_id,"count":1,"prefix":"OTHSTAT"})),
                )
                .await,
            )
            .await;
            let _other_batch = other_generated["data"]["batch_id"].as_str().unwrap();

            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/gift-card/statistics";
            let (status, response) =
                super::admin_plugin_tests::http_request(port, path, &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["data"]["total_stats"]["templates_count"], 1);
            assert_eq!(response["data"]["total_stats"]["active_templates_count"], 1);
            assert_eq!(response["data"]["total_stats"]["codes_count"], 2);
            assert_eq!(response["data"]["total_stats"]["used_codes_count"], 1);
            assert_eq!(response["data"]["total_stats"]["usages_count"], 1);
            assert_eq!(
                response["data"]["daily_usages"].as_array().unwrap().len(),
                1
            );
            assert_eq!(response["data"]["daily_usages"][0]["count"], 1);
            assert_eq!(
                response["data"]["type_stats"][0]["template_name"],
                "Statistics contract"
            );
            assert_eq!(response["data"]["type_stats"][0]["count"], 1);

            let (status, invalid) = super::admin_plugin_tests::http_request(
                port,
                "/api/v2/plugintest/gift-card/statistics?start_date=2026-02-30",
                &owner,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
            let (status, denied) =
                super::admin_plugin_tests::http_request(port, path, &viewer, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            drop(server);

            let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
                &schema,
                &other_tenant.to_string(),
            )
            .await;
            let (status, other_response) =
                super::admin_plugin_tests::http_request(port, path, &other_owner, None).await;
            assert_eq!(status, StatusCode::OK, "{other_response}");
            assert_eq!(other_response["data"]["total_stats"]["templates_count"], 1);
            assert_eq!(other_response["data"]["total_stats"]["codes_count"], 1);
            assert_eq!(other_response["data"]["total_stats"]["usages_count"], 0);
            drop(server);

            assert_eq!(
                db_query("SELECT count(*)::bigint FROM gift_card_usages")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                1
            );
            assert_eq!(
                db_query("SELECT count(*)::bigint FROM gift_card_usages")
                    .fetch_one(&other)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                0
            );
            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            assert_eq!(
                db_query(
                    "SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'"
                )
                .fetch_one(&cleanup)
                .await
                .unwrap()
                .get::<i64, _>(0),
                0
            );
            cleanup.close().await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_toggle_code_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
        let owner = session(
            &pool,
            seed_admin(&pool).await,
            "gift-toggle-http-owner",
            json!(["giftcard.manage"]),
        )
        .await;
        let viewer = session(
            &pool,
            seed_admin_named(&pool).await,
            "gift-toggle-http-viewer",
            json!(["plans.manage"]),
        )
        .await;
        let other_owner = session(
            &other,
            seed_admin(&other).await,
            "gift-toggle-http-other",
            json!(["giftcard.manage"]),
        )
        .await;

        let (status, template) = body(
            xboard_admin_gift_create(
                State(state(&pool)),
                owner.clone(),
                b(json!({"name":"Toggle template","type":1,"rewards":{"balance":10}})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{template}");
        let template_id = template["data"]["id"].as_i64().unwrap();
        let (status, generated) = body(
            xboard_admin_gift_generate(
                State(state(&pool)),
                owner.clone(),
                b(json!({"template_id":template_id,"count":1,"prefix":"TOGGLE"})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{generated}");
        let batch = generated["data"]["batch_id"].as_str().unwrap().to_owned();
        let code_id: i64 = db_query(
            "SELECT id FROM gift_card_codes WHERE batch_id=$1 AND tenant_id=sevenboard_tenant_or_null()",
        )
        .bind(&batch)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);

        let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
        let path = "/api/v2/plugintest/gift-card/toggle-code";
        let (status, disabled) = super::admin_plugin_tests::http_request(
            port,
            path,
            &owner,
            Some(json!({"id":code_id,"action":"disable"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{disabled}");
        assert_eq!(disabled["data"]["message"], "已禁用");
        let status_in_db: i16 = db_query("SELECT status FROM gift_card_codes WHERE id=$1")
            .bind(code_id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
        assert_eq!(status_in_db, 3);

        let (status, enabled) = super::admin_plugin_tests::http_request(
            port,
            path,
            &owner,
            Some(json!({"id":code_id,"action":"enable"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{enabled}");
        assert_eq!(enabled["data"]["message"], "已启用");
        let status_in_db: i16 = db_query("SELECT status FROM gift_card_codes WHERE id=$1")
            .bind(code_id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
        assert_eq!(status_in_db, 0);

        let (status, invalid) = super::admin_plugin_tests::http_request(
            port,
            path,
            &owner,
            Some(json!({"id":code_id,"action":"invalid"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");

        let (status, denied) = super::admin_plugin_tests::http_request(
            port,
            path,
            &viewer,
            Some(json!({"id":code_id,"action":"disable"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        drop(server);

        let (other_port, other_server) = super::admin_plugin_tests::start_server_for_tenant(
            &schema,
            &other_tenant.to_string(),
        )
        .await;
        let (status, cross_tenant) = super::admin_plugin_tests::http_request(
            other_port,
            path,
            &other_owner,
            Some(json!({"id":code_id,"action":"disable"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{cross_tenant}");
        drop(other_server);

        let status_in_db: i16 = db_query("SELECT status FROM gift_card_codes WHERE id=$1")
            .bind(code_id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
        assert_eq!(status_in_db, 0);
        let other_codes: i64 = db_query("SELECT count(*)::bigint FROM gift_card_codes")
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
        assert_eq!(other_codes, 0);

        drop_env(admin_pool, schema, vec![pool, other]).await;
        let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        assert_eq!(
            db_query("SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'")
                .fetch_one(&cleanup)
                .await
                .unwrap()
                .get::<i64, _>(0),
            0
        );
        cleanup.close().await;
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_templates_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
        let owner = session(
            &pool,
            seed_admin(&pool).await,
            "gift-templates-http-owner",
            json!(["giftcard.manage"]),
        )
        .await;
        let viewer = session(
            &pool,
            seed_admin_named(&pool).await,
            "gift-templates-http-viewer",
            json!(["plans.manage"]),
        )
        .await;
        let other_owner = session(
            &other,
            seed_admin(&other).await,
            "gift-templates-http-other",
            json!(["giftcard.manage"]),
        )
        .await;

        for (name, sort) in [("First template", 1), ("Second template", 2), ("Third template", 3)] {
            let (status, created) = body(xboard_admin_gift_create(
                State(state(&pool)),
                owner.clone(),
                b(json!({"name":name,"type":1,"rewards":{"balance":sort},"sort":sort})),
            ).await).await;
            assert_eq!(status, StatusCode::OK, "{created}");
        }
        let (status, other_created) = body(xboard_admin_gift_create(
            State(state(&other)),
            other_owner.clone(),
            b(json!({"name":"Other tenant template","type":2,"rewards":{"balance":99},"sort":1})),
        ).await).await;
        assert_eq!(status, StatusCode::OK, "{other_created}");

        let path = "/api/v2/plugintest/gift-card/templates?page=1&per_page=2";
        let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
        let (status, first) = super::admin_plugin_tests::http_get(port, path, &owner).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(first["pagination"]["current_page"], 1, "{first}");
        assert_eq!(first["pagination"]["per_page"], 2, "{first}");
        assert_eq!(first["pagination"]["total"], 3, "{first}");
        assert_eq!(first["pagination"]["last_page"], 2, "{first}");
        assert_eq!(first["data"].as_array().unwrap().len(), 2, "{first}");
        assert_eq!(first["data"][0]["name"], "First template", "{first}");
        assert_eq!(first["data"][0]["codes_count"], 0, "{first}");

        let (status, second) = super::admin_plugin_tests::http_request(
            port,
            "/api/v2/plugintest/gift-card/templates",
            &owner,
            Some(json!({"page":2,"per_page":2})),
        ).await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_eq!(second["pagination"]["current_page"], 2, "{second}");
        assert_eq!(second["data"].as_array().unwrap().len(), 1, "{second}");
        assert_eq!(second["data"][0]["name"], "Third template", "{second}");

        let (status, denied) = super::admin_plugin_tests::http_get(
            port,
            "/api/v2/plugintest/gift-card/templates",
            &viewer,
        ).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        drop(server);

        let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
            &schema,
            &other_tenant.to_string(),
        ).await;
        let (status, other_list) = super::admin_plugin_tests::http_get(
            port,
            "/api/v2/plugintest/gift-card/templates?page=1&per_page=10",
            &other_owner,
        ).await;
        assert_eq!(status, StatusCode::OK, "{other_list}");
        assert_eq!(other_list["pagination"]["total"], 1, "{other_list}");
        assert_eq!(other_list["data"][0]["name"], "Other tenant template", "{other_list}");
        drop(server);

        let owner_rows: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_templates")
            .fetch_one(&pool).await.unwrap().get(0);
        let other_rows: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_templates")
            .fetch_one(&other).await.unwrap().get(0);
        assert_eq!(owner_rows, 3);
        assert_eq!(other_rows, 1);

        drop_env(admin_pool, schema, vec![pool, other]).await;
        let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap()).await.unwrap();
        let schemas: i64 = db_query("SELECT count(*)::bigint AS count FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'")
            .fetch_one(&cleanup).await.unwrap().get(0);
        assert_eq!(schemas, 0);
        cleanup.close().await;
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_types_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
        let owner = session(
            &pool,
            seed_admin(&pool).await,
            "gift-types-http-owner",
            json!(["giftcard.manage"]),
        )
        .await;
        let viewer = session(
            &pool,
            seed_admin_named(&pool).await,
            "gift-types-http-viewer",
            json!(["plans.manage"]),
        )
        .await;
        let other_owner = session(
            &other,
            seed_admin(&other).await,
            "gift-types-http-other",
            json!(["giftcard.manage"]),
        )
        .await;

        let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
        let (status, response) = super::admin_plugin_tests::http_get(
            port,
            "/api/v2/plugintest/gift-card/types",
            &owner,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["data"]["1"], "balance", "{response}");
        assert_eq!(response["data"]["2"], "traffic", "{response}");
        assert_eq!(response["data"]["3"], "plan", "{response}");
        assert_eq!(response["data"]["4"], "device", "{response}");
        assert_eq!(response["data"]["5"], "mixed", "{response}");
        assert_eq!(response["data"]["99"], "mystery", "{response}");

        let (status, denied) = super::admin_plugin_tests::http_get(
            port,
            "/api/v2/plugintest/gift-card/types",
            &viewer,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        drop(server);

        let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
            &schema,
            &other_tenant.to_string(),
        )
        .await;
        let (status, other_response) = super::admin_plugin_tests::http_get(
            port,
            "/api/v2/plugintest/gift-card/types",
            &other_owner,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{other_response}");
        assert_eq!(other_response, response, "type catalog must be tenant-safe");
        drop(server);

        let owner_rows: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_templates")
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
        let other_rows: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_templates")
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
        assert_eq!(owner_rows, 0);
        assert_eq!(other_rows, 0);

        drop_env(admin_pool, schema, vec![pool, other]).await;
        let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let schemas: i64 = db_query(
            "SELECT count(*)::bigint AS count FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
        )
        .fetch_one(&cleanup)
        .await
        .unwrap()
        .get(0);
        assert_eq!(schemas, 0);
        cleanup.close().await;
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_update_code_real_loopback_http_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
        let owner = session(
            &pool,
            seed_admin(&pool).await,
            "gift-update-code-http-owner",
            json!(["giftcard.manage"]),
        )
        .await;
        let viewer = session(
            &pool,
            seed_admin_named(&pool).await,
            "gift-update-code-http-viewer",
            json!(["plans.manage"]),
        )
        .await;
        let other_owner = session(
            &other,
            seed_admin(&other).await,
            "gift-update-code-http-other",
            json!(["giftcard.manage"]),
        )
        .await;

        let (status, template) = body(
            xboard_admin_gift_create(
                State(state(&pool)),
                owner.clone(),
                b(json!({"name":"Update code template","type":1,"rewards":{"balance":10}})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{template}");
        let template_id = template["data"]["id"].as_i64().unwrap();
        let (status, generated) = body(
            xboard_admin_gift_generate(
                State(state(&pool)),
                owner.clone(),
                b(json!({"template_id":template_id,"count":1,"prefix":"UPDATE"})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{generated}");
        let batch = generated["data"]["batch_id"].as_str().unwrap().to_owned();
        let code_id: i64 = db_query(
            "SELECT id FROM gift_card_codes WHERE batch_id=$1 AND tenant_id=sevenboard_tenant_or_null()",
        )
        .bind(&batch)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);

        let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
        let path = "/api/v2/plugintest/gift-card/update-code";
        let (status, updated) = super::admin_plugin_tests::http_request(
            port,
            path,
            &owner,
            Some(json!({"id":code_id,"status":3,"max_usage":2})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["data"]["status"], 3, "{updated}");
        assert_eq!(updated["data"]["max_usage"], 2, "{updated}");
        let row = db_query(
            "SELECT status,max_usage FROM gift_card_codes WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()",
        )
        .bind(code_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.get::<i16, _>(0), 3);
        assert_eq!(row.get::<i32, _>(1), 2);

        let (status, invalid) = super::admin_plugin_tests::http_request(
            port,
            path,
            &owner,
            Some(json!({"id":code_id,"max_usage":0})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
        let status_after_invalid: i16 = db_query("SELECT status FROM gift_card_codes WHERE id=$1")
            .bind(code_id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
        assert_eq!(status_after_invalid, 3);

        let (status, denied) = super::admin_plugin_tests::http_request(
            port,
            path,
            &viewer,
            Some(json!({"id":code_id,"status":0})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        drop(server);

        let (other_port, other_server) = super::admin_plugin_tests::start_server_for_tenant(
            &schema,
            &other_tenant.to_string(),
        )
        .await;
        let (status, cross_tenant) = super::admin_plugin_tests::http_request(
            other_port,
            path,
            &other_owner,
            Some(json!({"id":code_id,"status":0})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{cross_tenant}");
        drop(other_server);

        let status_after_cross_tenant: i16 = db_query("SELECT status FROM gift_card_codes WHERE id=$1")
            .bind(code_id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
        assert_eq!(status_after_cross_tenant, 3);
        let other_rows: i64 = db_query("SELECT count(*)::bigint AS count FROM gift_card_codes")
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
        assert_eq!(other_rows, 0);

        drop_env(admin_pool, schema, vec![pool, other]).await;
        let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let schemas: i64 = db_query(
            "SELECT count(*)::bigint AS count FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
        )
        .fetch_one(&cleanup)
        .await
        .unwrap()
        .get(0);
        assert_eq!(schemas, 0);
        cleanup.close().await;
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_giftcard_usages_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "gift-usages-http-owner",
                json!(["giftcard.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                seed_admin_named(&pool).await,
                "gift-usages-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "gift-usages-http-other",
                json!(["giftcard.manage"]),
            )
            .await;

            let (_, template) = body(
                xboard_admin_gift_create(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({"name":"Usages contract","type":1,"rewards":{"balance":9}})),
                )
                .await,
            )
            .await;
            let template_id = template["data"]["id"].as_i64().unwrap();
            let (_, generated) = body(
                xboard_admin_gift_generate(
                    State(state(&pool)),
                    owner.clone(),
                    b(json!({"template_id":template_id,"count":2,"prefix":"USE"})),
                )
                .await,
            )
            .await;
            let batch = generated["data"]["batch_id"].as_str().unwrap().to_owned();
            let code: String =
                db_query("SELECT code FROM gift_card_codes WHERE batch_id=$1 ORDER BY id LIMIT 1")
                    .bind(&batch)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get(0);
            let user = seed_user(&pool, 0).await;
            let user_row = db_query("SELECT compat_user_id,email FROM users WHERE id=$1")
                .bind(user)
                .fetch_one(&pool)
                .await
                .unwrap();
            let user_compat_id: i64 = user_row.get(0);
            let user_email: String = user_row.get(1);
            redeem_gift_card(&pool, user, &code, None).await.unwrap();

            let (_, other_template) = body(
                xboard_admin_gift_create(
                    State(state(&other)),
                    other_owner.clone(),
                    b(json!({"name":"Other tenant usage","type":1,"rewards":{"balance":10}})),
                )
                .await,
            )
            .await;
            let other_template_id = other_template["data"]["id"].as_i64().unwrap();
            let (_, other_generated) = body(
                xboard_admin_gift_generate(
                    State(state(&other)),
                    other_owner.clone(),
                    b(json!({"template_id":other_template_id,"count":1,"prefix":"OTHUSE"})),
                )
                .await,
            )
            .await;
            let other_batch = other_generated["data"]["batch_id"].as_str().unwrap();
            let other_code: String =
                db_query("SELECT code FROM gift_card_codes WHERE batch_id=$1 LIMIT 1")
                    .bind(other_batch)
                    .fetch_one(&other)
                    .await
                    .unwrap()
                    .get(0);
            let other_user = seed_user(&other, 0).await;
            redeem_gift_card(&other, other_user, &other_code, None)
                .await
                .unwrap();

            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/gift-card/usages";
            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                path,
                &owner,
                Some(json!({"page":1,"per_page":10,"template_id":template_id})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["pagination"]["total"], 1, "{response}");
            assert_eq!(response["pagination"]["current_page"], 1);
            assert_eq!(response["pagination"]["per_page"], 10);
            assert_eq!(response["data"].as_array().unwrap().len(), 1);
            assert_eq!(response["data"][0]["template_name"], "Usages contract");
            assert_eq!(response["data"][0]["user_email"], user_email);
            assert!(
                response["data"][0]["code"]
                    .as_str()
                    .unwrap()
                    .starts_with("USE")
            );

            let (status, filtered) = super::admin_plugin_tests::http_get(
                port,
                &format!("{path}?user_id={user_compat_id}&per_page=1"),
                &owner,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{filtered}");
            assert_eq!(filtered["pagination"]["total"], 1);
            assert_eq!(filtered["data"].as_array().unwrap().len(), 1);

            let (status, denied) =
                super::admin_plugin_tests::http_request(port, path, &viewer, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            drop(server);

            let (port, server) = super::admin_plugin_tests::start_server_for_tenant(
                &schema,
                &other_tenant.to_string(),
            )
            .await;
            let (status, other_response) =
                super::admin_plugin_tests::http_get(port, path, &other_owner).await;
            assert_eq!(status, StatusCode::OK, "{other_response}");
            assert_eq!(other_response["pagination"]["total"], 1);
            assert_eq!(
                other_response["data"][0]["template_name"],
                "Other tenant usage"
            );
            drop(server);

            assert_eq!(
                db_query("SELECT count(*)::bigint FROM gift_card_usages")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                1
            );
            assert_eq!(
                db_query("SELECT count(*)::bigint FROM gift_card_usages")
                    .fetch_one(&other)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                1
            );
            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            assert_eq!(
                db_query(
                    "SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
                )
                .fetch_one(&cleanup)
                .await
                .unwrap()
                .get::<i64, _>(0),
                0
            );
            cleanup.close().await;
        })
        .await;
}
