//! `server/manage/{resetTraffic,save,sort,update}` and `server/route/drop` real loopback HTTP
//! contracts.
//!
//! Upstream reference (commit 4f48e61a): `V2/Admin/Server/ManageController.php`
//! `{resetTraffic,save,sort,update}` and `V2/Admin/Server/RouteController.php::drop`. Every case
//! drives the assembled router on a loopback port against a disposable PostgreSQL schema, so route
//! wiring, envelope shape, permission gate and the resulting authoritative rows are exercised
//! together.
//!
//! Recorded deliberate divergences (see also `native/fabric_admin.rs` and
//! `native/xboard_admin_node_editor.rs` module notes):
//!   * upstream answers `400202` as a numeric business code; 7Board keeps the passport envelope and
//!     returns HTTP 400 with the upstream message text.
//!   * `manage/sort` rejects a non-array body and negative/fractional `order` with 422, and rejects
//!     unknown or cross-tenant ids instead of silently skipping them (upstream `numeric` + silent
//!     per-row update). Every batch write is audited per target.
//!   * `manage/resetTraffic` records a display baseline (`node_traffic_reset_baselines`) instead of
//!     zeroing `u`/`d` on the server row; raw batches and the ledger stay untouched.
//!   * `server/route/drop` keeps the upstream raw `{"data":true}` body (no `status`/`message` keys),
//!     because `RouteController` returns a plain array rather than `$this->success()`.
use super::admin_machine_tests::seed_machine;
use super::admin_notice_tests::audit_count;
use super::admin_plugin_tests::{http_get, http_request, route, start_server, with_plugin_env};
use super::*;

fn manage_route() -> String {
    route("server/manage")
}

async fn seed_node(pool: &PgPool, name: &str, sort: i32) -> (Uuid, i64) {
    let id = Uuid::new_v4();
    let compat: i64 = db_query(
        "INSERT INTO logical_nodes(tenant_id,id,name,node_kind,sort) \
         VALUES(sevenboard_tenant_or_null(),$1,$2,'vless',$3) RETURNING compat_node_id",
    )
    .bind(id)
    .bind(name)
    .bind(sort)
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0);
    (id, compat)
}

/// A node of another tenant; requests must never see or touch it.
async fn seed_foreign_node(other: &PgPool, name: &str) -> i64 {
    db_query(
        "INSERT INTO logical_nodes(tenant_id,id,name,node_kind) \
         VALUES(sevenboard_tenant_or_null(),$1,$2,'vless') RETURNING compat_node_id",
    )
    .bind(Uuid::new_v4())
    .bind(name)
    .fetch_one(other)
    .await
    .unwrap()
    .get(0)
}

/// One accepted traffic batch for `node`, so reset baselines have a real cumulative total.
async fn seed_traffic(pool: &PgPool, node: Uuid, member_key: &str, up: i64, down: i64) {
    let member = Uuid::new_v4();
    db_query(
        "INSERT INTO node_members(tenant_id,id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status) \
         VALUES(sevenboard_tenant_or_null(),$1,$2,$3,'localhost',443,$4,'online')",
    )
    .bind(member)
    .bind(node)
    .bind(member_key)
    .bind(vec![7_u8; 32])
    .execute(pool)
    .await
    .unwrap();
    db_query(
        "INSERT INTO traffic_batches(tenant_id,id,node_member_id,node_epoch,first_sequence,last_sequence,payload_sha256,total_up,total_down) \
         VALUES(sevenboard_tenant_or_null(),$1,$2,$3,1,1,$4,$5,$6)",
    )
    .bind(Uuid::new_v4())
    .bind(member)
    .bind(Uuid::new_v4())
    .bind(vec![9_u8; 32])
    .bind(up)
    .bind(down)
    .execute(pool)
    .await
    .unwrap();
}

