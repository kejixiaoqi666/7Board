//! `server/route/*` (upstream RouteController + 7Board sort) against a disposable PostgreSQL.
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::*;
use axum::body::Bytes;

fn b(v: Value) -> Bytes {
    Bytes::from(v.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_server_routes_fetch_save_drop_sort_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "route-owner", json!(["owner"])).await;
    let st = || State(state(&pool));

    for (v, msg) in [
        (json!({"match": ["a"], "action": "block"}), "备注不能为空"),
        (
            json!({"remarks": "r", "match": ["", null], "action": "block"}),
            "匹配值不能为空",
        ),
        (
            json!({"remarks": "r", "match": ["a"], "action": "nope"}),
            "动作类型参数有误",
        ),
        (
            json!({"remarks": "r", "match": ["a"], "action": "dns"}),
            "该动作需要填写动作值",
        ),
    ] {
        let (status, r) = body(xboard_admin_route_save(st(), owner.clone(), b(v)).await).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(r["message"], msg);
    }
    let (status, r) = body(xboard_admin_route_save(st(), owner.clone(), b(json!({"remarks": "屏蔽广告", "match": ["geosite:category-ads", "", "domain:ads.example"], "action": "block"}))).await).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    body(xboard_admin_route_save(st(), owner.clone(), b(json!({"remarks": "DNS", "match": ["geosite:cn"], "action": "dns", "action_value": "223.5.5.5"}))).await).await;
    body(
        xboard_admin_route_save(
            st(),
            owner.clone(),
            b(json!({"remarks": "直连", "match": ["geoip:private"], "action": "direct"})),
        )
        .await,
    )
    .await;

    let (status, list) = body(xboard_admin_route_fetch(st(), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK);
    let rows = list["data"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0]["match"],
        json!(["geosite:category-ads", "domain:ads.example"])
    );
    let ids: Vec<i64> = rows.iter().map(|r| r["id"].as_i64().unwrap()).collect();

    // Update.
    let (status, _) = body(xboard_admin_route_save(st(), owner.clone(), b(json!({"id": ids[1], "remarks": "DNS2", "match": ["geosite:cn"], "action": "dns", "action_value": "1.1.1.1"}))).await).await;
    assert_eq!(status, StatusCode::OK);
    let v: String = db_query("SELECT action_value FROM node_route_rules WHERE compat_route_id=$1")
        .bind(ids[1])
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(v, "1.1.1.1");
    let (status, _) = body(
        xboard_admin_route_save(
            st(),
            owner.clone(),
            b(json!({"id": 99999, "remarks": "x", "match": ["a"], "action": "block"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Sort reverses the order.
    let rev: Vec<i64> = ids.iter().rev().copied().collect();
    let (status, _) =
        body(xboard_admin_route_sort(st(), owner.clone(), b(json!({"ids": rev}))).await).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = body(xboard_admin_route_fetch(st(), owner.clone()).await).await;
    assert_eq!(list["data"][0]["id"], ids[2]);
    let (status, _) = body(
        xboard_admin_route_sort(st(), owner.clone(), b(json!({"ids": [ids[0], ids[0]]}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = body(
        xboard_admin_route_sort(st(), owner.clone(), b(json!({"ids": [ids[0], 99999]}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Drop.
    let (status, r) =
        body(xboard_admin_route_drop(st(), owner.clone(), b(json!({"id": ids[0]}))).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(r["data"], true);
    let (status, _) =
        body(xboard_admin_route_drop(st(), owner.clone(), b(json!({"id": ids[0]}))).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let audits: i64 = db_query("SELECT count(*)::bigint FROM audit_events WHERE action LIKE 'server.route.%' AND actor_admin_id=$1").bind(admin).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(audits, 6);

    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "route-viewer",
        json!(["users.manage"]),
    )
    .await;
    let (status, _) = body(xboard_admin_route_fetch(st(), viewer.clone()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_route_drop(
            State(state(&other)),
            owner.clone(),
            b(json!({"id": ids[1]})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let n: i64 = db_query("SELECT count(*)::bigint FROM node_route_rules")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(n, 0);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}
