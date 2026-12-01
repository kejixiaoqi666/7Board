//! Admin notice API (`/api/v2/{admin}/notice/*`) against a disposable PostgreSQL.
//!
//! Proves persisted outcomes: create/update/show/sort/drop land in `notices`, every write
//! leaves an audit row, invalid input is refused without writes, a non-content admin is
//! forbidden and another tenant can neither read nor mutate the rows.
//! Shared request helpers (`state`, `session`, `body`) are reused by the other branch-A tests.
use super::admin_plugin_tests::{
    http_form_request, http_request, start_server, start_server_for_tenant,
};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::*;
use axum::body::{Bytes, to_bytes};
use sha2::{Digest, Sha256};

pub(super) fn state(pool: &PgPool) -> AppState {
    AppState {
        pool: Some(pool.clone()),
        build_id: Arc::from("test"),
        db_error: None,
        migration_applied: true,
    }
}

/// Creates an admin session with `roles` for `admin` and returns bearer + JSON headers.
pub(super) async fn session(pool: &PgPool, admin: i64, token: &str, roles: Value) -> HeaderMap {
    db_query("UPDATE admin_users SET roles=$2 WHERE id=$1")
        .bind(admin)
        .bind(roles)
        .execute(pool)
        .await
        .unwrap();
    db_query(
        "INSERT INTO admin_sessions(id,admin_user_id,token_hash,expires_at) \
         VALUES($1,$2,$3,now()+interval '1 hour')",
    )
    .bind(Uuid::new_v4())
    .bind(admin)
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .execute(pool)
    .await
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    headers.insert("content-type", "application/json".parse().unwrap());
    headers
}

pub(super) async fn second_admin(pool: &PgPool, email: &str) -> i64 {
    db_query(
        "INSERT INTO admin_users(email,email_normalized,password_hash) VALUES($1,$1,'x') RETURNING id",
    )
    .bind(email)
    .fetch_one(pool)
    .await
    .unwrap()
    .get::<i64, _>("id")
}

