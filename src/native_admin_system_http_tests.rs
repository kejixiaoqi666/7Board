//! Admin system/stat read routes (#196 `stat/getTrafficRank`, #197 `system/getAuditLog`,
//! #198 `system/getHorizonFailedJobs`, #199 `system/getQueueMasters`, #200 `system/getQueueStats`,
//! #201 `system/getQueueWorkload`) real loopback HTTP contracts.
//!
//! Every case drives the assembled admin router on a loopback port against a disposable PostgreSQL
//! schema, so routing, envelope shape, permission gate, tenant isolation and the authoritative rows
//! are exercised together. Upstream reference (commit 4f48e61a):
//! `V2/Admin/StatController::getTrafficRank`, `V2/Admin/SystemController::{getAuditLog,
//! getHorizonFailedJobs,getQueueStats}` and Horizon's `MasterSupervisorController@index`.
//!
//! Recorded deliberate divergences (see also the handler modules):
//!   * `stat/getTrafficRank` answers the bare upstream `{timestamp,data}` envelope; IDs are the
//!     compatibility integer IDs rendered as strings, `name` is the node name / user email, and an
//!     inverted range returns empty `data` exactly like upstream instead of a 422.
//!   * `system/getAuditLog` requires `settings.manage` (upstream only requires any logged-in admin)
//!     and answers the passport envelope on refusal; `keyword` matches `resource_id`/`details`
//!     because 7Board's audit table has no `uri`/`request_data` columns.
//!   * `system/getHorizonFailedJobs` never returns the job payload nor mail variables, caps
//!     `page_size` at 100 and reports `failed_at` as Unix seconds.
//!   * `system/getQueueMasters` reports the single real server process (no Horizon supervisors);
//!     `system/getQueueStats` derives every figure from `job_runs`/`mail_outbox`.
//!   * `system/getQueueWorkload` lists the real PostgreSQL queues (`job_runs` kinds plus `mail`) and
//!     counts only rows that are due (`status='queued' AND available_at <= now()`); `wait` is the
//!     oldest due row's queue age, `processes` is 0 and `split_queues` is null because 7Board has no
//!     Redis queue shards.
use super::admin_plugin_tests::{
    http_get, http_multipart, http_request, route, start_server, with_plugin_env,
};
use super::admin_stat_http_tests::{seed_ledger, seed_node_member, seed_user};
use super::*;

const START: i64 = 1_704_067_200; // 2024-01-01T00:00:00Z
const END: i64 = START + 1_000;
const PREV_BEFORE: i64 = START - 1_001; // one second before the previous window opens

fn assert_refused(value: &Value, message: &str) {
    assert_eq!(value["status"], json!("fail"), "{value}");
    assert_eq!(value["message"], json!(message), "{value}");
    assert_eq!(value["data"], Value::Null, "{value}");
    assert_eq!(value.as_object().unwrap().len(), 4, "{value}");
}

/// Compatibility (wire) ID of a seeded user, i.e. the `id` `getTrafficRank` must echo.
async fn compat_user(pool: &PgPool, email: &str) -> i64 {
    db_query("SELECT compat_user_id AS id FROM users WHERE email=$1")
        .bind(email)
        .fetch_one(pool)
        .await
        .unwrap()
        .get("id")
}

async fn compat_node(pool: &PgPool, name: &str) -> i64 {
    db_query("SELECT compat_node_id AS id FROM logical_nodes WHERE name=$1")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
        .get("id")
}

/// ISO8601 rendering of an epoch second, as produced by the module's SQL.
async fn iso(pool: &PgPool, at: i64) -> String {
    db_query(
        "SELECT to_char(to_timestamp($1)::timestamptz,'YYYY-MM-DD\"T\"HH24:MI:SSTZH:TZM') AS stamp",
    )
    .bind(at as f64)
    .fetch_one(pool)
    .await
    .unwrap()
    .get("stamp")
}

/// `(id, name, value, previousValue, change)` in the order the route must return it.
type RankRow = (i64, String, i64, i64, f64);

