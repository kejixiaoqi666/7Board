//! Admin knowledge-base API (`/api/v2/{admin}/knowledge/*`) against a disposable PostgreSQL.
//!
//! Proves persisted outcomes: save (create + edit), detail, category list (hidden included),
//! show toggle, form-encoded `ids[]` sort, drop, audit rows, validation without writes,
//! permission refusal and tenant isolation.
use super::admin_notice_tests::{audit_count, body, json_body, second_admin, session, state};
use super::admin_plugin_tests::{
    http_form_request, http_request, start_server, start_server_for_tenant,
};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::*;
use axum::body::Bytes;

async fn articles(pool: &PgPool) -> Vec<(i64, String, String, bool, i32)> {
    db_query("SELECT id,category,title,show,sort FROM knowledge_articles ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect()
}

async fn save(pool: &PgPool, headers: &HeaderMap, value: Value) -> (StatusCode, Value) {
    body(xboard_admin_knowledge_save(State(state(pool)), headers.clone(), json_body(value)).await)
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_knowledge_crud_category_sort_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "kb-owner", json!(["owner"])).await;

    let (status, out) = save(
        &pool,
        &owner,
        json!({"language": "zh-CN", "category": "入门", "title": "如何订阅", "body": "# 步骤", "show": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let (status, _) = save(
        &pool,
        &owner,
        json!({"language": "en-US", "category": "FAQ", "title": "Hidden", "body": "draft"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = articles(&pool).await;
    assert_eq!(rows.len(), 2);
    let (first, second) = (rows[0].0, rows[1].0);
    assert!(rows[0].3 && !rows[1].3);
    assert_eq!(audit_count(&pool, "knowledge.create").await, 2);

    // Validation failures write nothing.
    for bad in [
        json!({"language": "z", "category": "a", "title": "t", "body": "b"}),
        json!({"language": "zh-CN", "category": "", "title": "t", "body": "b"}),
        json!({"language": "zh-CN", "category": "a", "title": "t", "body": "b", "show": "yes"}),
    ] {
        let (status, _) = save(&pool, &owner, bad).await;
        assert!(!status.is_success());
    }
    assert_eq!(articles(&pool).await.len(), 2);

    // Edit and read the detail.
    let (status, _) = save(
        &pool,
        &owner,
        json!({"id": first, "language": "zh-CN", "category": "入门", "title": "如何订阅（新）", "body": "## 新步骤"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, detail) = body(
        xboard_admin_knowledge_fetch(
            State(state(&pool)),
            owner.clone(),
            Query(serde_json::from_value(json!({"id": first})).unwrap()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["data"]["title"], "如何订阅（新）");
    assert_eq!(detail["data"]["body"], "## 新步骤");

    // Categories include hidden articles.
    let (_, cats) = body(
        xboard_admin_knowledge_get_category(
            State(state(&pool)),
            owner.clone(),
            Query(AdminEmptyQuery {}),
        )
        .await,
    )
    .await;
    assert_eq!(cats["data"], json!(["入门", "FAQ"]));

    // Show toggle and Laravel form-encoded sort.
    let (status, _) = body(
        xboard_admin_knowledge_show(
            State(state(&pool)),
            owner.clone(),
            json_body(json!({"id": second})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut form = owner.clone();
    form.insert(
        "content-type",
        "application/x-www-form-urlencoded".parse().unwrap(),
    );
    let (status, sorted) = body(
        xboard_admin_knowledge_sort(
            State(state(&pool)),
            form,
            Bytes::from(format!("ids[]={second}&ids[]={first}")),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sorted}");
    let rows = articles(&pool).await;
    assert!(rows[1].3, "hidden article now shown");
    assert_eq!((rows[0].4, rows[1].4), (2, 1));
    let (_, list) = body(
        xboard_admin_knowledge_fetch(
            State(state(&pool)),
            owner.clone(),
            Query(serde_json::from_value(json!({})).unwrap()),
        )
        .await,
    )
    .await;
    assert_eq!(list["data"][0]["id"], second);
    assert!(list["data"][0].get("body").is_none(), "list omits bodies");

    // Permission and tenant isolation.
    let viewer = session(
        &pool,
        second_admin(&pool, "kb-viewer@example.invalid").await,
        "kb-viewer",
        json!(["orders.manage"]),
    )
    .await;
    let (status, _) = save(
        &pool,
        &viewer,
        json!({"language": "zh-CN", "category": "x", "title": "x", "body": "x"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_knowledge_drop(
            State(state(&other)),
            owner.clone(),
            json_body(json!({"id": first})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let foreign: i64 = db_query("SELECT count(*)::bigint FROM knowledge_articles")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(foreign, 0);
    assert_eq!(articles(&pool).await.len(), 2);

    // Drop: success, then missing.
    let (status, _) = body(
        xboard_admin_knowledge_drop(
            State(state(&pool)),
            owner.clone(),
            json_body(json!({"id": first})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = body(
        xboard_admin_knowledge_drop(
            State(state(&pool)),
            owner.clone(),
            json_body(json!({"id": first})),
        )
        .await,
    )
    .await;
    assert!(!status.is_success());
    assert_eq!(articles(&pool).await.len(), 1);
    assert_eq!(audit_count(&pool, "knowledge.drop").await, 1);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_knowledge_drop_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let result = tokio::task::spawn_local(knowledge_drop_contract(
                schema.clone(),
                pool.clone(),
                other.clone(),
                tenant_b,
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(
                result.is_ok(),
                "knowledge drop contract task failed: {result:?}"
            );
        })
        .await;
}

async fn knowledge_drop_contract(schema: String, pool: PgPool, other: PgPool, tenant_b: Uuid) {
    let admin = seed_admin(&pool).await;
    let owner = session(
        &pool,
        admin,
        "knowledge-drop-owner",
        json!(["knowledge.manage"]),
    )
    .await;
    let viewer = session(
        &pool,
        second_admin(&pool, "knowledge-drop-viewer@example.invalid").await,
        "knowledge-drop-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let article: i64 = db_query(
        "INSERT INTO knowledge_articles (tenant_id,language,category,title,body) \
         SELECT sevenboard_tenant_or_null(),'en','contract','to-delete','body' \
         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap()
    .get("id");
    let foreign: i64 = db_query(
        "INSERT INTO knowledge_articles (tenant_id,language,category,title,body) \
         SELECT sevenboard_tenant_or_null(),'en','foreign','keep','body' \
         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
    )
    .fetch_one(&other)
    .await
    .unwrap()
    .get("id");

    let (port, server) = start_server(&schema).await;
    let api = |p: &str| format!("/api/v2/plugintest/{p}");
    let (status, deleted) = http_request(
        port,
        &api("knowledge/drop"),
        &owner,
        Some(json!({"id": article})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "knowledge/drop: {deleted}");
    assert_eq!(deleted["data"], true);
    let remaining: i64 = db_query(
        "SELECT count(*)::bigint AS n FROM knowledge_articles \
         WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
    )
    .bind(article)
    .fetch_one(&pool)
    .await
    .unwrap()
    .get("n");
    assert_eq!(remaining, 0);
    let audits: i64 = db_query(
        "SELECT count(*)::bigint AS n FROM audit_events \
         WHERE tenant_id=sevenboard_tenant_or_null() AND action='knowledge.drop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap()
    .get("n");
    assert_eq!(audits, 1);

    let (status, denied) = http_request(
        port,
        &api("knowledge/drop"),
        &viewer,
        Some(json!({"id": foreign})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "permission boundary: {denied}"
    );

    drop(server);
    let (other_port, other_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
    let other_owner = session(
        &other,
        seed_admin(&other).await,
        "knowledge-drop-other",
        json!(["knowledge.manage"]),
    )
    .await;
    let (status, isolated) = http_request(
        other_port,
        &api("knowledge/drop"),
        &other_owner,
        Some(json!({"id": article})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "cross-tenant delete: {isolated}"
    );
    let kept: i64 = db_query(
        "SELECT count(*)::bigint AS n FROM knowledge_articles \
         WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
    )
    .bind(foreign)
    .fetch_one(&other)
    .await
    .unwrap()
    .get("n");
    assert_eq!(kept, 1);
    drop(other_server);
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_knowledge_fetch_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let result = tokio::task::spawn_local(knowledge_fetch_contract(
                schema.clone(),
                pool.clone(),
                other.clone(),
                tenant_b,
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(
                result.is_ok(),
                "knowledge fetch contract task failed: {result:?}"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_knowledge_save_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let result = tokio::task::spawn_local(knowledge_save_contract(
                schema.clone(),
                pool.clone(),
                other.clone(),
                tenant_b,
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(
                result.is_ok(),
                "knowledge save contract task failed: {result:?}"
            );
        })
        .await;
}

async fn knowledge_save_contract(schema: String, pool: PgPool, other: PgPool, tenant_b: Uuid) {
    let admin = seed_admin(&pool).await;
    let owner = session(
        &pool,
        admin,
        "knowledge-save-owner",
        json!(["knowledge.manage"]),
    )
    .await;
    let viewer = session(
        &pool,
        second_admin(&pool, "knowledge-save-viewer@example.invalid").await,
        "knowledge-save-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (port, server) = start_server(&schema).await;
    let api = |p: &str| format!("/api/v2/plugintest/{p}");

    let (status, created) = http_request(
        port,
        &api("knowledge/save"),
        &owner,
        Some(json!({
            "language": "zh-CN",
            "category": "contract",
            "title": "saved",
            "body": "initial",
            "show": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "knowledge/save create: {created}");
    assert_eq!(created["data"], true);
    let article: i64 = db_query(
        "SELECT id FROM knowledge_articles WHERE tenant_id=sevenboard_tenant_or_null() AND title='saved'",
    )
    .fetch_one(&pool)
    .await
    .unwrap()
    .get("id");

    let (status, updated) = http_request(
        port,
        &api("knowledge/save"),
        &owner,
        Some(json!({
            "id": article,
            "language": "en-US",
            "category": "updated",
            "title": "saved-updated",
            "body": "changed",
            "show": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "knowledge/save update: {updated}");
    assert_eq!(updated["data"], true);
    let row = db_query(
        "SELECT language,category,title,body,show FROM knowledge_articles \
         WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1",
    )
    .bind(article)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("language"), "en-US");
    assert_eq!(row.get::<String, _>("category"), "updated");
    assert_eq!(row.get::<String, _>("title"), "saved-updated");
    assert_eq!(row.get::<String, _>("body"), "changed");
    assert!(!row.get::<bool, _>("show"));

    let (status, invalid) = http_request(
        port,
        &api("knowledge/save"),
        &owner,
        Some(json!({
            "language": "en-US",
            "category": "updated",
            "title": "",
            "body": "ignored"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation: {invalid}"
    );
    let count: i64 = db_query(
        "SELECT count(*)::bigint AS n FROM knowledge_articles WHERE tenant_id=sevenboard_tenant_or_null()",
    )
    .fetch_one(&pool)
    .await
    .unwrap()
    .get("n");
    assert_eq!(count, 1);

    let (status, denied) = http_request(
        port,
        &api("knowledge/save"),
        &viewer,
        Some(json!({
            "language": "en-US",
            "category": "denied",
            "title": "denied",
            "body": "denied"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "permission boundary: {denied}"
    );

    drop(server);
    let (other_port, other_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
    let other_owner = session(
        &other,
        seed_admin(&other).await,
        "knowledge-save-other",
        json!(["knowledge.manage"]),
    )
    .await;
    let (status, isolated) = http_request(
        other_port,
        &api("knowledge/save"),
        &other_owner,
        Some(json!({
            "id": article,
            "language": "en-US",
            "category": "foreign",
            "title": "foreign",
            "body": "foreign"
        })),
    )
    .await;
    assert!(
        !status.is_success(),
        "cross-tenant update must fail: {isolated}"
    );
    let other_count: i64 = db_query(
        "SELECT count(*)::bigint AS n FROM knowledge_articles WHERE tenant_id=sevenboard_tenant_or_null()",
    )
    .fetch_one(&other)
    .await
    .unwrap()
    .get("n");
    assert_eq!(other_count, 0);
    drop(other_server);
}

async fn knowledge_fetch_contract(schema: String, pool: PgPool, other: PgPool, tenant_b: Uuid) {
    let admin = seed_admin(&pool).await;
    let owner = session(
        &pool,
        admin,
        "knowledge-fetch-owner",
        json!(["knowledge.manage"]),
    )
    .await;
    let viewer = session(
        &pool,
        second_admin(&pool, "knowledge-fetch-viewer@example.invalid").await,
        "knowledge-fetch-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let article: i64 = db_query(
        "INSERT INTO knowledge_articles (tenant_id,language,category,title,body,show,sort) \
         SELECT sevenboard_tenant_or_null(),'en','contract','visible','article-body',true,7 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap()
    .get("id");
    let foreign: i64 = db_query(
        "INSERT INTO knowledge_articles (tenant_id,language,category,title,body,show,sort) \
         SELECT sevenboard_tenant_or_null(),'en','foreign','other-tenant','secret',true,1 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
    )
    .fetch_one(&other)
    .await
    .unwrap()
    .get("id");

    let (port, server) = start_server(&schema).await;
    let api = |p: &str| format!("/api/v2/plugintest/{p}");
    let (status, listed) = http_request(port, &api("knowledge/fetch"), &owner, None).await;
    assert_eq!(status, StatusCode::OK, "knowledge/fetch list: {listed}");
    assert_eq!(listed["data"].as_array().unwrap().len(), 1);
    assert_eq!(listed["data"][0]["id"], article);
    assert_eq!(listed["data"][0]["title"], "visible");
    assert_eq!(listed["data"][0]["category"], "contract");
    assert_eq!(listed["data"][0]["show"], true);
    assert!(listed["data"][0].get("body").is_none());

    let (status, detail) = http_request(
        port,
        &format!("{}?id={article}", api("knowledge/fetch")),
        &owner,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "knowledge/fetch detail: {detail}");
    assert_eq!(detail["data"]["id"], article);
    assert_eq!(detail["data"]["body"], "article-body");
    assert_eq!(detail["data"]["language"], "en");
    assert_eq!(detail["data"]["sort"], 7);

    let (status, denied) = http_request(port, &api("knowledge/fetch"), &viewer, None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "permission boundary: {denied}"
    );

    drop(server);
    let (other_port, other_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
    let other_owner = session(
        &other,
        seed_admin(&other).await,
        "knowledge-fetch-other",
        json!(["knowledge.manage"]),
    )
    .await;
    let (status, isolated) = http_request(
        other_port,
        &format!("{}?id={article}", api("knowledge/fetch")),
        &other_owner,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "cross-tenant detail: {isolated}"
    );
    let (status, own_detail) = http_request(
        other_port,
        &format!("{}?id={foreign}", api("knowledge/fetch")),
        &other_owner,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tenant B detail: {own_detail}");
    assert_eq!(own_detail["data"]["title"], "other-tenant");
    drop(other_server);
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_knowledge_get_category_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let result = tokio::task::spawn_local(knowledge_category_contract(
                schema.clone(),
                pool.clone(),
                other.clone(),
                tenant_b,
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(
                result.is_ok(),
                "knowledge category contract task failed: {result:?}"
            );
        })
        .await;
}

async fn knowledge_category_contract(schema: String, pool: PgPool, other: PgPool, tenant_b: Uuid) {
    let owner = session(
        &pool,
        seed_admin(&pool).await,
        "knowledge-category-owner",
        json!(["knowledge.manage"]),
    )
    .await;
    let viewer = session(
        &pool,
        second_admin(&pool, "knowledge-category-viewer@example.invalid").await,
        "knowledge-category-viewer",
        json!(["plans.manage"]),
    )
    .await;
    db_query(
        "INSERT INTO knowledge_articles (tenant_id,language,category,title,body,show,sort) \
         SELECT sevenboard_tenant_or_null(),'en','Alpha','a','a',true,1 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .execute(&pool)
    .await
    .unwrap();
    db_query(
        "INSERT INTO knowledge_articles (tenant_id,language,category,title,body,show,sort) \
         SELECT sevenboard_tenant_or_null(),'en','Beta','b','b',false,2 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .execute(&pool)
    .await
    .unwrap();
    db_query(
        "INSERT INTO knowledge_articles (tenant_id,language,category,title,body,show,sort) \
         SELECT sevenboard_tenant_or_null(),'en','Other','x','x',true,1 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .execute(&other)
    .await
    .unwrap();

    let (port, server) = start_server(&schema).await;
    let api = "/api/v2/plugintest/knowledge/getCategory";
    let (status, listed) = http_request(port, api, &owner, None).await;
    assert_eq!(status, StatusCode::OK, "category list: {listed}");
    assert_eq!(listed["data"], json!(["Alpha", "Beta"]));
    let (status, denied) = http_request(port, api, &viewer, None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "permission boundary: {denied}"
    );
    drop(server);

    let (other_port, other_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
    let other_owner = session(
        &other,
        seed_admin(&other).await,
        "knowledge-category-other",
        json!(["knowledge.manage"]),
    )
    .await;
    let (status, isolated) = http_request(other_port, api, &other_owner, None).await;
    assert_eq!(status, StatusCode::OK, "tenant B category list: {isolated}");
    assert_eq!(isolated["data"], json!(["Other"]));
    drop(other_server);
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_knowledge_show_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let result = tokio::task::spawn_local(knowledge_show_contract(
                schema.clone(),
                pool.clone(),
                other.clone(),
                tenant_b,
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(
                result.is_ok(),
                "knowledge show contract task failed: {result:?}"
            );
        })
        .await;
}

async fn article_show(pool: &PgPool, id: i64) -> bool {
    db_query("SELECT show FROM knowledge_articles WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        .get("show")
}

async fn knowledge_show_contract(schema: String, pool: PgPool, other: PgPool, tenant_b: Uuid) {
    let owner = session(
        &pool,
        seed_admin(&pool).await,
        "knowledge-show-owner",
        json!(["knowledge.manage"]),
    )
    .await;
    let viewer = session(
        &pool,
        second_admin(&pool, "knowledge-show-viewer@example.invalid").await,
        "knowledge-show-viewer",
        json!(["plans.manage"]),
    )
    .await;
    db_query(
        "INSERT INTO knowledge_articles (tenant_id,language,category,title,body,show,sort) \
         SELECT sevenboard_tenant_or_null(),'en','Show','visible','v',true,1 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .execute(&pool)
    .await
    .unwrap();
    let article: i64 = db_query(
        "SELECT id FROM knowledge_articles \
         WHERE tenant_id=sevenboard_tenant_or_null() AND title='visible'",
    )
    .fetch_one(&pool)
    .await
    .unwrap()
    .get("id");

    let (port, server) = start_server(&schema).await;
    let api = "/api/v2/plugintest/knowledge/show";

    // Toggle down, then back up: both directions persist and respond true.
    let (status, hidden) = http_request(port, api, &owner, Some(json!({"id": article}))).await;
    assert_eq!(status, StatusCode::OK, "knowledge/show hide: {hidden}");
    assert_eq!(hidden["data"], true);
    assert!(
        !article_show(&pool, article).await,
        "show must persist false"
    );
    let (status, shown) = http_request(port, api, &owner, Some(json!({"id": article}))).await;
    assert_eq!(status, StatusCode::OK, "knowledge/show restore: {shown}");
    assert_eq!(shown["data"], true);
    assert!(article_show(&pool, article).await, "show must persist true");
    assert_eq!(audit_count(&pool, "knowledge.show").await, 2);

    let (status, invalid) = http_request(port, api, &owner, Some(json!({}))).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "missing id: {invalid}"
    );
    let (status, absent) = http_request(port, api, &owner, Some(json!({"id": 987654321}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown article: {absent}");

    let (status, denied) = http_request(port, api, &viewer, Some(json!({"id": article}))).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "permission boundary: {denied}"
    );
    assert!(
        article_show(&pool, article).await,
        "denied toggle must not change state"
    );
    drop(server);

    let (other_port, other_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
    let other_owner = session(
        &other,
        seed_admin(&other).await,
        "knowledge-show-other",
        json!(["knowledge.manage"]),
    )
    .await;
    let (status, isolated) =
        http_request(other_port, api, &other_owner, Some(json!({"id": article}))).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "cross-tenant toggle: {isolated}"
    );
    assert!(
        article_show(&pool, article).await,
        "cross-tenant toggle must not change tenant A"
    );
    drop(other_server);
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_knowledge_sort_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let result = tokio::task::spawn_local(knowledge_sort_contract(
                schema.clone(),
                pool.clone(),
                other.clone(),
                tenant_b,
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(
                result.is_ok(),
                "knowledge sort contract task failed: {result:?}"
            );
        })
        .await;
}

async fn article_sort(pool: &PgPool, id: i64) -> i32 {
    db_query("SELECT sort FROM knowledge_articles WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        .get("sort")
}

async fn seed_article(pool: &PgPool, title: &str, sort: i32) -> i64 {
    db_query(
        "INSERT INTO knowledge_articles (tenant_id,language,category,title,body,show,sort) \
         SELECT sevenboard_tenant_or_null(),'en','Sort',$1,'body',true,$2 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
    )
    .bind(title)
    .bind(sort)
    .fetch_one(pool)
    .await
    .unwrap()
    .get("id")
}

async fn knowledge_sort_contract(schema: String, pool: PgPool, other: PgPool, tenant_b: Uuid) {
    let owner = session(
        &pool,
        seed_admin(&pool).await,
        "knowledge-sort-owner",
        json!(["knowledge.manage"]),
    )
    .await;
    let viewer = session(
        &pool,
        second_admin(&pool, "knowledge-sort-viewer@example.invalid").await,
        "knowledge-sort-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let first = seed_article(&pool, "first", 1).await;
    let second = seed_article(&pool, "second", 2).await;
    let third = seed_article(&pool, "third", 3).await;

    let (port, server) = start_server(&schema).await;
    let api = "/api/v2/plugintest/knowledge/sort";

    // The real admin page posts a Laravel form array in display order.
    let (status, sorted) = http_form_request(
        port,
        api,
        &owner,
        format!("ids[]={third}&ids[]={first}&ids[]={second}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "knowledge/sort form: {sorted}");
    assert_eq!(sorted["data"], true);
    assert_eq!(article_sort(&pool, third).await, 1);
    assert_eq!(article_sort(&pool, first).await, 2);
    assert_eq!(article_sort(&pool, second).await, 3);

    // The same order semantics hold for a JSON array body.
    let (status, sorted) = http_request(
        port,
        api,
        &owner,
        Some(json!({ "ids": [second, third, first] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "knowledge/sort json: {sorted}");
    assert_eq!(sorted["data"], true);
    assert_eq!(article_sort(&pool, second).await, 1);
    assert_eq!(article_sort(&pool, third).await, 2);
    assert_eq!(article_sort(&pool, first).await, 3);
    assert_eq!(audit_count(&pool, "knowledge.sort").await, 2);

    // Malformed batches are rejected without writing anything.
    for invalid in [
        json!({}),
        json!({ "ids": [] }),
        json!({ "ids": [first, first] }),
        json!({ "ids": ["x"] }),
        json!({ "ids": [first, 0] }),
    ] {
        let (status, rejected) = http_request(port, api, &owner, Some(invalid.clone())).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid batch {invalid}: {rejected}"
        );
    }
    let (status, rejected) =
        http_form_request(port, api, &owner, format!("ids[]={first}&ids[]={first}")).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "duplicate form ids: {rejected}"
    );
    assert_eq!(
        article_sort(&pool, first).await,
        3,
        "invalid batches must not write"
    );
    assert_eq!(audit_count(&pool, "knowledge.sort").await, 2);

    // A batch holding an id outside the tenant is rejected as a whole and rolls back.
    let foreign = seed_article(&other, "foreign", 9).await;
    let (status, blocked) =
        http_request(port, api, &owner, Some(json!({ "ids": [first, foreign] }))).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "cross-tenant batch: {blocked}"
    );
    assert_eq!(
        article_sort(&pool, first).await,
        3,
        "failed batch must roll back every row it touched"
    );
    assert_eq!(article_sort(&other, foreign).await, 9);

    // knowledge.manage is the knowledge group gate; plans.manage must be refused.
    let (status, denied) =
        http_request(port, api, &viewer, Some(json!({ "ids": [second, first] }))).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "permission boundary: {denied}"
    );
    assert_eq!(article_sort(&pool, second).await, 1);
    assert_eq!(article_sort(&pool, first).await, 3);
    drop(server);

    // Tenant B sorts its own articles and cannot renumber tenant A's.
    let (other_port, other_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
    let other_owner = session(
        &other,
        seed_admin(&other).await,
        "knowledge-sort-other",
        json!(["knowledge.manage"]),
    )
    .await;
    let foreign_second = seed_article(&other, "foreign-second", 5).await;
    let (status, isolated) = http_form_request(
        other_port,
        api,
        &other_owner,
        format!("ids[]={foreign_second}&ids[]={foreign}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tenant B sort: {isolated}");
    assert_eq!(isolated["data"], true);
    assert_eq!(article_sort(&other, foreign_second).await, 1);
    assert_eq!(article_sort(&other, foreign).await, 2);
    let (status, cross) = http_request(
        other_port,
        api,
        &other_owner,
        Some(json!({ "ids": [first] })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "tenant B sorting tenant A article: {cross}"
    );
    assert_eq!(
        article_sort(&pool, first).await,
        3,
        "cross-tenant sort must not renumber tenant A"
    );
    drop(other_server);
}