pub(super) async fn body(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub(super) fn json_body(value: Value) -> Bytes {
    Bytes::from(value.to_string())
}

pub(super) async fn audit_count(pool: &PgPool, action: &str) -> i64 {
    db_query("SELECT count(*)::bigint FROM audit_events WHERE action=$1")
        .bind(action)
        .fetch_one(pool)
        .await
        .unwrap()
        .get(0)
}

async fn notices(pool: &PgPool) -> Vec<(i64, String, bool, i32)> {
    db_query("SELECT id,title,show,sort FROM notices ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_notice_crud_sort_audit_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "notice-owner", json!(["owner"])).await;
    let st = state(&pool);

    // Create two notices; the second carries image + tags + show.
    let (status, created) = body(
        xboard_admin_notice_save(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"title": "维护通知", "content": "今晚维护"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["data"], true);
    let (status, _) = body(
        xboard_admin_notice_save(
            State(st.clone()),
            owner.clone(),
            json_body(json!({
                "title": "新节点", "content": "上线", "show": true,
                "img_url": "https://img.example.invalid/a.png", "tags": ["节点", "公告"]
            })),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = notices(&pool).await;
    assert_eq!(rows.len(), 2);
    let (first, second) = (rows[0].0, rows[1].0);
    assert!(!rows[0].2 && rows[1].2);
    assert_eq!(audit_count(&pool, "notice.create").await, 2);

    // Invalid input writes nothing.
    for bad_body in [
        json!({"title": "", "content": "x"}),
        json!({"title": "x", "content": "y", "img_url": "javascript:alert(1)"}),
        json!({"title": "x", "content": "y", "id": "abc"}),
    ] {
        let (status, _) = body(
            xboard_admin_notice_save(State(st.clone()), owner.clone(), json_body(bad_body)).await,
        )
        .await;
        assert!(!status.is_success());
    }
    assert_eq!(notices(&pool).await.len(), 2);

    // Edit through save(id) and the update alias.
    let (status, _) = body(
        xboard_admin_notice_save(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"id": first, "title": "维护通知（更新）", "content": "改期"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = body(
        xboard_admin_notice_update(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"id": second, "title": "新节点上线", "content": "上线"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = notices(&pool).await;
    assert_eq!(rows[0].1, "维护通知（更新）");
    assert_eq!(rows[1].1, "新节点上线");
    assert!(rows[1].2, "update without show keeps visibility");

    // Toggle show and reorder.
    let (status, _) = body(
        xboard_admin_notice_show(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"id": first})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = body(
        xboard_admin_notice_sort(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"ids": [second, first]})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = notices(&pool).await;
    assert!(rows[0].2, "show toggled on");
    assert_eq!((rows[0].3, rows[1].3), (2, 1));
    // A sort naming a missing id rolls back entirely.
    let (status, _) = body(
        xboard_admin_notice_sort(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"ids": [first, 999_999]})),
        )
        .await,
    )
    .await;
    assert!(!status.is_success());
    assert_eq!(notices(&pool).await[0].3, 2);

    // Fetch returns sort ASC with the persisted fields.
    let (status, list) = body(
        xboard_admin_notice_fetch(State(st.clone()), owner.clone(), Query(AdminEmptyQuery {}))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list = list["data"].as_array().unwrap().clone();
    assert_eq!(list[0]["id"], second);
    assert_eq!(list[0]["tags"], json!(["节点", "公告"]));
    assert_eq!(list[0]["img_url"], "https://img.example.invalid/a.png");

    // Permission: a plans-only admin is refused; another tenant sees/changes nothing.
    let viewer = session(
        &pool,
        second_admin(&pool, "viewer@example.invalid").await,
        "notice-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (status, _) = body(
        xboard_admin_notice_drop(State(st.clone()), viewer, json_body(json!({"id": first}))).await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_notice_drop(
            State(state(&other)),
            owner.clone(),
            json_body(json!({"id": first})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(notices(&pool).await.len(), 2);
    let other_rows: i64 = db_query("SELECT count(*)::bigint FROM notices")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(other_rows, 0);

    // Drop removes the row and audits it.
    let (status, _) = body(
        xboard_admin_notice_drop(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"id": first})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(notices(&pool).await.len(), 1);
    assert_eq!(audit_count(&pool, "notice.drop").await, 1);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}

/// Upstream `V2/Admin/NoticeController::drop` over real loopback HTTP.
///
/// Upstream trims `id` through the global `TrimStrings` middleware, answers `422 公告ID不能为空`
/// for an empty id, `400 公告不存在` for a missing/foreign row and `data=true` only after the row
/// is really gone. The response alone is never trusted: every assertion re-reads the authoritative
/// row through the tenant-bound pools.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_notice_drop_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "notice-drop-owner",
                json!(["content.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "notice-drop-viewer@example.invalid").await,
                "notice-drop-viewer",
                json!(["plans.manage"]),
            )
            .await;

            let seed = |pool: &PgPool, title: &'static str| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "INSERT INTO notices (tenant_id, title, content, show) \
                         SELECT sevenboard_tenant_or_null(), $1, '正文', true \
                         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
                    )
                    .bind(title)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>("id")
                }
            };
            let titles = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query("SELECT title FROM notices WHERE tenant_id = sevenboard_tenant_or_null() ORDER BY id")
                        .fetch_all(&pool)
                        .await
                        .unwrap()
                        .iter()
                        .map(|r| r.get::<String, _>(0))
                        .collect::<Vec<String>>()
                }
            };
            let drops = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT resource_type,resource_id,outcome FROM audit_events \
                         WHERE action='notice.drop' ORDER BY id",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| {
                        (
                            r.get::<String, _>(0),
                            r.get::<String, _>(1),
                            r.get::<String, _>(2),
                        )
                    })
                    .collect::<Vec<(String, String, String)>>()
                }
            };

            let mine = seed(&pool, "待删除公告").await;
            let keep = seed(&pool, "保留公告").await;
            let foreign = seed(&other, "他租户公告").await;

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // 1. A padded id is what Laravel `TrimStrings` hands to the controller, so `" <id> "`
            // must drop the same row instead of being refused as a malformed id.
            let (status, out) = http_request(
                port,
                &api("notice/drop"),
                &owner,
                Some(json!({ "id": format!(" {mine} ") })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "TrimStrings id parity: {out}");
            assert_eq!(out["status"], "success", "{out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(
                titles(&pool).await,
                ["保留公告".to_owned()],
                "the dropped row must be gone from the authoritative table"
            );
            assert_eq!(
                drops(&pool).await,
                [(
                    "notice".to_owned(),
                    mine.to_string(),
                    "success".to_owned()
                )],
                "one notice.drop audit row, keyed by the trimmed id"
            );

            // 2. A row id that exists only for the other tenant is a 400 and stays untouched.
            let (status, out) = http_request(
                port,
                &api("notice/drop"),
                &owner,
                Some(json!({ "id": foreign })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross-tenant drop: {out}");
            assert_eq!(out["message"], "公告不存在", "{out}");
            assert_eq!(out["data"], Value::Null, "{out}");
            assert_eq!(
                titles(&other).await,
                ["他租户公告".to_owned()],
                "another tenant's notice must survive"
            );
            assert_eq!(drops(&other).await.len(), 0, "no audit for a foreign row");

            // 3. An unknown id is the same upstream 400 branch, never a silent success.
            let (status, out) = http_request(
                port,
                &api("notice/drop"),
                &owner,
                Some(json!({ "id": 9_999_999 })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "unknown id: {out}");
            assert_eq!(out["message"], "公告不存在", "{out}");
            assert_eq!(titles(&pool).await, ["保留公告".to_owned()]);

            // 3b. A present-but-unusable id is not "empty" upstream: `Notice::find()` returns null
            // and the controller answers 400 公告不存在 (never 422, never a silent success).
            for body_value in [
                json!({ "id": "abc" }),
                json!({ "id": -1 }),
                json!({ "id": " 9999999 " }),
            ] {
                let (status, out) =
                    http_request(port, &api("notice/drop"), &owner, Some(body_value.clone())).await;
                assert_eq!(
                    status,
                    StatusCode::BAD_REQUEST,
                    "unusable id {body_value} must use the upstream find() branch: {out}"
                );
                assert_eq!(out["message"], "公告不存在", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(titles(&pool).await, ["保留公告".to_owned()]);
            assert_eq!(drops(&pool).await.len(), 1);

            // 4. Missing / empty / zero ids hit the upstream `empty()` guard: 422, nothing deleted.
            for body_value in [json!({}), json!({ "id": "" }), json!({ "id": 0 }), json!({ "id": "  " })] {
                let (status, out) =
                    http_request(port, &api("notice/drop"), &owner, Some(body_value.clone())).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "empty id {body_value}: {out}"
                );
                assert_eq!(out["message"], "公告ID不能为空", "{out}");
            }
            assert_eq!(titles(&pool).await, ["保留公告".to_owned()]);

            // 5. `content.manage` is required: a plans-only session is forbidden and writes nothing.
            let (status, out) = http_request(
                port,
                &api("notice/drop"),
                &viewer,
                Some(json!({ "id": keep })),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "permission gate: {out}");
            assert_eq!(out["message"], "无权访问", "{out}");
            assert_eq!(titles(&pool).await, ["保留公告".to_owned()]);
            assert_eq!(drops(&pool).await.len(), 1, "no audit without permission");

            // 6. The real row goes, and the audit stays exactly one.
            let (status, out) = http_request(
                port,
                &api("notice/drop"),
                &owner,
                Some(json!({ "id": keep })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(titles(&pool).await, Vec::<String>::new());
            assert_eq!(
                drops(&pool).await,
                [
                    ("notice".to_owned(), mine.to_string(), "success".to_owned()),
                    ("notice".to_owned(), keep.to_string(), "success".to_owned()),
                ],
                "exactly one audit row per successful drop"
            );
            drop(server);

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get(0);
            assert_eq!(schemas, 0, "disposable schema must be gone");
            cleanup.close().await;
        })
        .await;
}

/// Upstream `V2/Admin/NoticeController::fetch` over real loopback HTTP.
///
/// Upstream answers `success(Notice::orderBy('sort','ASC')->orderBy('id','DESC')->get())`: every
/// row of the tenant, hidden ones included, ordered by `sort` then `id` descending, inside the
/// `{status,message,data,error}` envelope with `data` always an array. The response alone is never
/// trusted: the expected payload is rebuilt from the authoritative rows through the tenant-bound
/// pool, and the read must leave `notices`/`audit_events` untouched.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_notice_fetch_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "notice-fetch-owner",
                json!(["content.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "notice-fetch-viewer@example.invalid").await,
                "notice-fetch-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let other_admin = session(
                &other,
                second_admin(&other, "notice-fetch-other@example.invalid").await,
                "notice-fetch-other",
                json!(["content.manage"]),
            )
            .await;

            // Deterministic fractional timestamps: upstream serialises `$dateFormat='U'`, so the
            // contract is the truncated epoch second, never a rounded one.
            let seed = |pool: &PgPool,
                        title: &'static str,
                        content: &'static str,
                        show: bool,
                        img: Option<&'static str>,
                        tags: &'static str,
                        sort: i32,
                        created: &'static str,
                        updated: &'static str| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "INSERT INTO notices (tenant_id,title,content,show,img_url,tags,sort,created_at,updated_at) \
                         SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,$5::jsonb,$6,$7::timestamptz,$8::timestamptz \
                         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
                    )
                    .bind(title)
                    .bind(content)
                    .bind(show)
                    .bind(img)
                    .bind(tags)
                    .bind(sort)
                    .bind(created)
                    .bind(updated)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>("id")
                }
            };

            let first = seed(
                &pool,
                "维护公告",
                "今晚 02:00 维护\n请提前保存作业",
                true,
                None,
                r#"["维护","公告"]"#,
                2,
                "2026-01-02T03:04:05.700+00:00",
                "2026-01-02T04:05:06.250+00:00",
            )
            .await;
            let second = seed(
                &pool,
                "新节点上线",
                "正文 乙",
                false,
                Some("https://img.example.invalid/a.png"),
                "[]",
                1,
                "2026-02-03T05:06:07.900+00:00",
                "2026-02-03T05:06:07.900+00:00",
            )
            .await;
            let third = seed(
                &pool,
                "并列甲",
                "正文 甲",
                true,
                Some(""),
                r#"["x"]"#,
                1,
                "2026-03-04T06:07:08.123+00:00",
                "2026-03-04T06:07:08.123+00:00",
            )
            .await;
            let fourth = seed(
                &pool,
                "并列乙",
                "正文 丙",
                true,
                None,
                r#"["节点","公告","日本語"]"#,
                1,
                "2026-03-05T07:08:09.999+00:00",
                "2026-03-05T07:08:09.999+00:00",
            )
            .await;
            let foreign = seed(
                &other,
                "他租户公告",
                "他租户正文",
                true,
                None,
                r#"["他租户"]"#,
                0,
                "2026-01-01T00:00:00.000+00:00",
                "2026-01-01T00:00:00.000+00:00",
            )
            .await;

            // Authoritative projection: rebuilt from the table itself, same ordering as upstream.
            let expected = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT id,title,content,img_url,tags,show,sort, \
                                FLOOR(EXTRACT(EPOCH FROM created_at))::bigint AS created_at, \
                                FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint AS updated_at \
                         FROM notices WHERE tenant_id = sevenboard_tenant_or_null() \
                         ORDER BY sort ASC, id DESC",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| {
                        json!({
                            "id": row.get::<i64, _>("id"),
                            "title": row.get::<String, _>("title"),
                            "content": row.get::<String, _>("content"),
                            "img_url": row.get::<Option<String>, _>("img_url"),
                            "tags": row.get::<Value, _>("tags"),
                            "show": row.get::<bool, _>("show"),
                            "sort": row.get::<i32, _>("sort"),
                            "created_at": row.get::<i64, _>("created_at"),
                            "updated_at": row.get::<i64, _>("updated_at"),
                        })
                    })
                    .collect::<Vec<Value>>()
                }
            };
            let snapshot = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT count(*)::bigint AS rows, \
                                COALESCE(sum(EXTRACT(EPOCH FROM updated_at)),0)::numeric AS stamps \
                         FROM notices",
                    )
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>("rows")
                }
            };

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");
            let rows_before = snapshot(&pool).await;

            // 1. `content.manage` reads every row, hidden ones included, ordered sort ASC / id DESC.
            let (status, out) = http_request(port, &api("notice/fetch"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "notice/fetch: {out}");
            assert_eq!(out["status"], "success", "{out}");
            assert_eq!(out["message"], "操作成功", "{out}");
            assert_eq!(out["error"], Value::Null, "{out}");
            let list = out["data"]
                .as_array()
                .unwrap_or_else(|| panic!("data must be an array, not null: {out}"))
                .clone();
            assert_eq!(
                list,
                expected(&pool).await,
                "response must match the authoritative rows byte for byte"
            );
            assert_eq!(
                list.iter()
                    .map(|n| n["id"].as_i64().unwrap())
                    .collect::<Vec<i64>>(),
                vec![fourth, third, second, first],
                "sort ASC then id DESC"
            );
            // The hidden row is listed for the admin even though the user side filters it out.
            assert_eq!(list[2]["show"], false, "hidden notice still listed: {out}");
            assert_eq!(list[2]["img_url"], "https://img.example.invalid/a.png");
            assert_eq!(list[1]["img_url"], "", "stored empty img_url is not null");
            assert_eq!(list[3]["content"], "今晚 02:00 维护\n请提前保存作业");
            assert_eq!(list[0]["tags"], json!(["节点", "公告", "日本語"]));
            assert_eq!(list[3]["created_at"], 1_767_323_045i64, "truncated epoch");
            assert_eq!(list[3]["updated_at"], 1_767_326_706i64);
            assert_eq!(list[0]["updated_at"], 1_772_694_489i64);

            // 2. Another tenant's rows are invisible to this tenant.
            assert!(
                list.iter().all(|n| n["id"].as_i64() != Some(foreign)),
                "cross-tenant row leaked: {out}"
            );
            // A server bound to the other tenant serves that tenant's own row and nothing else.
            let (other_port, other_server) =
                start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let (status, theirs) =
                http_request(other_port, &api("notice/fetch"), &other_admin, None).await;
            assert_eq!(status, StatusCode::OK, "{theirs}");
            assert_eq!(theirs["data"], json!([expected(&other).await[0].clone()]));

            // 3. Reading writes nothing: no audit row, no touch on any notice.
            assert_eq!(audit_count(&pool, "notice.fetch").await, 0);
            assert_eq!(audit_count(&pool, "notice.read").await, 0);
            assert_eq!(snapshot(&pool).await, rows_before);

            // 4. A plans-only session is refused with a null payload.
            let (status, out) = http_request(port, &api("notice/fetch"), &viewer, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "permission gate: {out}");
            assert_eq!(out["message"], "无权访问", "{out}");
            assert_eq!(out["data"], Value::Null, "{out}");

            // 5. No session at all is the same refusal, never an empty list.
            let (status, out) = http_request(port, &api("notice/fetch"), &HeaderMap::new(), None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "anonymous: {out}");
            assert_eq!(out["data"], Value::Null, "{out}");

            // 5b. Upstream ignores paging/filter query params on this endpoint: it returns the whole
            // tenant list, never a 400 and never a paginated envelope.
            let (status, out) = http_request(
                port,
                &format!("{}?page=1&per_page=10&keyword=x&sort=asc", api("notice/fetch")),
                &owner,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "query params must be ignored: {out}");
            assert_eq!(
                out["data"],
                json!(expected(&pool).await),
                "paging params must not change the list: {out}"
            );

            // 6. An empty table answers an empty array, never null.
            db_query("DELETE FROM notices WHERE tenant_id = sevenboard_tenant_or_null()")
                .execute(&pool)
                .await
                .unwrap();
            let (status, out) = http_request(port, &api("notice/fetch"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!([]), "empty tenant must answer []: {out}");
            let (status, theirs) =
                http_request(other_port, &api("notice/fetch"), &other_admin, None).await;
            assert_eq!(status, StatusCode::OK, "{theirs}");
            assert_eq!(
                theirs["data"].as_array().map(Vec::len),
                Some(1),
                "the other tenant keeps its own row: {theirs}"
            );
            drop(other_server);
            drop(server);

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get(0);
            assert_eq!(schemas, 0, "disposable schema must be gone");
            cleanup.close().await;
        })
        .await;
}

