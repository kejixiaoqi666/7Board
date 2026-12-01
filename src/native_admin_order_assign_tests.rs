//! `order/assign` (upstream `OrderController::assign`) against a disposable PostgreSQL.
//!
//! Covers order-type derivation (new/renew/upgrade/reset), the pending-order
//! guard, the frozen admin price through settlement, audit, validation,
//! permission and tenant isolation.
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;
use axum::body::Bytes;

async fn assign(pool: &PgPool, headers: &HeaderMap, v: Value) -> (StatusCode, Value) {
    body(
        xboard_admin_order_assign(
            State(state(pool)),
            headers.clone(),
            Bytes::from(v.to_string()),
        )
        .await,
    )
    .await
}

async fn compat_plan(pool: &PgPool, id: Uuid) -> i64 {
    db_query("SELECT compat_plan_id FROM plans WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        .get(0)
}

async fn order_row(pool: &PgPool, trade: &str) -> (i16, i64, String, String) {
    let r =
        db_query("SELECT order_type, amount_minor, status, period FROM orders WHERE trade_no=$1")
            .bind(trade)
            .fetch_one(pool)
            .await
            .unwrap();
    (r.get(0), r.get(1), r.get(2), r.get(3))
}

async fn pay(pool: &PgPool, headers: &HeaderMap, trade: &str) {
    let (status, v) = body(
        xboard_admin_order_paid(
            State(state(pool)),
            headers.clone(),
            Bytes::from(json!({"trade_no": trade}).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_order_assign_types_guard_frozen_price_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "assign-owner", json!(["orders.manage"])).await;
    let basic = seed_plan(&pool, "assign-basic", 7_000, &[("monthly", 1200)]).await;
    let pro = seed_plan(&pool, "assign-pro", 9_000, &[("monthly", 3000)]).await;
    db_query("UPDATE plans SET is_visible=false, sell=false WHERE id=$1")
        .bind(pro)
        .execute(&pool)
        .await
        .unwrap();
    let user = seed_user(&pool, 0).await;
    let email = format!("{user}@example.invalid");
    let basic_id = compat_plan(&pool, basic).await;
    let pro_id = compat_plan(&pool, pro).await;

    // Validation & lookups.
    let (status, v) = assign(
        &pool,
        &owner,
        json!({"email": email, "plan_id": basic_id, "total_amount": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(v["message"], "订阅周期不能为空");
    let (status, _) = assign(
        &pool,
        &owner,
        json!({"email": email, "plan_id": basic_id, "period": "monthly", "total_amount": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, v) = assign(&pool, &owner, json!({"email": "nobody@example.invalid", "plan_id": basic_id, "period": "month_price", "total_amount": 1})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["message"], "该用户不存在");
    let (status, v) = assign(
        &pool,
        &owner,
        json!({"email": email, "plan_id": 999_999, "period": "month_price", "total_amount": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["message"], "该订阅不存在");

    // New purchase at an admin price that differs from the list price.
    let (status, v) = assign(&pool, &owner, json!({"email": email.to_uppercase(), "plan_id": basic_id, "period": "month_price", "total_amount": 555})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let t1 = v["data"].as_str().unwrap().to_owned();
    assert_eq!(
        order_row(&pool, &t1).await,
        (1, 555, "pending".into(), "monthly".into())
    );

    // Pending guard.
    let (status, v) = assign(
        &pool,
        &owner,
        json!({"email": email, "plan_id": basic_id, "period": "month_price", "total_amount": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["message"], "该用户还有待支付的订单，无法分配");

    // Price is frozen: changing the plan price does not change what settles.
    db_query("UPDATE plan_prices SET amount_minor=99999 WHERE plan_id=$1")
        .bind(basic)
        .execute(&pool)
        .await
        .unwrap();
    pay(&pool, &owner, &t1).await;
    let r = db_query("SELECT current_plan_id, traffic_limit_bytes FROM users WHERE id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(r.get::<Option<Uuid>, _>(0), Some(basic));
    assert_eq!(r.get::<i64, _>(1), 7_000);
    let (_, amount, status_text, _) = order_row(&pool, &t1).await;
    assert_eq!((amount, status_text.as_str()), (555, "paid"));

    // Renewal on the same, unexpired plan.
    let (_, v) = assign(&pool, &owner, json!({"email": email, "plan_id": basic_id, "period": "quarter_price", "total_amount": "0"})).await;
    let t2 = v["data"].as_str().unwrap().to_owned();
    assert_eq!(order_row(&pool, &t2).await.0, 2);
    pay(&pool, &owner, &t2).await;

    // Reset traffic on the current plan; on another plan it is refused.
    let (status, v) = assign(
        &pool,
        &owner,
        json!({"email": email, "plan_id": pro_id, "period": "reset_price", "total_amount": 100}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let (_, v) = assign(
        &pool,
        &owner,
        json!({"email": email, "plan_id": basic_id, "period": "reset_price", "total_amount": 100}),
    )
    .await;
    let t3 = v["data"].as_str().unwrap().to_owned();
    assert_eq!(order_row(&pool, &t3).await.0, 4);
    body(
        xboard_admin_order_cancel(
            State(state(&pool)),
            owner.clone(),
            Bytes::from(json!({"trade_no": t3}).to_string()),
        )
        .await,
    )
    .await;

    // Upgrade to a hidden, not-for-sale plan is allowed for admins.
    let (status, v) = assign(
        &pool,
        &owner,
        json!({"email": email, "plan_id": pro_id, "period": "month_price", "total_amount": 2000}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let t4 = v["data"].as_str().unwrap().to_owned();
    assert_eq!(order_row(&pool, &t4).await.0, 3);
    pay(&pool, &owner, &t4).await;
    let plan_now: Option<Uuid> = db_query("SELECT current_plan_id FROM users WHERE id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(plan_now, Some(pro));

    // Audit rows carry the admin actor.
    let audits: i64 = db_query(
        "SELECT count(*)::bigint FROM audit_events WHERE action='order.assign' AND actor_admin_id=$1",
    )
    .bind(admin)
    .fetch_one(&pool)
    .await
    .unwrap()
    .get(0);
    assert_eq!(audits, 4);

    // Permission and tenant isolation.
    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "assign-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (status, _) = assign(
        &pool,
        &viewer,
        json!({"email": email, "plan_id": basic_id, "period": "month_price", "total_amount": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = assign(
        &other,
        &owner,
        json!({"email": email, "plan_id": basic_id, "period": "month_price", "total_amount": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let total: i64 = db_query("SELECT count(*)::bigint FROM orders WHERE user_id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(total, 4);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}