// #181 POST server/manage/resetTraffic
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_reset_traffic_real_loopback_http_contract() {
    with_plugin_env(
        "manage-reset-traffic",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/resetTraffic", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `validate(['id' => 'required|integer'])`：缺失 / null / 非整数 → 422。
            for body in [
                json!({}),
                json!({"id": null}),
                json!({"id": "abc"}),
                json!({"id": 1.5}),
                json!({"ids": [1]}),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["message"], "请求格式不正确");
                assert_eq!(out["data"], Value::Null);
            }

            // 未知 / 跨租户 id → 400「服务器不存在」，不写基线。
            let foreign = seed_foreign_node(&other, "别人的").await;
            for absent in [987654_i64, foreign] {
                let (status, out) =
                    http_request(port, &path, &owner, Some(json!({"id": absent}))).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "服务器不存在");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.reset_traffic").await, 0);
            let foreign_baselines: i64 =
                db_query("SELECT count(*)::bigint AS n FROM node_traffic_reset_baselines")
                    .fetch_one(&other)
                    .await
                    .unwrap()
                    .get("n");
            assert_eq!(foreign_baselines, 0);

            // 有真实累计流量的节点：重置写入展示基线 = 已接受批次之和（有意差异，见模块注释）。
            let (node, compat) = seed_node(&pool, "重置节点", 1).await;
            seed_traffic(&pool, node, "reset-a", 100, 200).await;
            seed_traffic(&pool, node, "reset-b", 50, 25).await;

            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": compat}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert_eq!(out["message"], "操作成功");
            assert_eq!(out["status"], "success");
            let baseline = db_query(
                "SELECT baseline_up_bytes, baseline_down_bytes FROM node_traffic_reset_baselines \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(baseline.get::<i64, _>(0), 150);
            assert_eq!(baseline.get::<i64, _>(1), 225);
            // 原始批次与账本不动：重置只写展示基线。
            let batches: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM traffic_batches b JOIN node_members m \
                 ON m.tenant_id=b.tenant_id AND m.id=b.node_member_id \
                 WHERE m.tenant_id=sevenboard_tenant_or_null() AND m.logical_node_id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(batches, 2);
            assert_eq!(audit_count(&pool, "node.reset_traffic").await, 1);

            // 再重置一次：基线幂等更新，不新增行。
            seed_traffic(&pool, node, "reset-c", 5, 5).await;
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": compat}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let rows: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_traffic_reset_baselines \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(rows, 1);
            let up: i64 = db_query(
                "SELECT baseline_up_bytes FROM node_traffic_reset_baselines \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            assert_eq!(up, 155);
            assert_eq!(audit_count(&pool, "node.reset_traffic").await, 2);

            // 权限：viewer / 匿名 → 403 data=null，不写不审计。
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) =
                    http_request(port, &path, headers, Some(json!({"id": compat}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.reset_traffic").await, 2);
            drop(server);
        },
    )
    .await;
}

// #182 POST server/manage/save
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_save_real_loopback_http_contract() {
    with_plugin_env(
        "manage-save",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/save", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 ServerSave 必填字段：type / name / host / port / server_port / rate，
            // vless 还需 protocol_settings.tls 与 network。
            let base = json!({
                "type": "vless", "name": "保存节点", "host": "save.example.invalid",
                "port": "443", "server_port": 8443, "rate": 1.25,
                "protocol_settings": {"tls": 2, "network": "tcp", "flow": "xtls-rprx-vision"},
                "tags": ["HK"], "show": 0, "enabled": true
            });
            for (mutate, message) in [
                ("type", "节点类型有误"),
                ("name", "节点名称不能为空"),
                ("host", "节点地址不能为空"),
                ("port", "连接端口不能为空"),
                ("server_port", "服务端口格式有误"),
                ("rate", "倍率格式有误"),
            ] {
                let mut bad = base.clone();
                bad[mutate] = Value::Null;
                let (status, out) = http_request(port, &path, &owner, Some(bad)).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{mutate}: {out}");
                assert_eq!(out["message"], message);
                assert_eq!(out["data"], Value::Null);
            }
            let mut bad = base.clone();
            bad["protocol_settings"] = json!({"network": "tcp"});
            let (status, out) = http_request(port, &path, &owner, Some(bad)).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "TLS 设置不能为空");
            // 有意差异：新节点不能携带 getNodes 的脱敏占位值。
            let mut bad = base.clone();
            bad["protocol_settings"] = json!({"tls": 2, "network": "tcp", "password": "[REDACTED]"});
            let (status, out) = http_request(port, &path, &owner, Some(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "新节点不能包含已脱敏的值");

            // 未知 / 跨租户 id → 400「服务器不存在」。
            let foreign = seed_foreign_node(&other, "别人的").await;
            for absent in [987654_i64, foreign] {
                let mut body = base.clone();
                body["id"] = json!(absent);
                let (status, out) = http_request(port, &path, &owner, Some(body)).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "服务器不存在");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.create").await, 0);
            assert_eq!(audit_count(&pool, "node.update").await, 0);

            // 新建：组/路由绑定、面板字段落到 protocol_policy、审计一次。
            let (status, _) = http_request(
                port,
                &route("server/group/save"),
                &owner,
                Some(json!({"name": "保存组"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let (status, _) = http_request(
                port,
                &route("server/route/save"),
                &owner,
                Some(json!({"remarks": "保存路由", "match": ["geosite:ads"], "action": "block"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let group: i64 = db_query("SELECT compat_group_id FROM node_groups")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            let route_id: i64 = db_query("SELECT compat_route_id FROM node_route_rules")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);

            let mut create = base.clone();
            create["group_ids"] = json!([group]);
            create["route_ids"] = json!([route_id]);
            let (status, out) = http_request(port, &path, &owner, Some(create.clone())).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert_eq!(out["message"], "操作成功");
            let row = db_query(
                "SELECT id, compat_node_id, node_kind, name, show, enabled, protocol_policy \
                 FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null()",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            let node: Uuid = row.get("id");
            let compat: i64 = row.get("compat_node_id");
            assert_eq!(row.get::<String, _>("node_kind"), "vless");
            assert_eq!(row.get::<String, _>("name"), "保存节点");
            assert!(!row.get::<bool, _>("show"));
            assert!(row.get::<bool, _>("enabled"));
            let policy: Value = row.get("protocol_policy");
            assert_eq!(policy["host"], "save.example.invalid");
            assert_eq!(policy["port"], "443");
            assert_eq!(policy["server_port"], 8443);
            assert_eq!(policy["rate"], 1.25);
            assert_eq!(policy["tags"], json!(["HK"]));
            assert_eq!(policy["flow"], "xtls-rprx-vision");
            let bound: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_group_memberships \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(bound, 1);
            let routes: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_route_bindings \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(routes, 1);
            assert_eq!(audit_count(&pool, "node.create").await, 1);

            // getNodes 回读：面板字段在顶层、组/路由以兼容 id 字符串数组返回。
            let (status, list) = http_get(port, &route("server/manage/getNodes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            let items = list["data"].as_array().unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["id"], json!(compat));
            assert_eq!(items[0]["host"], "save.example.invalid");
            assert_eq!(items[0]["group_ids"], json!([group.to_string()]));
            assert_eq!(items[0]["route_ids"], json!([route_id.to_string()]));

            // 编辑：同一 id 走 update 分支，名称与组解绑同时生效。
            let mut edit = create.clone();
            edit["id"] = json!(compat);
            edit["name"] = json!("保存节点 2");
            edit["group_ids"] = json!([]);
            let (status, out) = http_request(port, &path, &owner, Some(edit)).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let name: String =
                db_query("SELECT name FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
                    .bind(node)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get(0);
            assert_eq!(name, "保存节点 2");
            let bound: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_group_memberships \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(bound, 0);
            assert_eq!(audit_count(&pool, "node.update").await, 1);

            // 权限：viewer / 匿名 → 403 data=null。
            for headers in [&viewer, &HeaderMap::new()] {
                let mut body = create.clone();
                body["name"] = json!("越权");
                let (status, out) = http_request(port, &path, headers, Some(body)).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.create").await, 1);
            assert_eq!(audit_count(&pool, "node.update").await, 1);
            drop(server);
        },
    )
    .await;
}

// #183 POST server/manage/sort
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_sort_real_loopback_http_contract() {
    with_plugin_env(
        "manage-sort",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/sort", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            let (node_a, compat_a) = seed_node(&pool, "排序-A", 0).await;
            let (node_b, compat_b) = seed_node(&pool, "排序-B", 1).await;

            // 上游 `*.id` / `*.order` 为 numeric；7Board 有意收紧为非负整数数组（见模块注释）。
            for body in [
                json!({}),
                json!({"ids": []}),
                json!({"id": compat_a, "order": 1}),
                json!([{"id": compat_a, "order": -1}]),
                json!([{"id": compat_a, "order": 1.5}]),
                json!([{"id": "abc", "order": 1}]),
                json!([{"id": compat_a, "order": "x"}]),
                json!("not-an-array"),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["message"], "请求格式不正确");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.sort").await, 0);

            // 未知 / 跨租户 id 整批拒绝（有意差异：上游静默忽略）。
            let foreign = seed_foreign_node(&other, "别人的").await;
            for absent in [987654_i64, foreign] {
                let (status, out) = http_request(
                    port,
                    &path,
                    &owner,
                    Some(json!([{"id": compat_a, "order": 3}, {"id": absent, "order": 4}])),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "服务器不存在");
                assert_eq!(out["data"], Value::Null);
            }
            let untouched: Vec<i32> = db_query(
                "SELECT sort FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() \
                 AND id=ANY($1) ORDER BY compat_node_id",
            )
            .bind(vec![node_a, node_b])
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
            assert_eq!(untouched, vec![0, 1]);
            assert_eq!(audit_count(&pool, "node.sort").await, 0);

            // 正常排序：一次写两条，逐目标审计。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!([{"id": compat_a, "order": 9}, {"id": compat_b, "order": 2}])),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert_eq!(out["message"], "操作成功");
            let sorts: Vec<(i64, i32)> = db_query(
                "SELECT compat_node_id, sort FROM logical_nodes \
                 WHERE tenant_id=sevenboard_tenant_or_null() ORDER BY compat_node_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
            assert_eq!(sorts, vec![(compat_a, 9), (compat_b, 2)]);
            assert_eq!(audit_count(&pool, "node.sort").await, 2);

            // 空数组 / 缺少 order 的条目：合法但不写（上游同样返回成功）。
            for body in [json!([]), json!([{"id": compat_a}]), json!([{"order": 1}])] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::OK, "{body}: {out}");
                assert_eq!(out["data"], json!(true));
            }
            assert_eq!(audit_count(&pool, "node.sort").await, 2);

            // 权限：viewer / 匿名 → 403 data=null，排序不变。
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_request(
                    port,
                    &path,
                    headers,
                    Some(json!([{"id": compat_a, "order": 0}])),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            let kept: i32 = db_query(
                "SELECT sort FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
            )
            .bind(node_a)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            assert_eq!(kept, 9);
            assert_eq!(audit_count(&pool, "node.sort").await, 2);
            drop(server);
        },
    )
    .await;
}

// #184 POST server/manage/update
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_update_real_loopback_http_contract() {
    with_plugin_env(
        "manage-update",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/update", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `'id' => 'required|integer'`。
            for body in [json!({}), json!({"id": null}), json!({"id": "abc"}), json!({"id": 1.5})] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["message"], "节点ID不能为空");
                assert_eq!(out["data"], Value::Null);
            }
            // 上游 `show: nullable|integer`、`enabled: nullable|boolean`。
            let (node, compat) = seed_node(&pool, "更新节点", 3).await;
            for (body, message) in [
                (json!({"id": compat, "show": "yes"}), "show 格式有误"),
                (json!({"id": compat, "enabled": "maybe"}), "enabled 格式有误"),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body)).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
                assert_eq!(out["message"], message);
            }
            // 未知 / 跨租户 id → 400「服务器不存在」。
            let foreign = seed_foreign_node(&other, "别人的").await;
            for absent in [987654_i64, foreign] {
                let (status, out) = http_request(
                    port,
                    &path,
                    &owner,
                    Some(json!({"id": absent, "show": 0})),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "服务器不存在");
                assert_eq!(out["data"], Value::Null);
            }
            // 未知机器 → 400「机器不存在」，节点不变。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": compat, "machine_id": 987654})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "机器不存在");
            assert_eq!(audit_count(&pool, "node.update").await, 0);

            // show=0：只改 show，enabled 保持。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": compat, "show": 0}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let row = db_query(
                "SELECT show, enabled, machine_id IS NULL AS detached FROM logical_nodes \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(!row.get::<bool, _>("show"));
            assert!(row.get::<bool, _>("enabled"));
            assert!(row.get::<bool, _>("detached"));

            // enabled=0 + 绑定机器。
            let (machine, _token) = seed_machine(port, &owner, "更新机器").await;
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": compat, "enabled": 0, "machine_id": machine})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let row = db_query(
                "SELECT show, enabled, m.compat_machine_id AS machine FROM logical_nodes n \
                 LEFT JOIN machines m ON m.tenant_id=n.tenant_id AND m.id=n.machine_id \
                 WHERE n.tenant_id=sevenboard_tenant_or_null() AND n.id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(!row.get::<bool, _>("show"));
            assert!(!row.get::<bool, _>("enabled"));
            assert_eq!(row.get::<Option<i64>, _>("machine"), Some(machine));

            // machine_id=null 解绑，其余字段不动。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": compat, "machine_id": null})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let row = db_query(
                "SELECT show, enabled, machine_id IS NULL AS detached FROM logical_nodes \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(!row.get::<bool, _>("show"));
            assert!(!row.get::<bool, _>("enabled"));
            assert!(row.get::<bool, _>("detached"));
            assert_eq!(audit_count(&pool, "node.update").await, 3);

            // 权限：viewer / 匿名 → 403 data=null。
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) =
                    http_request(port, &path, headers, Some(json!({"id": compat, "show": 1}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.update").await, 3);
            drop(server);
        },
    )
    .await;
}

// Controlled legacy/batch traffic mode switch for a whole logical node.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_traffic_mode_real_loopback_http_contract() {
    with_plugin_env(
        "manage-traffic-mode",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("server/manage/trafficMode");
            let (node, compat) = seed_node(&pool, "traffic-mode-node", 0).await;
            let member = Uuid::new_v4();
            db_query(
                "INSERT INTO node_members(tenant_id,id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status,traffic_mode,config_revision) \
                 VALUES(sevenboard_tenant_or_null(),$1,$2,'mode-member','127.0.0.1',46301,$3,'pending','legacy',4)",
            )
            .bind(member)
            .bind(node)
            .bind(vec![7_u8; 32])
            .execute(&pool)
            .await
            .unwrap();
            let revision: i64 = db_query("SELECT desired_revision FROM logical_nodes WHERE id=$1")
                .bind(node)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);

            for body in [
                json!({}),
                json!({"id": compat, "traffic_mode": "bogus"}),
                json!({"id": compat, "traffic_mode": null}),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["data"], Value::Null);
            }

            let foreign = seed_foreign_node(&other, "foreign-traffic-mode").await;
            for absent in [987654_i64, foreign] {
                let (status, out) = http_request(
                    port,
                    &path,
                    &owner,
                    Some(json!({"id": absent, "traffic_mode": "batch_v1"})),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "服务器不存在");
            }

            let (status, out) = http_request(
                port,
                &path,
                &viewer,
                Some(json!({"id": compat, "traffic_mode": "batch_v1"})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_request(
                port,
                &path,
                &HeaderMap::new(),
                Some(json!({"id": compat, "traffic_mode": "batch_v1"})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");

            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": compat, "traffic_mode": "batch_v1"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"]["traffic_mode"], "batch_v1");
            assert_eq!(out["data"]["members"], 1);
            assert_eq!(
                db_query("SELECT traffic_mode FROM node_members WHERE id=$1")
                    .bind(member)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<String, _>(0),
                "batch_v1"
            );
            assert_eq!(
                db_query("SELECT desired_revision FROM logical_nodes WHERE id=$1")
                    .bind(node)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                revision + 1
            );
            let audit: Value = db_query(
                "SELECT details FROM audit_events WHERE action='node.traffic_mode' AND resource_id=$1 ORDER BY id DESC LIMIT 1",
            )
            .bind(node.to_string())
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            assert_eq!(audit["traffic_mode"], "batch_v1");
            assert_eq!(audit["members"], 1);

            // An active heartbeat blocks a protocol switch and leaves the row untouched.
            db_query("UPDATE node_members SET last_seen_at=now() WHERE id=$1")
                .bind(member)
                .execute(&pool)
                .await
                .unwrap();
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": compat, "traffic_mode": "legacy"})),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{out}");
            assert!(out["message"].as_str().unwrap().contains("在线"));
            assert_eq!(
                db_query("SELECT traffic_mode FROM node_members WHERE id=$1")
                    .bind(member)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<String, _>(0),
                "batch_v1"
            );

            // A recent durable batch also blocks the switch even without a heartbeat.
            db_query("UPDATE node_members SET last_seen_at=NULL WHERE id=$1")
                .bind(member)
                .execute(&pool)
                .await
                .unwrap();
            db_query(
                "INSERT INTO traffic_batches(tenant_id,id,node_member_id,node_epoch,first_sequence,last_sequence,payload_sha256,total_up,total_down) \
                 VALUES(sevenboard_tenant_or_null(),$1,$2,$3,1,1,$4,10,20)",
            )
            .bind(Uuid::new_v4())
            .bind(member)
            .bind(Uuid::new_v4())
            .bind(vec![9_u8; 32])
            .execute(&pool)
            .await
            .unwrap();
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": compat, "traffic_mode": "legacy"})),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{out}");
            assert!(out["message"].as_str().unwrap().contains("批次"));

            db_query("UPDATE traffic_batches SET accepted_at=now()-interval '2 minutes'")
                .execute(&pool)
                .await
                .unwrap();
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": compat, "traffic_mode": "legacy"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"]["traffic_mode"], "legacy");
            assert_eq!(
                db_query("SELECT traffic_mode, config_revision FROM node_members WHERE id=$1")
                    .bind(member)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<String, _>(0),
                "legacy"
            );
            assert_eq!(
                db_query("SELECT config_revision FROM node_members WHERE id=$1")
                    .bind(member)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                6
            );
            drop(server);
        },
    )
    .await;
}

// #185 POST server/route/drop
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_route_drop_real_loopback_http_contract() {
    with_plugin_env(
        "route-drop",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("server/route/drop");
            let save = route("server/route/save");

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 drop 没有 validate：`find($request->input('id'))` 为 null → ApiException 400
            // 「路由不存在」。
            for body in [json!({}), json!({"id": null}), json!({"id": "abc"})] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {out}");
                assert_eq!(out["message"], "路由不存在");
            }
            // 未知 / 跨租户 id → 400「路由不存在」，跨租户行保留。
            let foreign_id: i64 = db_query(
                "INSERT INTO node_route_rules(tenant_id,id,remarks,match_rules,action) \
                 VALUES(sevenboard_tenant_or_null(),$1,'别人的路由','[\"geosite:ads\"]','block') \
                 RETURNING compat_route_id",
            )
            .bind(Uuid::new_v4())
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            for absent in [987654_i64, foreign_id] {
                let (status, out) =
                    http_request(port, &path, &owner, Some(json!({"id": absent}))).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "路由不存在");
            }
            let kept: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_route_rules WHERE tenant_id=sevenboard_tenant_or_null()",
            )
            .fetch_one(&other)
            .await
            .unwrap()
            .get("n");
            assert_eq!(kept, 1);
            assert_eq!(audit_count(&pool, "server.route.drop").await, 0);

            // 建两条本租户路由，一条绑在节点上验证级联解除。
            for remarks in ["待删", "绑定中"] {
                let (status, out) = http_request(
                    port,
                    &save,
                    &owner,
                    Some(json!({"remarks": remarks, "match": ["geosite:cn"], "action": "direct"})),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{remarks}: {out}");
            }
            let ids: Vec<i64> = db_query(
                "SELECT compat_route_id FROM node_route_rules \
                 WHERE tenant_id=sevenboard_tenant_or_null() ORDER BY compat_route_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
            assert_eq!(ids.len(), 2);
            let (node, _compat) = seed_node(&pool, "路由节点", 0).await;
            db_query(
                "INSERT INTO node_route_bindings(tenant_id,logical_node_id,route_id,sort) \
                 SELECT sevenboard_tenant_or_null(),$1,id,0 FROM node_route_rules \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND compat_route_id=$2",
            )
            .bind(node)
            .bind(ids[1])
            .execute(&pool)
            .await
            .unwrap();

            // 成功删除：上游 RouteController 返回裸 `{"data":true}`，没有 status/message 字段。
            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": ids[0]}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out, json!({"data": true}));
            let gone: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_route_rules \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND compat_route_id=$1",
            )
            .bind(ids[0])
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(gone, 0);
            assert_eq!(audit_count(&pool, "server.route.drop").await, 1);

            // 重复删除 → 400「路由不存在」，不新增审计。
            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": ids[0]}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "路由不存在");
            assert_eq!(audit_count(&pool, "server.route.drop").await, 1);

            // 绑定中的路由：删除后绑定级联消失。
            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": ids[1]}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let bindings: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_route_bindings \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1",
            )
            .bind(node)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(bindings, 0);
            assert_eq!(audit_count(&pool, "server.route.drop").await, 2);

            // 权限：viewer / 匿名 → 403 data=null。
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) =
                    http_request(port, &path, headers, Some(json!({"id": ids[1]}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "server.route.drop").await, 2);
            drop(server);
        },
    )
    .await;
}

