//! Admin system status / queue views (`/api/v2/{admin}/system/*`) against a disposable
//! PostgreSQL. Proves: empty state is honest (no fake workers), seeded job_runs/mail_outbox rows
//! are reported per queue, failed jobs are paged without payload/mail variables, update is
//! refused, a non-settings admin is forbidden and another tenant sees none of the rows.
use super::admin_notice_tests::{body, second_admin, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::*;

async fn seed_job(pool: &PgPool, kind: &str, status: &str, err: Option<&str>) {
    db_query(
        "INSERT INTO job_runs(id,kind,status,attempts,available_at,started_at,finished_at,last_error,payload) \
         VALUES($1,$2,$3,1,now()-interval '30 seconds', \
         CASE WHEN $3 IN ('succeeded','failed') THEN now()-interval '20 seconds' END, \
         CASE WHEN $3 IN ('succeeded','failed') THEN now()-interval '10 seconds' END,$4,'{\"secret\":\"payload-secret\"}')",
    )
    .bind(Uuid::new_v4())
    .bind(kind)
    .bind(status)
    .bind(err)
    .execute(pool)
    .await
    .unwrap();
}

/// One finished `job_runs` row whose `finished_at` is `ago` in the past (database clock).
async fn seed_finished(pool: &PgPool, kind: &str, ago: &str) {
    db_query(
        "INSERT INTO job_runs(id,kind,status,attempts,available_at,started_at,finished_at,payload) \
         VALUES($1,$2,'succeeded',1,now()-($3::interval),now()-($3::interval),\
         now()-($3::interval),'{}')",
    )
    .bind(Uuid::new_v4())
    .bind(kind)
    .bind(ago)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_status_real_loopback_http_contract() {
    super::admin_plugin_tests::with_plugin_env(
        "system-status",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = super::admin_plugin_tests::route("system/getSystemStatus");

            // Empty state is honest: no scheduler, no Horizon, no fabricated runtime; the extra
            // self-proving fields report the real schema/process instead of guessing.
            let (status, out) = super::admin_plugin_tests::http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], json!("success"), "{out}");
            assert_eq!(out.as_object().unwrap().len(), 4, "{out}");
            assert_eq!(out["data"].as_object().unwrap().len(), 9, "{out}");
            assert_eq!(out["data"]["schedule"], json!(false), "{out}");
            assert_eq!(out["data"]["horizon"], json!(false), "{out}");
            assert_eq!(out["data"]["schedule_last_runtime"], Value::Null, "{out}");
            assert_eq!(out["data"]["database"], json!(true), "{out}");
            assert_eq!(out["data"]["schema_version"], json!(CURRENT_SCHEMA_VERSION), "{out}");
            assert_eq!(
                out["data"]["expected_schema_version"],
                json!(CURRENT_SCHEMA_VERSION),
                "{out}"
            );
            assert!(out["data"]["build_id"].is_string(), "{out}");
            let started = out["data"]["started_at"].as_i64().expect("started_at");
            assert!(started > 0, "{out}");
            assert!(
                out["data"]["uptime_seconds"].as_i64().unwrap() >= 0,
                "{out}"
            );

            // A stale finished job keeps `schedule` false but is still reported as last runtime.
            seed_finished(&pool, "traffic", "600 seconds").await;
            let (_, stale) = super::admin_plugin_tests::http_get(port, &path, &owner).await;
            assert_eq!(stale["data"]["schedule"], json!(false), "{stale}");
            let stale_at = stale["data"]["schedule_last_runtime"]
                .as_i64()
                .expect("stale runtime");
            assert!(stale_at > 0, "{stale}");

            // A job finished 20 s ago marks the scheduler alive and moves the runtime forward.
            seed_finished(&pool, "reconcile", "20 seconds").await;
            let (_, live) = super::admin_plugin_tests::http_get(port, &path, &owner).await;
            assert_eq!(live["data"]["schedule"], json!(true), "{live}");
            let live_at = live["data"]["schedule_last_runtime"].as_i64().unwrap();
            assert!(live_at > stale_at, "{live}");

            // A fresher job in another tenant must not move this tenant's status.
            seed_finished(&other, "traffic", "1 seconds").await;
            let (_, again) = super::admin_plugin_tests::http_get(port, &path, &owner).await;
            assert_eq!(
                again["data"]["schedule_last_runtime"].as_i64().unwrap(),
                live_at,
                "tenant B leaked into the schedule runtime: {again}"
            );

            // Read-only and anonymous admins are refused with the passport envelope.
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, denied) =
                    super::admin_plugin_tests::http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
                assert_eq!(denied["status"], json!("fail"), "{denied}");
                assert_eq!(denied["message"], json!("无权访问"), "{denied}");
                assert_eq!(denied["data"], Value::Null, "{denied}");
                assert_eq!(denied.as_object().unwrap().len(), 4, "{denied}");
            }
            drop(server);
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_system_status_queues_and_isolation() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "system-owner", json!(["owner"])).await;
    let st = state(&pool);
    mark_process_started();

    // Empty state: no workers, no queues, no failures.
    let (status, stats) =
        body(xboard_admin_queue_stats(State(st.clone()), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["data"]["failedJobs"], 0);
    assert_eq!(stats["data"]["processes"], 0);
    assert_eq!(stats["data"]["status"], false);
    assert_eq!(stats["data"]["wait"], json!({}));
    let (_, wl) = body(xboard_admin_queue_workload(State(st.clone()), owner.clone()).await).await;
    assert_eq!(wl["data"], json!([]));
    let (_, sys) = body(xboard_admin_system_status(State(st.clone()), owner.clone()).await).await;
    assert_eq!(sys["data"]["schedule"], false);
    assert_eq!(sys["data"]["horizon"], false);
    assert_eq!(sys["data"]["schedule_last_runtime"], Value::Null);
    assert_eq!(sys["data"]["database"], true);
    assert_eq!(sys["data"]["schema_version"], json!(CURRENT_SCHEMA_VERSION));

    // Seed real rows.
    seed_job(&pool, "traffic", "succeeded", None).await;
    seed_job(&pool, "traffic", "queued", None).await;
    seed_job(&pool, "reconcile", "failed", Some("boom: upstream timeout")).await;
    db_query(
        "INSERT INTO mail_outbox(id,recipient,subject,template,variables,status,attempts,last_error) \
         VALUES($1,'a@example.invalid','s','verify','{\"code\":\"123456\"}','failed',3,'smtp refused')",
    )
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();

    let (_, sys) = body(xboard_admin_system_status(State(st.clone()), owner.clone()).await).await;
    assert_eq!(sys["data"]["schedule"], true);
    assert!(sys["data"]["schedule_last_runtime"].as_i64().is_some());
    let (_, stats) = body(xboard_admin_queue_stats(State(st.clone()), owner.clone()).await).await;
    assert_eq!(stats["data"]["failedJobs"], 2);
    assert_eq!(stats["data"]["recentJobs"], 4);
    assert_eq!(stats["data"]["jobsPerMinute"], 2);
    assert!(stats["data"]["wait"]["postgres:traffic"].as_i64().unwrap() >= 29);
    let (_, wl) = body(xboard_admin_queue_workload(State(st.clone()), owner.clone()).await).await;
    let names: Vec<&str> = wl["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["mail", "reconcile", "traffic"]);
    let traffic = &wl["data"][2];
    assert_eq!(traffic["length"], 1);
    assert_eq!(traffic["processes"], 0);

    let (status, failed) = body(
        xboard_admin_failed_jobs(
            State(st.clone()),
            owner.clone(),
            Query(FailedJobsQuery {
                current: Some("1".into()),
                page_size: Some("10".into()),
            }),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(failed["total"], 2);
    let text = failed.to_string();
    assert!(text.contains("smtp refused") && text.contains("boom: upstream timeout"));
    assert!(
        !text.contains("payload-secret") && !text.contains("123456"),
        "{text}"
    );

    let (_, masters) =
        body(xboard_admin_queue_masters(State(st.clone()), owner.clone()).await).await;
    assert_eq!(masters["data"][0]["pid"], json!(std::process::id()));
    assert_eq!(masters["data"][0]["supervisors"], json!([]));

    let (status, upd) =
        body(xboard_admin_update_refused(State(st.clone()), owner.clone()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{upd}");

    // Permission: plans-only admin refused.
    let viewer = session(
        &pool,
        second_admin(&pool, "sys-viewer@example.invalid").await,
        "system-viewer",
        json!(["plans"]),
    )
    .await;
    let (status, _) = body(xboard_admin_queue_stats(State(st.clone()), viewer.clone()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(xboard_admin_update_refused(State(st.clone()), viewer).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Tenant isolation: other tenant's admin sees empty queues.
    let other_admin = seed_admin(&other).await;
    let other_owner = session(&other, other_admin, "system-other", json!(["owner"])).await;
    let (status, ostats) =
        body(xboard_admin_queue_stats(State(state(&other)), other_owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK, "{ostats}");
    assert_eq!(ostats["data"]["failedJobs"], 0);
    assert_eq!(ostats["data"]["recentJobs"], 0);
    let (_, owl) = body(xboard_admin_queue_workload(State(state(&other)), other_owner).await).await;
    assert_eq!(owl["data"], json!([]));

    drop_env(admin_pool, schema, vec![pool, other]).await;
}
