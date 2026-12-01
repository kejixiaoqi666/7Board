//! Admin order API (`/api/v2/{admin}/order/*`) against a disposable PostgreSQL.
//!
//! Proves the business outcome, not just 200: listing with filters, detail,
//! manual settlement granting the subscription through the commerce service,
//! cancel guards, permission and tenant isolation.
use super::commerce::{CreateOrder, create_order};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;
use axum::body::{Bytes, to_bytes};
use sha2::{Digest, Sha256};

pub(super) fn state(pool: &PgPool) -> AppState {
    AppState {
        pool: Some(pool.clone()),
        build_id: Arc::from("test"),
        db_error: None,
        migration_applied: true,
    }
}

pub(super) async fn session(pool: &PgPool, admin: i64, token: &str, roles: Value) -> HeaderMap {
    db_query("UPDATE admin_users SET roles=$2 WHERE id=$1")
        .bind(admin)
        .bind(roles)
        .execute(pool)
        .await
        .unwrap();
    db_query(
        "INSERT INTO admin_sessions(id,admin_user_id,token_hash,expires_at) \
         VALUES($1,$2,$3,now()+interval '1 hour')",
    )
    .bind(Uuid::new_v4())
    .bind(admin)
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .execute(pool)
    .await
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    headers.insert("content-type", "application/json".parse().unwrap());
    headers
}