// #186 GET server/route/fetch
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_route_fetch_real_loopback_http_contract() {
    with_plugin_env(
        "route-fetch",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            async fn seed_route(
                pool: &PgPool,
                remarks: &str,
                matches: Value,
                action: &str,
                action_value: Option<&str>,
                sort: i32,
            ) -> i64 {
                db_query(
                    "INSERT INTO node_route_rules(remarks,match_rules,action,action_value,sort) \
                     VALUES($1,$2,$3,$4,$5) RETURNING compat_route_id",
                )
                .bind(remarks)
                .bind(matches)
                .bind(action)
                .bind(action_value)
                .bind(sort)
                .fetch_one(pool)
                .await
                .unwrap()
                .get(0)
            }

            let (port, server) = start_server(&schema).await;
            let path = route("server/route/fetch");
            let (status, control) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {control}");

            // Empty tenant: bare `{data: []}` — no status/message envelope (upstream raw array).
            let (status, empty) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{empty}");
            assert_eq!(empty, json!({"data": []}));

            seed_route(&pool, "直连", json!(["geoip:cn"]), "direct", None, 2).await;
            seed_route(&pool, "屏蔽广告", json!(["geosite:ads", "domain:ads.example"]), "block", None, 0).await;
            seed_route(&pool, "DNS", json!(["geosite:cn"]), "dns", Some("223.5.5.5"), 1).await;
            // Another tenant's route must never surface.
            db_query(
                "INSERT INTO node_route_rules(remarks,match_rules,action) \
                 VALUES('别人的','[\"geosite:ads\"]','block')",
            )
            .execute(&other)
            .await
            .unwrap();

            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out.as_object().unwrap().len(), 1, "bare envelope: {out}");
            let rows = out["data"].as_array().unwrap();
            assert_eq!(rows.len(), 3, "{out}");
            // Ordered by sort (0,1,2) then compat id.
            let remarks: Vec<&str> = rows.iter().map(|r| r["remarks"].as_str().unwrap()).collect();
            assert_eq!(remarks, ["屏蔽广告", "DNS", "直连"]);
            for row in rows {
                let mut keys: Vec<&str> = row.as_object().unwrap().keys().map(String::as_str).collect();
                keys.sort_unstable();
                assert_eq!(
                    keys,
                    ["action", "action_value", "created_at", "id", "match", "remarks", "sort", "updated_at"],
                    "row shape: {row}"
                );
                assert!(row["created_at"].as_i64().is_some(), "{row}");
                assert!(row["updated_at"].as_i64().is_some(), "{row}");
            }
            assert_eq!(rows[0]["match"], json!(["geosite:ads", "domain:ads.example"]));
            assert_eq!(rows[0]["action_value"], Value::Null);
            assert_eq!(rows[1]["action_value"], json!("223.5.5.5"));

            // Permission: viewer holds only `plans`; anonymous has no session.
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            drop(server);
        },
    )
    .await;
}

