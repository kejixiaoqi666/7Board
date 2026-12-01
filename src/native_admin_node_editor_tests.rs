//! XBoard node editor (`server/manage/getNodes|save|update|generateEchKey|copy`) against PG.
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::*;
use axum::body::Bytes;
use axum::extract::RawQuery;

fn b(v: Value) -> Bytes {
    Bytes::from(v.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_node_editor_full_fields_groups_routes_parent_redaction_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "node-owner", json!(["owner"])).await;
    let st = || State(state(&pool));

    // Fixtures: groups, routes, machine.
    for name in ["HK", "JP"] {
        body(xboard_admin_group_save(st(), owner.clone(), b(json!({"name": name}))).await).await;
    }
    for r in ["ads", "cn"] {
        body(
            xboard_admin_route_save(
                st(),
                owner.clone(),
                b(json!({"remarks": r, "match": [format!("geosite:{r}")], "action": "block"})),
            )
            .await,
        )
        .await;
    }
    let (_, m) =
        body(xboard_admin_machine_save(st(), owner.clone(), b(json!({"name": "m1"}))).await).await;
    let machine = m["data"]["id"].as_i64().unwrap();
    let groups: Vec<i64> =
        db_query("SELECT compat_group_id FROM node_groups ORDER BY compat_group_id")
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
    let routes: Vec<i64> =
        db_query("SELECT compat_route_id FROM node_route_rules ORDER BY compat_route_id")
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();

    // Validation per upstream ServerSave.
    let base = json!({"type": "vless", "name": "东京 VLESS", "host": "jp.example.invalid", "port": "443", "server_port": 8443, "rate": 1.5,
        "protocol_settings": {"tls": 2, "network": "tcp", "flow": "xtls-rprx-vision",
            "reality_settings": {"server_name": "www.example.com", "server_port": 443, "public_key": "pub", "private_key_ref": "env:REALITY_KEY", "short_id": "ab12"}},
        "group_ids": [groups[1], groups[0]], "route_ids": [routes[1], routes[0]], "tags": ["JP", "IPLC"], "machine_id": machine,
        "rate_time_enable": true, "rate_time_ranges": [{"start": "00:00", "end": "08:00", "rate": 0.5}], "show": 1});
    let mut bad = base.clone();
    bad["protocol_settings"] = json!({"network": "tcp"});
    let (status, v) = body(xboard_admin_node_save(st(), owner.clone(), b(bad)).await).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let mut bad = base.clone();
    bad["group_ids"] = json!([99999]);
    let (status, v) = body(xboard_admin_node_save(st(), owner.clone(), b(bad)).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["message"], "权限组不存在");

    let (status, v) =
        body(xboard_admin_node_save(st(), owner.clone(), b(base.clone())).await).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let mut child = base.clone();
    child["name"] = json!("东京 中转");
    child["type"] = json!("shadowsocks");
    child["protocol_settings"] = json!({"cipher": "2022-blake3-aes-128-gcm"});
    child["group_ids"] = json!([]);
    child["route_ids"] = json!([]);
    let (status, _) =
        body(xboard_admin_node_save(st(), owner.clone(), b(child.clone())).await).await;
    assert_eq!(status, StatusCode::OK);

    // getNodes shape.
    let (status, list) = body(xboard_admin_node_get_nodes(st(), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["status"], "success");
    let nodes = list["data"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    let main = &nodes[0];
    let main_id = main["id"].as_i64().unwrap();
    let child_id = nodes[1]["id"].as_i64().unwrap();
    assert_eq!(main["type"], "vless");
    assert_eq!(main["host"], "jp.example.invalid");
    assert_eq!(main["server_port"], 8443);
    assert_eq!(main["rate"], 1.5);
    assert_eq!(main["tags"], json!(["JP", "IPLC"]));
    assert_eq!(main["machine_id"], machine);
    assert_eq!(
        main["group_ids"],
        json!([groups[0].to_string(), groups[1].to_string()])
    );
    assert_eq!(main["groups"].as_array().unwrap().len(), 2);
    assert_eq!(
        main["route_ids"],
        json!([routes[1].to_string(), routes[0].to_string()])
    );
    assert_eq!(main["protocol_settings"]["flow"], "xtls-rprx-vision");
    assert!(main["protocol_settings"].get("host").is_none());
    assert_eq!(main["rate_time_ranges"][0]["rate"], 0.5);
    assert_eq!(main["is_online"], false);

    // Parent + cycle guard.
    let mut set_parent = child.clone();
    set_parent["id"] = json!(child_id);
    set_parent["parent_id"] = json!(main_id);
    let (status, v) = body(xboard_admin_node_save(st(), owner.clone(), b(set_parent)).await).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let mut cyc = base.clone();
    cyc["id"] = json!(main_id);
    cyc["parent_id"] = json!(child_id);
    let (status, v) = body(xboard_admin_node_save(st(), owner.clone(), b(cyc)).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["message"], "父节点不能形成循环");
    let (_, list) = body(xboard_admin_node_get_nodes(st(), owner.clone()).await).await;
    let c = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == child_id)
        .unwrap()
        .clone();
    assert_eq!(c["parent_id"], main_id);
    assert_eq!(c["parent"]["name"], "东京 VLESS");

    // Redaction round-trip: a stored secret is masked and survives an edit carrying [REDACTED].
    db_query("UPDATE logical_nodes SET protocol_policy = jsonb_set(protocol_policy, '{password}', '\"s3cret-pass\"') WHERE compat_node_id=$1")
        .bind(child_id).execute(&pool).await.unwrap();
    let (_, list) = body(xboard_admin_node_get_nodes(st(), owner.clone()).await).await;
    let c = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == child_id)
        .unwrap()
        .clone();
    assert_eq!(c["protocol_settings"]["password"], "[REDACTED]");
    assert!(!list.to_string().contains("s3cret-pass"));
    let mut edit = c.clone();
    edit["name"] = json!("东京 中转 2");
    let (status, v) = body(xboard_admin_node_save(st(), owner.clone(), b(edit)).await).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let pw: String =
        db_query("SELECT protocol_policy->>'password' FROM logical_nodes WHERE compat_node_id=$1")
            .bind(child_id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
    assert_eq!(pw, "s3cret-pass");

    // update (show/enabled/machine) and ECH GET.
    let (status, _) = body(
        xboard_admin_node_update(
            st(),
            owner.clone(),
            b(json!({"id": main_id, "show": 0, "enabled": false, "machine_id": null})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let r = db_query(
        "SELECT show, enabled, machine_id IS NULL FROM logical_nodes WHERE compat_node_id=$1",
    )
    .bind(main_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!r.get::<bool, _>(0) && !r.get::<bool, _>(1) && r.get::<bool, _>(2));
    let (status, v) = body(
        xboard_admin_node_generate_ech_key(
            st(),
            owner.clone(),
            RawQuery(Some("public_name=ech.example.invalid".into())),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        v["data"]["config"]
            .as_str()
            .unwrap()
            .starts_with("-----BEGIN ECH CONFIGS-----")
    );

    // Copy keeps groups/routes.
    let (status, _) =
        body(xboard_admin_node_copy(st(), owner.clone(), b(json!({"id": main_id}))).await).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = body(xboard_admin_node_get_nodes(st(), owner.clone()).await).await;
    assert_eq!(list["data"].as_array().unwrap().len(), 3);

    let audits: i64 = db_query("SELECT count(*)::bigint FROM audit_events WHERE action IN ('node.create','node.update') AND actor_admin_id=$1").bind(admin).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(audits, 5);

    // Permission and tenant isolation.
    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "node-viewer",
        json!(["users.manage"]),
    )
    .await;
    let (status, _) = body(xboard_admin_node_get_nodes(st(), viewer.clone()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) =
        body(xboard_admin_node_save(State(state(&other)), owner.clone(), b(base)).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let n: i64 = db_query("SELECT count(*)::bigint FROM logical_nodes")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(n, 0);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}
