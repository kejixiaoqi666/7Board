//! `server/manage/*` batchUpdate/copy/drop/generateEchKey/getNodes real loopback HTTP contracts.
//!
//! Upstream reference (commit 4f48e61a): `V2/Admin/Server/ManageController.php`
//! `{batchUpdate,copy,drop,generateEchKey,getNodes}`. Each contract drives the assembled router
//! on a loopback port against a disposable PostgreSQL schema, so route wiring, envelope shape,
//! permission gate and the resulting authoritative rows are all exercised together.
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

/// A node of another tenant; requests must not see or touch it.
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

/// Minimal standard-alphabet base64 decoder for the ECH PEM payloads (no extra dependency).
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut lookup = [255_u8; 256];
    for (index, byte) in TABLE.iter().enumerate() {
        lookup[*byte as usize] = index as u8;
    }
    let mut out = Vec::new();
    let mut buffer = 0_u32;
    let mut bits = 0_u32;
    for byte in input.bytes().filter(|b| *b != b'=') {
        let value = lookup[byte as usize];
        if value == 255 {
            return None;
        }
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

// #176 POST server/manage/batchUpdate
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_batch_update_real_loopback_http_contract() {
    with_plugin_env(
        "manage-batch-update",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/batchUpdate", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            let (node_a, compat_a) = seed_node(&pool, "批更新-A", 5).await;
            let (node_b, compat_b) = seed_node(&pool, "批更新-B", 6).await;

            // 上游 `ids: required|array|ids.*:integer`，`show: nullable|integer|in:0,1`，
            // `enabled: nullable|boolean`：任一条不满足都是 422。
            for body in [
                json!({}),
                json!({"ids": []}),
                json!({"ids": "1,2"}),
                json!({"ids": ["abc"]}),
                json!({"ids": [1.5]}),
                json!({"ids": [compat_a], "show": 2}),
                json!({"ids": [compat_a], "show": "yes"}),
                json!({"ids": [compat_a], "enabled": "maybe"}),
                json!({"ids": [compat_a], "machine_id": "abc"}),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["message"], "请求格式不正确");
                assert_eq!(out["data"], Value::Null);
            }

            // 只给 ids 没有可更新字段 → 上游 400「没有可更新的字段」。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"ids": [compat_a]}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "没有可更新的字段");
            assert_eq!(out["data"], Value::Null);
            // 显式 null 与缺省同义（上游 array_key_exists + !== null）。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"ids": [compat_a], "show": null, "enabled": null})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "没有可更新的字段");
            assert_eq!(audit_count(&pool, "node.batch_update").await, 0);

            // 缺失/跨租户目标整批拒绝（模块注释记录的有意差异：上游静默忽略未知 id）。
            let foreign = seed_foreign_node(&other, "别人的").await;
            for absent in [i64::MAX, foreign] {
                let (status, out) = http_request(
                    port,
                    &path,
                    &owner,
                    Some(json!({"ids": [compat_a, absent], "show": 0})),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "服务器不存在");
                assert_eq!(out["data"], Value::Null);
            }
            let untouched: Vec<(bool, bool)> = db_query(
                "SELECT show, enabled FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id=ANY($1) ORDER BY compat_node_id",
            )
            .bind(vec![node_a, node_b])
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
            assert_eq!(untouched, vec![(true, true), (true, true)]);
            assert_eq!(audit_count(&pool, "node.batch_update").await, 0);

            // 未知机器 → 400「机器不存在」，整批不写。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"ids": [compat_a], "machine_id": 987654})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "机器不存在");
            assert_eq!(audit_count(&pool, "node.batch_update").await, 0);

            let (machine_compat, _token) = seed_machine(port, &owner, "批更新机器").await;
            // show=0 + enabled=false + 绑定机器。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"ids": [compat_a, compat_b], "show": 0, "enabled": false, "machine_id": machine_compat})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert_eq!(out["message"], "操作成功");
            let rows = db_query(
                "SELECT n.show, n.enabled, m.compat_machine_id AS machine FROM logical_nodes n \
                 LEFT JOIN machines m ON m.tenant_id=n.tenant_id AND m.id=n.machine_id \
                 WHERE n.tenant_id=sevenboard_tenant_or_null() AND n.id=ANY($1) ORDER BY n.compat_node_id",
            )
            .bind(vec![node_a, node_b])
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(rows.len(), 2);
            for row in &rows {
                assert!(!row.get::<bool, _>("show"));
                assert!(!row.get::<bool, _>("enabled"));
                assert_eq!(row.get::<Option<i64>, _>("machine"), Some(machine_compat));
            }
            assert_eq!(audit_count(&pool, "node.batch_update").await, 2);

            // machine_id=null 解绑（上游 `$params['machine_id'] ?: null`），其余字段保持。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"ids": [compat_a], "machine_id": null, "show": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let row = db_query(
                "SELECT show, enabled, machine_id IS NULL AS detached FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
            )
            .bind(node_a)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(row.get::<bool, _>("show"));
            assert!(!row.get::<bool, _>("enabled"));
            assert!(row.get::<bool, _>("detached"));
            assert_eq!(audit_count(&pool, "node.batch_update").await, 3);

            // 权限：viewer / 匿名 → 403 data=null，不写不审计。
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_request(
                    port,
                    &path,
                    headers,
                    Some(json!({"ids": [compat_a], "show": 0})),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.batch_update").await, 3);
            drop(server);
        },
    )
    .await;
}

