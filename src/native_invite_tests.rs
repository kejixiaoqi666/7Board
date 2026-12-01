//! Invite / commission regression tests against a disposable PostgreSQL (restricted role).
//!
//! ```text
//! SEVENBOARD_TEST_DATABASE_URL=postgres://role@127.0.0.1/sevenboard_test_x \
//!     cargo test --ignored postgres_invite_
//! ```
//! The role has `CONNECTION LIMIT 8`: pools here use 1 (admin) + 4 + 1 connections.

use super::commerce::{CreateOrder, act_order, create_order};
use super::commerce_tests::{domain_env, drop_env};
use super::xboard_invite::{commission_sweep, pay_order_commission, transfer_commission};
use super::*;
use sqlx_core::row::Row;

// 直接调用实际passport HTTP handler，响应不输出身份令牌。
async fn register_invited(pool: &PgPool, label: &str, code: Option<&str>) -> StatusCode {
    let state = AppState {
        pool: Some(pool.clone()),
        build_id: Arc::from("test"),
        db_error: None,
        migration_applied: true,
    };
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    let mut body =
        json!({"email":format!("{label}@example.invalid"),"password":"isolated-test-password"});
    if let Some(code) = code {
        body["invite_code"] = json!(code);
    }
    passport_register(
        State(state),
        headers,
        axum::body::Bytes::from(body.to_string()),
    )
    .await
    .status()
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_invite_registration_force_atomic_consumption_never_expire_and_tenants() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let inviter = user_with_inviter(&pool, None).await;
    save_invite_settings(
        &pool,
        json!({"invite_force":1,"invite_never_expire":0})
            .as_object()
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        register_invited(&pool, "missing", None).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        register_invited(&pool, "invalid", Some("INVALID")).await,
        StatusCode::BAD_REQUEST
    );
    db_query("INSERT INTO invite_codes(tenant_id,user_id,code) SELECT sevenboard_tenant_or_null(),$1,'ONEUSE01' WHERE sevenboard_tenant_or_null() IS NOT NULL").bind(inviter).execute(&pool).await.unwrap();
    save_invite_settings(&other, json!({"invite_force":1}).as_object().unwrap())
        .await
        .unwrap();
    assert_eq!(
        register_invited(&other, "foreign", Some("ONEUSE01")).await,
        StatusCode::BAD_REQUEST
    );
    let mut tasks = Vec::new();
    for label in ["racea", "raceb"] {
        let p = pool.clone();
        tasks.push(tokio::spawn(async move {
            register_invited(&p, label, Some("ONEUSE01")).await
        }));
    }
    let mut winners = 0;
    for task in tasks {
        if task.await.unwrap() == StatusCode::OK {
            winners += 1;
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(
        register_invited(&pool, "exhausted", Some("ONEUSE01")).await,
        StatusCode::BAD_REQUEST
    );
    let row=db_query("SELECT pv,status FROM invite_codes WHERE code='ONEUSE01' AND tenant_id=sevenboard_tenant_or_null()").fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<i32, _>("pv"), 1);
    assert_eq!(row.get::<i16, _>("status"), 1);
    save_invite_settings(&pool, json!({"invite_never_expire":1}).as_object().unwrap())
        .await
        .unwrap();
    db_query("INSERT INTO invite_codes(tenant_id,user_id,code) SELECT sevenboard_tenant_or_null(),$1,'NEVER001' WHERE sevenboard_tenant_or_null() IS NOT NULL").bind(inviter).execute(&pool).await.unwrap();
    assert_eq!(
        register_invited(&pool, "nevera", Some("NEVER001")).await,
        StatusCode::OK
    );
    assert_eq!(
        register_invited(&pool, "neverb", Some("NEVER001")).await,
        StatusCode::OK
    );
    let row=db_query("SELECT pv,status FROM invite_codes WHERE code='NEVER001' AND tenant_id=sevenboard_tenant_or_null()").fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<i32, _>("pv"), 2);
    assert_eq!(row.get::<i16, _>("status"), 0);
    assert_eq!(
        read_invite_settings(&other).await.unwrap()["invite_never_expire"],
        0
    );
    assert!(
        save_invite_settings(
            &pool,
            json!({"commission_distribution_l1":90,"commission_distribution_l2":20})
                .as_object()
                .unwrap()
        )
        .await
        .is_err()
    );
    drop_env(admin, schema, vec![pool, other]).await;
}