/// Upstream `V2/Admin/NoticeController::save` over real loopback HTTP.
///
/// Upstream runs the global `TrimStrings` and `ConvertEmptyStringsToNull` middleware before
/// `NoticeSave`/`$request->only([...])`, creates when `id` is falsy and otherwise updates
/// `Notice::find($id)`. Every assertion re-reads `notices`/`audit_events` through the tenant-bound
/// pools, so the response alone never counts as proof.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_notice_save_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "notice-save-owner",
                json!(["content.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "notice-save-viewer@example.invalid").await,
                "notice-save-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let other_admin = session(
                &other,
                second_admin(&other, "notice-save-other@example.invalid").await,
                "notice-save-other",
                json!(["content.manage"]),
            )
            .await;

            let read = |pool: &PgPool, id: i64| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT title,content,img_url,tags,show,sort FROM notices \
                         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
                    )
                    .bind(id)
                    .fetch_optional(&pool)
                    .await
                    .unwrap()
                    .map(|row| {
                        json!({
                            "title": row.get::<String, _>("title"),
                            "content": row.get::<String, _>("content"),
                            "img_url": row.get::<Option<String>, _>("img_url"),
                            "tags": row.get::<Value, _>("tags"),
                            "show": row.get::<bool, _>("show"),
                            "sort": row.get::<i32, _>("sort"),
                        })
                    })
                }
            };
            let total = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query("SELECT count(*)::bigint AS rows FROM notices")
                        .fetch_one(&pool)
                        .await
                        .unwrap()
                        .get::<i64, _>("rows")
                }
            };
            let audits = |pool: &PgPool, action: &'static str| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT resource_type,resource_id,outcome FROM audit_events \
                         WHERE action=$1 ORDER BY id",
                    )
                    .bind(action)
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| {
                        (
                            row.get::<String, _>(0),
                            row.get::<String, _>(1),
                            row.get::<String, _>(2),
                        )
                    })
                    .collect::<Vec<(String, String, String)>>()
                }
            };

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // 1. No `id` creates. `TrimStrings` trims every string field (and the strings inside
            // `tags`), so the stored row is the trimmed request, byte for byte.
            let (status, out) = http_request(
                port,
                &api("notice/save"),
                &owner,
                Some(json!({
                    "title": "  维护公告  ",
                    "content": "  今晚 02:00 维护\n请提前保存作业\n ",
                    "img_url": "  https://img.example.invalid/a.png  ",
                    "tags": ["维护", " 公告 "],
                    "show": true
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "create: {out}");
            assert_eq!(out["status"], "success", "{out}");
            assert_eq!(out["message"], "操作成功", "{out}");
            assert_eq!(out["error"], Value::Null, "{out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(total(&pool).await, 1, "one row created");
            let created: i64 =
                db_query("SELECT id FROM notices WHERE tenant_id = sevenboard_tenant_or_null()")
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get("id");
            assert_eq!(
                read(&pool, created).await,
                Some(json!({
                    "title": "维护公告",
                    "content": "今晚 02:00 维护\n请提前保存作业",
                    "img_url": "https://img.example.invalid/a.png",
                    "tags": json!(["维护", "公告"]),
                    "show": true,
                    "sort": 0
                })),
                "stored fields must equal the trimmed request"
            );
            assert_eq!(
                audits(&pool, "notice.create").await,
                [(
                    "notice".to_owned(),
                    created.to_string(),
                    "success".to_owned()
                )],
                "one notice.create audit row keyed by the new id"
            );

            // 2. A padded `id` is what `TrimStrings` hands over, so `" <id> "` must update instead
            // of falling through to the 500 branch, and only the submitted fields may change.
            let (status, out) = http_request(
                port,
                &api("notice/save"),
                &owner,
                Some(json!({
                    "id": format!(" {created} "),
                    "title": "维护公告（更新）",
                    "content": "改期到 03:00"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "TrimStrings id parity: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(total(&pool).await, 1, "an update must not create a row");
            assert_eq!(
                read(&pool, created).await,
                Some(json!({
                    "title": "维护公告（更新）",
                    "content": "改期到 03:00",
                    "img_url": "https://img.example.invalid/a.png",
                    "tags": json!(["维护", "公告"]),
                    "show": true,
                    "sort": 0
                })),
                "unsubmitted img_url/tags/show must keep their previous values"
            );
            assert_eq!(
                audits(&pool, "notice.update").await,
                [(
                    "notice".to_owned(),
                    created.to_string(),
                    "success".to_owned()
                )]
            );

            // 3. A whitespace-only `img_url` is `ConvertEmptyStringsToNull`, i.e. "clear it".
            let (status, out) = http_request(
                port,
                &api("notice/save"),
                &owner,
                Some(json!({
                    "id": created,
                    "title": "维护公告（更新）",
                    "content": "改期到 03:00",
                    "img_url": "   "
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "blank img_url: {out}");
            assert_eq!(
                read(&pool, created).await.unwrap()["img_url"],
                Value::Null,
                "blank img_url must clear the column, not fail validation"
            );

            // 4. Validation refusals never write and never audit.
            let before = read(&pool, created).await;
            let creates = audits(&pool, "notice.create").await.len();
            let updates = audits(&pool, "notice.update").await.len();
            for (payload, message) in [
                (json!({ "title": "", "content": "x" }), "标题不能为空"),
                (json!({ "title": "   ", "content": "x" }), "标题不能为空"),
                (json!({ "content": "x" }), "标题不能为空"),
                (json!({ "title": "x", "content": "" }), "内容不能为空"),
                (json!({ "title": "x", "content": "\n\t" }), "内容不能为空"),
                (json!({ "title": "x" }), "内容不能为空"),
                (
                    json!({ "title": "x", "content": "y", "img_url": "not a url" }),
                    "图片URL格式不正确",
                ),
                (
                    json!({ "title": "x", "content": "y", "img_url": "/relative.png" }),
                    "图片URL格式不正确",
                ),
                (
                    json!({ "title": "x", "content": "y", "tags": "nope" }),
                    "标签格式不正确",
                ),
                (
                    json!({ "title": "x", "content": "y", "tags": 5 }),
                    "标签格式不正确",
                ),
            ] {
                let (status, out) =
                    http_request(port, &api("notice/save"), &owner, Some(payload.clone())).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "{payload}: {out}"
                );
                assert_eq!(out["message"], message, "{payload}: {out}");
                assert_eq!(out["data"], Value::Null, "{payload}: {out}");
            }
            assert_eq!(total(&pool).await, 1, "invalid input must not create");
            assert_eq!(
                read(&pool, created).await,
                before,
                "invalid input must not touch the row"
            );
            assert_eq!(audits(&pool, "notice.create").await.len(), creates);
            assert_eq!(audits(&pool, "notice.update").await.len(), updates);

            // 5. `content.manage` is required, with or without a session.
            for headers in [viewer.clone(), HeaderMap::new()] {
                let (status, out) = http_request(
                    port,
                    &api("notice/save"),
                    &headers,
                    Some(json!({ "title": "t", "content": "c" })),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "permission gate: {out}");
                assert_eq!(out["message"], "无权访问", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(total(&pool).await, 1, "a refused save writes nothing");

            // 6. Another tenant can neither update this row nor audit the attempt.
            let (other_port, other_server) =
                start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let (status, out) = http_request(
                other_port,
                &api("notice/save"),
                &other_admin,
                Some(json!({ "id": created, "title": "越权", "content": "越权" })),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::INTERNAL_SERVER_ERROR,
                "cross-tenant update: {out}"
            );
            assert_eq!(out["message"], "保存失败", "{out}");
            assert_eq!(
                read(&pool, created).await,
                before,
                "another tenant must not touch the row"
            );
            assert_eq!(audits(&other, "notice.update").await.len(), 0);
            assert_eq!(total(&other).await, 0);
            // The same session still writes its own tenant's row.
            let (status, out) = http_request(
                other_port,
                &api("notice/save"),
                &other_admin,
                Some(json!({ "title": "他租户公告", "content": "他租户正文" })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "own tenant create: {out}");
            assert_eq!(total(&other).await, 1, "tenant B writes its own row only");
            assert_eq!(audits(&other, "notice.create").await.len(), 1);
            assert_eq!(total(&pool).await, 1, "tenant A is unaffected");
            assert_eq!(read(&pool, created).await, before);

            // 7. Falsy ids are creations upstream, padded zero included.
            for id_value in [json!(0), json!("0"), json!(" 0 "), json!(""), json!(null)] {
                let (status, out) = http_request(
                    port,
                    &api("notice/save"),
                    &owner,
                    Some(json!({ "id": id_value, "title": "假值新增", "content": "假值新增" })),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "falsy id {id_value}: {out}");
                assert_eq!(out["data"], true, "{out}");
            }
            assert_eq!(
                total(&pool).await,
                6,
                "each of the five falsy ids creates its own row on top of the first create"
            );
            assert_eq!(audits(&pool, "notice.create").await.len(), 6);

            drop(other_server);
            drop(server);

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get("n");
            assert_eq!(schemas, 0, "disposable schema must be gone");
            cleanup.close().await;
        })
        .await;
}

/// Upstream `V2/Admin/NoticeController::show` over real loopback HTTP.
///
/// Upstream: `empty($request->input('id'))` answers `500 公告ID不能为空`; `Notice::find()` null
/// answers `fail([400202,'公告不存在'])`, whose first three digits make the HTTP status `400`;
/// otherwise `show` flips and `save()` refreshes `updated_at`. The global `TrimStrings` middleware
/// runs first, so the trimmed id picks the branch: `" 0 "` is the empty branch, while `"abc"`,
/// `-1` and `1.5` are rows that `find()` cannot locate (400), never 500. Every assertion re-reads
/// `notices`/`audit_events` through the tenant-bound pools; the response alone is never trusted.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_notice_show_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "notice-show-owner",
                json!(["content.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "notice-show-viewer@example.invalid").await,
                "notice-show-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let other_admin = session(
                &other,
                second_admin(&other, "notice-show-other@example.invalid").await,
                "notice-show-other",
                json!(["content.manage"]),
            )
            .await;

            // Fixed 2026-01-01 timestamps prove the toggle refreshes `updated_at`.
            const SEEDED: i64 = 1_767_225_600;
            let seed = |pool: &PgPool, title: &'static str, show: bool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "INSERT INTO notices (tenant_id,title,content,show,sort,created_at,updated_at) \
                         SELECT sevenboard_tenant_or_null(),$1,'正文',$2,0, \
                         '2026-01-01T00:00:00Z'::timestamptz,'2026-01-01T00:00:00Z'::timestamptz \
                         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
                    )
                    .bind(title)
                    .bind(show)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>("id")
                }
            };
            let read = |pool: &PgPool, id: i64| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT show, extract(epoch FROM updated_at)::bigint AS updated \
                         FROM notices WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
                    )
                    .bind(id)
                    .fetch_optional(&pool)
                    .await
                    .unwrap()
                    .map(|row| (row.get::<bool, _>("show"), row.get::<i64, _>("updated")))
                }
            };
            let audits = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT resource_type,resource_id FROM audit_events \
                         WHERE action='notice.show' ORDER BY id",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| {
                        (
                            row.get::<String, _>(0),
                            row.get::<String, _>(1),
                        )
                    })
                    .collect::<Vec<(String, String)>>()
                }
            };

            let visible = seed(&pool, "可见公告", true).await;
            let hidden = seed(&pool, "隐藏公告", false).await;
            let theirs = seed(&other, "他租户公告", true).await;

            let (port, server) = start_server(&schema).await;
            let (other_port, other_server) =
                start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // 1. A content admin flips a visible notice to hidden and the database agrees.
            let (status, out) =
                http_request(port, &api("notice/show"), &owner, Some(json!({"id": visible}))).await;
            assert_eq!(status, StatusCode::OK, "hide: {out}");
            assert_eq!(out["status"], "success", "{out}");
            assert_eq!(out["message"], "操作成功", "{out}");
            assert_eq!(out["error"], Value::Null, "{out}");
            assert_eq!(out["data"], true, "{out}");
            let (show, updated) = read(&pool, visible).await.expect("row must exist");
            assert!(!show, "show must flip to false");
            assert!(updated > SEEDED, "updated_at must be refreshed: {updated}");
            assert_eq!(
                audits(&pool).await,
                vec![("notice".to_string(), visible.to_string())],
                "one notice.show audit for the flipped row"
            );
            assert_eq!(
                read(&pool, hidden).await,
                Some((false, SEEDED)),
                "the untouched row keeps its value and timestamp"
            );

            // 2. Toggling again returns to the original value.
            let (status, out) =
                http_request(port, &api("notice/show"), &owner, Some(json!({"id": visible}))).await;
            assert_eq!(status, StatusCode::OK, "show again: {out}");
            assert_eq!(out["data"], true, "{out}");
            let (show, updated_again) = read(&pool, visible).await.expect("row must exist");
            assert!(show, "show must return to true");
            assert!(
                updated_again >= updated,
                "updated_at must move forward: {updated} -> {updated_again}"
            );
            assert_eq!(audits(&pool).await.len(), 2);

            // 3. A hidden notice becomes visible.
            let (status, out) =
                http_request(port, &api("notice/show"), &owner, Some(json!({"id": hidden}))).await;
            assert_eq!(status, StatusCode::OK, "show hidden: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(read(&pool, hidden).await.map(|row| row.0), Some(true));
            assert_eq!(audits(&pool).await.len(), 3);

            // 4. Falsy ids are the upstream `empty()` branch: 500, no write, no audit.
            for id_value in [
                json!(null),
                json!(""),
                json!("  "),
                json!(0),
                json!("0"),
                json!(" 0 "),
                json!(false),
            ] {
                let (status, out) = http_request(
                    port,
                    &api("notice/show"),
                    &owner,
                    Some(json!({ "id": id_value })),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "falsy id {id_value}: {out}"
                );
                assert_eq!(out["status"], "fail", "{out}");
                assert_eq!(out["message"], "公告ID不能为空", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            let (status, out) =
                http_request(port, &api("notice/show"), &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "missing id: {out}");
            assert_eq!(out["message"], "公告ID不能为空", "{out}");
            assert_eq!(read(&pool, visible).await.map(|row| row.0), Some(true));
            assert_eq!(read(&pool, hidden).await.map(|row| row.0), Some(true));
            assert_eq!(audits(&pool).await.len(), 3, "no audit for empty ids");

            // 5. Ids that `find()` cannot locate are 400, never 500 and never a write.
            for id_value in [json!(999_999), json!("abc"), json!(-1), json!(1.5), json!(" 9 ")] {
                let (status, out) = http_request(
                    port,
                    &api("notice/show"),
                    &owner,
                    Some(json!({ "id": id_value })),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "unlocatable id {id_value}: {out}");
                assert_eq!(out["status"], "fail", "{out}");
                assert_eq!(out["message"], "公告不存在", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(audits(&pool).await.len(), 3, "no audit for unlocatable ids");
            assert_eq!(read(&pool, visible).await.map(|row| row.0), Some(true));

            // 6. Without `content.manage` the route is forbidden and nothing moves.
            let (status, out) =
                http_request(port, &api("notice/show"), &viewer, Some(json!({"id": visible}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "viewer: {out}");
            assert_eq!(out["status"], "fail", "{out}");
            assert_eq!(out["message"], "无权访问", "{out}");
            assert_eq!(out["data"], Value::Null, "{out}");
            assert_eq!(read(&pool, visible).await.map(|row| row.0), Some(true));
            assert_eq!(audits(&pool).await.len(), 3);

            // 7. Another tenant cannot toggle this tenant's notice, and writes its own normally.
            let (status, out) = http_request(
                other_port,
                &api("notice/show"),
                &other_admin,
                Some(json!({"id": visible})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross tenant: {out}");
            assert_eq!(out["message"], "公告不存在", "{out}");
            assert_eq!(read(&pool, visible).await.map(|row| row.0), Some(true));
            assert_eq!(audits(&pool).await.len(), 3);
            assert_eq!(audits(&other).await.len(), 0, "no audit in tenant B");

            let (status, out) = http_request(
                other_port,
                &api("notice/show"),
                &other_admin,
                Some(json!({"id": theirs})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "own tenant: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(read(&other, theirs).await.map(|row| row.0), Some(false));
            assert_eq!(
                audits(&other).await,
                vec![("notice".to_string(), theirs.to_string())]
            );
            assert_eq!(read(&pool, visible).await.map(|row| row.0), Some(true));

            drop(other_server);
            drop(server);

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get("n");
            assert_eq!(schemas, 0, "disposable schema must be gone");
            cleanup.close().await;
        })
        .await;
}

/// Upstream `V2/Admin/NoticeController::sort` over real loopback HTTP.
///
/// 上游语义（固定参考 `app/Http/Controllers/V2/Admin/NoticeController.php`）：
/// `$request->validate(['ids' => 'required|array'])` 之后在一个事务里按提交顺序
/// `Notice::findOrFail($v)` 并 `$notice->update(['sort' => $k + 1])`，成功返回
/// `success(true)`；任何 `findOrFail` 失败都被 `catch (\Exception)` 捕获，整批 `rollBack()`
/// 并返回 `fail([500, '排序保存失败'])`。`Notice` 未关闭 `$timestamps`，所以每次 `update`
/// 都会刷新 `updated_at`（与 `KnowledgeController::sort` 显式 `timestamps = false` 不同）。
/// Laravel 会把 `ids[]=…` 表单数组解析成 PHP 数组，因此真实主题的表单编码必须被接受。
/// 本项目有意差异：整批留一条 `notice.sort` 审计（上游无审计）、校验错误沿用 422 信封与
/// 「参数有误」文案、拒绝重复 ID 与超过 500 项的批次（上游不校验）。
/// 每条断言都通过租户绑定连接池回读 `notices`/`audit_events`，不信任响应本身。
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_notice_sort_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "notice-sort-owner",
                json!(["content.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "notice-sort-viewer@example.invalid").await,
                "notice-sort-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let other_admin = session(
                &other,
                second_admin(&other, "notice-sort-other@example.invalid").await,
                "notice-sort-other",
                json!(["content.manage"]),
            )
            .await;

            // 固定 2026-01-01 时间戳：`created_at` 必须保持不变，`updated_at` 必须前移。
            const SEEDED: i64 = 1_767_225_600;
            let seed = |pool: &PgPool, title: &'static str| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "INSERT INTO notices (tenant_id,title,content,show,sort,created_at,updated_at) \
                         SELECT sevenboard_tenant_or_null(),$1,'正文',true,0, \
                         '2026-01-01T00:00:00Z'::timestamptz,'2026-01-01T00:00:00Z'::timestamptz \
                         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
                    )
                    .bind(title)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>("id")
                }
            };
            let snapshot = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT id, sort, extract(epoch FROM created_at)::bigint AS created, \
                                extract(epoch FROM updated_at)::bigint AS updated \
                         FROM notices WHERE tenant_id = sevenboard_tenant_or_null() ORDER BY id",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| {
                        (
                            row.get::<i64, _>("id"),
                            row.get::<i32, _>("sort"),
                            row.get::<i64, _>("created"),
                            row.get::<i64, _>("updated"),
                        )
                    })
                    .collect::<Vec<(i64, i32, i64, i64)>>()
                }
            };
            let sort_audits = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT resource_type, resource_id, details->>'count' AS batch \
                         FROM audit_events WHERE action='notice.sort' ORDER BY id",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| {
                        (
                            row.get::<String, _>("resource_type"),
                            row.get::<Option<String>, _>("resource_id"),
                            row.get::<Option<String>, _>("batch"),
                        )
                    })
                    .collect::<Vec<(String, Option<String>, Option<String>)>>()
                }
            };

            fn sorts(rows: &[(i64, i32, i64, i64)]) -> Vec<(i64, i32)> {
                rows.iter().map(|row| (row.0, row.1)).collect()
            }
            fn created(rows: &[(i64, i32, i64, i64)]) -> Vec<i64> {
                rows.iter().map(|row| row.2).collect()
            }

            let a = seed(&pool, "公告A").await;
            let b = seed(&pool, "公告B").await;
            let c = seed(&pool, "公告C").await;
            let theirs = seed(&other, "他租户公告").await;

            let (port, server) = start_server(&schema).await;
            let (other_port, other_server) =
                start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // 1. JSON 有序 id 列表：sort 从 1 起按输入顺序落库，`created_at` 不动，
            //    `updated_at` 按上游 `Notice::update()` 语义刷新，整批只留一条审计。
            let (status, out) = http_request(
                port,
                &api("notice/sort"),
                &owner,
                Some(json!({ "ids": [c, a, b] })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "first order: {out}");
            assert_eq!(out["status"], "success", "{out}");
            assert_eq!(out["message"], "操作成功", "{out}");
            assert_eq!(out["error"], Value::Null, "{out}");
            assert_eq!(out["data"], true, "{out}");
            let rows = snapshot(&pool).await;
            assert_eq!(
                sorts(&rows),
                vec![(a, 2), (b, 3), (c, 1)],
                "sort follows the submitted order from 1"
            );
            assert_eq!(
                created(&rows),
                vec![SEEDED; 3],
                "sort must not touch created_at"
            );
            for (id, _, _, updated) in &rows {
                assert!(
                    *updated > SEEDED,
                    "notice {id}: updated_at must be refreshed like upstream Notice::update()"
                );
            }
            assert_eq!(
                sort_audits(&pool).await,
                vec![("notice".to_string(), None, Some("3".to_string()))],
                "one notice.sort audit for the whole batch"
            );

            // 2. Laravel 表单数组 `ids[]=…`（真实主题的编码）必须被解析成有序数组。
            let (status, out) = http_form_request(
                port,
                &api("notice/sort"),
                &owner,
                format!("ids[]={b}&ids[]={a}&ids[]={c}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "form ids[]: {out}");
            assert_eq!(out["data"], true, "form ids[]: {out}");
            assert_eq!(
                sorts(&snapshot(&pool).await),
                vec![(a, 2), (b, 1), (c, 3)],
                "form array order must be persisted"
            );
            assert_eq!(sort_audits(&pool).await.len(), 2);

            // 3. 显式下标 `ids[0]=…` 与 `ids[]` 等价。
            let (status, out) = http_form_request(
                port,
                &api("notice/sort"),
                &owner,
                format!("ids[0]={a}&ids[1]={c}&ids[2]={b}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "form ids[i]: {out}");
            assert_eq!(
                sorts(&snapshot(&pool).await),
                vec![(a, 1), (b, 3), (c, 2)],
                "indexed form array order must be persisted"
            );
            assert_eq!(sort_audits(&pool).await.len(), 3);

            // 4. 倒序重排把顺序彻底反转。
            let (status, out) = http_request(
                port,
                &api("notice/sort"),
                &owner,
                Some(json!({ "ids": [b, c, a] })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "reverse: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(sorts(&snapshot(&pool).await), vec![(a, 3), (b, 1), (c, 2)]);
            assert_eq!(sort_audits(&pool).await.len(), 4);

            // 5. 任一 id 定位不到（含他租户 id）→ 上游 `catch (\Exception)` 的
            //    500「排序保存失败」，整批回滚：无部分写入、无审计、他租户不受影响。
            for ids in [json!([a, 999_999]), json!([999_999, a]), json!([a, theirs])] {
                let (status, out) =
                    http_request(port, &api("notice/sort"), &owner, Some(json!({ "ids": ids })))
                        .await;
                assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "missing id {ids}: {out}");
                assert_eq!(out["status"], "fail", "{out}");
                assert_eq!(out["message"], "排序保存失败", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(
                sorts(&snapshot(&pool).await),
                vec![(a, 3), (b, 1), (c, 2)],
                "failed batches must not write partially"
            );
            assert_eq!(created(&snapshot(&pool).await), vec![SEEDED; 3]);
            assert_eq!(sort_audits(&pool).await.len(), 4, "no audit on rollback");
            assert_eq!(
                sorts(&snapshot(&other).await),
                vec![(theirs, 0)],
                "another tenant's row is untouched"
            );

            // 6. 非法批次一律 422「参数有误」，不写不审计。
            let too_many: Vec<i64> = (1..=501).collect();
            let cases: Vec<Value> = vec![
                json!({}),
                json!({ "ids": [] }),
                json!({ "ids": "nope" }),
                json!({ "ids": 5 }),
                json!({ "ids": { "a": 1 } }),
                json!({ "ids": [a, a] }),
                json!({ "ids": [a, "abc"] }),
                json!({ "ids": [0] }),
                json!({ "ids": [-1] }),
                json!({ "ids": [a, 1.5] }),
                json!({ "ids": [true] }),
                json!({ "ids": too_many }),
                json!({ "ids": [a, null] }),
            ];
            for body in cases {
                let (status, out) =
                    http_request(port, &api("notice/sort"), &owner, Some(body.clone())).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid {body}: {out}"
                );
                assert_eq!(out["status"], "fail", "{out}");
                assert_eq!(out["message"], "参数有误", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            // 表单编码的非法批次同样被拒绝：非数字、重复、零值走「参数有误」；
            // JSON 与表单混用、稀疏或重复下标属于无法确定的批次，走「请求格式不正确」。
            for (form, message) in [
                ("ids[]=abc".to_string(), "参数有误"),
                (format!("ids[]={a}&ids[]={a}"), "参数有误"),
                (format!("ids[]={a}&ids[]=0"), "参数有误"),
                (String::new(), "参数有误"),
                (format!("ids={a}&ids[]={b}"), "请求格式不正确"),
                (format!("ids[1]={a}"), "请求格式不正确"),
                (format!("ids[0]={a}&ids[0]={b}"), "请求格式不正确"),
            ] {
                let (status, out) = http_form_request(port, &api("notice/sort"), &owner, form.clone())
                    .await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid form {form:?}: {out}"
                );
                assert_eq!(out["status"], "fail", "{out}");
                assert_eq!(out["message"], message, "form {form:?}: {out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(
                sorts(&snapshot(&pool).await),
                vec![(a, 3), (b, 1), (c, 2)]
            );
            assert_eq!(created(&snapshot(&pool).await), vec![SEEDED; 3]);
            assert_eq!(sort_audits(&pool).await.len(), 4);

            // 7. 缺少 `content.manage` 的会话 403 且不动任何行。
            let (status, out) =
                http_request(port, &api("notice/sort"), &viewer, Some(json!({ "ids": [a, b] })))
                    .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "viewer: {out}");
            assert_eq!(out["status"], "fail", "{out}");
            assert_eq!(out["message"], "无权访问", "{out}");
            assert_eq!(out["data"], Value::Null, "{out}");
            assert_eq!(
                sorts(&snapshot(&pool).await),
                vec![(a, 3), (b, 1), (c, 2)]
            );
            assert_eq!(sort_audits(&pool).await.len(), 4);

            // 8. 租户 B 不能重排租户 A 的公告；对自己的公告排序正常。
            let (status, out) = http_request(
                other_port,
                &api("notice/sort"),
                &other_admin,
                Some(json!({ "ids": [theirs, a] })),
            )
            .await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "cross tenant: {out}");
            assert_eq!(out["message"], "排序保存失败", "{out}");
            assert_eq!(sorts(&snapshot(&other).await), vec![(theirs, 0)], "cross-tenant batch rolls back");
            assert_eq!(sort_audits(&other).await.len(), 0, "no audit in tenant B");
            assert_eq!(sorts(&snapshot(&pool).await), vec![(a, 3), (b, 1), (c, 2)]);

            let (status, out) = http_request(
                other_port,
                &api("notice/sort"),
                &other_admin,
                Some(json!({ "ids": [theirs] })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "own tenant: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(sorts(&snapshot(&other).await), vec![(theirs, 1)]);
            assert_eq!(sort_audits(&other).await.len(), 1);
            assert_eq!(sort_audits(&pool).await.len(), 4);

            drop(other_server);
            drop(server);

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get("n");
            assert_eq!(schemas, 0, "disposable schema must be gone");
            cleanup.close().await;
        })
        .await;
}

/// Upstream `V2/Admin/NoticeController` 没有 `update` 方法，但 `AdminRoute.php:162` 仍注册了
/// `POST /api/v2/{secure_path}/notice/update`：真实上游命中该路由会抛
/// `BadMethodCallException`（方法不存在）并以 HTTP 500 失败，主题从未走到过它。
/// 本项目保留该路由作为 `save` 的等价更新入口，这是有意差异，已在 `xboard_admin_content`
/// 模块注释登记。契约因此完全由本项目定义，并在此逐条固定：
/// 已存在 id + 修剪后的 title/content → 200/data=true、未提交的 img_url/tags/show/sort 保持
/// 原值、留一条 `notice.update` 审计；假值 id（缺省/null/`""`/`"0"`/0）→ 422「公告ID不能为空」；
/// 格式合法但定位不到的 id（不存在、他租户 id）→ 500「保存失败」且不新增行、不写审计；
/// 空白/超长 title、空白 content、非法 img_url、非数组 tags → 422 且不写不审计；
/// 无 `content.manage` 会话 → 403 且 data=null；租户 B 不能改租户 A 的公告。
/// 每条断言都通过租户绑定连接池回读 `notices`/`audit_events`，不信任响应本身。
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_notice_update_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "notice-update-owner",
                json!(["content.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "notice-update-viewer@example.invalid").await,
                "notice-update-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let other_admin = session(
                &other,
                second_admin(&other, "notice-update-other@example.invalid").await,
                "notice-update-other",
                json!(["content.manage"]),
            )
            .await;

            // 固定 2026-01-01 时间戳：update 必须前移 updated_at 且不动 created_at。
            const SEEDED: i64 = 1_767_225_600;
            let seed = |pool: &PgPool, title: &'static str, sort: i32| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "INSERT INTO notices (tenant_id,title,content,img_url,tags,show,sort,created_at,updated_at) \
                         SELECT sevenboard_tenant_or_null(),$1,'原正文','https://img.example.invalid/keep.png', \
                         '[\"旧标签\"]'::jsonb,true,$2, \
                         '2026-01-01T00:00:00Z'::timestamptz,'2026-01-01T00:00:00Z'::timestamptz \
                         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
                    )
                    .bind(title)
                    .bind(sort)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .get::<i64, _>("id")
                }
            };
            let read = |pool: &PgPool, id: i64| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT title,content,img_url,tags,show,sort, \
                                extract(epoch FROM created_at)::bigint AS created, \
                                extract(epoch FROM updated_at)::bigint AS updated \
                         FROM notices WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
                    )
                    .bind(id)
                    .fetch_optional(&pool)
                    .await
                    .unwrap()
                    .map(|row| {
                        json!({
                            "title": row.get::<String, _>("title"),
                            "content": row.get::<String, _>("content"),
                            "img_url": row.get::<Option<String>, _>("img_url"),
                            "tags": row.get::<Value, _>("tags"),
                            "show": row.get::<bool, _>("show"),
                            "sort": row.get::<i32, _>("sort"),
                            "created": row.get::<i64, _>("created"),
                            "updated": row.get::<i64, _>("updated"),
                        })
                    })
                }
            };
            let total = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query("SELECT count(*)::bigint AS rows FROM notices")
                        .fetch_one(&pool)
                        .await
                        .unwrap()
                        .get::<i64, _>("rows")
                }
            };
            let updates = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT resource_type,resource_id,outcome FROM audit_events \
                         WHERE action='notice.update' ORDER BY id",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| {
                        (
                            row.get::<String, _>(0),
                            row.get::<String, _>(1),
                            row.get::<String, _>(2),
                        )
                    })
                    .collect::<Vec<(String, String, String)>>()
                }
            };

            let target = seed(&pool, "待更新公告", 7).await;
            let untouched = seed(&pool, "旁观公告", 3).await;
            let untouched_before = read(&pool, untouched).await;
            assert_eq!(total(&pool).await, 2);

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // 1. 已存在 id + 修剪后的 title/content：200，且只改提交的字段。
            let (status, out) = http_request(
                port,
                &api("notice/update"),
                &owner,
                Some(json!({
                    "id": target,
                    "title": "  更新后的公告  ",
                    "content": "  更新正文第一行\n第二行  "
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "update: {out}");
            assert_eq!(out["status"], "success", "{out}");
            assert_eq!(out["message"], "操作成功", "{out}");
            assert_eq!(out["error"], Value::Null, "{out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(total(&pool).await, 2, "an update must not create a row");
            let after = read(&pool, target).await.unwrap();
            assert_eq!(after["title"], "更新后的公告", "title is TrimStrings-trimmed");
            assert_eq!(
                after["content"], "更新正文第一行\n第二行",
                "content is TrimStrings-trimmed"
            );
            assert_eq!(
                after["img_url"], "https://img.example.invalid/keep.png",
                "unsubmitted img_url keeps its value"
            );
            assert_eq!(after["tags"], json!(["旧标签"]), "unsubmitted tags keep theirs");
            assert_eq!(after["show"], true, "unsubmitted show keeps its value");
            assert_eq!(after["sort"], 7, "unsubmitted sort keeps its value");
            assert_eq!(after["created"], SEEDED, "created_at never moves");
            assert!(
                after["updated"].as_i64().unwrap() > SEEDED,
                "updated_at moves forward: {after}"
            );
            assert_eq!(
                updates(&pool).await,
                [(
                    "notice".to_owned(),
                    target.to_string(),
                    "success".to_owned()
                )],
                "exactly one notice.update audit keyed by the id"
            );
            assert_eq!(
                read(&pool, untouched).await,
                untouched_before,
                "another row is untouched"
            );

            // 2. 假值 id 属参数错误：422「公告ID不能为空」，不写不审计。
            for id_value in [json!(null), json!(""), json!("  "), json!("0"), json!(" 0 "), json!(0)] {
                let mut payload = json!({ "title": "假值", "content": "假值" });
                if !id_value.is_null() {
                    payload["id"] = id_value.clone();
                }
                let (status, out) =
                    http_request(port, &api("notice/update"), &owner, Some(payload.clone())).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "falsy id {id_value}: {out}"
                );
                assert_eq!(out["message"], "公告ID不能为空", "{payload}: {out}");
                assert_eq!(out["data"], Value::Null, "{payload}: {out}");
            }
            assert_eq!(total(&pool).await, 2, "falsy ids must not create rows");
            assert_eq!(updates(&pool).await.len(), 1, "falsy ids must not audit");

            // 3. 定位不到的 id（不存在 / 非数字 / 负数 / 小数 / 他租户）→ 500「保存失败」，
            // 不新增行、不写审计。非数字 id 不是“参数为空”：`save` 对同一个值就是 500
            // 「保存失败」，update 必须给出同一结论，否则同一请求体在两个入口得到不同语义。
            let snapshot = read(&pool, target).await;
            for missing in [
                json!(999_999),
                json!("999999"),
                json!(" 999999 "),
                json!("abc"),
                json!("9x"),
                json!(-1),
                json!("-1"),
                json!(1.5),
                json!("1.5"),
            ] {
                let (status, out) = http_request(
                    port,
                    &api("notice/update"),
                    &owner,
                    Some(json!({ "id": missing, "title": "定位不到", "content": "定位不到" })),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "missing id {missing}: {out}"
                );
                assert_eq!(out["message"], "保存失败", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(total(&pool).await, 2, "a missing id must not insert");
            assert_eq!(updates(&pool).await.len(), 1, "a missing id must not audit");
            assert_eq!(read(&pool, target).await, snapshot, "rows unchanged");
            // `save` 的同一分支给出同一结论，两个入口的 id 语义不得分叉。
            let (status, out) = http_request(
                port,
                &api("notice/save"),
                &owner,
                Some(json!({ "id": "abc", "title": "非数字", "content": "非数字" })),
            )
            .await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "save parity: {out}");
            assert_eq!(out["message"], "保存失败", "save parity: {out}");
            assert_eq!(total(&pool).await, 2, "save parity must not insert");

            // 4. 校验失败：422，且不写不审计。
            let creates_before = updates(&pool).await.len();
            for (payload, message) in [
                (json!({ "title": "", "content": "x" }), "标题不能为空"),
                (json!({ "title": "   ", "content": "x" }), "标题不能为空"),
                (json!({ "content": "x" }), "标题不能为空"),
                (json!({ "title": "x", "content": "" }), "内容不能为空"),
                (json!({ "title": "x", "content": "\n\t" }), "内容不能为空"),
                (json!({ "title": "x" }), "内容不能为空"),
                (
                    json!({ "title": "x", "content": "y", "img_url": "not a url" }),
                    "图片URL格式不正确",
                ),
                (
                    json!({ "title": "x", "content": "y", "img_url": "/relative.png" }),
                    "图片URL格式不正确",
                ),
                (
                    json!({ "title": "x", "content": "y", "tags": "nope" }),
                    "标签格式不正确",
                ),
                (json!({ "title": "x", "content": "y", "tags": 5 }), "标签格式不正确"),
                (
                    json!({ "title": "长".repeat(256), "content": "y" }),
                    "标题过长",
                ),
            ] {
                let mut payload = payload;
                payload["id"] = json!(target);
                let (status, out) =
                    http_request(port, &api("notice/update"), &owner, Some(payload.clone())).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "{payload}: {out}"
                );
                assert_eq!(out["message"], message, "{payload}: {out}");
                assert_eq!(out["data"], Value::Null, "{payload}: {out}");
            }
            // 正文超出可达请求体上限（64 KiB）时被入口拒绝，同样 422 且不写。
            let (status, out) = http_request(
                port,
                &api("notice/update"),
                &owner,
                Some(json!({ "id": target, "title": "x", "content": "x".repeat(70_000) })),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "oversized body: {out}");
            assert_eq!(out["message"], "请求格式不正确", "{out}");
            assert_eq!(read(&pool, target).await, snapshot, "refused payloads never write");
            assert_eq!(updates(&pool).await.len(), creates_before, "and never audit");

            // 5. content.manage 是硬门：其他角色与无会话都 403，data=null。
            for headers in [viewer.clone(), HeaderMap::new()] {
                let (status, out) = http_request(
                    port,
                    &api("notice/update"),
                    &headers,
                    Some(json!({ "id": target, "title": "越权", "content": "越权" })),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "permission gate: {out}");
                assert_eq!(out["message"], "无权访问", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(read(&pool, target).await, snapshot, "a refused update writes nothing");

            // 6. 租户 B 改租户 A 的公告 → 500，双方都不留痕迹；B 改自己的成功。
            let (other_port, other_server) =
                start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let (status, out) = http_request(
                other_port,
                &api("notice/update"),
                &other_admin,
                Some(json!({ "id": target, "title": "跨租户", "content": "跨租户" })),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::INTERNAL_SERVER_ERROR,
                "cross-tenant update: {out}"
            );
            assert_eq!(out["message"], "保存失败", "{out}");
            assert_eq!(read(&pool, target).await, snapshot, "tenant A row unchanged");
            assert_eq!(updates(&other).await.len(), 0, "tenant B records nothing");
            assert_eq!(total(&other).await, 0);

            let theirs = seed(&other, "他租户公告", 1).await;
            let (status, out) = http_request(
                other_port,
                &api("notice/update"),
                &other_admin,
                Some(json!({ "id": theirs, "title": "他租户改后", "content": "他租户改后" })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "own tenant update: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(read(&other, theirs).await.unwrap()["title"], "他租户改后");
            assert_eq!(updates(&other).await.len(), 1);
            assert_eq!(total(&pool).await, 2, "tenant A is unaffected");
            assert_eq!(read(&pool, target).await, snapshot);

            drop(other_server);
            drop(server);

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get("n");
            assert_eq!(schemas, 0, "disposable schema must be gone");
            cleanup.close().await;
        })
        .await;
}
