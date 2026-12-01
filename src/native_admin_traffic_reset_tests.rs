//! Admin traffic-reset API (`/api/v2/{admin}/traffic-reset/*`) against a disposable PostgreSQL.
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};

async fn compat(pool: &PgPool, user: Uuid) -> i64 {
    db_query("SELECT compat_user_id FROM users WHERE id=$1")
        .bind(user)
        .fetch_one(pool)
        .await
        .unwrap()
        .get(0)
}

async fn reset(pool: &PgPool, h: &HeaderMap, v: Value) -> (StatusCode, Value) {
    body(
        xboard_admin_traffic_reset_user(State(state(pool)), h.clone(), Bytes::from(v.to_string()))
            .await,
    )
    .await
}

async fn logs(pool: &PgPool, h: &HeaderMap, q: &str) -> (StatusCode, Value) {
    body(
        xboard_admin_traffic_reset_logs(
            State(state(pool)),
            h.clone(),
            RawQuery(Some(q.to_owned())),
        )
        .await,
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_traffic_reset_logs_stats_history_reset_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "reset-owner", json!(["users.manage"])).await;
    let plan = seed_plan(&pool, "reset-plan", 10_000, &[("monthly", 100)]).await;
    let alice = seed_user(&pool, 0).await;
    let bob = seed_user(&pool, 0).await;
    db_query(
        "UPDATE users SET current_plan_id=$2, expires_at=now()+interval '10 days', \
         traffic_up_bytes=300, traffic_down_bytes=700, traffic_used_bytes=1000 WHERE id=$1",
    )
    .bind(alice)
    .bind(plan)
    .execute(&pool)
    .await
    .unwrap();
    let alice_id = compat(&pool, alice).await;
    let bob_id = compat(&pool, bob).await;

    // Bob has no plan -> cannot reset.
    let (status, v) = reset(&pool, &owner, json!({"user_id": bob_id})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let (status, _) = reset(&pool, &owner, json!({"user_id": 99_999_999})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = reset(
        &pool,
        &owner,
        json!({"user_id": alice_id, "reason": "x".repeat(256)}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, v) = reset(
        &pool,
        &owner,
        json!({"user_id": alice_id, "reason": "客服补偿"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["user_id"], alice_id);
    let row = db_query("SELECT traffic_used_bytes, traffic_up_bytes, reset_count, last_reset_at IS NOT NULL FROM users WHERE id=$1")
        .bind(alice).fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<i64, _>(0), 0);
    assert_eq!(row.get::<i64, _>(1), 0);
    assert_eq!(row.get::<i32, _>(2), 1);
    assert!(row.get::<bool, _>(3));
    let log = db_query("SELECT previous_used_bytes, previous_up_bytes, previous_down_bytes, reset_type, source, metadata->>'reason', actor_admin_id FROM traffic_reset_logs WHERE user_id=$1")
        .bind(alice).fetch_one(&pool).await.unwrap();
    assert_eq!(log.get::<i64, _>(0), 1000);
    assert_eq!(log.get::<i64, _>(1), 300);
    assert_eq!(log.get::<i64, _>(2), 700);
    assert_eq!(log.get::<String, _>(3), "monthly");
    assert_eq!(log.get::<String, _>(4), "admin");
    assert_eq!(log.get::<Option<String>, _>(5).as_deref(), Some("客服补偿"));
    assert_eq!(log.get::<Option<i64>, _>(6), Some(admin));
    let audits: i64 = db_query("SELECT count(*)::bigint FROM audit_events WHERE action='traffic_reset.user' AND actor_admin_id=$1")
        .bind(admin).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(audits, 1);

    // A purchase-sourced log for filtering.
    db_query("INSERT INTO traffic_reset_logs(user_id,previous_used_bytes,source,reset_type) VALUES($1,5,'gift_card','purchase')")
        .bind(alice).execute(&pool).await.unwrap();

    let (status, v) = logs(&pool, &owner, "per_page=10").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["pagination"]["total"], 2);
    let (_, v) = logs(&pool, &owner, "trigger_source=manual").await;
    assert_eq!(v["pagination"]["total"], 1);
    assert_eq!(v["data"][0]["old_traffic"]["total"], 1000);
    assert_eq!(v["data"][0]["trigger_source"], "manual");
    assert_eq!(v["data"][0]["user_id"], alice_id);
    let (_, v) = logs(
        &pool,
        &owner,
        &format!("user_email={}", &alice.to_string()[..8]),
    )
    .await;
    assert_eq!(v["pagination"]["total"], 2);
    let (_, v) = logs(&pool, &owner, "reset_type=purchase").await;
    assert_eq!(v["pagination"]["total"], 1);
    let (status, _) = logs(&pool, &owner, "reset_type=bogus").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = logs(&pool, &owner, "start_date=2026-10-02&end_date=2026-10-01").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, v) = body(
        xboard_admin_traffic_reset_stats(
            State(state(&pool)),
            owner.clone(),
            RawQuery(Some("days=7".into())),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["data"]["total_resets"], 2);
    assert_eq!(v["data"]["manual_resets"], 1);

    let (status, v) = body(
        xboard_admin_traffic_reset_user_history(
            State(state(&pool)),
            owner.clone(),
            Path(alice_id.to_string()),
            RawQuery(None),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["user"]["reset_count"], 1);
    assert_eq!(v["data"]["history"].as_array().unwrap().len(), 2);

    // Permission and tenant isolation.
    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "reset-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (status, _) = reset(&pool, &viewer, json!({"user_id": alice_id})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = logs(&pool, &viewer, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = logs(&other, &owner, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let n: i64 = db_query("SELECT count(*)::bigint FROM traffic_reset_logs")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(n, 0);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}