async fn user_with_inviter(pool: &PgPool, inviter: Option<Uuid>) -> Uuid {
    let id = Uuid::new_v4();
    db_query(
        "INSERT INTO users(id,email,email_normalized,password_hash,invite_user_id) \
         VALUES($1,$2,$2,'x',$3)",
    )
    .bind(id)
    .bind(format!("{id}@example.invalid"))
    .bind(inviter)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn plan_with_price(pool: &PgPool, amount: i64) -> Uuid {
    let id = Uuid::new_v4();
    db_query(
        "INSERT INTO plans(id,slug,name,interval_days,price_minor,traffic_limit_bytes,reset_traffic_method) \
         VALUES($1,$2,$2,30,1000,1000000,1)",
    )
    .bind(id)
    .bind(format!("p{id}"))
    .execute(pool)
    .await
    .unwrap();
    db_query("INSERT INTO plan_prices(plan_id,period,amount_minor) VALUES($1,'monthly',$2)")
        .bind(id)
        .bind(amount)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn paid_order(pool: &PgPool, buyer: Uuid, plan: Uuid, key: &str) -> (Uuid, String) {
    let order = create_order(
        pool,
        CreateOrder {
            user_id: buyer,
            plan_id: plan,
            period: "monthly".to_owned(),
            coupon_code: None,
            idempotency_key: key.to_owned(),
        },
    )
    .await
    .unwrap();
    let trade = order["trade_no"].as_str().unwrap().to_owned();
    act_order(pool, &trade, None, "paid", None, None, None, None)
        .await
        .unwrap();
    let id: Uuid = db_query("SELECT id FROM orders WHERE trade_no = $1")
        .bind(&trade)
        .fetch_one(pool)
        .await
        .unwrap()
        .get("id");
    (id, trade)
}

async fn scalar(pool: &PgPool, sql: &str, bind: Uuid) -> i64 {
    db_query(sql)
        .bind(bind)
        .fetch_one(pool)
        .await
        .unwrap()
        .get::<i64, _>("n")
}

async fn confirm(pool: &PgPool, order: Uuid) {
    db_query("UPDATE orders SET commission_status = 1 WHERE id = $1")
        .bind(order)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_invite_commission_accrues_and_pays_once_under_concurrency() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let inviter = user_with_inviter(&pool, None).await;
    let buyer = user_with_inviter(&pool, Some(inviter)).await;
    let plan = plan_with_price(&pool, 5000).await;
    let (order, _) = paid_order(&pool, buyer, plan, "k1").await;

    // Default rate is 10 percent of the cash amount, accrued but not yet paid.
    let accrued: i64 = scalar(
        &pool,
        "SELECT commission_balance_minor AS n FROM orders WHERE id = $1",
        order,
    )
    .await;
    assert_eq!(accrued, 500);
    let commission_row=db_query("SELECT commission_status,commission_balance_minor,actual_commission_minor,invite_user_id FROM orders WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(order).fetch_one(&pool).await.unwrap();
    assert_eq!(commission_row.get::<i16, _>("commission_status"), 0);
    assert_eq!(
        commission_row.get::<i64, _>("commission_balance_minor"),
        500
    );
    assert_eq!(commission_row.get::<i64, _>("actual_commission_minor"), 0);
    assert_eq!(
        commission_row.get::<Option<Uuid>, _>("invite_user_id"),
        Some(inviter)
    );
    assert_eq!(
        scalar(
            &pool,
            "SELECT commission_balance_minor AS n FROM users WHERE id = $1",
            inviter
        )
        .await,
        0
    );
    // Unconfirmed commission is never paid.
    assert!(!pay_order_commission(&pool, order).await.unwrap());

    confirm(&pool, order).await;
    let mut handles = Vec::new();
    for _ in 0..4 {
        let pool = pool.clone();
        handles.push(tokio::spawn(async move {
            pay_order_commission(&pool, order).await.unwrap()
        }));
    }
    let mut winners = 0;
    for handle in handles {
        if handle.await.unwrap() {
            winners += 1;
        }
    }
    assert_eq!(winners, 1, "exactly one payer claims the order");
    assert_eq!(
        scalar(
            &pool,
            "SELECT commission_balance_minor AS n FROM users WHERE id = $1",
            inviter
        )
        .await,
        500
    );
    let paid_row=db_query("SELECT commission_status,commission_balance_minor,actual_commission_minor FROM orders WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(order).fetch_one(&pool).await.unwrap();
    assert_eq!(paid_row.get::<i16, _>("commission_status"), 2);
    assert_eq!(paid_row.get::<i64, _>("commission_balance_minor"), 500);
    assert_eq!(paid_row.get::<i64, _>("actual_commission_minor"), 500);
    assert_eq!(
        scalar(
            &pool,
            "SELECT count(*)::bigint AS n FROM commission_logs WHERE order_id = $1",
            order
        )
        .await,
        1
    );
    assert_eq!(
        scalar(
            &pool,
            "SELECT count(*)::bigint AS n FROM wallet_entries WHERE user_id = $1 AND wallet = 'commission'",
            inviter
        )
        .await,
        1
    );
    // A paid order cannot be paid out again, not even by the sweep.
    let (_, paid) = commission_sweep(&pool).await.unwrap();
    assert_eq!(paid, 0);

    // The other tenant sees none of it.
    assert_eq!(
        scalar(
            &other,
            "SELECT count(*)::bigint AS n FROM commission_logs WHERE invite_user_id = $1",
            inviter
        )
        .await,
        0
    );
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_invite_first_purchase_only_and_refund_voids_unpaid() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let inviter = user_with_inviter(&pool, None).await;
    let buyer = user_with_inviter(&pool, Some(inviter)).await;
    let plan = plan_with_price(&pool, 2000).await;
    let (first, first_trade) = paid_order(&pool, buyer, plan, "a").await;
    // Default policy pays only on the first purchase.
    let (second, _) = paid_order(&pool, buyer, plan, "b").await;
    assert_eq!(
        scalar(
            &pool,
            "SELECT commission_balance_minor AS n FROM orders WHERE id = $1",
            first
        )
        .await,
        200
    );
    assert_eq!(
        scalar(
            &pool,
            "SELECT commission_balance_minor AS n FROM orders WHERE id = $1",
            second
        )
        .await,
        0
    );

    // Refunding before the commission is paid out voids it. A separate buyer keeps the refund
    // free of the "later entitlement exists" guard.
    let refund_buyer = user_with_inviter(&pool, Some(inviter)).await;
    let (refund_order, refund_trade) = paid_order(&pool, refund_buyer, plan, "c").await;
    assert_eq!(
        scalar(
            &pool,
            "SELECT commission_balance_minor AS n FROM orders WHERE id = $1",
            refund_order
        )
        .await,
        200
    );
    let admin_id: i64 = db_query(
        "INSERT INTO admin_users(email,email_normalized,password_hash) \
         VALUES('a@example.invalid','a@example.invalid','x') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap()
    .get("id");
    let refunded = act_order(
        &pool,
        &refund_trade,
        None,
        "refund",
        Some(admin_id),
        None,
        Some(2000),
        Some("r"),
    )
    .await
    .unwrap();
    assert_eq!(refunded["status"], "refunded");
    assert_eq!(
        scalar(
            &pool,
            "SELECT commission_status::bigint AS n FROM orders WHERE id = $1",
            refund_order
        )
        .await,
        3
    );
    // A voided order is not claimable even if someone flips it back to confirmed.
    confirm(&pool, refund_order).await;
    assert!(!pay_order_commission(&pool, refund_order).await.unwrap());
    assert_eq!(
        scalar(
            &pool,
            "SELECT commission_balance_minor AS n FROM users WHERE id = $1",
            inviter
        )
        .await,
        0
    );
    let _ = first_trade;
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_invite_transfer_moves_commission_once_per_key() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = user_with_inviter(&pool, None).await;
    db_query("UPDATE users SET commission_balance_minor = 900 WHERE id = $1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    transfer_commission(&pool, user, 400, "t1").await.unwrap();
    // Same key again is a no-op; a fresh key spends more of what is left.
    transfer_commission(&pool, user, 400, "t1").await.unwrap();
    assert_eq!(
        scalar(
            &pool,
            "SELECT commission_balance_minor AS n FROM users WHERE id = $1",
            user
        )
        .await,
        500
    );
    assert_eq!(
        scalar(
            &pool,
            "SELECT balance_minor AS n FROM users WHERE id = $1",
            user
        )
        .await,
        400
    );
    assert!(transfer_commission(&pool, user, 501, "t2").await.is_err());
    assert_eq!(
        scalar(
            &pool,
            "SELECT count(*)::bigint AS n FROM wallet_entries WHERE user_id = $1",
            user
        )
        .await,
        2
    );

    // Concurrent transfers cannot overdraw.
    let mut handles = Vec::new();
    for index in 0..4 {
        let pool = pool.clone();
        handles.push(tokio::spawn(async move {
            transfer_commission(&pool, user, 300, &format!("c{index}")).await
        }));
    }
    let mut ok = 0;
    for handle in handles {
        if handle.await.unwrap().is_ok() {
            ok += 1;
        }
    }
    assert_eq!(ok, 1, "only one 300 transfer fits into 500");
    assert_eq!(
        scalar(
            &pool,
            "SELECT commission_balance_minor AS n FROM users WHERE id = $1",
            user
        )
        .await,
        200
    );
    drop_env(admin, schema, vec![pool, other]).await;
}