pub(super) async fn body(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn fetch(pool: &PgPool, headers: &HeaderMap, query: Value) -> (StatusCode, Value) {
    body(
        xboard_admin_order_fetch_post(
            State(state(pool)),
            headers.clone(),
            Bytes::from(query.to_string()),
        )
        .await,
    )
    .await
}

async fn act(pool: &PgPool, headers: &HeaderMap, paid: bool, trade: &str) -> (StatusCode, Value) {
    let b = Bytes::from(json!({ "trade_no": trade }).to_string());
    body(if paid {
        xboard_admin_order_paid(State(state(pool)), headers.clone(), b).await
    } else {
        xboard_admin_order_cancel(State(state(pool)), headers.clone(), b).await
    })
    .await
}

pub(super) async fn order(pool: &PgPool, user: Uuid, plan: Uuid, key: &str) -> String {
    create_order(
        pool,
        CreateOrder {
            user_id: user,
            plan_id: plan,
            period: "monthly".into(),
            coupon_code: None,
            idempotency_key: key.into(),
        },
    )
    .await
    .unwrap()["trade_no"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_orders_list_filter_settle_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "orders-owner", json!(["owner"])).await;
    let plan = seed_plan(&pool, "admin-orders", 5_000, &[("monthly", 1200)]).await;
    let alice = seed_user(&pool, 0).await;
    let bob = seed_user(&pool, 0).await;
    let to_pay = order(&pool, alice, plan, "admin-orders-a").await;
    let to_cancel = order(&pool, bob, plan, "admin-orders-b").await;

    // List: newest first, owner email attached, XBoard status codes.
    let (status, list) = fetch(&pool, &owner, json!({"current": 1, "pageSize": 10})).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["total"], 2);
    let rows = list["data"].as_array().unwrap();
    assert!(
        rows.iter()
            .all(|r| r["status"] == 0 && r["total_amount"] == 1200)
    );
    assert!(
        rows.iter()
            .any(|r| r["user"]["email"] == format!("{alice}@example.invalid"))
    );

    // Filter by email and by trade number fragment.
    let (_, by_email) = fetch(
        &pool,
        &owner,
        json!({"filter": [{"id": "email", "value": alice.to_string()}]}),
    )
    .await;
    assert_eq!(by_email["total"], 1);
    assert_eq!(by_email["data"][0]["trade_no"], to_pay.as_str());
    let (_, by_trade) = fetch(&pool, &owner, json!({"trade_no": &to_cancel[3..12]})).await;
    assert_eq!(by_trade["total"], 1);
    let (status, _) = fetch(
        &pool,
        &owner,
        json!({"filter": [{"id": "password_hash", "value": "x"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Manual settlement grants the plan via the shared commerce service.
    let (status, paid) = act(&pool, &owner, true, &to_pay).await;
    assert_eq!(status, StatusCode::OK, "{paid}");
    let row = db_query("SELECT current_plan_id, traffic_limit_bytes FROM users WHERE id=$1")
        .bind(alice)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<Option<Uuid>, _>(0), Some(plan));
    assert_eq!(row.get::<i64, _>(1), 5_000);
    // Upstream `paid` rejects any order whose status is no longer pending, so a retry is a
    // 400「只能对待支付的订单进行操作」; the guard still grants nothing twice.
    let (status, again) = act(&pool, &owner, true, &to_pay).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{again}");
    assert_eq!(again["message"], "只能对待支付的订单进行操作", "{again}");
    let limit: i64 = db_query("SELECT traffic_limit_bytes FROM users WHERE id=$1")
        .bind(alice)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(limit, 5_000);
    assert_eq!(
        db_query("SELECT count(*)::bigint FROM subscriptions WHERE user_id=$1")
            .bind(alice)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get::<i64, _>(0),
        1
    );

    // Cancel; then a paid filter returns only the settled order.
    let (status, refused) = act(&pool, &owner, false, &to_pay).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["message"], "只能对待支付的订单进行操作");
    let (status, _) = act(&pool, &owner, false, &to_cancel).await;
    assert_eq!(status, StatusCode::OK);
    let (_, settled) = fetch(&pool, &owner, json!({"status": "3"})).await;
    assert_eq!(settled["total"], 1);
    assert_eq!(settled["data"][0]["trade_no"], to_pay.as_str());
    let (_, cancelled) = fetch(&pool, &owner, json!({"status": "2"})).await;
    assert_eq!(cancelled["total"], 1);

    // Detail by trade number.
    let (status, detail) = body(
        xboard_admin_order_detail_post(
            State(state(&pool)),
            owner.clone(),
            Bytes::from(json!({"trade_no": to_pay}).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["data"]["status"], 3);
    assert_eq!(detail["data"]["plan"]["name"], "admin-orders");

    // An admin without orders.manage is refused; another tenant sees nothing.
    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "orders-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (status, _) = fetch(&pool, &viewer, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = fetch(&other, &owner, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}

async fn update_order(pool: &PgPool, headers: &HeaderMap, value: Value) -> (StatusCode, Value) {
    body(
        xboard_admin_order_update(
            State(state(pool)),
            headers.clone(),
            Bytes::from(value.to_string()),
        )
        .await,
    )
    .await
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_order_update_commission_preserves_financial_state() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let outcome = {
        use futures_util::FutureExt;
        std::panic::AssertUnwindSafe(async {
            let admin = seed_admin(&pool).await;
            let owner = session(&pool, admin, "commission-owner", json!(["owner"])).await;
            let plan = seed_plan(&pool, "commission-update", 5000, &[("monthly",1200)]).await;
            let user = seed_user(&pool, 0).await;
            let trade = order(&pool, user, plan, "commission-update").await;
            let snapshot = db_query("SELECT to_jsonb(o)-'commission_status'-'updated_at' AS snapshot FROM orders o WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1")
                .bind(&trade).fetch_one(&pool).await.unwrap().get::<Value,_>("snapshot");
            let (status, response) = update_order(&pool, &owner, json!({"trade_no":trade,"commission_status":1,"status":3})).await;
            assert_eq!(status,StatusCode::OK,"{response}");
            assert_eq!(response["data"],true);
            let row = db_query("SELECT commission_status,to_jsonb(o)-'commission_status'-'updated_at' AS snapshot FROM orders o WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1")
                .bind(&trade).fetch_one(&pool).await.unwrap();
            assert_eq!(row.get::<i16,_>("commission_status"),1);
            assert_eq!(row.get::<Value,_>("snapshot"),snapshot,"status and all monetary/entitlement fields must remain unchanged");
            assert_eq!(update_order(&pool,&owner,json!({"trade_no":trade,"commission_status":1})).await.0,StatusCode::OK);
            let audit_count:i64 = db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND action='order.commission.update'")
                .fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(audit_count,1,"no-op must not write a second change audit");
            // 上游 `Admin/OrderUpdate` 的 `in:0,1,3` 按 PHP `(string)` 比较，所以 `true` 是 "1"
            // 而不是非法值（`false`/`null` 才是空串）；与当前值相同即无变更、仍返回 200。
            for value in [json!(2),json!("abc"),json!(false)] {
                assert_eq!(update_order(&pool,&owner,json!({"trade_no":trade,"commission_status":value})).await.0,StatusCode::UNPROCESSABLE_ENTITY);
            }
            assert_eq!(update_order(&pool,&owner,json!({"trade_no":trade,"commission_status":true})).await.0,StatusCode::OK);
            assert_eq!(update_order(&pool,&owner,json!({"trade_no":trade,"commission_status":"01"})).await.0,StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(update_order(&pool,&owner,json!({"trade_no":trade,"status":4})).await.0,StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(update_order(&pool,&owner,json!({"trade_no":"missing-order","commission_status":1})).await.0,StatusCode::BAD_REQUEST);
            let foreign_plan=seed_plan(&other,"foreign-commission",5000,&[("monthly",1200)]).await;
            let foreign_user=seed_user(&other,0).await;
            let foreign_trade=order(&other,foreign_user,foreign_plan,"foreign-commission").await;
            assert_eq!(update_order(&pool,&owner,json!({"trade_no":foreign_trade,"commission_status":1})).await.0,StatusCode::BAD_REQUEST);
            let viewer=session(&pool,seed_admin_named(&pool).await,"commission-viewer",json!(["plans.manage"])).await;
            assert_eq!(update_order(&pool,&viewer,json!({"trade_no":trade,"commission_status":0})).await.0,StatusCode::FORBIDDEN);
            db_query("UPDATE orders SET commission_status=2 WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1")
                .bind(&trade).execute(&pool).await.unwrap();
            assert_eq!(update_order(&pool,&owner,json!({"trade_no":trade,"commission_status":1})).await.0,StatusCode::CONFLICT,"paid-out commissions must not reopen");
            db_query("UPDATE orders SET status='refunded',commission_status=3 WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1")
                .bind(&trade).execute(&pool).await.unwrap();
            assert_eq!(update_order(&pool,&owner,json!({"trade_no":trade,"commission_status":0})).await.0,StatusCode::CONFLICT,"refund-void commissions must remain void");
        }).catch_unwind().await
    };
    drop_env(admin_pool, schema, vec![pool, other]).await;
    assert!(
        outcome.is_ok(),
        "commission contract failed after fixture cleanup"
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_order_update_real_http_router() {
    tokio::task::LocalSet::new().run_until(async {
        use futures_util::FutureExt;
        let (admin_pool,schema,pool,other,_) = domain_env().await;
        let outcome = std::panic::AssertUnwindSafe(async {
            let admin=seed_admin(&pool).await;
            let owner=session(&pool,admin,"http-order-update",json!(["owner"])).await;
            let plan=seed_plan(&pool,"http-order-update",5000,&[("monthly",1200)]).await;
            let user=seed_user(&pool,0).await;
            let trade=order(&pool,user,plan,"http-order-update").await;
            let (port,_server)=super::admin_plugin_tests::start_server(&schema).await;
            let endpoint="/api/v2/plugintest/order/update";
            let (status,result)=super::admin_plugin_tests::http_request(port,endpoint,&owner,
                Some(json!({"trade_no":trade,"commission_status":1}))).await;
            assert_eq!(status,StatusCode::OK,"{result}");
            assert_eq!(result["data"],true);
            let row=db_query("SELECT commission_status,status FROM orders WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1")
                .bind(&trade).fetch_one(&pool).await.unwrap();
            assert_eq!(row.get::<i16,_>("commission_status"),1);
            assert_eq!(row.get::<String,_>("status"),"pending");
            assert_eq!(super::admin_plugin_tests::http_request(port,endpoint,&owner,
                Some(json!({"trade_no":"http-missing","commission_status":1}))).await.0,StatusCode::BAD_REQUEST);
            assert_eq!(super::admin_plugin_tests::http_request(port,endpoint,&owner,
                Some(json!({"trade_no":trade,"commission_status":2}))).await.0,StatusCode::UNPROCESSABLE_ENTITY);
        }).catch_unwind().await;
        drop_env(admin_pool,schema,vec![pool,other]).await;
        assert!(outcome.is_ok(),"HTTP order contract failed after fixture cleanup");
    }).await;
}

pub(super) async fn seed_admin_named(pool: &PgPool) -> i64 {
    db_query(
        "INSERT INTO admin_users(email,email_normalized,password_hash) \
         VALUES('viewer@example.invalid','viewer@example.invalid','x') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap()
    .get::<i64, _>("id")
}

#[test]
fn c3_order_filter_sort_are_strict_and_minor_parser_never_uses_float() {
    use super::xboard_admin_orders::{
        admin_order_filter, admin_order_sort, integer_text, parse_order_body,
    };
    for value in [
        json!({"filter":[{"id":"status","value":[0,3]}]}),
        json!({"filter":[{"id":"period","value":["month_price","year_price"]}]}),
        json!({"filter":[{"id":"commission_status","value":[0,1,3]}]}),
        json!({"filter":[{"id":"commission_balance","value":"gt:0"}]}),
        json!({"filter":[{"id":"trade_no","value":"eq:abc"}]}),
        json!({"filter":[{"id":"email","value":"like:user"}]}),
    ] {
        assert!(admin_order_filter(value.as_object().unwrap()).is_ok());
    }
    for value in [
        json!({"filter":null}),
        json!({"filter":{}}),
        json!({"filter":[{"id":"unknown","value":""}]}),
        json!({"filter":[{"id":"email","value":"unsupported:x"}]}),
        json!({"filter":[{"id":"type","value":[1,false]}]}),
        json!({"filter":[{"id":"status","value":5}]}),
        json!({"filter":[{"id":"commission_status","value":4}]}),
        json!({"filter":[{"id":"plan_id","value":null}]}),
        json!({"filter":[{"id":"email","value":"x","operator":"eq"}]}),
        json!({"is_commission":"invalid"}),
    ] {
        assert!(
            admin_order_filter(value.as_object().unwrap()).is_err(),
            "{value}"
        );
    }
    assert!(
        admin_order_sort(
            json!({"sort":[{"id":"total_amount","desc":false},
        {"id":"created_at","desc":true}]})
            .as_object()
            .unwrap()
        )
        .unwrap()
        .starts_with("o.amount_minor ASC, o.created_at DESC")
    );
    for value in [
        json!({"sort":"created_at"}),
        json!({"sort":null}),
        json!({"sort":[{"id":"created_at","desc":"false"}]}),
        json!({"sort":[{"id":"password_hash","desc":false}]}),
        json!({"sort":[{"id":"created_at","desc":false},{"id":"created_at","desc":true}]}),
    ] {
        assert!(admin_order_sort(value.as_object().unwrap()).is_err());
    }
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, "application/json".parse().unwrap());
    for token in [
        "1.00000000000000001",
        "999999999999.99999",
        "1e2",
        "-0",
        "1.0",
        "9223372036854775808",
        "18446744073709551616",
        "true",
        "null",
        "[]",
        "{}",
    ] {
        let bytes = Bytes::from(format!(r#"{{"total_amount":{token}}}"#));
        let map = parse_order_body(&headers, &bytes).unwrap();
        assert!(
            map.get("total_amount").and_then(integer_text).is_none(),
            "{token}"
        );
    }
    for (token, expected) in [
        ("0", 0),
        ("9999", 9999),
        ("1000000000000", 1_000_000_000_000),
    ] {
        let map = parse_order_body(
            &headers,
            &Bytes::from(format!(r#"{{"total_amount":{token}}}"#)),
        )
        .unwrap();
        assert_eq!(integer_text(&map["total_amount"]), Some(expected));
    }
    assert!(
        parse_order_body(
            &headers,
            &Bytes::from_static(br#"{"total_amount":1,"total_amount":2}"#)
        )
        .is_none()
    );
}