// #177 POST server/manage/copy
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_copy_real_loopback_http_contract() {
    with_plugin_env(
        "manage-copy",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/copy", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `Server::find($request->input('id'))` 无 validate：缺省/非数字/未知 id 都是
            // 400202「服务器不存在」（400）。
            let foreign = seed_foreign_node(&other, "别人的").await;
            for body in [
                json!({}),
                json!({"id": null}),
                json!({"id": "abc"}),
                json!({"id": 0}),
                json!({"id": 987654}),
                json!({"id": foreign}),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {out}");
                assert_eq!(out["message"], "服务器不存在");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.copy").await, 0);
            let count: i64 = db_query("SELECT count(*)::bigint AS n FROM logical_nodes")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(count, 0, "rejected copies must not create rows");

            // 源节点：策略含敏感字段、协议、组、路由、成员、证书、流量基线。
            let (source, compat) = seed_node(&pool, "复制源", 3).await;
            db_query(
                "UPDATE logical_nodes SET enabled=true, show=true, protocol_policy=$2 WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
            )
            .bind(source)
            .bind(json!({"host":"copy.example.invalid","server_port":8443,
                "tls":{"private_key":"fixture-only","secret_ref":"env:TEST","server_name":"tls.example.invalid"}}))
            .execute(&pool)
            .await
            .unwrap();
            db_query(
                "INSERT INTO node_protocols(tenant_id,id,logical_node_id,protocol,enabled,config) VALUES(sevenboard_tenant_or_null(),$1,$2,'vless',true,$3)",
            )
            .bind(Uuid::new_v4())
            .bind(source)
            .bind(json!({"port":443,"tls":{"private_key":"fixture-only","secret_ref":"env:TEST"}}))
            .execute(&pool)
            .await
            .unwrap();
            let group = Uuid::new_v4();
            db_query("INSERT INTO node_groups(tenant_id,id,name) VALUES(sevenboard_tenant_or_null(),$1,'复制组')")
                .bind(group).execute(&pool).await.unwrap();
            db_query("INSERT INTO node_group_memberships(tenant_id,group_id,logical_node_id) VALUES(sevenboard_tenant_or_null(),$1,$2)")
                .bind(group).bind(source).execute(&pool).await.unwrap();
            let route_rule = Uuid::new_v4();
            db_query("INSERT INTO node_route_rules(tenant_id,id,remarks,match_rules,action,action_value) VALUES(sevenboard_tenant_or_null(),$1,'复制路由','[\"domain:example.invalid\"]','proxy','out')")
                .bind(route_rule).execute(&pool).await.unwrap();
            db_query("INSERT INTO node_route_bindings(tenant_id,logical_node_id,route_id,sort) VALUES(sevenboard_tenant_or_null(),$1,$2,1)")
                .bind(source).bind(route_rule).execute(&pool).await.unwrap();
            db_query("INSERT INTO node_members(tenant_id,id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status) VALUES(sevenboard_tenant_or_null(),$1,$2,'copy-member','localhost',443,$3,'online')")
                .bind(Uuid::new_v4()).bind(source).bind(vec![1_u8;32]).execute(&pool).await.unwrap();
            db_query("INSERT INTO node_certificates(tenant_id,id,logical_node_id,subject,secret_ref,state,revision) VALUES(sevenboard_tenant_or_null(),$1,$2,'copy.example.invalid','env:TEST_CERT','valid',1)")
                .bind(Uuid::new_v4()).bind(source).execute(&pool).await.unwrap();
            db_query("INSERT INTO node_traffic_reset_baselines(tenant_id,logical_node_id,baseline_up_bytes,baseline_down_bytes) VALUES(sevenboard_tenant_or_null(),$1,11,22)")
                .bind(source).execute(&pool).await.unwrap();

            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": compat}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));

            let row = db_query(
                "SELECT id, compat_node_id, name, enabled, show, protocol_policy FROM logical_nodes \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND id<>$1",
            )
            .bind(source)
            .fetch_one(&pool)
            .await
            .unwrap();
            let copied: Uuid = row.get("id");
            assert_ne!(copied, source);
            assert_ne!(row.get::<i64, _>("compat_node_id"), compat);
            let name: String = row.get("name");
            assert!(name.starts_with("复制源"), "copy keeps the source name prefix: {name}");
            assert!(name.contains(&copied.to_string()), "suffix carries the new id: {name}");
            // 有意差异（模块注释记录）：副本隐藏且禁用，防止复制后立刻对用户可见。
            assert!(!row.get::<bool, _>("show"));
            assert!(!row.get::<bool, _>("enabled"));
            // 有意差异：内嵌敏感字段直接移除，secret_ref 指针保留。
            let policy: Value = row.get("protocol_policy");
            assert_eq!(
                policy,
                json!({"host":"copy.example.invalid","server_port":8443,
                    "tls":{"secret_ref":"env:TEST","server_name":"tls.example.invalid"}})
            );

            for (table, expected) in [("node_protocols", 1_i64), ("node_group_memberships", 1), ("node_route_bindings", 1)] {
                let n: i64 = db_query(&format!(
                    "SELECT count(*)::bigint AS n FROM {table} WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1"
                ))
                .bind(copied)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
                assert_eq!(n, expected, "{table} must be copied");
            }
            // 成员/证书/流量基线不复制（模块注释记录的有意差异）。
            for table in ["node_members", "node_certificates", "node_traffic_reset_baselines"] {
                let n: i64 = db_query(&format!(
                    "SELECT count(*)::bigint AS n FROM {table} WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1"
                ))
                .bind(copied)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
                assert_eq!(n, 0, "{table} must not be copied");
            }
            let protocols: Value = db_query(
                "SELECT config FROM node_protocols WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1",
            )
            .bind(copied)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("config");
            assert_eq!(protocols, json!({"port":443,"tls":{"secret_ref":"env:TEST"}}));

            let details: Value = db_query(
                "SELECT details FROM audit_events WHERE action='node.copy' ORDER BY id DESC LIMIT 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("details");
            assert_eq!(details["source_id"], json!(source));
            assert_eq!(details["protocols_copied"], json!(1));
            assert_eq!(audit_count(&pool, "node.copy").await, 1);

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_request(port, &path, headers, Some(json!({"id": compat}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.copy").await, 1);
            let total: i64 = db_query("SELECT count(*)::bigint AS n FROM logical_nodes")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(total, 2, "denied copies must not create rows");
            drop(server);
        },
    )
    .await;
}

// #178 POST server/manage/drop
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_drop_real_loopback_http_contract() {
    with_plugin_env(
        "manage-drop",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/drop", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `validate(['id' => 'required|integer'])` → 缺失/非整数 422。
            for body in [json!({}), json!({"id": null}), json!({"id": "abc"}), json!({"id": 1.5})] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["message"], "请求格式不正确");
                assert_eq!(out["data"], Value::Null);
            }
            // 未知/跨租户 id → 400202「服务器不存在」。
            let foreign = seed_foreign_node(&other, "别人的").await;
            for absent in [987654_i64, foreign] {
                let (status, out) =
                    http_request(port, &path, &owner, Some(json!({"id": absent}))).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "服务器不存在");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.drop").await, 0);
            let foreign_kept: i64 =
                db_query("SELECT count(*)::bigint AS n FROM logical_nodes WHERE compat_node_id=$1")
                    .bind(foreign)
                    .fetch_one(&other)
                    .await
                    .unwrap()
                    .get("n");
            assert_eq!(foreign_kept, 1);

            // 普通节点：200 true，行消失，逐节点审计。
            let (plain, plain_compat) = seed_node(&pool, "待删", 1).await;
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": plain_compat}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert_eq!(out["message"], "操作成功");
            let gone: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
            )
            .bind(plain)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(gone, 0);
            assert_eq!(audit_count(&pool, "node.drop").await, 1);

            // 重置过流量的节点也必须能删：基线是 0017 的 ON DELETE RESTRICT 外键，
            // 上游没有这张表，因此 drop 在同一事务内先删基线（模块注释记录的有意差异）。
            let (reset, reset_compat) = seed_node(&pool, "已重置", 2).await;
            db_query("INSERT INTO node_traffic_reset_baselines(tenant_id,logical_node_id,baseline_up_bytes,baseline_down_bytes) VALUES(sevenboard_tenant_or_null(),$1,7,8)")
                .bind(reset).execute(&pool).await.unwrap();
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": reset_compat}))).await;
            assert_eq!(status, StatusCode::OK, "reset node must stay deletable: {out}");
            assert_eq!(out["data"], json!(true));
            let leftovers: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM node_traffic_reset_baselines WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1",
            )
            .bind(reset)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(leftovers, 0, "baseline must be removed with the node");
            assert_eq!(audit_count(&pool, "node.drop").await, 2);

            // 重复删除已消失的 id → 400「服务器不存在」，不再新增审计。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": plain_compat}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "服务器不存在");
            assert_eq!(audit_count(&pool, "node.drop").await, 2);

            for headers in [&viewer, &HeaderMap::new()] {
                let (_, kept) = seed_node(&pool, "权限保留", 4).await;
                let (status, out) =
                    http_request(port, &path, headers, Some(json!({"id": kept}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
                let alive: i64 = db_query(
                    "SELECT count(*)::bigint AS n FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND compat_node_id=$1",
                )
                .bind(kept)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
                assert_eq!(alive, 1);
            }
            assert_eq!(audit_count(&pool, "node.drop").await, 2);
            drop(server);
        },
    )
    .await;
}

// #179 GET server/manage/generateEchKey
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_generate_ech_key_real_loopback_http_contract() {
    with_plugin_env(
        "manage-ech",
        |schema, pool, _other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let base = format!("{}/generateEchKey", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 GET，`public_name` 缺省 'ech.example.com'，长度 1..253，否则 ApiException(400)。
            let (status, out) = http_get(port, &base, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success");
            let key = out["data"]["key"].as_str().expect("key pem");
            let config = out["data"]["config"].as_str().expect("config pem");
            assert!(key.starts_with("-----BEGIN ECH KEYS-----"));
            assert!(key.trim_end().ends_with("-----END ECH KEYS-----"));
            assert!(config.starts_with("-----BEGIN ECH CONFIGS-----"));
            assert!(config.trim_end().ends_with("-----END ECH CONFIGS-----"));
            assert_ne!(key, config);
            // 默认 public_name 出现在 ECHConfigContents 里（服务端名以长度前缀 + 明文字节编码）。
            let body: String = config
                .lines()
                .filter(|line| !line.starts_with("-----"))
                .collect::<Vec<_>>()
                .join("");
            let decoded = base64_decode(&body).expect("config base64 decodes");
            assert!(
                decoded.windows(15).any(|w| w == b"ech.example.com"),
                "default public_name must be embedded in the ECH config"
            );

            // 显式 public_name 出现在配置里，且每次调用生成不同密钥。
            let (status, out) = http_get(port, &format!("{base}?public_name=node.example.invalid"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let second_key = out["data"]["key"].as_str().unwrap();
            assert_ne!(second_key, key, "each call must mint a fresh key pair");
            let second_body: String = out["data"]["config"]
                .as_str()
                .unwrap()
                .lines()
                .filter(|line| !line.starts_with("-----"))
                .collect::<Vec<_>>()
                .join("");
            let decoded = base64_decode(&second_body).expect("config base64 decodes");
            assert!(decoded.windows(20).any(|w| w == b"node.example.invalid"));

            // 空值与超长（254 字节）都是 400 + 上游原文文案。
            for query in [format!("{base}?public_name="), format!("{base}?public_name={}", "a".repeat(254))] {
                let (status, out) = http_get(port, &query, &owner).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
                assert_eq!(out["message"], "public_name must be a valid domain (1-253 bytes)");
                assert_eq!(out["data"], Value::Null);
            }

            // 审计只记 public_name，不含任何密钥材料。
            let rows = db_query(
                "SELECT details FROM audit_events WHERE action='server.generate_ech_key' ORDER BY id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(rows.len(), 2, "only successful generations are audited");
            assert_eq!(rows[0].get::<Value, _>("details"), json!({"public_name":"ech.example.com"}));
            assert_eq!(rows[1].get::<Value, _>("details"), json!({"public_name":"node.example.invalid"}));
            for row in &rows {
                let text = row.get::<Value, _>("details").to_string();
                assert!(!text.contains("ECH KEYS") && !text.contains("BEGIN"));
            }

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &base, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "server.generate_ech_key").await, 2);
            drop(server);
        },
    )
    .await;
}

// #180 GET server/manage/getNodes
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_get_nodes_real_loopback_http_contract() {
    with_plugin_env(
        "manage-get-nodes",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/getNodes", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 空租户：200 + 空数组（上游 getAllServers() 的 Collection 序列化为 []）。
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success");
            assert_eq!(out["data"], json!([]));

            let (_parent, parent_compat) = seed_node(&pool, "父节点", 2).await;
            let (child, child_compat) = seed_node(&pool, "子节点", 1).await;
            db_query(
                "UPDATE logical_nodes SET parent_id=(SELECT id FROM logical_nodes WHERE compat_node_id=$2), \
                 protocol_policy=$3, show=false, enabled=false \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
            )
            .bind(child)
            .bind(parent_compat)
            .bind(json!({"host":"edge.example.invalid","port":"443","server_port":8443,"rate":1.5,
                "tags":["JP"],"password":"fixture-secret","tls":{"private_key":"fixture-key"}}))
            .execute(&pool)
            .await
            .unwrap();
            let group = Uuid::new_v4();
            let group_compat: i64 = db_query(
                "INSERT INTO node_groups(tenant_id,id,name) VALUES(sevenboard_tenant_or_null(),$1,'HK') RETURNING compat_group_id",
            )
            .bind(group)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            db_query("INSERT INTO node_group_memberships(tenant_id,group_id,logical_node_id) VALUES(sevenboard_tenant_or_null(),$1,$2)")
                .bind(group).bind(child).execute(&pool).await.unwrap();
            let route_rule = Uuid::new_v4();
            let route_compat: i64 = db_query(
                "INSERT INTO node_route_rules(tenant_id,id,remarks,match_rules,action,action_value) VALUES(sevenboard_tenant_or_null(),$1,'ads','[\"geosite:ads\"]','block',NULL) RETURNING compat_route_id",
            )
            .bind(route_rule)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            db_query("INSERT INTO node_route_bindings(tenant_id,logical_node_id,route_id,sort) VALUES(sevenboard_tenant_or_null(),$1,$2,0)")
                .bind(child).bind(route_rule).execute(&pool).await.unwrap();
            seed_foreign_node(&other, "别人的").await;

            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success");
            let nodes = out["data"].as_array().expect("array");
            // 上游 orderBy('sort')：sort=1 的子节点在前。
            assert_eq!(nodes.len(), 2, "tenant isolation: {out}");
            assert_eq!(nodes[0]["id"], json!(child_compat));
            assert_eq!(nodes[0]["name"], json!("子节点"));
            assert_eq!(nodes[0]["type"], json!("vless"));
            assert_eq!(nodes[0]["show"], json!(false));
            assert_eq!(nodes[0]["enabled"], json!(false));
            assert_eq!(nodes[0]["sort"], json!(1));
            // 上游 `$item['groups'] = ServerGroup::whereIn('id', group_ids)->get(['name','id'])`。
            assert_eq!(nodes[0]["groups"][0]["name"], json!("HK"));
            assert_eq!(nodes[0]["groups"][0]["id"], json!(group_compat));
            assert_eq!(nodes[0]["group_ids"], json!([group_compat.to_string()]));
            assert_eq!(nodes[0]["route_ids"], json!([route_compat.to_string()]));
            assert_eq!(nodes[0]["parent_id"], json!(parent_compat));
            assert_eq!(nodes[0]["parent"]["name"], json!("父节点"));
            assert_eq!(nodes[1]["id"], json!(parent_compat));
            assert_eq!(nodes[1]["parent"], Value::Null);
            // 有意差异（模块注释记录）：敏感叶子按 [REDACTED] 脱敏，绝不回显明文。
            assert_eq!(nodes[0]["protocol_settings"]["password"], json!("[REDACTED]"));
            assert_eq!(nodes[0]["protocol_settings"]["tls"]["private_key"], json!("[REDACTED]"));
            assert_eq!(nodes[0]["host"], json!("edge.example.invalid"));
            assert_eq!(nodes[0]["server_port"], json!(8443));
            let text = out.to_string();
            assert!(!text.contains("fixture-secret") && !text.contains("fixture-key"));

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