// #187 POST server/route/save
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_route_save_real_loopback_http_contract() {
    with_plugin_env(
        "route-save",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("server/route/save");
            let (status, control) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {control}");

            // Upstream validate() custom messages, all surfaced at 422 with data=null.
            let cases: Vec<(Value, &str)> = vec![
                (json!({"match": ["a"], "action": "block"}), "备注不能为空"),
                (json!({"remarks": "   ", "match": ["a"], "action": "block"}), "备注不能为空"),
                (json!({"remarks": "x".repeat(101), "match": ["a"], "action": "block"}), "备注最多100个字符"),
                (json!({"remarks": "r", "action": "block"}), "匹配值不能为空"),
                (json!({"remarks": "r", "match": "geosite:cn", "action": "block"}), "匹配值不能为空"),
                (json!({"remarks": "r", "match": [], "action": "block"}), "匹配值不能为空"),
                (json!({"remarks": "r", "match": ["", null, "  "], "action": "block"}), "匹配值不能为空"),
                (json!({"remarks": "r", "match": [42], "action": "block"}), "匹配值格式有误"),
                (json!({"remarks": "r", "match": ["a"]}), "动作类型不能为空"),
                (json!({"remarks": "r", "match": ["a"], "action": "nope"}), "动作类型参数有误"),
                (json!({"remarks": "r", "match": ["a"], "action": "dns"}), "该动作需要填写动作值"),
                (json!({"remarks": "r", "match": ["a"], "action": "proxy"}), "该动作需要填写动作值"),
            ];
            for (body, message) in &cases {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["message"], json!(*message), "{body}: {out}");
                assert_eq!(out["data"], Value::Null);
            }

            // Create with blank/duplicate match entries: dropped and trimmed like array_filter.
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"remarks": "  屏蔽广告  ", "match": ["geosite:ads", "", null, "  domain:ads.example  "], "action": "block"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out, json!({"status":"success","message":"操作成功","data":true,"error":null}));
            // `id: 0` is falsy upstream → create path; action_value stays null for block.
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": 0, "remarks": "DNS", "match": ["geosite:cn"], "action": "dns", "action_value": "223.5.5.5"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");

            let rows = db_query(
                "SELECT compat_route_id AS id, remarks, match_rules, action, action_value, sort \
                 FROM node_route_rules WHERE tenant_id = sevenboard_tenant_or_null() ORDER BY sort, compat_route_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert_eq!(rows[0].get::<String, _>("remarks"), "屏蔽广告");
            assert_eq!(rows[0].get::<Value, _>("match_rules"), json!(["geosite:ads", "domain:ads.example"]));
            assert_eq!(rows[0].get::<String, _>("action"), "block");
            assert_eq!(rows[0].get::<Option<String>, _>("action_value"), None);
            assert_eq!(rows[0].get::<i32, _>("sort"), 0);
            assert_eq!(rows[1].get::<String, _>("remarks"), "DNS");
            assert_eq!(rows[1].get::<Option<String>, _>("action_value"), Some("223.5.5.5".to_owned()));
            assert_eq!(rows[1].get::<i32, _>("sort"), 1);
            let id = rows[0].get::<i64, _>("id");

            // Update by id.
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": id, "remarks": "屏蔽广告2", "match": ["geosite:ads"], "action": "proxy", "action_value": "socks5://127.0.0.1:1080"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let updated = db_query(
                "SELECT remarks, action, action_value FROM node_route_rules WHERE tenant_id = sevenboard_tenant_or_null() AND compat_route_id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(updated.get::<String, _>("remarks"), "屏蔽广告2");
            assert_eq!(updated.get::<String, _>("action"), "proxy");
            assert_eq!(updated.get::<Option<String>, _>("action_value"), Some("socks5://127.0.0.1:1080".to_owned()));

            // Unknown / malformed / cross-tenant ids → 400 路由不存在, nothing written.
            let foreign: i64 = db_query(
                "INSERT INTO node_route_rules(remarks,match_rules,action) \
                 VALUES('别人的','[\"geosite:ads\"]','block') RETURNING compat_route_id",
            )
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            for bad_id in [json!(999999), json!("abc"), json!(foreign)] {
                let (status, out) = http_request(
                    port,
                    &path,
                    &owner,
                    Some(json!({"id": bad_id, "remarks": "x", "match": ["a"], "action": "block"})),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_id}: {out}");
                assert_eq!(out["message"], json!("路由不存在"));
            }
            let foreign_remarks: String = db_query(
                "SELECT remarks FROM node_route_rules WHERE tenant_id = sevenboard_tenant_or_null()",
            )
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            assert_eq!(foreign_remarks, "别人的");
            let total: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_route_rules WHERE tenant_id = sevenboard_tenant_or_null()",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(total, 2);

            // Audit: two creates, one update.
            assert_eq!(audit_count(&pool, "server.route.create").await, 2);
            assert_eq!(audit_count(&pool, "server.route.update").await, 1);

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_request(
                    port,
                    &path,
                    headers,
                    Some(json!({"remarks": "x", "match": ["a"], "action": "block"})),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "server.route.create").await, 2);
            drop(server);
        },
    )
    .await;
}
