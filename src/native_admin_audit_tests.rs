use super::*;

#[test]
fn postgres_admin_audit_query_boundaries() {
    assert_eq!(audit_page(None), 1);
    assert_eq!(audit_page(Some(0)), 1);
    assert_eq!(super::audit_page_size(None), 10);
    assert_eq!(super::audit_page_size(Some(1)), 10);
    assert_eq!(super::audit_page_size(Some(101)), 100);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_audit_pagination_filters_and_tenant_isolation() {
    use axum::{
        extract::{Query, State},
        http::{HeaderMap, HeaderValue, StatusCode, header::AUTHORIZATION},
    };
    use http_body_util::BodyExt;

    async fn setup(pool: &PgPool) -> (AppState, HeaderMap, i64) {
        let email = format!("audit-{}@example.invalid", Uuid::new_v4());
        let admin: i64 = db_query("INSERT INTO admin_users(email,email_normalized,password_hash,roles,tenant_id) VALUES($1,$1,'x',$2,sevenboard_tenant_or_null()) RETURNING id")
            .bind(&email).bind(json!(["owner"])).fetch_one(pool).await.unwrap().get(0);
        let token = format!("audit-token-{}", Uuid::new_v4());
        db_query("INSERT INTO admin_sessions(id,admin_user_id,token_hash,expires_at,tenant_id) VALUES($1,$2,$3,now()+interval '1 hour',sevenboard_tenant_or_null())")
            .bind(Uuid::new_v4()).bind(admin).bind(Sha256::digest(token.as_bytes()).to_vec()).execute(pool).await.unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        (
            AppState {
                pool: Some(pool.clone()),
                build_id: Arc::from("admin-audit-tests"),
                db_error: None,
                migration_applied: true,
            },
            headers,
            admin,
        )
    }
    async fn call(state: AppState, headers: HeaderMap, query: AdminAuditQuery) -> Value {
        let response = xboard_admin_audit_get(State(state), headers, Query(query)).await;
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
    }

    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, actor) = setup(&pool).await;
    for i in 0..12_i64 {
        db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) VALUES(sevenboard_tenant_or_null(),$1,$2,'test',$3,'success',$4)")
            .bind(actor).bind(if i % 2 == 0 { "audit.even" } else { "audit.odd" }).bind(format!("resource-{i}"))
            .bind(json!({"keyword": format!("detail-{i}")})).execute(&pool).await.unwrap();
    }
    let (_, other_headers, other_actor) = setup(&other).await;
    db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) VALUES(sevenboard_tenant_or_null(),$1,'other.action','test','other-resource','success','{}')")
        .bind(other_actor).execute(&other).await.unwrap();

    let first = call(
        state.clone(),
        headers.clone(),
        AdminAuditQuery {
            page_size: Some(10),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(first["total"], 12);
    assert_eq!(first["data"].as_array().unwrap().len(), 10);
    assert!(first["data"][0]["id"].as_i64().unwrap() > first["data"][1]["id"].as_i64().unwrap());
    assert_eq!(first["data"][0]["admin"]["id"], actor);
    assert_eq!(
        first["data"][0]["admin"]["email"],
        db_query::<sqlx_postgres::Postgres>(
            "SELECT email FROM admin_users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1"
        )
        .bind(actor)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get::<String, _>(0)
    );
    let second = call(
        state.clone(),
        headers.clone(),
        AdminAuditQuery {
            current: Some(2),
            page_size: Some(10),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(second["total"], 12);
    assert_eq!(second["data"].as_array().unwrap().len(), 2);
    let action = call(
        state.clone(),
        headers.clone(),
        AdminAuditQuery {
            action: Some("audit.even".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(action["total"], 6);
    let by_admin = call(
        state.clone(),
        headers.clone(),
        AdminAuditQuery {
            admin_id: Some(actor),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(by_admin["total"], 12);
    let keyword = call(
        state.clone(),
        headers.clone(),
        AdminAuditQuery {
            keyword: Some("detail-3".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(keyword["total"], 1);
    let miss = call(
        state.clone(),
        headers.clone(),
        AdminAuditQuery {
            keyword: Some("does-not-exist".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(miss["total"], 0);
    let cross = call(state, headers, AdminAuditQuery::default()).await;
    assert_eq!(cross["total"], 12);
    let _ = other_headers;
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

// C4 uses the assembled admin router and disposable PostgreSQL schema. Run each
// ignored loopback case alone (--exact --test-threads=1): the shared server helper
// changes process-local environment and restores it on guard drop.
use super::admin_plugin_tests::{
    http_get, http_multipart, http_request, route, start_server, start_server_for_tenant,
    with_plugin_env,
};

async fn system_log_seed(
    pool: &PgPool,
    action: &str,
    resource: &str,
    outcome: &str,
    details: Value,
    at: i64,
) -> i64 {
    db_query(
        "INSERT INTO audit_events(tenant_id,action,resource_type,resource_id,outcome,details,created_at) \
         VALUES(sevenboard_tenant_or_null(),$1,'system-log-test',$2,$3,$4,to_timestamp($5::double precision)) \
         RETURNING id",
    )
    .bind(action)
    .bind(resource)
    .bind(outcome)
    .bind(details)
    .bind(at as f64)
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0)
}

async fn system_log_snapshot(pool: &PgPool) -> Value {
    db_query(
        "SELECT jsonb_build_object('count',count(*),'rows', \
         COALESCE(jsonb_agg(to_jsonb(ae) ORDER BY ae.id),'[]'::jsonb)) AS snapshot \
         FROM audit_events AS ae WHERE ae.tenant_id=sevenboard_tenant_or_null()",
    )
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0)
}

fn system_log_ids(out: &Value) -> Vec<i64> {
    assert!(out["total"].is_i64(), "total must be a JSON integer");
    out["data"]
        .as_array()
        .expect("top-level data array")
        .iter()
        .map(|row| row["id"].as_i64().expect("integer audit id"))
        .collect()
}

fn system_log_query(value: &str) -> String {
    // Encode UTF-8 without another dependency; `%`, `_`, `\` and quotes must
    // reach the handler literally, not as URI syntax.
    value.bytes().map(|byte| format!("%{byte:02X}")).collect()
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_log_projection_pagination_filters_and_redaction_http() {
    with_plugin_env(
        "system-log-projection",
        |schema, pool, other, _tenant_b, owner, _viewer| async move {
            let actions = [
                ("config.save", "保存系统设置"),
                ("node.create", "创建节点"),
                ("node.update", "更新节点"),
                ("order.create", "创建订单"),
                ("ticket.reply", "回复工单"),
                ("server.generate_ech_key", "生成节点 ECH 密钥"),
            ];
            let mut expected = Vec::new();
            let mut projections = Vec::new();
            for i in 0..12_usize {
                let (action, title) = actions[i % actions.len()];
                let outcome = ["success", "rejected", "failed"][i % 3];
                let level = ["info", "warning", "error"][i % 3];
                let id = system_log_seed(
                    &pool, action, &format!("c4-resource-{i}"), outcome,
                    json!({"visible": format!("needle-{i}")}), 1_704_067_200,
                ).await;
                expected.push(id);
                projections.push((id, title, level, 1_704_067_200_i64));
            }
            // Insertion order disagrees with timestamp order. Exact timestamp ties
            // cross the first page boundary and must use id DESC as tie-breaker.
            let old = system_log_seed(&pool, "c4.unknown", "c4-old", "success", json!({}), 1_704_067_100).await;
            projections.push((old, "系统操作", "info", 1_704_067_100));
            system_log_seed(&other, "node.create", "tenant-b-only", "failed", json!({}), 1_704_067_300).await;
            expected.reverse();
            expected.push(old);
            // Two nonintegral timestamps in the same second; the newer timestamp
            // deliberately has the smaller id. Sorting by FLOOR(epoch) is wrong.
            let subsecond_new = system_log_seed(&pool, "c4.subsecond-new", "sub-new", "success", json!({}), 1_704_067_201).await;
            let subsecond_old = system_log_seed(&pool, "c4.subsecond-old", "sub-old", "success", json!({}), 1_704_067_201).await;
            for (id, micros) in [(subsecond_new, 900_001_i64), (subsecond_old, 100_001)] {
                db_query("UPDATE audit_events SET created_at=to_timestamp(1704067201)+($2::bigint * interval '1 microsecond') WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
                    .bind(id).bind(micros).execute(&pool).await.unwrap();
                projections.push((id, "系统操作", "info", 1_704_067_201));
            }
            expected.insert(0, subsecond_old);
            expected.insert(0, subsecond_new);
            let sql_ids: Vec<i64> = db_query("SELECT id FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() ORDER BY created_at DESC,id DESC")
                .fetch_all(&pool).await.unwrap().iter().map(|row| row.get(0)).collect();
            assert_eq!(sql_ids, expected);
            let (port, server) = start_server(&schema).await;
            let path = route("system/getSystemLog");
            // Original skin's `all` omits level entirely; explicit empty is invalid.
            let (status, first) = http_get(port, &format!("{path}?current=1&page_size=10&keyword=&t=1795700000000"), &owner).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(first.as_object().unwrap().len(), 2);
            assert_eq!(first["total"], json!(15));
            assert_eq!(system_log_ids(&first), expected[..10]);
            let (status, second) = http_get(port, &format!("{path}?current=2&page_size=10"), &owner).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(second["total"], json!(15));
            assert_eq!(system_log_ids(&second), expected[10..]);
            assert_eq!(http_get(port, &format!("{path}?current=2&page_size=10"), &owner).await.1, second);
            let (status, exhausted) = http_get(port, &format!("{path}?current=3&page_size=10"), &owner).await;
            assert_eq!(status, StatusCode::OK);
            assert!(system_log_ids(&exhausted).is_empty());
            assert_eq!(exhausted["total"], json!(15));
            for size in [1, 100] {
                let (status, out) = http_get(port, &format!("{path}?page_size={size}"), &owner).await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(system_log_ids(&out), expected[..(size as usize).min(15)]);
            }
            let (status, all) = http_get(port, &format!("{path}?page_size=100"), &owner).await;
            assert_eq!(status, StatusCode::OK);
            for row in all["data"].as_array().unwrap() {
                let mut keys = row.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>();
                keys.sort_unstable();
                assert_eq!(keys, ["context", "created_at", "id", "ip", "level", "message", "method", "title", "uri"]);
                let (_, title, level, at) = projections.iter().find(|p| row["id"] == p.0).unwrap();
                assert_eq!(row["title"], *title);
                assert_eq!(row["level"], *level);
                assert_eq!(row["created_at"].as_i64(), Some(*at));
                for key in ["message", "context", "uri", "method", "ip"] {
                    assert_eq!(row[key], Value::Null);
                }
            }
            for (level, outcome, count) in [("info", "success", 7_i64), ("warning", "rejected", 4), ("error", "failed", 4)] {
                let (status, out) = http_get(port, &format!("{path}?level={level}&page_size=100"), &owner).await;
                assert_eq!(status, StatusCode::OK);
                let sql_count: i64 = db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND outcome=$1")
                    .bind(outcome).fetch_one(&pool).await.unwrap().get(0);
                assert_eq!(sql_count, count);
                assert_eq!(out["total"], json!(sql_count));
                assert_eq!(system_log_ids(&out).len() as i64, sql_count);
                assert!(out["data"].as_array().unwrap().iter().all(|row| row["level"] == level));
            }
            for (keyword, count) in [("创建节点", 2), ("节点", 6), ("ech", 2), ("系统操作", 3)] {
                let (status, out) = http_get(port, &format!("{path}?keyword={}", system_log_query(keyword)), &owner).await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(out["total"], json!(count));
                assert_eq!(system_log_ids(&out).len(), count as usize);
            }
            // No fixed title contains these metacharacters: literal searches must
            // return zero, never wildcard-match or execute interpolated SQL. Raw
            // action/resource/details are deliberately outside the search surface.
            for literal in ["%", "_", "\\", "' OR 1=1 --", "x'; SELECT 1; --", "%_\\", "node.create", "c4-resource-3", "needle-4", "tenant-b-only"] {
                let (status, out) = http_get(port, &format!("{path}?keyword={}", system_log_query(literal)), &owner).await;
                assert_eq!(status, StatusCode::OK, "literal search must not become SQL error");
                assert_eq!(out["total"], json!(0), "nonmatching literal: {literal}");
                assert!(system_log_ids(&out).is_empty());
            }
            for (level, count) in [("warning", 2), ("error", 0)] {
                let (status, out) = http_get(port, &format!("{path}?level={level}&keyword={}", system_log_query("创建节点")), &owner).await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(out["total"], json!(count));
            }
            // Synthetic canaries only. Known action plus secret suffix must fall
            // back to the fixed title; no arbitrary column is returned or searched.
            let sensitive = system_log_seed(&pool, "config.save.c4-action-canary", "c4-resource-canary", "failed", json!({
                "safe": "c4-safe-value-not-projected",
                "password": "c4-password-canary",
                "token": "c4-token-canary",
                "private_key": "c4-private-key-canary",
                "Authorization": "Bearer c4-authorization-canary",
                "payment_config": {"merchant_secret": "c4-payment-canary"},
                "nested": [{"api_key": "c4-nested-canary"}]
            }), 1_704_067_400).await;
            let (status, out) = http_get(port, &format!("{path}?page_size=1"), &owner).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(system_log_ids(&out), vec![sensitive]);
            assert_eq!(out["data"][0]["title"], "系统操作");
            let text = out.to_string();
            for canary in ["c4-action-canary", "c4-resource-canary", "c4-safe-value-not-projected", "c4-password-canary", "c4-token-canary", "c4-private-key-canary", "c4-authorization-canary", "c4-payment-canary", "c4-nested-canary"] {
                assert!(!text.contains(canary), "synthetic value leaked through projection");
                let (status, filtered) = http_get(port, &format!("{path}?keyword={}", system_log_query(canary)), &owner).await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(filtered["total"], json!(0), "sensitive search/count side channel");
            }
            drop(server);
        },
    ).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_log_stats_clear_immutable_and_legacy_audit_http() {
    with_plugin_env(
        "system-log-clear",
        |schema, pool, other, _tenant_b, owner, _viewer| async move {
            for (i, outcome) in ["success", "rejected", "failed"].iter().enumerate() {
                system_log_seed(&pool, "c4.immutable", &format!("kept-{i}"), outcome, json!({"visible": "old-audit-compatible", "password": "c4-legacy-password-canary"}), 1_704_067_200).await;
            }
            system_log_seed(&other, "c4.other", "kept-other", "failed", json!({}), 1_704_067_200).await;
            let before = system_log_snapshot(&pool).await;
            let other_before = system_log_snapshot(&other).await;
            let (port, server) = start_server(&schema).await;
            let old_path = route("system/getAuditLog");
            let (status, legacy_before) = http_get(port, &old_path, &owner).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(legacy_before.as_object().unwrap().len(), 2);
            assert_eq!(legacy_before["total"], before["count"]);
            assert_eq!(legacy_before["data"][0]["action"], "c4.immutable");
            assert_eq!(legacy_before["data"][0]["details"]["visible"], "old-audit-compatible");
            assert_eq!(legacy_before["data"][0]["details"]["password"], "[REDACTED]");
            assert!(!legacy_before.to_string().contains("c4-legacy-password-canary"));
            let stats_path = route("system/getLogClearStats");
            for days in [0, 1, 365] {
                for level in [None, Some("info"), Some("warning"), Some("error")] {
                    let suffix = level.map(|level| format!("&level={level}")).unwrap_or_default();
                    let started: i64 = db_query("SELECT FLOOR(EXTRACT(EPOCH FROM now()))::bigint AS epoch").fetch_one(&pool).await.unwrap().get(0);
                    let (status, out) = http_get(port, &format!("{stats_path}?days={days}{suffix}&t=1795700000000"), &owner).await;
                    let finished: i64 = db_query("SELECT FLOOR(EXTRACT(EPOCH FROM now()))::bigint AS epoch").fetch_one(&pool).await.unwrap().get(0);
                    assert_eq!(status, StatusCode::OK);
                    // total_logs is all current-tenant rows, never severity/day filtered.
                    assert_eq!(out["data"]["total_logs"].as_i64(), before["count"].as_i64());
                    assert_eq!(out["data"]["logs_to_clear"].as_i64(), Some(0));
                    assert_eq!(out["data"].as_object().unwrap().len(), 3);
                    let cutoff = out["data"]["cutoff_date"].as_str().expect("UTC cutoff");
                    assert_eq!(cutoff.len(), 20);
                    assert!(cutoff.ends_with('Z'));
                    let cutoff: i64 = db_query("SELECT FLOOR(EXTRACT(EPOCH FROM $1::timestamptz))::bigint AS epoch").bind(cutoff).fetch_one(&pool).await.unwrap().get(0);
                    let age = days as i64 * 86_400;
                    assert!((started - age - 2..=finished - age + 2).contains(&cutoff));
                }
            }
            let clear_path = route("system/clearSystemLog");
            for payload in [json!({"days":0,"limit":100}), json!({"days":365,"level":"error","limit":10000}), json!({"days":1,"level":"warning","limit":100})] {
                let (status, out) = http_request(port, &clear_path, &owner, Some(payload)).await;
                assert_eq!(status, StatusCode::CONFLICT);
                assert_eq!(out["status"], "fail");
                let reason = out["message"].as_str().expect("visible refusal reason");
                assert!(reason.contains("审计") && (reason.contains("清理") || reason.contains("删除")));
                assert!(!reason.is_ascii(), "Chinese refusal must reach the original skin");
                assert!(out.get("cleared_count").is_none());
                assert!(out["data"].get("cleared_count").is_none());
                assert_eq!(system_log_snapshot(&pool).await, before, "SQL count and every audit field must remain unchanged");
                assert_eq!(system_log_snapshot(&other).await, other_before);
            }
            let (status, legacy_after) = http_get(port, &old_path, &owner).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(legacy_after, legacy_before);
            let (status, posted) = http_request(port, &old_path, &owner, Some(json!({"action":"c4.immutable"}))).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(posted["total"], json!(3));
            assert_eq!(posted["data"][0].as_object().unwrap().len(), 9);
            let (status, filtered) = http_get(port, &format!("{old_path}?keyword=old-audit-compatible"), &owner).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(filtered["total"], json!(3), "old details keyword semantics preserved");
            drop(server);
        },
    ).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_log_authorization_tenant_isolation_and_invalid_422_http() {
    with_plugin_env(
        "system-log-permission",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            use super::admin_notice_tests::{second_admin, session};
            let own_id = system_log_seed(
                &pool,
                "c4.tenant-a",
                "only-a",
                "success",
                json!({}),
                1_704_067_200,
            )
            .await;
            let other_id = system_log_seed(
                &other,
                "c4.tenant-b",
                "only-b",
                "failed",
                json!({}),
                1_704_067_200,
            )
            .await;
            let other_admin = second_admin(&other, "c4-other-owner@example.invalid").await;
            let other_owner = session(
                &other,
                other_admin,
                "c4-disposable-other-session",
                json!(["owner"]),
            )
            .await;
            let manager = second_admin(&pool, "c4-settings-manager@example.invalid").await;
            let manager_headers = session(
                &pool,
                manager,
                "c4-disposable-manager-session",
                json!(["settings.manage"]),
            )
            .await;
            let before = system_log_snapshot(&pool).await;
            let other_before = system_log_snapshot(&other).await;
            let (port, server) = start_server(&schema).await;
            let list = route("system/getSystemLog");
            let stats = route("system/getLogClearStats");
            let clear = route("system/clearSystemLog");
            for headers in [&owner, &manager_headers] {
                let (status, out) = http_get(port, &list, headers).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "settings.manage must suffice without owner"
                );
                assert_eq!(system_log_ids(&out), vec![own_id]);
                let (status, out) = http_get(port, &format!("{stats}?days=0"), headers).await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(out["data"]["total_logs"], json!(1));
                let (status, _) =
                    http_request(port, &clear, headers, Some(json!({"days":0,"limit":100}))).await;
                assert_eq!(status, StatusCode::CONFLICT);
            }
            for headers in [&viewer, &HeaderMap::new(), &other_owner] {
                for path in [&list, &format!("{stats}?days=0")] {
                    let (status, out) = http_get(port, path, headers).await;
                    assert!(matches!(
                        status,
                        StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
                    ));
                    assert_eq!(out["data"], Value::Null);
                }
                let (status, _) =
                    http_request(port, &clear, headers, Some(json!({"days":0,"limit":100}))).await;
                assert!(matches!(
                    status,
                    StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
                ));
            }
            for query in [
                "current=0",
                "current=-1",
                "current=no",
                "current=9223372036854775808",
                "current=9223372036854775807&page_size=100",
                "page_size=0",
                "page_size=-1",
                "page_size=101",
                "page_size=no",
                "level=debug",
                "level=all",
                "level=",
                "path=%2Fetc%2Fpasswd",
                "t=not-a-number",
            ] {
                let (status, _) = http_get(port, &format!("{list}?{query}"), &owner).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "list query: {query}"
                );
            }
            for query in [
                "",
                "days=-1",
                "days=366",
                "days=no",
                "days=2147483648",
                "days=0&level=debug",
                "days=0&level=all",
                "days=0&level=",
                "days=0&path=%2Fetc%2Fpasswd",
                "days=0&t=not-a-number",
            ] {
                let (status, _) = http_get(port, &format!("{stats}?{query}"), &owner).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "stats query: {query}"
                );
            }
            for payload in [
                json!({}),
                json!({"days":0}),
                json!({"limit":100}),
                json!({"days":-1,"limit":100}),
                json!({"days":366,"limit":100}),
                json!({"days":"no","limit":100}),
                json!({"days":null,"limit":100}),
                json!({"days":0.5,"limit":100}),
                json!({"days":0,"limit":99}),
                json!({"days":0,"limit":10001}),
                json!({"days":0,"limit":"no"}),
                json!({"days":0,"level":"debug","limit":100}),
                json!({"days":0,"level":"all","limit":100}),
                json!({"days":0,"level":"","limit":100}),
                json!({"days":0,"limit":100,"path":"/etc/passwd"}),
            ] {
                let (status, _) = http_request(port, &clear, &owner, Some(payload)).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid clear body"
                );
            }
            for body in [b"".as_slice(), b"{\"days\":", b"null", b"[]"] {
                let (status, _) =
                    http_multipart(port, &clear, &owner, "application/json", body).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "malformed clear body"
                );
            }
            let (status, _) = http_request(
                port,
                &format!("{clear}?days=0&limit=100"),
                &owner,
                Some(json!({"days":0,"limit":100})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(system_log_snapshot(&pool).await, before);
            assert_eq!(system_log_snapshot(&other).await, other_before);
            drop(server);
            // Inverse direction catches hardcoded default-tenant filters and proves
            // B's valid session really works in its own tenant, not just invalid auth.
            let (port, server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let (status, out) = http_get(port, &list, &other_owner).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(system_log_ids(&out), vec![other_id]);
            let (status, out) = http_get(port, &format!("{stats}?days=0"), &other_owner).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(out["data"]["total_logs"], json!(1));
            let (status, _) = http_request(
                port,
                &clear,
                &other_owner,
                Some(json!({"days":0,"limit":100})),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT);
            let (status, _) = http_get(port, &list, &owner).await;
            assert!(matches!(
                status,
                StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
            ));
            assert_eq!(system_log_snapshot(&other).await, other_before);
            drop(server);
        },
    )
    .await;
}