/// Seeds one tenant's ranking fixture. Returns the expected `type=user` rows (top ten only, extras
/// 3/2/1 fall outside the cut) and the expected `type=node` rows.
async fn seed_traffic_rank(pool: &PgPool, scale: i64) -> (Vec<RankRow>, Vec<RankRow>) {
    let a = seed_user(pool, "rank-a@example.invalid", START, START).await;
    let b = seed_user(pool, "rank-b@example.invalid", START, START).await;
    let only_previous = seed_user(pool, "rank-c@example.invalid", START, START).await;
    let on_nodes = seed_user(pool, "rank-node-user@example.invalid", START, START).await;
    let sink = seed_node_member(pool, "u-sink", "vless").await.1;
    let node_a = seed_node_member(pool, "node-a", "vless").await.1;
    let node_b = seed_node_member(pool, "node-b", "vmess").await.1;
    let bulk = seed_node_member(pool, "bulk", "vless").await.1;

    // Current window is the closed interval [START, END]; the previous one is [START-1000, START).
    seed_ledger(pool, sink, a, 100 * scale, 200 * scale, START + 1).await;
    seed_ledger(pool, sink, a, scale, scale, START).await; // start boundary counts
    seed_ledger(pool, sink, a, scale, scale, END).await; // end boundary counts
    seed_ledger(pool, sink, a, 50 * scale, 50 * scale, START - 500).await; // previous window
    seed_ledger(pool, sink, a, 1000 * scale, 1000 * scale, PREV_BEFORE).await; // before previous
    seed_ledger(pool, sink, a, 1000 * scale, 1000 * scale, END + 1).await; // after the window
    seed_ledger(pool, sink, b, 10 * scale, 10 * scale, START + 2).await;
    seed_ledger(pool, sink, only_previous, 7 * scale, 7 * scale, START - 1).await;

    seed_ledger(pool, node_a, on_nodes, 30 * scale, 40 * scale, START + 5).await;
    seed_ledger(pool, node_a, on_nodes, 10 * scale, 10 * scale, START - 500).await;
    seed_ledger(pool, node_b, on_nodes, 5 * scale, 5 * scale, START + 6).await;

    // Eleven more users with strictly decreasing traffic prove the hard top-10 cut.
    for i in 1..=11_i64 {
        let email = format!("rank-extra-{i}@example.invalid");
        let user = seed_user(pool, &email, START, START).await;
        seed_ledger(pool, bulk, user, i * scale, 0, START + 10).await;
    }

    let mut users = vec![
        (
            compat_user(pool, "rank-a@example.invalid").await,
            "rank-a@example.invalid".to_owned(),
            304 * scale,
            100 * scale,
            204.0,
        ),
        // The user behind the node fixture ranks on its own (70 current + 10 previous window).
        (
            compat_user(pool, "rank-node-user@example.invalid").await,
            "rank-node-user@example.invalid".to_owned(),
            80 * scale,
            20 * scale,
            300.0,
        ),
        (
            compat_user(pool, "rank-b@example.invalid").await,
            "rank-b@example.invalid".to_owned(),
            20 * scale,
            0,
            0.0,
        ),
    ];
    for i in (5..=11_i64).rev() {
        users.push((
            compat_user(pool, &format!("rank-extra-{i}@example.invalid")).await,
            format!("rank-extra-{i}@example.invalid"),
            i * scale,
            0,
            0.0,
        ));
    }
    // `u-sink` aggregates every user row on that node: 324 current, 114 previous (100 + 14).
    let nodes = vec![
        (
            compat_node(pool, "u-sink").await,
            "u-sink".to_owned(),
            324 * scale,
            114 * scale,
            184.2,
        ),
        (
            compat_node(pool, "node-a").await,
            "node-a".to_owned(),
            70 * scale,
            20 * scale,
            250.0,
        ),
        (
            compat_node(pool, "bulk").await,
            "bulk".to_owned(),
            66 * scale,
            0,
            0.0,
        ),
        (
            compat_node(pool, "node-b").await,
            "node-b".to_owned(),
            10 * scale,
            0,
            0.0,
        ),
    ];
    (users, nodes)
}

