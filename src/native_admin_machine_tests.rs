//! `server/machine/*` (upstream MachineController) incl. hashed show-once token lifecycle.
use super::admin_notice_tests::audit_count;
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::admin_plugin_tests::{http_get, http_request, route, start_server, with_plugin_env};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::*;
use axum::body::Bytes;
use axum::extract::RawQuery;
use futures_util::FutureExt;

fn b(v: Value) -> Bytes {
    Bytes::from(v.to_string())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machine_name_matches_upstream_255_char_limit() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let outcome = std::panic::AssertUnwindSafe(async {
        let owner = session(
            &pool,
            seed_admin(&pool).await,
            "machine-name-boundary",
            json!(["owner"]),
        )
        .await;
        let name = "a".repeat(255);
        let (status, created) = body(
            xboard_admin_machine_save(State(state(&pool)), owner.clone(), b(json!({"name":name})))
                .await,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "255-char upstream-valid machine name rejected: {created}"
        );
        let id = created["data"]["id"].as_i64().expect("machine id");
        let updated = "b".repeat(200);
        let (status, result) = body(
            xboard_admin_machine_save(
                State(state(&pool)),
                owner.clone(),
                b(json!({"id":id,"name":updated})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "200-char update rejected: {result}");
        assert_eq!(result["data"], true);
        let (status, list) =
            body(xboard_admin_machine_fetch(State(state(&pool)), owner.clone()).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["data"][0]["name"], updated);
        let (status, _) = body(
            xboard_admin_machine_save(
                State(state(&pool)),
                owner,
                b(json!({"name":"c".repeat(256)})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    })
    .catch_unwind()
    .await;
    drop_env(admin_pool, schema, vec![pool, other]).await;
    assert!(
        outcome.is_ok(),
        "machine name boundary test failed after cleanup"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machines_crud_token_show_once_detach_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "machine-owner", json!(["owner"])).await;
    let st = || State(state(&pool));
    let q = |id: i64| RawQuery(Some(format!("id={id}")));

    let (status, _) =
        body(xboard_admin_machine_save(st(), owner.clone(), b(json!({"name": ""}))).await).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, v) = body(
        xboard_admin_machine_save(
            st(),
            owner.clone(),
            b(json!({"name": "东京-1", "notes": "n"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let id = v["data"]["id"].as_i64().unwrap();
    let token = v["data"]["token"].as_str().unwrap().to_owned();
    assert_eq!(token.len(), 48);
    assert!(
        v["data"]["install_command"]
            .as_str()
            .unwrap()
            .contains(&format!("--machine-id {id}"))
    );

    // Only the hash is stored; no plaintext at rest after creation.
    let row = db_query("SELECT token_hash, token_pending FROM machines WHERE compat_machine_id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        row.get::<Option<Vec<u8>>, _>(0),
        Some(Sha256::digest(token.as_bytes()).to_vec())
    );
    assert_eq!(row.get::<Option<String>, _>(1), None);
    let leaked: i64 = db_query(
        "SELECT count(*)::bigint FROM audit_events WHERE details::text LIKE '%' || $1 || '%'",
    )
    .bind(&token)
    .fetch_one(&pool)
    .await
    .unwrap()
    .get(0);
    assert_eq!(leaked, 0);

    // getToken without a pending token cannot recover it.
    let (status, v) = body(xboard_admin_machine_get_token(st(), owner.clone(), q(id)).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");

    // resetToken rotates; first reveal shows it, second does not.
    let (status, v) =
        body(xboard_admin_machine_reset_token(st(), owner.clone(), b(json!({"id": id}))).await)
            .await;
    assert_eq!(status, StatusCode::OK);
    let rotated = v["data"]["token"].as_str().unwrap().to_owned();
    assert_ne!(rotated, token);
    let hash: Vec<u8> = db_query("SELECT token_hash FROM machines WHERE compat_machine_id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(hash, Sha256::digest(rotated.as_bytes()).to_vec());
    let (status, v) =
        body(xboard_admin_machine_install_command(st(), owner.clone(), q(id)).await).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v["data"]["command"].as_str().unwrap().contains(&rotated));
    let (status, _) = body(xboard_admin_machine_get_token(st(), owner.clone(), q(id)).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    body(xboard_admin_machine_reset_token(st(), owner.clone(), b(json!({"id": id}))).await).await;
    let (status, v) = body(xboard_admin_machine_get_token(st(), owner.clone(), q(id)).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["data"]["token"].as_str().unwrap().len(), 48);
    let pending: Option<String> =
        db_query("SELECT token_pending FROM machines WHERE compat_machine_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
    assert_eq!(pending, None);

    // Update and fetch.
    let (status, _) = body(
        xboard_admin_machine_save(
            st(),
            owner.clone(),
            b(json!({"id": id, "name": "东京-2", "is_active": 0})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, list) = body(xboard_admin_machine_fetch(st(), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["data"][0]["name"], "东京-2");
    assert_eq!(list["data"][0]["is_active"], false);
    assert_eq!(list["data"][0]["notes"], "n");
    assert!(list["data"][0].get("token").is_none());

    // Drop detaches nodes.
    let node = Uuid::new_v4();
    db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind,machine_id) SELECT sevenboard_tenant_or_null(),$1,'n','vless',id FROM machines WHERE compat_machine_id=$2").bind(node).bind(id).execute(&pool).await.unwrap();
    let (_, list) = body(xboard_admin_machine_fetch(st(), owner.clone()).await).await;
    assert_eq!(list["data"][0]["servers_count"], 1);
    let (status, _) =
        body(xboard_admin_machine_drop(st(), owner.clone(), b(json!({"id": id}))).await).await;
    assert_eq!(status, StatusCode::OK);
    let m: Option<Uuid> = db_query("SELECT machine_id FROM logical_nodes WHERE id=$1")
        .bind(node)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(m, None);
    let (status, _) =
        body(xboard_admin_machine_drop(st(), owner.clone(), b(json!({"id": id}))).await).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let audits: i64 = db_query("SELECT count(*)::bigint FROM audit_events WHERE resource_type='machine' AND actor_admin_id=$1").bind(admin).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(audits, 7);

    let viewer = session(
        &pool,
        seed_admin_named(&pool).await,
        "machine-viewer",
        json!(["users.manage"]),
    )
    .await;
    let (status, _) = body(xboard_admin_machine_fetch(st(), viewer.clone()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) =
        body(xboard_admin_machine_reset_token(st(), viewer.clone(), b(json!({"id": id}))).await)
            .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_machine_save(State(state(&other)), owner.clone(), b(json!({"name": "x"})))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}

// ---------------------------------------------------------------------------------------------
// Per-route loopback contracts for `server/machine/*` (#166 drop, #167 fetch, #168 getToken,
// #169 history, #170 installCommand). 上游对照：V2/Admin/Server/MachineController 同名方法。
// 有意差异（模块注释已记录）：权限收紧为 owner 且回 passport 403 envelope；token 只存
// SHA-256 并以 token_pending 实现 show-once；drop 在同一事务内解除成员/节点绑定并清采样。
// ---------------------------------------------------------------------------------------------

fn machine_route() -> String {
    route("server/machine")
}

pub(super) async fn seed_machine(port: u16, owner: &HeaderMap, name: &str) -> (i64, String) {
    let (status, out) = http_request(
        port,
        &format!("{}/save", machine_route()),
        owner,
        Some(json!({"name": name, "notes": "n"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "seed machine {name}: {out}");
    (
        out["data"]["id"].as_i64().expect("machine id"),
        out["data"]["token"].as_str().expect("plaintext token").to_owned(),
    )
}

// #166 POST server/machine/drop
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machine_drop_real_loopback_http_contract() {
    with_plugin_env(
        "machine-drop",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/drop", machine_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `required|exists:v2_server_machine,id` → 422「机器不存在」。
            for body in [json!({}), json!({"id": 99999}), json!({"id": "abc"})] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["message"], "机器不存在");
                assert_eq!(out["data"], Value::Null);
            }

            let (id, _token) = seed_machine(port, &owner, "东京-1").await;
            // 关联一个节点与一个成员，以及两条采样：drop 必须整块清理。
            let node = Uuid::new_v4();
            db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind,machine_id) SELECT sevenboard_tenant_or_null(),$1,'n','vless',id FROM machines WHERE compat_machine_id=$2")
                .bind(node).bind(id).execute(&pool).await.unwrap();
            let member = Uuid::new_v4();
            db_query("INSERT INTO node_members(tenant_id,id,logical_node_id,machine_id,member_key,endpoint_host,endpoint_port,report_token_hash,status) SELECT sevenboard_tenant_or_null(),$1,$2,id,$3,'localhost',443,$4,'online' FROM machines WHERE compat_machine_id=$5")
                .bind(member).bind(node).bind(member.to_string()).bind(vec![0_u8;32]).bind(id).execute(&pool).await.unwrap();
            db_query("INSERT INTO machine_load_samples(tenant_id,machine_id,cpu_usage_percent,memory_total_bytes,memory_used_bytes,disk_total_bytes,disk_used_bytes,upload_bytes_per_second,download_bytes_per_second) SELECT sevenboard_tenant_or_null(),id,1.5,100,10,200,20,5,6 FROM machines WHERE compat_machine_id=$1")
                .bind(id).execute(&pool).await.unwrap();
            let (rev_before, node_id): (i64, Uuid) =
                db_query("SELECT desired_revision, id FROM logical_nodes WHERE id=$1")
                    .bind(node)
                    .fetch_one(&pool)
                    .await
                    .map(|r| (r.get(0), r.get(1)))
                    .unwrap();

            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": id}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert_eq!(out["message"], "操作成功");

            // 节点保留但解绑并推进 desired_revision（上游只置 null；版本推进是本实现的同步需要）。
            let (machine_after, rev_after): (Option<Uuid>, i64) =
                db_query("SELECT machine_id, desired_revision FROM logical_nodes WHERE id=$1")
                    .bind(node_id)
                    .fetch_one(&pool)
                    .await
                    .map(|r| (r.get(0), r.get(1)))
                    .unwrap();
            assert_eq!(machine_after, None);
            assert_eq!(rev_after, rev_before + 1);
            let members: i64 = db_query("SELECT count(*)::bigint AS n FROM node_members WHERE id=$1 AND machine_id IS NULL")
                .bind(member).fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(members, 1, "member must be detached, not deleted");
            let samples: i64 = db_query("SELECT count(*)::bigint AS n FROM machine_load_samples")
                .fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(samples, 0);
            let machines: i64 = db_query("SELECT count(*)::bigint AS n FROM machines")
                .fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(machines, 0);

            // 审计记录被解绑的节点数，且不含 token。
            let details: Value = db_query("SELECT details FROM audit_events WHERE action='machine.drop' ORDER BY id DESC LIMIT 1")
                .fetch_one(&pool).await.unwrap().get("details");
            assert_eq!(details["detached_nodes"], 1, "{details}");
            assert_eq!(audit_count(&pool, "machine.drop").await, 1);

            // 重复删除：上游 exists 校验失败 → 422。
            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": id}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "机器不存在");
            assert_eq!(audit_count(&pool, "machine.drop").await, 1);

            // 权限：无 owner / 匿名 → 403 data=null，且不删任何行。
            let (other_id, _) = seed_machine(port, &owner, "大阪-1").await;
            let (status, out) = http_request(port, &path, &viewer, Some(json!({"id": other_id}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) =
                http_request(port, &path, &HeaderMap::new(), Some(json!({"id": other_id}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            let left: i64 = db_query("SELECT count(*)::bigint AS n FROM machines")
                .fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(left, 1, "denied drops must not delete");
            drop(server);

            // 跨租户：另一租户的机器不可见，也不可删。
            let foreign: i64 = db_query(
                "INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'other','env:SEVENBOARD_MACHINE_TEST') RETURNING compat_machine_id",
            )
            .bind(Uuid::new_v4())
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": foreign}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "机器不存在");
            let kept: i64 = db_query("SELECT count(*)::bigint AS n FROM machines WHERE compat_machine_id=$1")
                .bind(foreign).fetch_one(&other).await.unwrap().get("n");
            assert_eq!(kept, 1);
            drop(server);
        },
    )
    .await;
}

// #167 GET server/machine/fetch
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machine_fetch_real_loopback_http_contract() {
    with_plugin_env(
        "machine-fetch",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/fetch", machine_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 空租户：上游 `->get()->map(...)` → data 为空数组。
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!([]));

            let (first, _) = seed_machine(port, &owner, "东京-1").await;
            let (second, _) = seed_machine(port, &owner, "大阪-2").await;
            let node = Uuid::new_v4();
            db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind,machine_id) SELECT sevenboard_tenant_or_null(),$1,'n','vless',id FROM machines WHERE compat_machine_id=$2")
                .bind(node).bind(first).execute(&pool).await.unwrap();

            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let rows = out["data"].as_array().expect("machines array");
            assert_eq!(rows.len(), 2, "{out}");
            // 上游 `orderBy('id')`：按兼容 ID 升序。
            assert_eq!(rows[0]["id"], first);
            assert_eq!(rows[1]["id"], second);
            let row = &rows[0];
            assert_eq!(row["name"], "东京-1");
            assert_eq!(row["notes"], "n");
            assert_eq!(row["is_active"], true);
            assert_eq!(row["last_seen_at"], Value::Null);
            assert_eq!(row["load_status"], json!({}));
            assert_eq!(row["servers_count"], 1, "{row}");
            assert_eq!(rows[1]["servers_count"], 0);
            assert!(row["created_at"].is_i64(), "epoch seconds: {row}");
            assert!(row["updated_at"].is_i64(), "epoch seconds: {row}");
            // 上游 `$hidden = ['token']`：列表永不回 token；本实现额外给出 has_token/token_pending。
            assert!(row.get("token").is_none(), "{row}");
            assert_eq!(row["has_token"], true);
            assert_eq!(row["token_pending"], false);

            // 读取不写审计。
            assert_eq!(audit_count(&pool, "machine.update").await, 0);
            let (status, _) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(audit_count(&pool, "machine.update").await, 0);

            // 权限：无 owner / 匿名 → 403 data=null。
            let (status, out) = http_get(port, &path, &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_get(port, &path, &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);

            // 跨租户：另一租户的机器不出现在本租户列表。
            db_query("INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'other','env:SEVENBOARD_MACHINE_TEST')")
                .bind(Uuid::new_v4()).execute(&other).await.unwrap();
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"].as_array().unwrap().len(), 2, "{out}");
            drop(server);
        },
    )
    .await;
}

// #168 GET server/machine/getToken
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machine_get_token_real_loopback_http_contract() {
    with_plugin_env(
        "machine-get-token",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let base = format!("{}/getToken", machine_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `required|exists` → 422；缺参与未知 id 同一文案。
            for query in ["", "?id=99999", "?id=abc"] {
                let (status, out) = http_get(port, &format!("{base}{query}"), &owner).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {out}");
                assert_eq!(out["message"], "机器不存在");
                assert_eq!(out["data"], Value::Null);
            }

            let (id, created_token) = seed_machine(port, &owner, "东京-1").await;
            // 有意差异：创建后不落明文，未重置过就没有可展示的 token（上游会永远回明文）。
            let (status, out) = http_get(port, &format!("{base}?id={id}"), &owner).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], TOKEN_GONE);
            assert_eq!(out["data"], Value::Null);
            assert_eq!(audit_count(&pool, "machine.token.reveal").await, 0);

            // resetToken 后首次展示即消耗；第二次回 400。
            let (status, out) = http_request(
                port,
                &format!("{}/resetToken", machine_route()),
                &owner,
                Some(json!({"id": id})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let rotated = out["data"]["token"].as_str().unwrap().to_owned();
            assert_eq!(rotated.len(), 48);
            assert_ne!(rotated, created_token);
            let (status, out) = http_get(port, &format!("{base}?id={id}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"]["token"], rotated);
            assert_eq!(audit_count(&pool, "machine.token.reveal").await, 1);
            let pending: Option<String> =
                db_query("SELECT token_pending FROM machines WHERE compat_machine_id=$1")
                    .bind(id).fetch_one(&pool).await.unwrap().get(0);
            assert_eq!(pending, None, "reveal must clear token_pending");
            // 明文只在这次响应里出现，审计与库内都没有。
            let leaked: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM audit_events WHERE details::text LIKE '%' || $1 || '%'",
            )
            .bind(&rotated).fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(leaked, 0);
            let (status, out) = http_get(port, &format!("{base}?id={id}"), &owner).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], TOKEN_GONE);

            // 权限：viewer / 匿名 → 403，且不消耗 pending。
            db_query("UPDATE machines SET token_pending='PENDINGFIXTURE0000000000000000000000000000000000' WHERE compat_machine_id=$1")
                .bind(id).execute(&pool).await.unwrap();
            let (status, out) = http_get(port, &format!("{base}?id={id}"), &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_get(port, &format!("{base}?id={id}"), &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            let pending: Option<String> =
                db_query("SELECT token_pending FROM machines WHERE compat_machine_id=$1")
                    .bind(id).fetch_one(&pool).await.unwrap().get(0);
            assert_eq!(pending.as_deref(), Some("PENDINGFIXTURE0000000000000000000000000000000000"));
            db_query("UPDATE machines SET token_pending=NULL WHERE compat_machine_id=$1")
                .bind(id).execute(&pool).await.unwrap();
            drop(server);

            // 跨租户：另一租户的机器 id 在本租户是「机器不存在」，且不改动对方行。
            let foreign: i64 = db_query(
                "INSERT INTO machines(tenant_id,id,name,secret_ref,token_hash,token_pending) VALUES(sevenboard_tenant_or_null(),$1,'other','env:SEVENBOARD_MACHINE_TEST',decode(repeat('0a',32),'hex'),'FOREIGNPENDING0000000000000000000000000000000000') RETURNING compat_machine_id",
            )
            .bind(Uuid::new_v4()).fetch_one(&other).await.unwrap().get(0);
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_get(port, &format!("{base}?id={foreign}"), &owner).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "机器不存在");
            let pending: Option<String> =
                db_query("SELECT token_pending FROM machines WHERE compat_machine_id=$1")
                    .bind(foreign).fetch_one(&other).await.unwrap().get(0);
            assert_eq!(pending.as_deref(), Some("FOREIGNPENDING0000000000000000000000000000000000"));
            drop(server);
        },
    )
    .await;
}

// #169 GET server/machine/history
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machine_history_real_loopback_http_contract() {
    with_plugin_env(
        "machine-history",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let base = format!("{}/history", machine_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `required|integer|exists` → 422（缺参也一样，不是 axum 的 400）。
            for query in ["", "?machine_id=99999", "?machine_id=abc"] {
                let (status, out) = http_get(port, &format!("{base}{query}"), &owner).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {out}");
                assert_eq!(out["data"], Value::Null);
            }
            // 上游 `limit:min:10|max:1440`、`range_hours:min:1|max:24` → 422。
            let (id, _) = seed_machine(port, &owner, "东京-1").await;
            for query in [
                format!("?machine_id={id}&limit=9"),
                format!("?machine_id={id}&limit=1441"),
                format!("?machine_id={id}&range_hours=0"),
                format!("?machine_id={id}&range_hours=25"),
            ] {
                let (status, out) = http_get(port, &format!("{base}{query}"), &owner).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {out}");
                assert_eq!(out["message"], "请求格式不正确");
            }

            // 空历史：上游 `->reverse()->values()` → 空数组。
            let (status, out) = http_get(port, &format!("{base}?machine_id={id}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!([]));

            let machine: Uuid = db_query("SELECT id FROM machines WHERE compat_machine_id=$1")
                .bind(id).fetch_one(&pool).await.unwrap().get(0);
            // 半小时间隔避开移动的一小时边界；小数秒用于检出时间戳四舍五入错误。
            for index in 0..14_i32 {
                db_query("INSERT INTO machine_load_samples(tenant_id,machine_id,sampled_at,cpu_usage_percent,memory_total_bytes,memory_used_bytes,disk_total_bytes,disk_used_bytes,upload_bytes_per_second,download_bytes_per_second) VALUES(sevenboard_tenant_or_null(),$1,now()-make_interval(secs=>$2::double precision)+interval '0.123 seconds',$3,100,10,200,20,5,6)")
                    .bind(machine).bind(900+index*1800).bind(f64::from(index)).execute(&pool).await.unwrap();
            }

            // 默认 limit=60 且按时间升序（上游 `orderByDesc` 后 `reverse`）。
            let (status, out) = http_get(port, &format!("{base}?machine_id={id}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let rows = out["data"].as_array().expect("history array");
            assert_eq!(rows.len(), 14, "{out}");
            assert!(
                rows.windows(2).all(|w| w[0]["recorded_at"].as_i64().unwrap()
                    < w[1]["recorded_at"].as_i64().unwrap()),
                "ascending recorded_at: {out}"
            );
            for row in rows {
                assert!(row["recorded_at"].is_i64(), "{row}");
                assert!(row["cpu"].is_f64(), "{row}");
                assert_eq!(row["mem_total"], 100);
                assert_eq!(row["mem_used"], 10);
                assert_eq!(row["disk_total"], 200);
                assert_eq!(row["disk_used"], 20);
                assert_eq!(row["net_in_speed"], 6);
                assert_eq!(row["net_out_speed"], 5);
            }

            // limit 生效：只回最近的 N 条，仍然升序。
            let (status, out) =
                http_get(port, &format!("{base}?machine_id={id}&limit=10"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let rows = out["data"].as_array().unwrap();
            assert_eq!(rows.len(), 10, "{out}");
            let newest: i64 = db_query(
                "SELECT FLOOR(EXTRACT(EPOCH FROM max(sampled_at)))::bigint AS ts FROM machine_load_samples",
            )
            .fetch_one(&pool).await.unwrap().get("ts");
            assert_eq!(rows[9]["recorded_at"], newest);

            // range_hours 生效：一小时窗口只剩最近两条。
            let (status, out) =
                http_get(port, &format!("{base}?machine_id={id}&range_hours=1"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"].as_array().unwrap().len(), 2, "{out}");

            // 读取不写审计。
            let audits: i64 = db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE action LIKE 'machine.%'")
                .fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(audits, 1, "only the seeded create is audited");

            // 权限：viewer / 匿名 → 403 data=null。
            let (status, out) = http_get(port, &format!("{base}?machine_id={id}"), &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_get(port, &format!("{base}?machine_id={id}"), &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);

            // 跨租户：另一租户的机器 id 在本租户 → 422「机器不存在」。
            let foreign: i64 = db_query(
                "INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'other','env:SEVENBOARD_MACHINE_TEST') RETURNING compat_machine_id",
            )
            .bind(Uuid::new_v4()).fetch_one(&other).await.unwrap().get(0);
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_get(port, &format!("{base}?machine_id={foreign}"), &owner).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "机器不存在");
            drop(server);
        },
    )
    .await;
}

// #170 GET server/machine/installCommand
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machine_install_command_real_loopback_http_contract() {
    with_plugin_env(
        "machine-install-command",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let base = format!("{}/installCommand", machine_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            for query in ["", "?id=99999", "?id=abc"] {
                let (status, out) = http_get(port, &format!("{base}{query}"), &owner).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {out}");
                assert_eq!(out["message"], "机器不存在");
                assert_eq!(out["data"], Value::Null);
            }

            let (id, created_token) = seed_machine(port, &owner, "东京-1").await;
            // 面板地址来自 site.app_url（末尾斜杠被裁掉，与上游 rtrim 一致）。
            db_query("INSERT INTO tenant_settings(tenant_id,key,value) VALUES(sevenboard_tenant_or_null(),'site.app_url','\"https://panel.example/\"'::jsonb) ON CONFLICT (tenant_id,key) DO UPDATE SET value=EXCLUDED.value")
                .execute(&pool).await.unwrap();

            // 未重置过：没有可展示的 token → 400（有意差异，上游永远回明文）。
            let (status, out) = http_get(port, &format!("{base}?id={id}"), &owner).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], TOKEN_GONE);

            let (status, out) = http_request(
                port,
                &format!("{}/resetToken", machine_route()),
                &owner,
                Some(json!({"id": id})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let rotated = out["data"]["token"].as_str().unwrap().to_owned();
            assert_ne!(rotated, created_token);

            let (status, out) = http_get(port, &format!("{base}?id={id}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let command = out["data"]["command"].as_str().expect("command string");
            assert_eq!(
                command,
                format!(
                    "curl -fsSL https://raw.githubusercontent.com/cedar2025/xboard-node/dev/install.sh \
                     | sudo bash -s -- --mode machine --panel 'https://panel.example' --token '{rotated}' --machine-id {id}"
                ),
                "{command}"
            );
            assert_eq!(audit_count(&pool, "machine.install_command").await, 1);
            // 明文 token 只出现在这次响应里，审计与库内都没有。
            let leaked: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM audit_events WHERE details::text LIKE '%' || $1 || '%'",
            )
            .bind(&rotated).fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(leaked, 0);
            let pending: Option<String> =
                db_query("SELECT token_pending FROM machines WHERE compat_machine_id=$1")
                    .bind(id).fetch_one(&pool).await.unwrap().get(0);
            assert_eq!(pending, None, "installCommand consumes the pending token");

            // 与 getToken 共享 show-once：再取一次是 400。
            let (status, out) = http_get(port, &format!("{base}?id={id}"), &owner).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], TOKEN_GONE);

            // 权限：viewer / 匿名 → 403，且不消耗 pending。
            db_query("UPDATE machines SET token_pending='PENDINGFIXTURE0000000000000000000000000000000000' WHERE compat_machine_id=$1")
                .bind(id).execute(&pool).await.unwrap();
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &format!("{base}?id={id}"), headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            let pending: Option<String> =
                db_query("SELECT token_pending FROM machines WHERE compat_machine_id=$1")
                    .bind(id).fetch_one(&pool).await.unwrap().get(0);
            assert_eq!(pending.as_deref(), Some("PENDINGFIXTURE0000000000000000000000000000000000"));
            db_query("UPDATE machines SET token_pending=NULL WHERE compat_machine_id=$1")
                .bind(id).execute(&pool).await.unwrap();
            drop(server);

            // 跨租户：另一租户的机器 id → 422，且不消耗对方 pending。
            let foreign: i64 = db_query(
                "INSERT INTO machines(tenant_id,id,name,secret_ref,token_hash,token_pending) VALUES(sevenboard_tenant_or_null(),$1,'other','env:SEVENBOARD_MACHINE_TEST',decode(repeat('0a',32),'hex'),'FOREIGNPENDING0000000000000000000000000000000000') RETURNING compat_machine_id",
            )
            .bind(Uuid::new_v4()).fetch_one(&other).await.unwrap().get(0);
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_get(port, &format!("{base}?id={foreign}"), &owner).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "机器不存在");
            let pending: Option<String> =
                db_query("SELECT token_pending FROM machines WHERE compat_machine_id=$1")
                    .bind(foreign).fetch_one(&other).await.unwrap().get(0);
            assert_eq!(pending.as_deref(), Some("FOREIGNPENDING0000000000000000000000000000000000"));
            drop(server);
        },
    )
    .await;
}

// #171 GET server/machine/nodes
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machine_nodes_real_loopback_http_contract() {
    with_plugin_env(
        "machine-nodes",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let base = format!("{}/nodes", machine_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `machine_id: required|integer|exists` → 422；本实现与同族 machine/* 一致。
            for query in ["", "?machine_id=99999", "?machine_id=abc"] {
                let (status, out) = http_get(port, &format!("{base}{query}"), &owner).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {out}");
                assert_eq!(out["message"], "机器不存在");
                assert_eq!(out["data"], Value::Null);
            }

            let (id, _) = seed_machine(port, &owner, "东京-1").await;
            let (other_machine, _) = seed_machine(port, &owner, "大阪-1").await;

            // 空机器：上游 `->get(...)` → 空数组。
            let (status, out) = http_get(port, &format!("{base}?machine_id={id}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!([]));
            assert_eq!(out["message"], "操作成功");

            // 三个节点，sort 故意乱序；另一个机器下的节点不得出现。
            let machine: Uuid = db_query("SELECT id FROM machines WHERE compat_machine_id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            let other_uuid: Uuid = db_query("SELECT id FROM machines WHERE compat_machine_id=$1")
                .bind(other_machine)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            let mut expected = Vec::new();
            for (name, host, port_text, show, enabled, sort, target) in [
                ("节点-B", "b.example.invalid", "8443", false, true, 5_i32, machine),
                ("节点-A", "a.example.invalid", "443", true, false, 1_i32, machine),
                ("节点-C", "c.example.invalid", "20000-20100", true, true, 5_i32, machine),
                ("别人的", "x.example.invalid", "443", true, true, 0_i32, other_uuid),
            ] {
                let compat: i64 = db_query(
                    "INSERT INTO logical_nodes(tenant_id,id,name,node_kind,show,enabled,sort,protocol_policy,machine_id) \
                     VALUES(sevenboard_tenant_or_null(),$1,$2,'vless',$3,$4,$5,$6,$7) RETURNING compat_node_id",
                )
                .bind(Uuid::new_v4())
                .bind(name)
                .bind(show)
                .bind(enabled)
                .bind(sort)
                .bind(json!({"host": host, "port": port_text}))
                .bind(target)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
                if target == machine {
                    expected.push((compat, name, host, port_text, show, enabled, sort));
                }
            }

            let (status, out) = http_get(port, &format!("{base}?machine_id={id}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let rows = out["data"].as_array().expect("nodes array");
            assert_eq!(rows.len(), 3, "{out}");
            // 上游 `orderBy('sort')`；同 sort 用 compat id 保持稳定。
            let actual: Vec<i64> = rows.iter().map(|r| r["id"].as_i64().unwrap()).collect();
            let mut sorted = expected.clone();
            sorted.sort_by_key(|(compat, _, _, _, _, _, sort)| (*sort, *compat));
            let want: Vec<i64> = sorted.iter().map(|(compat, ..)| *compat).collect();
            assert_eq!(actual, want, "{out}");
            for (row, (compat, name, host, port_text, show, enabled, sort)) in
                rows.iter().zip(sorted.iter())
            {
                // 上游 `get(['id','name','type','host','port','show','enabled','sort'])` 八字段。
                let keys: Vec<&str> = row.as_object().unwrap().keys().map(String::as_str).collect();
                let mut keys = keys;
                keys.sort_unstable();
                assert_eq!(
                    keys,
                    ["enabled", "host", "id", "name", "port", "show", "sort", "type"],
                    "{row}"
                );
                assert_eq!(row["id"], *compat);
                assert_eq!(row["name"], *name);
                assert_eq!(row["type"], "vless");
                assert_eq!(row["host"], *host);
                assert_eq!(row["port"], *port_text);
                assert_eq!(row["show"], *show);
                assert_eq!(row["enabled"], *enabled);
                assert_eq!(row["sort"], *sort);
            }

            // 读取不写审计（只有 seed 的两条 create）。
            let audits: i64 =
                db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE action LIKE 'machine.%'")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get("n");
            assert_eq!(audits, 2);

            // 权限：viewer / 匿名 → 403 data=null。
            let (status, out) = http_get(port, &format!("{base}?machine_id={id}"), &viewer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_get(port, &format!("{base}?machine_id={id}"), &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);

            // 跨租户：另一租户机器 id → 422，且不回对方节点。
            let foreign: i64 = db_query(
                "INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'other','env:SEVENBOARD_MACHINE_TEST') RETURNING compat_machine_id",
            )
            .bind(Uuid::new_v4())
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_get(port, &format!("{base}?machine_id={foreign}"), &owner).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "机器不存在");
            drop(server);
        },
    )
    .await;
}

// #172 POST server/machine/resetToken
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machine_reset_token_real_loopback_http_contract() {
    with_plugin_env(
        "machine-reset-token",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/resetToken", machine_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `id: required|integer|exists` → 422「机器不存在」。
            for body in [json!({}), json!({"id": 99999}), json!({"id": "abc"})] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["message"], "机器不存在");
                assert_eq!(out["data"], Value::Null);
            }

            let (id, created_token) = seed_machine(port, &owner, "东京-1").await;
            let before: (Vec<u8>, Option<String>, Option<String>) = db_query(
                "SELECT token_hash, token_pending, token_rotated_at::text FROM machines WHERE compat_machine_id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .unwrap();

            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": id}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["message"], "操作成功");
            let rotated = out["data"]["token"].as_str().expect("new token").to_owned();
            assert_eq!(rotated.len(), 48);
            assert_ne!(rotated, created_token);

            let after: (Vec<u8>, Option<String>) = db_query(
                "SELECT token_hash, token_pending FROM machines WHERE compat_machine_id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .map(|r| (r.get(0), r.get(1)))
            .unwrap();
            assert_eq!(after.0, Sha256::digest(rotated.as_bytes()).to_vec());
            assert_ne!(after.0, before.0, "hash must rotate");
            // 新 token 停在 token_pending，供紧随的 getToken/installCommand 展示一次。
            assert_eq!(after.1.as_deref(), Some(rotated.as_str()));
            assert_eq!(audit_count(&pool, "machine.token.reset").await, 1);
            let leaked: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM audit_events WHERE details::text LIKE '%' || $1 || '%'",
            )
            .bind(&rotated)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(leaked, 0, "audit must never carry the plaintext token");

            // 每次调用都换新 token（上游 `generateToken()` 无幂等）。
            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": id}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_ne!(out["data"]["token"].as_str().unwrap(), rotated);
            assert_eq!(audit_count(&pool, "machine.token.reset").await, 2);

            // 权限：viewer / 匿名 → 403 data=null，且 token 不变。
            let snapshot: (Vec<u8>, Option<String>) = db_query(
                "SELECT token_hash, token_pending FROM machines WHERE compat_machine_id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .map(|r| (r.get(0), r.get(1)))
            .unwrap();
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_request(port, &path, headers, Some(json!({"id": id}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            let unchanged: (Vec<u8>, Option<String>) = db_query(
                "SELECT token_hash, token_pending FROM machines WHERE compat_machine_id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .map(|r| (r.get(0), r.get(1)))
            .unwrap();
            assert_eq!(unchanged, snapshot, "denied resets must not rotate");
            assert_eq!(audit_count(&pool, "machine.token.reset").await, 2);
            drop(server);

            // 跨租户：另一租户的机器 id → 422，且对方 token 逐字保留。
            let foreign: i64 = db_query(
                "INSERT INTO machines(tenant_id,id,name,secret_ref,token_hash) VALUES(sevenboard_tenant_or_null(),$1,'other','env:SEVENBOARD_MACHINE_TEST',decode(repeat('0a',32),'hex')) RETURNING compat_machine_id",
            )
            .bind(Uuid::new_v4())
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": foreign}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "机器不存在");
            let foreign_hash: Vec<u8> =
                db_query("SELECT token_hash FROM machines WHERE compat_machine_id=$1")
                    .bind(foreign)
                    .fetch_one(&other)
                    .await
                    .unwrap()
                    .get(0);
            assert_eq!(foreign_hash, vec![0x0a_u8; 32]);
            drop(server);
        },
    )
    .await;
}

// #173 POST server/machine/save
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_machine_save_real_loopback_http_contract() {
    with_plugin_env(
        "machine-save",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/save", machine_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `name: required|string|max:255`：缺省/空白/256 字符 → 422。
            for body in [
                json!({}),
                json!({"name": ""}),
                json!({"name": "   "}),
                json!({"name": "c".repeat(256)}),
                json!({"name": 5}),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["data"], Value::Null);
            }
            // 上游 `is_active: nullable|boolean` 是严格布尔：字符串 "on"/"yes"/" 1 " 均 422。
            for value in [json!("on"), json!("yes"), json!(" 1 "), json!("true"), json!(2)] {
                let (status, out) = http_request(
                    port,
                    &path,
                    &owner,
                    Some(json!({"name": "边界", "is_active": value})),
                )
                .await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}: {out}");
                assert_eq!(out["data"], Value::Null);
            }
            let created_rows: i64 = db_query("SELECT count(*)::bigint AS n FROM machines")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(created_rows, 0, "rejected creates must not insert");

            // 新建：回 id/token/install_command，默认 is_active=true，只落哈希。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"name": "  东京-1  ", "notes": "n"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let id = out["data"]["id"].as_i64().expect("machine id");
            let token = out["data"]["token"].as_str().expect("plaintext token").to_owned();
            assert_eq!(token.len(), 48);
            assert!(
                out["data"]["install_command"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("--machine-id {id}")),
                "{out}"
            );
            let row: (String, Option<String>, bool, Vec<u8>, Option<String>) = db_query(
                "SELECT name, notes, is_active, token_hash, token_pending FROM machines WHERE compat_machine_id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
            .unwrap();
            assert_eq!(row.0, "东京-1", "name is trimmed by TrimStrings");
            assert_eq!(row.1.as_deref(), Some("n"));
            assert!(row.2, "is_active defaults to true upstream");
            assert_eq!(row.3, Sha256::digest(token.as_bytes()).to_vec());
            assert_eq!(row.4, None);
            assert_eq!(audit_count(&pool, "machine.create").await, 1);

            // 新建 is_active=false 生效。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"name": "大阪-1", "is_active": false})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let second = out["data"]["id"].as_i64().unwrap();
            let active: bool = db_query("SELECT is_active FROM machines WHERE compat_machine_id=$1")
                .bind(second)
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            assert!(!active);

            // 更新：只改名，未提交的 notes/is_active 保持；返回 data=true。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": id, "name": " 东京-2 "})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let row: (String, Option<String>, bool) =
                db_query("SELECT name, notes, is_active FROM machines WHERE compat_machine_id=$1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .map(|r| (r.get(0), r.get(1), r.get(2)))
                    .unwrap();
            assert_eq!(row.0, "东京-2");
            assert_eq!(row.1.as_deref(), Some("n"));
            assert!(row.2);
            assert_eq!(audit_count(&pool, "machine.update").await, 1);
            let rows_after_update: i64 = db_query("SELECT count(*)::bigint AS n FROM machines")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(rows_after_update, 2, "update must not insert");

            // 更新显式 null notes 清空，is_active="0" 置 false。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": id, "name": "东京-3", "notes": null, "is_active": "0"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let row: (Option<String>, bool) =
                db_query("SELECT notes, is_active FROM machines WHERE compat_machine_id=$1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .map(|r| (r.get(0), r.get(1)))
                    .unwrap();
            assert_eq!(row.0, None);
            assert!(!row.1);

            // 未知 id：上游 `exists` 校验失败 → 422「机器不存在」。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": 99999, "name": "x"})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "机器不存在");
            assert_eq!(audit_count(&pool, "machine.update").await, 2);

            // 权限：viewer / 匿名 → 403 data=null，不写不审计。
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) =
                    http_request(port, &path, headers, Some(json!({"name": "越权"}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            let rows_denied: i64 = db_query("SELECT count(*)::bigint AS n FROM machines")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(rows_denied, 2);
            assert_eq!(audit_count(&pool, "machine.create").await, 2);
            drop(server);

            // 跨租户：用对方 id 更新 → 422，对方行逐字保留、本租户不新增。
            let foreign: i64 = db_query(
                "INSERT INTO machines(tenant_id,id,name,notes,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'别人的','原备注','env:SEVENBOARD_MACHINE_TEST') RETURNING compat_machine_id",
            )
            .bind(Uuid::new_v4())
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            let (port, server) = start_server(&schema).await;
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": foreign, "name": "被改"})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "机器不存在");
            let kept: (String, Option<String>) =
                db_query("SELECT name, notes FROM machines WHERE compat_machine_id=$1")
                    .bind(foreign)
                    .fetch_one(&other)
                    .await
                    .map(|r| (r.get(0), r.get(1)))
                    .unwrap();
            assert_eq!(kept.0, "别人的");
            assert_eq!(kept.1.as_deref(), Some("原备注"));
            drop(server);
        },
    )
    .await;
}

fn manage_route() -> String {
    route("server/manage")
}

async fn seed_node(pool: &PgPool, name: &str) -> (Uuid, i64) {
    let id = Uuid::new_v4();
    let compat: i64 = db_query(
        "INSERT INTO logical_nodes(tenant_id,id,name,node_kind) \
         VALUES(sevenboard_tenant_or_null(),$1,$2,'vless') RETURNING compat_node_id",
    )
    .bind(id)
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0);
    (id, compat)
}

// #174 POST server/manage/batchDelete
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_batch_delete_real_loopback_http_contract() {
    with_plugin_env(
        "manage-batch-delete",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/batchDelete", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            // 上游 `ids: required|array`：缺省/空数组/非数组/非整数元素一律 422。
            for body in [
                json!({}),
                json!({"ids": []}),
                json!({"ids": "1,2"}),
                json!({"ids": ["abc"]}),
                json!({"ids": [1.5]}),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["data"], Value::Null);
                assert_eq!(out["message"], "请求格式不正确");
            }

            let (node_a, compat_a) = seed_node(&pool, "待删-A").await;
            let (node_b, compat_b) = seed_node(&pool, "待删-B").await;
            let (_node_keep, compat_keep) = seed_node(&pool, "保留").await;

            // 有意差异（模块注释已记录）：上游 `whereIn(...)->delete()` 对不存在的 id 静默成功，
            // 本实现整批拒绝，避免 UI 误以为全部删除。缺失/跨租户目标 → 400「服务器不存在」。
            let (foreign_node, foreign_compat) = {
                let id = Uuid::new_v4();
                let compat: i64 = db_query(
                    "INSERT INTO logical_nodes(tenant_id,id,name,node_kind) VALUES(sevenboard_tenant_or_null(),$1,'别人','vless') RETURNING compat_node_id",
                )
                .bind(id)
                .fetch_one(&other)
                .await
                .unwrap()
                .get(0);
                (id, compat)
            };
            for absent in [i64::MAX, foreign_compat] {
                let (status, out) = http_request(
                    port,
                    &path,
                    &owner,
                    Some(json!({"ids": [compat_a, absent]})),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "服务器不存在");
                assert_eq!(out["data"], Value::Null);
            }
            let survived: i64 =
                db_query("SELECT count(*)::bigint AS n FROM logical_nodes WHERE id=$1")
                    .bind(node_a)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get("n");
            assert_eq!(survived, 1, "rejected batch must not delete anything");
            assert_eq!(audit_count(&pool, "node.batch_delete").await, 0);
            let foreign_kept: i64 =
                db_query("SELECT count(*)::bigint AS n FROM logical_nodes WHERE id=$1")
                    .bind(foreign_node)
                    .fetch_one(&other)
                    .await
                    .unwrap()
                    .get("n");
            assert_eq!(foreign_kept, 1);

            // 正常批量删除：两个目标消失，未提交的保留，逐目标一条审计。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"ids": [compat_a, compat_b]})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert_eq!(out["message"], "操作成功");
            for node in [node_a, node_b] {
                let gone: i64 =
                    db_query("SELECT count(*)::bigint AS n FROM logical_nodes WHERE id=$1")
                        .bind(node)
                        .fetch_one(&pool)
                        .await
                        .unwrap()
                        .get("n");
                assert_eq!(gone, 0);
            }
            let kept: i64 =
                db_query("SELECT count(*)::bigint AS n FROM logical_nodes WHERE compat_node_id=$1")
                    .bind(compat_keep)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get("n");
            assert_eq!(kept, 1);
            assert_eq!(audit_count(&pool, "node.batch_delete").await, 2);
            let targets: Vec<String> = db_query(
                "SELECT resource_id FROM audit_events WHERE action='node.batch_delete' ORDER BY resource_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<String, _>(0))
            .collect();
            let mut want = vec![node_a.to_string(), node_b.to_string()];
            want.sort();
            assert_eq!(targets, want);

            // 重复删除同一批：已不存在 → 整批拒绝 400，审计不增。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"ids": [compat_a, compat_b]})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "服务器不存在");
            assert_eq!(audit_count(&pool, "node.batch_delete").await, 2);

            // 节点成员下挂着已接受批次（traffic_batches → node_members ON DELETE RESTRICT）
            // → 500「批量删除失败」，整批回滚（不可变账本不可被删除绕过）。
            let (locked, locked_compat) = seed_node(&pool, "有批次").await;
            let (spare, spare_compat) = seed_node(&pool, "无批次").await;
            let locked_member = Uuid::new_v4();
            db_query(
                "INSERT INTO node_members(tenant_id,id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status) \
                 VALUES(sevenboard_tenant_or_null(),$1,$2,$3,'localhost',443,$4,'online')",
            )
            .bind(locked_member)
            .bind(locked)
            .bind(locked_member.to_string())
            .bind(vec![7_u8; 32])
            .execute(&pool)
            .await
            .unwrap();
            db_query(
                "INSERT INTO traffic_batches(tenant_id,id,node_member_id,node_epoch,first_sequence,last_sequence,payload_sha256,total_up,total_down) \
                 VALUES(sevenboard_tenant_or_null(),$1,$2,$3,1,2,$4,10,20)",
            )
            .bind(Uuid::new_v4())
            .bind(locked_member)
            .bind(Uuid::new_v4())
            .bind(vec![7_u8; 32])
            .execute(&pool)
            .await
            .unwrap();
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"ids": [spare_compat, locked_compat]})),
            )
            .await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{out}");
            assert_eq!(out["message"], "批量删除失败");
            assert_eq!(out["data"], Value::Null);
            for node in [spare, locked] {
                let n: i64 = db_query("SELECT count(*)::bigint AS n FROM logical_nodes WHERE id=$1")
                    .bind(node)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get("n");
                assert_eq!(n, 1, "foreign-key failure must roll back the whole batch");
            }
            assert_eq!(audit_count(&pool, "node.batch_delete").await, 2);

            // 权限：viewer / 匿名 → 403 data=null，不删不审计。
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) =
                    http_request(port, &path, headers, Some(json!({"ids": [spare_compat]}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            let spare_alive: i64 =
                db_query("SELECT count(*)::bigint AS n FROM logical_nodes WHERE id=$1")
                    .bind(spare)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get("n");
            assert_eq!(spare_alive, 1);
            assert_eq!(audit_count(&pool, "node.batch_delete").await, 2);
            drop(server);
        },
    )
    .await;
}

// #175 POST server/manage/batchResetTraffic
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_manage_batch_reset_traffic_real_loopback_http_contract() {
    with_plugin_env(
        "manage-batch-reset-traffic",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = format!("{}/batchResetTraffic", manage_route());

            let (status, out) = http_get(port, &route("theme/getThemes"), &owner).await;
            assert_eq!(status, StatusCode::OK, "control: {out}");

            for body in [
                json!({}),
                json!({"ids": []}),
                json!({"ids": "1"}),
                json!({"ids": ["abc"]}),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
                assert_eq!(out["message"], "请求格式不正确");
                assert_eq!(out["data"], Value::Null);
            }

            // 节点 + 成员 + 两个已接受批次：重置只写基线，不动账本。
            let mut nodes = Vec::new();
            let mut batches = Vec::new();
            for index in 0..2_u8 {
                let (node, compat) = seed_node(&pool, &format!("重置-{index}")).await;
                let member = Uuid::new_v4();
                db_query(
                    "INSERT INTO node_members(tenant_id,id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status) \
                     VALUES(sevenboard_tenant_or_null(),$1,$2,$3,'localhost',443,$4,'online')",
                )
                .bind(member)
                .bind(node)
                .bind(member.to_string())
                .bind(vec![index; 32])
                .execute(&pool)
                .await
                .unwrap();
                let batch = Uuid::new_v4();
                db_query(
                    "INSERT INTO traffic_batches(tenant_id,id,node_member_id,node_epoch,first_sequence,last_sequence,payload_sha256,total_up,total_down) \
                     VALUES(sevenboard_tenant_or_null(),$1,$2,$3,1,2,$4,$5,$6)",
                )
                .bind(batch)
                .bind(member)
                .bind(Uuid::new_v4())
                .bind(vec![index; 32])
                .bind(100_i64 * i64::from(index + 1))
                .bind(200_i64 * i64::from(index + 1))
                .execute(&pool)
                .await
                .unwrap();
                batches.push((batch, db_query("SELECT to_jsonb(b) FROM traffic_batches b WHERE id=$1").bind(batch).fetch_one(&pool).await.unwrap().get::<Value, _>(0)));
                nodes.push((node, compat));
            }
            let ids: Vec<i64> = nodes.iter().map(|(_, c)| *c).collect();

            // 缺失/跨租户目标 → 400「服务器不存在」，整批不写。
            let foreign_compat: i64 = db_query(
                "INSERT INTO logical_nodes(tenant_id,id,name,node_kind) VALUES(sevenboard_tenant_or_null(),$1,'别人','vless') RETURNING compat_node_id",
            )
            .bind(Uuid::new_v4())
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            for absent in [i64::MAX, foreign_compat] {
                let (status, out) = http_request(
                    port,
                    &path,
                    &owner,
                    Some(json!({"ids": [ids[0], absent]})),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "服务器不存在");
                assert_eq!(out["data"], Value::Null);
            }
            let baselines: i64 =
                db_query("SELECT count(*)::bigint AS n FROM node_traffic_reset_baselines")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get("n");
            assert_eq!(baselines, 0, "rejected batch must not write baselines");
            assert_eq!(audit_count(&pool, "node.batch_reset_traffic").await, 0);

            // 正常重置：两个节点各一条基线，值等于累计已接受字节，逐节点审计。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"ids": ids}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            for (node, _) in &nodes {
                let row: (i64, i64) = db_query(
                    "SELECT baseline_up_bytes, baseline_down_bytes FROM node_traffic_reset_baselines WHERE logical_node_id=$1",
                )
                .bind(node)
                .fetch_one(&pool)
                .await
                .map(|r| (r.get(0), r.get(1)))
                .unwrap();
                let index = nodes.iter().position(|(n, _)| n == node).unwrap() as i64;
                assert_eq!(row.0, 100 * (index + 1));
                assert_eq!(row.1, 200 * (index + 1));
            }
            assert_eq!(audit_count(&pool, "node.batch_reset_traffic").await, 2);

            // 幂等：再重置一次仍 200，基线不新增、账本逐字不变。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"ids": ids}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let baselines: i64 =
                db_query("SELECT count(*)::bigint AS n FROM node_traffic_reset_baselines")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get("n");
            assert_eq!(baselines, 2);
            assert_eq!(audit_count(&pool, "node.batch_reset_traffic").await, 4);
            for (batch, original) in &batches {
                let now: Value = db_query("SELECT to_jsonb(b) FROM traffic_batches b WHERE id=$1")
                    .bind(batch)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get(0);
                assert_eq!(now, *original, "reset must not touch the traffic ledger");
            }

            // 权限：viewer / 匿名 → 403 data=null，基线不变。
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) =
                    http_request(port, &path, headers, Some(json!({"ids": ids}))).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(audit_count(&pool, "node.batch_reset_traffic").await, 4);
            drop(server);
        },
    )
    .await;
}
