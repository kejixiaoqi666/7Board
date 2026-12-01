//! `server/group/*` (upstream GroupController) against a disposable PostgreSQL.
use super::admin_notice_tests::audit_count;
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::admin_plugin_tests::{http_get, http_request, route, start_server, with_plugin_env};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::*;
use axum::body::Bytes;

fn b(v: Value) -> Bytes {
    Bytes::from(v.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_server_groups_fetch_save_drop_guard_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "group-owner", json!(["owner"])).await;
    let st = || State(state(&pool));

    let (status, _) =
        body(xboard_admin_group_save(st(), owner.clone(), b(json!({"name": "  "}))).await).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, v) =
        body(xboard_admin_group_save(st(), owner.clone(), b(json!({"name": "香港组"}))).await)
            .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    body(xboard_admin_group_save(st(), owner.clone(), b(json!({"name": "日本组"}))).await).await;
    let (status, list) = body(xboard_admin_group_fetch(st(), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let groups = list["data"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["name"], "日本组");
    let hk = groups[1]["id"].as_i64().unwrap();
    let jp = groups[0]["id"].as_i64().unwrap();

    // Rename, unknown id rejected.
    let (status, _) = body(
        xboard_admin_group_save(st(), owner.clone(), b(json!({"id": hk, "name": "香港 HK"}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let name: String = db_query("SELECT name FROM node_groups WHERE compat_group_id=$1")
        .bind(hk)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(name, "香港 HK");
    let (status, _) = body(
        xboard_admin_group_save(st(), owner.clone(), b(json!({"id": 99999, "name": "x"}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A group in use by a node cannot be dropped.
    let node = Uuid::new_v4();
    db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind) VALUES(sevenboard_tenant_or_null(),$1,'n','vless')").bind(node).execute(&pool).await.unwrap();
    db_query("INSERT INTO node_group_memberships(group_id,logical_node_id) SELECT id,$2 FROM node_groups WHERE compat_group_id=$1").bind(hk).bind(node).execute(&pool).await.unwrap();
    let (_, list) = body(xboard_admin_group_fetch(st(), owner.clone()).await).await;
    assert_eq!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["id"] == hk)
            .unwrap()["server_count"],
        1
    );
    let (status, v) =
        body(xboard_admin_group_drop(st(), owner.clone(), b(json!({"id": hk}))).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["message"], "该组已被节点所使用，无法删除");
    let (status, _) =
        body(xboard_admin_group_drop(st(), owner.clone(), b(json!({"id": jp}))).await).await;
    assert_eq!(status, StatusCode::OK);
    let left: i64 = db_query("SELECT count(*)::bigint FROM node_groups")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 1);
    let audits: i64 = db_query("SELECT count(*)::bigint FROM audit_events WHERE action LIKE 'server.group.%' AND actor_admin_id=$1").bind(admin).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(audits, 4);

    // Non-owner and other tenant are refused.
    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "group-viewer",
        json!(["users.manage"]),
    )
    .await;
    let (status, _) = body(xboard_admin_group_fetch(st(), viewer.clone()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_group_drop(State(state(&other)), owner.clone(), b(json!({"id": hk}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let n: i64 = db_query("SELECT count(*)::bigint FROM node_groups")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(n, 0);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}

// ---------------------------------------------------------------------------------------------
// Per-route loopback contracts for `server/group/*` (#163 drop, #164 fetch, #165 save).
// 上游对照：V2/Admin/Server/GroupController::{drop,fetch,save}。
// 有意差异（模块注释已记录）：权限收紧为 owner；本 schema 没有 plan/user 的 group 列，
// drop 只拦节点占用；save 未知 id 回 400 而不是上游在 null 模型上赋值。
// ---------------------------------------------------------------------------------------------

// #164 GET server/group/fetch
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_server_group_fetch_real_loopback_http_contract() {
    with_plugin_env(
        "group-fetch",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("server/group/fetch");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 空租户：成功且 data 是空数组（上游 `withCount` 返回集合）。
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!([]));

            // 另一租户的分组绝不出现。
            db_query("INSERT INTO node_groups(name) VALUES('租户B分组')")
                .execute(&other)
                .await
                .unwrap();
            for name in ["香港组", "日本组"] {
                let (status, out) = http_request(
                    port,
                    &route("server/group/save"),
                    &owner,
                    Some(json!({"name": name})),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "seed {name}: {out}");
            }
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let groups = out["data"].as_array().expect("groups array");
            assert_eq!(groups.len(), 2, "{out}");
            // 上游 `orderByDesc('id')`：新组在前。
            assert_eq!(groups[0]["name"], "日本组");
            assert_eq!(groups[1]["name"], "香港组");
            let hk = groups[1]["id"].as_i64().expect("integer compat id");
            assert!(hk > 0);
            // 字段与上游模型一致；users_count 恒为 0（无 user.group_id 列），
            // server_count 来自 node_group_memberships。
            for group in groups {
                assert_eq!(group["users_count"], 0, "{group}");
                assert_eq!(group["server_count"], 0, "{group}");
                assert!(group["created_at"].is_i64(), "epoch seconds: {group}");
                assert!(group["updated_at"].is_i64(), "epoch seconds: {group}");
            }

            // 节点占用后 server_count 递增。
            let node = Uuid::new_v4();
            db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind) VALUES(sevenboard_tenant_or_null(),$1,'n','vless')")
                .bind(node)
                .execute(&pool)
                .await
                .unwrap();
            db_query("INSERT INTO node_group_memberships(group_id,logical_node_id) SELECT id,$2 FROM node_groups WHERE compat_group_id=$1")
                .bind(hk)
                .bind(node)
                .execute(&pool)
                .await
                .unwrap();
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let hk_row = out["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|group| group["id"] == hk)
                .expect("hk group")
                .clone();
            assert_eq!(hk_row["server_count"], 1, "{hk_row}");
            assert_eq!(hk_row["users_count"], 0, "{hk_row}");

            // 读取不写库、不审计：只与本次读之前的计数比较（上面的建组本身会审计）。
            let audits_before: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM audit_events WHERE action LIKE 'server.group.%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(audits_before, 2, "only the two seeded creates are audited");
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let audits_after: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM audit_events WHERE action LIKE 'server.group.%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(audits_after, audits_before, "fetch is read-only");

            // 权限：无 owner 角色 / 匿名 → 403 data=null。
            let (status, out) = http_get(port, &path, &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_get(port, &path, &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);
        },
    )
    .await;
}

// #165 POST server/group/save
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_server_group_save_real_loopback_http_contract() {
    with_plugin_env(
        "group-save",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("server/group/save");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `empty($request->input('name'))` → 422「组名不能为空」，含纯空白。
            for body in [json!({}), json!({"name": ""}), json!({"name": "   "})] {
                let (status, out) = http_request(port, &path, &owner, Some(body)).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
                assert_eq!(out["message"], "组名不能为空");
                assert_eq!(out["data"], Value::Null);
            }
            // 超过 100 字符是 7Board 的列约束，提前以 422 报出而不是 500。
            let long = "组".repeat(101);
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": long}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "组名最多100个字符");
            let rows: i64 = db_query("SELECT count(*)::bigint AS n FROM node_groups")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(rows, 0, "rejected saves must not insert");
            assert_eq!(audit_count(&pool, "server.group.create").await, 0);

            // 新建：上游 `$this->success($serverGroup->save())` → data=true，名字去首尾空白。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"name": "  香港组  "}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let (id, name): (i64, String) = db_query(
                "SELECT compat_group_id AS id, name FROM node_groups WHERE tenant_id=sevenboard_tenant_or_null()",
            )
            .fetch_one(&pool)
            .await
            .map(|row| (row.get("id"), row.get("name")))
            .unwrap();
            assert_eq!(name, "香港组");
            assert!(id > 0);
            assert_eq!(audit_count(&pool, "server.group.create").await, 1);
            // 组审计记录的是资源与名字，不是 plugin 那样的字段名列表。
            let details: Value = db_query(
                "SELECT details FROM audit_events WHERE action='server.group.create' ORDER BY id DESC LIMIT 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("details");
            assert_eq!(details["name"], "香港组", "{details}");
            let resource: (String, String) = db_query(
                "SELECT resource_type, resource_id FROM audit_events WHERE action='server.group.create' ORDER BY id DESC LIMIT 1",
            )
            .fetch_one(&pool)
            .await
            .map(|row| (row.get("resource_type"), row.get("resource_id")))
            .unwrap();
            assert_eq!(resource.0, "node_group");
            assert_eq!(resource.1, id.to_string());

            // 改名：id 命中即更新，不新增行；审计为 update。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": id, "name": "香港 HK"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let (count, renamed): (i64, String) = db_query(
                "SELECT (SELECT count(*)::bigint FROM node_groups) AS n, name FROM node_groups WHERE compat_group_id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .map(|row| (row.get("n"), row.get("name")))
            .unwrap();
            assert_eq!(count, 1, "rename must not insert");
            assert_eq!(renamed, "香港 HK");
            assert_eq!(audit_count(&pool, "server.group.update").await, 1);
            let updated_at: i64 = db_query(
                "SELECT FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint AS ts FROM node_groups WHERE compat_group_id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("ts");
            assert!(updated_at > 0, "updated_at trigger keeps epoch seconds");

            // 有意差异：未知 id 回 400「组不存在」，不静默新建（上游会在 null 模型上赋值）。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": 99999, "name": "x"}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "组不存在");
            let rows: i64 = db_query("SELECT count(*)::bigint AS n FROM node_groups")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(rows, 1);

            // 权限：无 owner / 匿名 → 403，不写库不审计。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"name": "越权组"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) =
                http_request(port, &path, &HeaderMap::new(), Some(json!({"name": "匿名组"}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(audit_count(&pool, "server.group.create").await, 1);
            drop(server);

            // 跨租户：本租户的组不给另一租户建行。
            let other_rows: i64 = db_query("SELECT count(*)::bigint AS n FROM node_groups")
                .fetch_one(&other)
                .await
                .unwrap()
                .get("n");
            assert_eq!(other_rows, 0);
        },
    )
    .await;
}

// #163 POST server/group/drop
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_server_group_drop_real_loopback_http_contract() {
    with_plugin_env(
        "group-drop",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("server/group/drop");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 缺 id 与未知 id 都是上游 400 的「组不存在」（上游码 400202，HTTP 400）。
            for body in [json!({}), json!({"id": 99999})] {
                let (status, out) = http_request(port, &path, &owner, Some(body)).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
                assert_eq!(out["message"], "组不存在");
                assert_eq!(out["data"], Value::Null);
            }

            for name in ["香港组", "日本组"] {
                let (status, out) = http_request(
                    port,
                    &route("server/group/save"),
                    &owner,
                    Some(json!({"name": name})),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "seed {name}: {out}");
            }
            let ids: Vec<i64> = db_query(
                "SELECT compat_group_id AS id FROM node_groups WHERE tenant_id=sevenboard_tenant_or_null() ORDER BY compat_group_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get("id"))
            .collect();
            assert_eq!(ids.len(), 2);
            let (hk, jp) = (ids[0], ids[1]);

            // 节点占用 → 400 且组与成员关系都保留。
            let node = Uuid::new_v4();
            db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind) VALUES(sevenboard_tenant_or_null(),$1,'n','vless')")
                .bind(node)
                .execute(&pool)
                .await
                .unwrap();
            db_query("INSERT INTO node_group_memberships(group_id,logical_node_id) SELECT id,$2 FROM node_groups WHERE compat_group_id=$1")
                .bind(hk)
                .bind(node)
                .execute(&pool)
                .await
                .unwrap();
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": hk}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该组已被节点所使用，无法删除");
            let kept: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_groups WHERE compat_group_id=$1",
            )
            .bind(hk)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(kept, 1, "guarded drop must not delete");
            assert_eq!(audit_count(&pool, "server.group.drop").await, 0);

            // 空闲组可删：data=true，行消失，只审计一次。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": jp}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let left: i64 = db_query("SELECT count(*)::bigint AS n FROM node_groups")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(left, 1);
            assert_eq!(audit_count(&pool, "server.group.drop").await, 1);
            let details: Value = db_query(
                "SELECT details FROM audit_events WHERE action='server.group.drop' ORDER BY id DESC LIMIT 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("details");
            assert_eq!(details, json!({}), "drop audits no changed fields");

            // 已删除的组再删：仍报「组不存在」，不产生第二次审计。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": jp}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "组不存在");
            assert_eq!(audit_count(&pool, "server.group.drop").await, 1);

            // 权限：无 owner / 匿名 → 403 data=null，组保留。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"id": hk}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) =
                http_request(port, &path, &HeaderMap::new(), Some(json!({"id": hk}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(audit_count(&pool, "server.group.drop").await, 1);
            drop(server);

            // 跨租户：另一租户既看不到也删不掉，且没有本地行。
            let (status, _) = body(
                xboard_admin_group_drop(State(state(&other)), owner.clone(), b(json!({"id": hk})))
                    .await,
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            let other_rows: i64 = db_query("SELECT count(*)::bigint AS n FROM node_groups")
                .fetch_one(&other)
                .await
                .unwrap()
                .get("n");
            assert_eq!(other_rows, 0);
        },
    )
    .await;
}