fn assert_rank_rows(out: &Value, expected: &[RankRow], stamp: &str) {
    let rows = out["data"].as_array().unwrap_or_else(|| panic!("{out}"));
    assert_eq!(rows.len(), expected.len(), "{out}");
    for (row, (id, name, value, previous, change)) in rows.iter().zip(expected) {
        assert_eq!(row["id"], json!(id.to_string()), "{row}");
        assert_eq!(row["name"], json!(name), "{row}");
        assert_eq!(row["value"], json!(value), "{row}");
        assert_eq!(row["previousValue"], json!(previous), "{row}");
        assert_eq!(row["change"], json!(change), "{row}");
        assert_eq!(row["timestamp"], json!(stamp), "{row}");
        assert_eq!(row.as_object().unwrap().len(), 6, "{row}");
    }
}

// #196 GET stat/getTrafficRank
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_traffic_rank_real_loopback_http_contract() {
    with_plugin_env(
        "system-traffic-rank",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            // Tenant B carries 10x traffic: any leak shows up as a 10x value.
            let (users, nodes) = seed_traffic_rank(&pool, 1).await;
            let _ = seed_traffic_rank(&other, 10).await;
            let (port, server) = start_server(&schema).await;
            let path = route("stat/getTrafficRank");
            let stamp = iso(&pool, END).await;
            let window = format!("start_time={START}&end_time={END}");

            let (status, out) = http_get(port, &format!("{path}?type=user&{window}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            // Upstream answers the bare `{timestamp,data}` envelope for this route.
            assert_eq!(out.as_object().unwrap().len(), 2, "{out}");
            assert_rank_rows(&out, &users, &stamp);
            let top = out["timestamp"].as_str().expect("timestamp");
            assert!(top.contains('T') && top.starts_with("20"), "{top}");
            let offset = &top[top.len() - 6..];
            assert!(
                offset.starts_with('+') || offset.starts_with('-'),
                "timestamp must carry an offset: {top}"
            );

            let (status, out) = http_get(port, &format!("{path}?type=node&{window}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_rank_rows(&out, &nodes, &stamp);

            // start == end is a single-instant window: only rows on that second, no previous value.
            let (status, instant) = http_get(
                port,
                &format!("{path}?type=user&start_time={START}&end_time={START}"),
                &owner,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{instant}");
            assert_rank_rows(
                &instant,
                &[(users[0].0, "rank-a@example.invalid".to_owned(), 2, 0, 0.0)],
                &iso(&pool, START).await,
            );

            // An inverted range is not an error upstream: empty data, no 422.
            let (status, inverted) = http_get(
                port,
                &format!("{path}?type=node&start_time={END}&end_time={START}"),
                &owner,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{inverted}");
            assert_eq!(inverted["data"], json!([]), "{inverted}");

            // Default window (last seven days) cannot reach the 2024 fixtures.
            let (status, defaulted) = http_get(port, &format!("{path}?type=node"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{defaulted}");
            assert_eq!(defaulted["data"], json!([]), "{defaulted}");

            // Validation keeps the passport envelope: type is required and enumerated.
            for query in ["", "?type=bogus"] {
                let (status, out) = http_get(port, &format!("{path}{query}"), &owner).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {out}");
                assert_refused(&out, "排行类型无效");
            }
            // Time bounds mirror upstream's 1000000000..9999999999 validation.
            for query in [
                format!("?type=user&start_time=999&end_time={END}"),
                format!("?type=user&start_time={START}&end_time=10000000000"),
            ] {
                let (status, out) = http_get(port, &format!("{path}{query}"), &owner).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {out}");
                assert_refused(&out, "时间范围无效");
            }
            // A non-numeric bound is a 422 passport, not axum's plain-text 400.
            let (status, out) =
                http_get(port, &format!("{path}?type=user&start_time=abc"), &owner).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_refused(&out, "查询参数格式不正确");

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &format!("{path}?type=user&{window}"), headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_refused(&out, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}

// #197 ANY system/getAuditLog
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_audit_log_real_loopback_http_contract() {
    with_plugin_env(
        "system-audit",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let actor: i64 = db_query("SELECT id FROM admin_users WHERE email='admin@example.invalid'")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            for i in 0..12_i64 {
                let details = if i == 0 {
                    json!({"keyword": "detail-0", "password": "audit-secret-value"})
                } else {
                    json!({"keyword": format!("detail-{i}")})
                };
                db_query(
                    "INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,\
                     resource_id,outcome,details) \
                     VALUES(sevenboard_tenant_or_null(),$1,$2,'test',$3,'success',$4)",
                )
                .bind(actor)
                .bind(if i % 2 == 0 { "audit.even" } else { "audit.odd" })
                .bind(format!("resource-{i}"))
                .bind(details)
                .execute(&pool)
                .await
                .unwrap();
            }
            // Another tenant's trail must never be counted or returned.
            let other_actor: i64 = db_query(
                "INSERT INTO admin_users(email,email_normalized,password_hash) \
                 VALUES('audit-b@example.invalid','audit-b@example.invalid','x') RETURNING id",
            )
            .fetch_one(&other)
            .await
            .unwrap()
            .get(0);
            db_query(
                "INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,\
                 resource_id,outcome) \
                 VALUES(sevenboard_tenant_or_null(),$1,'other.action','test','other-resource','success')",
            )
            .bind(other_actor)
            .execute(&other)
            .await
            .unwrap();

            let (port, server) = start_server(&schema).await;
            let path = route("system/getAuditLog");

            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            // Upstream answers the bare `{data,total}` body for this route.
            assert_eq!(out.as_object().unwrap().len(), 2, "{out}");
            assert_eq!(out["total"], json!(12), "{out}");
            let rows = out["data"].as_array().unwrap();
            assert_eq!(rows.len(), 10, "default page size 10: {out}");
            assert_eq!(rows[0]["resource_id"], json!("resource-11"), "{out}");
            assert_eq!(rows[1]["resource_id"], json!("resource-10"), "{out}");
            let text = out.to_string();
            assert!(!text.contains("audit-secret-value"), "{text}");
            let newest = &rows[0];
            assert_eq!(newest.as_object().unwrap().len(), 9, "{newest}");
            assert_eq!(newest["admin_id"], json!(actor), "{newest}");
            assert_eq!(newest["admin"]["id"], json!(actor), "{newest}");
            assert_eq!(newest["admin"]["email"], json!("admin@example.invalid"), "{newest}");
            assert_eq!(newest["action"], json!("audit.odd"), "{newest}");
            assert_eq!(newest["outcome"], json!("success"), "{newest}");
            assert!(newest["created_at"].as_i64().is_some(), "{newest}");

            // Page two holds the two oldest rows; the oldest carries a secret that must be masked.
            let (status, second) =
                http_get(port, &format!("{path}?current=2&page_size=10"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{second}");
            assert_eq!(second["total"], json!(12), "{second}");
            let page = second["data"].as_array().unwrap();
            assert_eq!(page.len(), 2, "{second}");
            assert_eq!(page[1]["resource_id"], json!("resource-0"), "{second}");
            assert_eq!(page[1]["details"]["keyword"], json!("detail-0"), "{second}");
            assert_eq!(page[1]["details"]["password"], json!("[REDACTED]"), "{second}");
            assert!(!second.to_string().contains("audit-secret-value"), "{second}");

            // Filters: action, admin, and a case-insensitive keyword over resource/details.
            let (_, even) = http_get(port, &format!("{path}?action=audit.even"), &owner).await;
            assert_eq!(even["total"], json!(6), "{even}");
            let (_, by_admin) = http_get(port, &format!("{path}?admin_id={actor}"), &owner).await;
            assert_eq!(by_admin["total"], json!(12), "{by_admin}");
            let (_, by_other) = http_get(port, &format!("{path}?admin_id=999999"), &owner).await;
            assert_eq!(by_other["total"], json!(0), "{by_other}");
            let (_, keyword) = http_get(port, &format!("{path}?keyword=detail-3"), &owner).await;
            assert_eq!(keyword["total"], json!(1), "{keyword}");
            let (_, upper) = http_get(port, &format!("{path}?keyword=RESOURCE-4"), &owner).await;
            assert_eq!(upper["total"], json!(1), "{upper}");
            let (_, miss) = http_get(port, &format!("{path}?keyword=does-not-exist"), &owner).await;
            assert_eq!(miss["total"], json!(0), "{miss}");
            // page_size is clamped to 10..=100 (upstream only enforces the lower bound).
            let (_, clamped) = http_get(port, &format!("{path}?page_size=1000"), &owner).await;
            assert_eq!(clamped["data"].as_array().unwrap().len(), 12, "{clamped}");
            let (_, small) = http_get(port, &format!("{path}?page_size=5"), &owner).await;
            assert_eq!(small["data"].as_array().unwrap().len(), 10, "{small}");

            // POST parity: the same filters arrive as a JSON body.
            let (status, posted) =
                http_request(port, &path, &owner, Some(json!({"action": "audit.odd"}))).await;
            assert_eq!(status, StatusCode::OK, "{posted}");
            assert_eq!(posted["total"], json!(6), "{posted}");
            assert_eq!(posted, http_get(port, &format!("{path}?action=audit.odd"), &owner).await.1);
            let (status, empty) = http_multipart(port, &path, &owner, "application/json", b"").await;
            assert_eq!(status, StatusCode::OK, "{empty}");
            assert_eq!(empty["total"], json!(12), "{empty}");
            let (status, malformed) =
                http_multipart(port, &path, &owner, "application/json", b"{\"current\":").await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{malformed}");
            assert_eq!(malformed["error"], json!("invalid_request"), "{malformed}");

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_refused(&out, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}

/// One `job_runs` row with explicit timestamps, all relative to the database clock.
#[allow(clippy::too_many_arguments)]
async fn seed_run(
    pool: &PgPool,
    kind: &str,
    status: &str,
    attempts: i32,
    created_ago: &str,
    started_ago: Option<&str>,
    finished_ago: Option<&str>,
    err: Option<&str>,
) -> Uuid {
    let id = Uuid::new_v4();
    db_query(
        "INSERT INTO job_runs(id,kind,status,attempts,available_at,started_at,finished_at,\
         last_error,payload,created_at) \
         VALUES($1,$2,$3,$4,now()-($5::interval),\
         CASE WHEN $6::text IS NULL THEN NULL ELSE now()-($6::interval) END,\
         CASE WHEN $7::text IS NULL THEN NULL ELSE now()-($7::interval) END,$8,\
         '{\"secret\":\"payload-secret\"}',now()-($5::interval))",
    )
    .bind(id)
    .bind(kind)
    .bind(status)
    .bind(attempts)
    .bind(created_ago)
    .bind(started_ago)
    .bind(finished_ago)
    .bind(err)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// One `mail_outbox` row; `sent` also fills the `sent_at` finish marker.
async fn seed_mail(pool: &PgPool, status: &str, attempts: i32, ago: &str, err: Option<&str>) {
    db_query(
        "INSERT INTO mail_outbox(id,recipient,subject,template,variables,status,attempts,\
         available_at,last_error,created_at,sent_at) \
         VALUES($1,'a@example.invalid','s','verify',$2,$3,$4,now()-($5::interval),$6,\
         now()-($5::interval),CASE WHEN $3::text='sent' THEN now()-($5::interval) END)",
    )
    .bind(Uuid::new_v4())
    .bind(json!({"code": "123456"}))
    .bind(status)
    .bind(attempts)
    .bind(ago)
    .bind(err)
    .execute(pool)
    .await
    .unwrap();
}

// #198 GET system/getHorizonFailedJobs
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_failed_jobs_real_loopback_http_contract() {
    with_plugin_env(
        "system-failed-jobs",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let long = "x".repeat(2_500);
            seed_run(&pool, "reconcile", "failed", 1, "300 seconds", Some("15 seconds"), Some("5 seconds"), Some(&long)).await;
            seed_run(&pool, "traffic", "failed", 3, "300 seconds", Some("70 seconds"), Some("50 seconds"), Some("boom: upstream timeout")).await;
            seed_mail(&pool, "failed", 3, "120 seconds", Some("smtp refused")).await;
            for i in 1..=10_i64 {
                let finished = format!("{} seconds", 200 + 10 * i);
                seed_run(&pool, "traffic", "failed", i as i32, "600 seconds", Some("400 seconds"), Some(&finished), Some(&format!("extra failure {i}"))).await;
            }
            // A succeeded run and a queued run are not failures.
            seed_run(&pool, "traffic", "succeeded", 1, "300 seconds", Some("20 seconds"), Some("1 seconds"), None).await;
            seed_run(&pool, "traffic", "queued", 0, "10 seconds", None, None, None).await;
            // Tenant B's failure must not be counted for tenant A.
            seed_run(&other, "traffic", "failed", 1, "60 seconds", Some("50 seconds"), Some("40 seconds"), Some("other tenant boom")).await;

            let (port, server) = start_server(&schema).await;
            let path = route("system/getHorizonFailedJobs");

            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out.as_object().unwrap().len(), 4, "{out}");
            assert_eq!(out["total"], json!(13), "{out}");
            assert_eq!(out["current"], json!(1), "{out}");
            assert_eq!(out["page_size"], json!(20), "upstream default 20: {out}");
            let rows = out["data"].as_array().unwrap();
            // Default page size is 20, so the first page carries all thirteen failures.
            assert_eq!(rows.len(), 13, "{out}");
            for row in rows {
                assert_eq!(row.as_object().unwrap().len(), 7, "{row}");
                assert_eq!(row["connection"], json!("postgres"), "{row}");
                assert!(row["failed_at"].as_i64().is_some(), "{row}");
                assert!(row["id"].is_string(), "{row}");
            }
            // Newest failure first, and the exception is truncated to 2000 characters.
            assert_eq!(rows[0]["queue"], json!("reconcile"), "{out}");
            assert_eq!(rows[0]["exception"].as_str().unwrap().len(), 2_000, "{out}");
            assert_eq!(rows[1]["name"], json!("traffic"), "{out}");
            assert_eq!(rows[1]["queue"], json!("traffic"), "{out}");
            assert_eq!(rows[1]["attempts"], json!(3), "{out}");
            assert_eq!(rows[1]["exception"], json!("boom: upstream timeout"), "{out}");
            assert_eq!(rows[2]["queue"], json!("mail"), "{out}");
            assert_eq!(rows[2]["exception"], json!("smtp refused"), "{out}");
            let stamps: Vec<i64> = rows.iter().map(|row| row["failed_at"].as_i64().unwrap()).collect();
            assert!(stamps.windows(2).all(|pair| pair[0] >= pair[1]), "{stamps:?}");
            // Neither the job payload nor the mail variables may leak (codes, secrets).
            let text = out.to_string();
            assert!(!text.contains("payload-secret"), "{text}");
            assert!(!text.contains("123456"), "{text}");

            // Page two: three remaining failures, `page_size` clamped to 10..=100.
            let (status, page) = http_get(port, &format!("{path}?current=2&page_size=10"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            assert_eq!(page["total"], json!(13), "{page}");
            assert_eq!(page["current"], json!(2), "{page}");
            assert_eq!(page["data"].as_array().unwrap().len(), 3, "{page}");
            let (_, clamped) = http_get(port, &format!("{path}?page_size=5"), &owner).await;
            assert_eq!(clamped["page_size"], json!(10), "{clamped}");
            let (_, wide) = http_get(port, &format!("{path}?page_size=1000"), &owner).await;
            assert_eq!(wide["page_size"], json!(100), "{wide}");
            assert_eq!(wide["data"].as_array().unwrap().len(), 13, "{wide}");
            let (_, zero) = http_get(port, &format!("{path}?current=0"), &owner).await;
            assert_eq!(zero["current"], json!(1), "{zero}");

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, denied) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
                assert_refused(&denied, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}

// #199 GET system/getQueueMasters
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_queue_masters_real_loopback_http_contract() {
    with_plugin_env(
        "system-queue-masters",
        |schema, _pool, _other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("system/getQueueMasters");
            let host = std::fs::read_to_string("/etc/hostname")
                .map(|name| name.trim().to_owned())
                .unwrap_or_else(|_| "7board".to_owned());

            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], json!("success"), "{out}");
            let masters = out["data"].as_array().unwrap();
            // Exactly one entry: the real server process, no fabricated supervisors.
            assert_eq!(masters.len(), 1, "{out}");
            let master = &masters[0];
            assert_eq!(master.as_object().unwrap().len(), 6, "{master}");
            assert_eq!(master["name"], json!(host), "{master}");
            assert_eq!(master["pid"], json!(std::process::id()), "{master}");
            assert_eq!(master["status"], json!("running"), "{master}");
            assert!(master["build_id"].is_string(), "{master}");
            assert!(master["started_at"].as_i64().is_some_and(|at| at > 0), "{master}");
            assert_eq!(master["supervisors"], json!([]), "{master}");

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, denied) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
                assert_refused(&denied, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}

// #200 GET system/getQueueStats
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_queue_stats_real_loopback_http_contract() {
    with_plugin_env(
        "system-queue-stats",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("system/getQueueStats");

            // Empty state stays honest: no workers, no queues, no failures.
            let (status, empty) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{empty}");
            assert_eq!(empty["data"]["failedJobs"], json!(0), "{empty}");
            assert_eq!(empty["data"]["jobsPerMinute"], json!(0), "{empty}");
            assert_eq!(empty["data"]["recentJobs"], json!(0), "{empty}");
            assert_eq!(empty["data"]["pausedMasters"], json!(0), "{empty}");
            assert_eq!(empty["data"]["processes"], json!(0), "{empty}");
            assert_eq!(empty["data"]["status"], json!(false), "{empty}");
            assert_eq!(empty["data"]["wait"], json!({}), "{empty}");
            assert_eq!(empty["data"]["queueWithMaxRuntime"], Value::Null, "{empty}");
            assert_eq!(empty["data"]["queueWithMaxThroughput"], Value::Null, "{empty}");

            // `traffic`: one success (10 s runtime), one failure that was queued 300 days ago and
            // only failed 50 s ago, one still waiting 90 s.
            seed_run(&pool, "traffic", "succeeded", 1, "300 seconds", Some("40 seconds"), Some("30 seconds"), None).await;
            seed_run(&pool, "reconcile", "succeeded", 1, "300 seconds", Some("15 seconds"), Some("10 seconds"), None).await;
            seed_run(&pool, "traffic", "failed", 2, "300 days", Some("70 seconds"), Some("50 seconds"), Some("timeout")).await;
            seed_run(&pool, "traffic", "queued", 0, "90 seconds", None, None, None).await;
            seed_mail(&pool, "failed", 3, "120 seconds", Some("smtp refused")).await;
            seed_mail(&pool, "queued", 0, "5 seconds", None).await;

            let (status, stats) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{stats}");
            assert_eq!(stats["status"], json!("success"), "{stats}");
            // Failure counted by failure time, not queue time (Horizon trims failed by failed_at).
            assert_eq!(stats["data"]["failedJobs"], json!(2), "{stats}");
            // Recent jobs are the runs queued within the last hour (Horizon `trim.recent`).
            assert_eq!(stats["data"]["recentJobs"], json!(5), "{stats}");
            assert_eq!(stats["data"]["jobsPerMinute"], json!(3), "{stats}");
            assert_eq!(stats["data"]["periods"]["failedJobs"], json!(10080), "{stats}");
            assert_eq!(stats["data"]["periods"]["recentJobs"], json!(60), "{stats}");
            assert_eq!(stats["data"]["processes"], json!(0), "{stats}");
            assert_eq!(stats["data"]["pausedMasters"], json!(0), "{stats}");
            assert_eq!(stats["data"]["status"], json!(false), "{stats}");
            // Highest average runtime: traffic (10 s + 20 s)/2 beats reconcile 5 s.
            assert_eq!(stats["data"]["queueWithMaxRuntime"], json!("traffic"), "{stats}");
            // Most completions in the last hour: traffic 2, reconcile 1.
            assert_eq!(stats["data"]["queueWithMaxThroughput"], json!("traffic"), "{stats}");
            let wait = stats["data"]["wait"].as_object().unwrap();
            assert_eq!(wait.len(), 1, "upstream takes only the first queue: {stats}");
            let waited = wait["postgres:traffic"].as_i64().expect("wait seconds");
            assert!((85..=120).contains(&waited), "{waited}");

            // Another tenant's queues must not move tenant A's numbers.
            for _ in 0..3 {
                seed_run(&other, "traffic", "failed", 1, "60 seconds", Some("50 seconds"), Some("40 seconds"), Some("other")).await;
            }
            seed_mail(&other, "failed", 1, "60 seconds", Some("other")).await;
            let (_, again) = http_get(port, &path, &owner).await;
            assert_eq!(again["data"]["failedJobs"], json!(2), "{again}");
            assert_eq!(again["data"]["recentJobs"], json!(5), "{again}");

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, denied) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
                assert_refused(&denied, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}

/// One `job_runs` row whose `available_at` is still in the future (a delayed retry, not runnable).
async fn seed_delayed(pool: &PgPool, kind: &str, delay: &str) {
    db_query(
        "INSERT INTO job_runs(id,kind,status,attempts,available_at,created_at,payload) \
         VALUES($1,$2,'queued',1,now()+($3::interval),now()-interval '90 seconds','{}')",
    )
    .bind(Uuid::new_v4())
    .bind(kind)
    .bind(delay)
    .execute(pool)
    .await
    .unwrap();
}

// #201 GET system/getQueueWorkload
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_queue_workload_real_loopback_http_contract() {
    with_plugin_env(
        "system-queue-workload",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = route("system/getQueueWorkload");

            // Empty state: no fabricated queues, no workers, upstream envelope.
            let (status, empty) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{empty}");
            assert_eq!(empty["status"], json!("success"), "{empty}");
            assert_eq!(empty["data"], json!([]), "{empty}");
            assert_eq!(empty.as_object().unwrap().len(), 4, "{empty}");

            // Real rows: two runnable pending jobs (`traffic` 30 s ago, `mail` 5 s ago), finished
            // jobs that are not pending work, and a delayed retry that is not yet runnable.
            seed_run(&pool, "traffic", "queued", 0, "30 seconds", None, None, None).await;
            seed_run(&pool, "traffic", "succeeded", 1, "300 seconds", Some("40 seconds"), Some("30 seconds"), None).await;
            seed_run(&pool, "reconcile", "failed", 2, "600 seconds", Some("550 seconds"), Some("500 seconds"), Some("boom")).await;
            seed_mail(&pool, "queued", 0, "5 seconds", None).await;
            seed_mail(&pool, "sent", 1, "20 seconds", None).await;
            seed_delayed(&pool, "backfill", "300 seconds").await;

            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], json!("success"), "{out}");
            let queues = out["data"].as_array().unwrap();
            let names: Vec<&str> = queues.iter().map(|q| q["name"].as_str().unwrap()).collect();
            // Sorted by name like upstream `sortBy('name')`; a queue only holding a delayed retry
            // still appears (Horizon lists configured queues) but with no runnable work.
            assert_eq!(names, vec!["backfill", "mail", "reconcile", "traffic"], "{out}");

            for q in queues {
                // Horizon workload shape: exactly these five keys, no job payloads.
                let keys: Vec<&str> = q.as_object().unwrap().keys().map(String::as_str).collect();
                assert_eq!(keys, vec!["length", "name", "processes", "split_queues", "wait"], "{q}");
                assert_eq!(q["processes"], json!(0), "no Horizon workers exist: {q}");
                assert_eq!(q["split_queues"], Value::Null, "{q}");
            }
            let traffic = &queues[3];
            assert_eq!(traffic["length"], json!(1), "only the due pending row counts: {traffic}");
            let waited = traffic["wait"].as_i64().unwrap();
            assert!((25..=90).contains(&waited), "wait is the due row's queue age: {waited}");
            assert_eq!(queues[1]["length"], json!(1), "mail outbox pending row: {out}");
            assert!(queues[1]["wait"].as_i64().unwrap() <= 30, "{out}");
            assert_eq!(queues[2]["length"], json!(0), "failed is not pending: {out}");
            assert_eq!(queues[0]["length"], json!(0), "delayed retry is not runnable yet: {out}");
            assert_eq!(queues[0]["wait"], json!(0), "{out}");
            let text = out.to_string();
            assert!(
                !text.contains("payload-secret") && !text.contains("123456") && !text.contains("boom"),
                "{text}"
            );

            // Another tenant's due jobs never move this tenant's queues.
            seed_run(&other, "traffic", "queued", 0, "900 seconds", None, None, None).await;
            seed_delayed(&other, "backfill", "60 seconds").await;
            let (_, again) = http_get(port, &path, &owner).await;
            let again = again["data"].as_array().unwrap();
            assert_eq!(again.len(), 4, "{again:?}");
            assert_eq!(again[3]["length"], json!(1), "tenant B leaked into length: {again:?}");
            assert!(again[0]["wait"].as_i64().unwrap() <= 0, "tenant B leaked into wait: {again:?}");

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, denied) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
                assert_refused(&denied, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}
