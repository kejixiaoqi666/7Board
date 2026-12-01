//! Admin ticket API (`/api/v2/{admin}/ticket/*`) against a disposable PostgreSQL.
//!
//! Proves list filters, conversation detail, reply persistence and reply_status,
//! close guard, audit rows, permission and tenant isolation.
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_user};
use super::*;
use axum::body::Bytes;
use super::admin_plugin_tests::{http_request, route, start_server};

const ADMIN_PATH: &str = "plugintest";

async fn seed_ticket(pool: &PgPool, user: Uuid, subject: &str, message: &str) -> i64 {
    let id: i64 =
        db_query("INSERT INTO tickets(user_id,subject,level) VALUES($1,$2,1) RETURNING id")
            .bind(user)
            .bind(subject)
            .fetch_one(pool)
            .await
            .unwrap()
            .get(0);
    db_query("INSERT INTO ticket_messages(ticket_id,user_id,message) VALUES($1,$2,$3)")
        .bind(id)
        .bind(user)
        .bind(message)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn fetch(pool: &PgPool, headers: &HeaderMap, q: Value) -> (StatusCode, Value) {
    body(
        xboard_admin_ticket_fetch_post(
            State(state(pool)),
            headers.clone(),
            Bytes::from(q.to_string()),
        )
        .await,
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_ticket_close_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(&pool, admin, "ticket-http-owner", json!(["tickets.manage"])).await;
            let user = seed_user(&pool, 0).await;
            let ticket_id = seed_ticket(&pool, user, "loopback close", "close me").await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = format!("/api/v2/{ADMIN_PATH}/ticket/close");

            let (status, response) = super::admin_plugin_tests::http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": ticket_id})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["data"], true, "{response}");

            let closed: i16 = db_query("SELECT status FROM tickets WHERE id=$1")
                .bind(ticket_id)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            assert_eq!(closed, 1);
            drop(server);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

// #209 ANY ticket/fetch
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_ticket_fetch_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(&pool, admin, "ticket-fetch-http", json!(["tickets.manage"])).await;
            let user = seed_user(&pool, 0).await;
            let ticket_id = seed_ticket(&pool, user, "fetch-http", "hello").await;
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_request(
                port,
                &route("ticket/fetch"),
                &owner,
                Some(json!({"id":ticket_id})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"]["id"], ticket_id);
            assert_eq!(out["data"]["messages"].as_array().unwrap().len(), 1);
            let (status, denied) = http_request(
                port,
                &route("ticket/fetch"),
                &HeaderMap::new(),
                Some(json!({})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            assert_eq!(denied["data"], Value::Null);
            drop(server);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

// #210 POST ticket/reply
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_ticket_reply_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(&pool, admin, "ticket-reply-http", json!(["tickets.manage"])).await;
            let user = seed_user(&pool, 0).await;
            let ticket_id = seed_ticket(&pool, user, "reply-http", "hello").await;
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_request(
                port,
                &route("ticket/reply"),
                &owner,
                Some(json!({"id":ticket_id,"message":"已回复"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], true);
            let row = db_query("SELECT reply_status FROM tickets WHERE id=$1")
                .bind(ticket_id)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(row.get::<i16, _>(0), 1);
            let (status, refused) = http_request(
                port,
                &route("ticket/reply"),
                &owner,
                Some(json!({"id":ticket_id,"message":"  "})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
            let (status, denied) = http_request(
                port,
                &route("ticket/reply"),
                &HeaderMap::new(),
                Some(json!({"id":ticket_id,"message":"x"})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            assert_eq!(denied["data"], Value::Null);
            drop(server);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_tickets_list_reply_close_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "tickets-owner", json!(["tickets.manage"])).await;
    let alice = seed_user(&pool, 0).await;
    let bob = seed_user(&pool, 0).await;
    let t1 = seed_ticket(&pool, alice, "无法连接节点", "hello from alice").await;
    let t2 = seed_ticket(&pool, bob, "退款问题", "hello from bob").await;

    let (status, list) = fetch(&pool, &owner, json!({"current": 1, "pageSize": 10})).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["total"], 2);
    let (_, by_subject) = fetch(
        &pool,
        &owner,
        json!({"filter": [{"id": "subject", "value": "退款"}]}),
    )
    .await;
    assert_eq!(by_subject["total"], 1);
    assert_eq!(by_subject["data"][0]["id"], t2);
    let (_, by_email) = fetch(
        &pool,
        &owner,
        json!({"filter": [{"id": "email", "value": alice.to_string()}]}),
    )
    .await;
    assert_eq!(by_email["total"], 1);
    assert_eq!(by_email["data"][0]["id"], t1);

    // Detail returns the conversation.
    let (status, detail) = fetch(&pool, &owner, json!({"id": t1})).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["data"]["messages"].as_array().unwrap().len(), 1);
    assert_eq!(detail["data"]["messages"][0]["is_from_user"], true);

    // Reply persists a message and flips reply_status.
    let reply = |id: i64, msg: &str| Bytes::from(json!({"id": id, "message": msg}).to_string());
    let (status, r) = body(
        xboard_admin_ticket_reply(State(state(&pool)), owner.clone(), reply(t1, "已处理")).await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    let row = db_query("SELECT reply_status FROM tickets WHERE id=$1")
        .bind(t1)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<i16, _>(0), 1);
    let (_, detail) = fetch(&pool, &owner, json!({"id": t1})).await;
    let msgs = detail["data"]["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1]["is_from_admin"], true);
    assert_eq!(msgs[1]["is_me"], true);
    assert_eq!(msgs[1]["message"], "已处理");
    let (_, replied) = fetch(&pool, &owner, json!({"reply_status": [1]})).await;
    assert_eq!(replied["total"], 1);

    // Empty message rejected with 422.
    let (status, _) =
        body(xboard_admin_ticket_reply(State(state(&pool)), owner.clone(), reply(t1, "  ")).await)
            .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Close, then reply is refused.
    let (status, _) = body(
        xboard_admin_ticket_close(
            State(state(&pool)),
            owner.clone(),
            Bytes::from(json!({"id": t1}).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let closed: i16 = db_query("SELECT status FROM tickets WHERE id=$1")
        .bind(t1)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(closed, 1);
    let (status, refused) = body(
        xboard_admin_ticket_reply(State(state(&pool)), owner.clone(), reply(t1, "again")).await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let audits: i64 = db_query(
        "SELECT count(*)::bigint FROM audit_events WHERE actor_admin_id=$1 \
         AND action IN ('ticket.reply','ticket.close') AND resource_id=$2",
    )
    .bind(admin)
    .bind(t1.to_string())
    .fetch_one(&pool)
    .await
    .unwrap()
    .get(0);
    assert_eq!(audits, 2);

    // Permission and tenant isolation.
    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "tickets-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (status, _) = fetch(&pool, &viewer, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) =
        body(xboard_admin_ticket_reply(State(state(&pool)), viewer.clone(), reply(t2, "x")).await)
            .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = fetch(&other, &owner, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, still) = fetch(&pool, &owner, json!({"id": t2})).await;
    assert_eq!(still["data"]["messages"].as_array().unwrap().len(), 1);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}
