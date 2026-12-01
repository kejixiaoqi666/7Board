//! Admin subscription-plan API (`/api/v2/{admin}/plan/*`) over real loopback HTTP.
//!
//! Contract target: fixed upstream `V2/Admin/PlanController::{fetch,save,drop,sort}`. Every case
//! starts the real router against a disposable PostgreSQL schema and speaks HTTP/1.1, so the
//! route wiring itself is part of the contract. Proven here: `fetch` lists by `sort` and reports
//! the per-plan counters; `save` creates/updates and only touches the fields the caller sent;
//! `drop` refuses while orders/subscriptions/current assignments still reference the plan;
//! `sort` rewrites the whole batch or nothing. Every write leaves an audit row, a caller without
//! `plans.manage` is refused with `data: null`, and another tenant can neither read nor mutate.
//!
//! Intentional divergences from upstream, all asserted below: validation failures answer HTTP 422
//! with the native Chinese message (`bad()`), unknown/cross-tenant ids answer HTTP 400
//! `该订阅不存在`, duplicate or stale sort ids are refused instead of double-written, and the form
//! spelling `plan_ids` is accepted alongside `ids`.
use super::admin_notice_tests::{audit_count, second_admin, session};
use super::admin_plugin_tests::{http_request, start_server, start_server_for_tenant};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;

const GIB: i64 = 1_073_741_824;
const BYTES_PER_SECOND_PER_MBPS: i64 = 125_000;

fn api(path: &str) -> String {
    format!("/api/v2/plugintest/{path}")
}

/// `(compat_plan_id, sort)` ordered by compat id, so a failed batch can be compared exactly.
async fn plan_sorts(pool: &PgPool) -> Vec<(i64, i32)> {
    db_query("SELECT compat_plan_id, sort FROM plans ORDER BY compat_plan_id")
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// Listing order as the API reports it.
async fn listed_ids(pool: &PgPool) -> Vec<i64> {
    db_query("SELECT compat_plan_id FROM plans ORDER BY sort ASC, compat_plan_id ASC")
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

async fn compat_of(pool: &PgPool, id: Uuid) -> i64 {
    db_query("SELECT compat_plan_id FROM plans WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        .get(0)
}

struct PlanRow {
    name: String,
    description: String,
    traffic_bytes: i64,
    speed_bps: i64,
    device_limit: Option<i32>,
    show: bool,
    sell: bool,
    renew: bool,
    price_minor: i64,
    interval_days: i32,
}

async fn plan_row(pool: &PgPool, compat: i64) -> PlanRow {
    let row = db_query(
        "SELECT name, description, traffic_limit_bytes, speed_limit_bps, device_limit, \
                is_visible, sell, renew, price_minor, interval_days \
         FROM plans WHERE compat_plan_id = $1",
    )
    .bind(compat)
    .fetch_one(pool)
    .await
    .unwrap();
    PlanRow {
        name: row.get(0),
        description: row.get(1),
        traffic_bytes: row.get(2),
        speed_bps: row.get(3),
        device_limit: row.get(4),
        show: row.get(5),
        sell: row.get(6),
        renew: row.get(7),
        price_minor: row.get(8),
        interval_days: row.get(9),
    }
}

async fn plan_exists(pool: &PgPool, compat: i64) -> bool {
    db_query("SELECT 1 FROM plans WHERE compat_plan_id = $1")
        .bind(compat)
        .fetch_optional(pool)
        .await
        .unwrap()
        .is_some()
}

async fn price_of(pool: &PgPool, compat: i64, period: &str) -> Option<i64> {
    db_query(
        "SELECT pp.amount_minor FROM plan_prices pp JOIN plans p ON p.id = pp.plan_id \
         WHERE p.compat_plan_id = $1 AND pp.period = $2",
    )
    .bind(compat)
    .bind(period)
    .fetch_optional(pool)
    .await
    .unwrap()
    .map(|row| row.get(0))
}

/// Owner holds `plans.manage`; viewer deliberately holds only `payments.manage`.
async fn with_plan_env<F, Fut>(name: &'static str, body: F)
where
    F: FnOnce(String, PgPool, PgPool, Uuid, HeaderMap, HeaderMap) -> Fut + 'static,
    Fut: std::future::Future<Output = ()> + 'static,
{
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                &format!("{name}-owner"),
                json!(["plans.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, &format!("{name}-viewer@example.invalid")).await,
                &format!("{name}-viewer"),
                json!(["payments.manage"]),
            )
            .await;
            let result = tokio::task::spawn_local(body(
                schema.clone(),
                pool.clone(),
                other.clone(),
                tenant_b,
                owner,
                viewer,
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(result.is_ok(), "{name} contract task failed: {result:?}");
        })
        .await;
}

// ---------------------------------------------------------------------------------------------
// #148 GET plan/fetch
// ---------------------------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_fetch_real_loopback_http_contract() {
    with_plan_env(
        "plan-fetch",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            let plan_a = seed_plan(&pool, "plan-a", 100 * GIB, &[("monthly", 1200)]).await;
            let plan_b = seed_plan(&pool, "plan-b", 200 * GIB, &[]).await;
            let (a_id, b_id) = (
                compat_of(&pool, plan_a).await,
                compat_of(&pool, plan_b).await,
            );
            // a：sort 2、1000 Mbps、3 台设备、容量 5，并有一个在用用户。
            db_query(
                "UPDATE plans SET name='月付套餐', sort=2, speed_limit_bps=$2, device_limit=3, \
                    capacity_limit=5, reset_traffic_method=1, tags='[\"推荐\"]'::jsonb \
                 WHERE id=$1",
            )
            .bind(plan_a)
            .bind(1000 * BYTES_PER_SECOND_PER_MBPS)
            .execute(&pool)
            .await
            .unwrap();
            // b：sort 1，无价格、无限速。
            db_query("UPDATE plans SET name='季付套餐', sort=1 WHERE id=$1")
                .bind(plan_b)
                .execute(&pool)
                .await
                .unwrap();
            let user = seed_user(&pool, 0).await;
            db_query("UPDATE users SET current_plan_id=$2 WHERE id=$1")
                .bind(user)
                .bind(plan_a)
                .execute(&pool)
                .await
                .unwrap();

            let (port, server) = start_server(&schema).await;
            let path = api("plan/fetch");

            let (status, out) = http_request(port, &path, &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success");
            let plans = out["data"].as_array().unwrap();
            assert_eq!(plans.len(), 2, "{out}");
            // 排序跟随 sort 升序。
            assert_eq!(
                (plans[0]["id"].as_i64(), plans[1]["id"].as_i64()),
                (Some(b_id), Some(a_id))
            );
            assert_eq!(plans[0]["name"], "季付套餐");
            assert_eq!(plans[0]["transfer_enable"], 200);
            // 0 B/s 是原生「不限速」，上游按 null 返回。
            assert!(plans[0]["speed_limit"].is_null(), "{out}");
            assert_eq!(plans[0]["month_price"], Value::Null);
            assert_eq!(plans[0]["users_count"], 0);
            assert!(plans[0]["group_id"].is_null());
            assert_eq!(plans[1]["name"], "月付套餐");
            assert_eq!(plans[1]["transfer_enable"], 100);
            assert_eq!(plans[1]["speed_limit"], 1000);
            assert_eq!(plans[1]["device_limit"], 3);
            assert_eq!(plans[1]["capacity_limit"], 5);
            assert_eq!(plans[1]["reset_traffic_method"], 1);
            assert_eq!(plans[1]["tags"], json!(["推荐"]));
            assert_eq!(plans[1]["show"], true);
            assert_eq!(plans[1]["sell"], true);
            assert_eq!(plans[1]["renew"], true);
            assert_eq!(plans[1]["month_price"], 1200);
            assert_eq!(plans[1]["users_count"], 1);
            assert_eq!(plans[1]["active_users_count"], 1);
            assert!(plans[1]["created_at"].as_i64().unwrap_or_default() > 0);

            // sort 交换后顺序翻转。
            db_query(
                "UPDATE plans SET sort=CASE compat_plan_id WHEN $1 THEN 9 ELSE 3 END \
                      WHERE tenant_id=sevenboard_tenant_or_null()",
            )
            .bind(a_id)
            .execute(&pool)
            .await
            .unwrap();
            let (_, out) = http_request(port, &path, &owner, None).await;
            assert_eq!(out["data"][0]["id"].as_i64(), Some(b_id));

            // id 查询返回单对象，不是数组。
            let (status, out) =
                http_request(port, &format!("{path}?id={a_id}"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"]["id"].as_i64(), Some(a_id));
            assert_eq!(out["data"]["name"], "月付套餐");
            // 不存在 / 非法 id 都是 400「该订阅不存在」（RLS 让跨租户与不存在不可区分）。
            for bad in ["999999", "0", "-3"] {
                let (status, out) =
                    http_request(port, &format!("{path}?id={bad}"), &owner, None).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "id={bad}: {out}");
                assert_eq!(out["message"], "该订阅不存在", "id={bad}: {out}");
                assert_eq!(out["data"], Value::Null);
            }

            // 无 plans.manage 权限、未登录。
            let (status, out) = http_request(port, &path, &viewer, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_request(port, &path, &HeaderMap::new(), None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            drop(server);

            // 跨租户读不到任何行。
            let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "plan-fetch-other",
                json!(["plans.manage"]),
            )
            .await;
            let (status, out) = http_request(port_b, &path, &other_owner, None).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!([]), "tenant leak: {out}");
            let (status, out) =
                http_request(port_b, &format!("{path}?id={a_id}"), &other_owner, None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross tenant: {out}");
            assert_eq!(out["message"], "该订阅不存在");
            drop(server_b);
        },
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// #149 POST plan/save
// ---------------------------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_save_real_loopback_http_contract() {
    with_plan_env(
        "plan-save",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = api("plan/save");

            // 新建：只发必填字段 + 一个周期价格。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({
                    "name": " 新建套餐 ",
                    "transfer_enable": "100",
                    "speed_limit": "200",
                    "device_limit": "2",
                    "content": "套餐说明",
                    "month_price": "1200",
                    "tags": ["新品"],
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success");
            assert_eq!(out["data"], json!(true));

            let compat = db_query(
                "SELECT compat_plan_id FROM plans WHERE name='新建套餐' ORDER BY created_at DESC LIMIT 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get::<i64, _>(0);
            let row = plan_row(&pool, compat).await;
            assert_eq!(row.name, "新建套餐");
            assert_eq!(row.description, "套餐说明");
            assert_eq!(row.traffic_bytes, 100 * GIB);
            assert_eq!(row.speed_bps, 200 * BYTES_PER_SECOND_PER_MBPS);
            assert_eq!(row.device_limit, Some(2));
            // 未显式传 show/sell/renew，按上游默认全开。
            assert!(row.show && row.sell && row.renew);
            assert_eq!(row.price_minor, 1200);
            assert_eq!(row.interval_days, 30);
            assert_eq!(price_of(&pool, compat, "monthly").await, Some(1200));
            assert_eq!(audit_count(&pool, "plan.create").await, 1);

            // 更新：只带 name + 必填 transfer_enable，其余字段保持不变。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": compat, "name": "改名套餐", "transfer_enable": "100"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let row = plan_row(&pool, compat).await;
            assert_eq!(row.name, "改名套餐");
            assert_eq!(row.description, "套餐说明", "absent content must not clear it");
            assert_eq!(row.speed_bps, 200 * BYTES_PER_SECOND_PER_MBPS);
            assert_eq!(row.device_limit, Some(2));
            assert_eq!(row.price_minor, 1200);
            assert_eq!(audit_count(&pool, "plan.update").await, 1);
            assert_eq!(audit_count(&pool, "plan.create").await, 1);

            // 显式关闭展示，其他状态位不受影响。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({
                    "id": compat,
                    "name": "改名套餐",
                    "transfer_enable": "100",
                    "show": "0",
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let row = plan_row(&pool, compat).await;
            assert!(!row.show, "show=0 must hide the plan");
            assert!(row.sell && row.renew);

            // 参数校验：422 + 原生中文文案，且不落库、不写审计。
            for (body, message) in [
                (
                    json!({"name": "", "transfer_enable": "10"}),
                    "套餐名称不能为空或过长",
                ),
                (
                    json!({"name": "零流量", "transfer_enable": "0"}),
                    "流量配额必须为大于 0 的整数",
                ),
                (
                    json!({"name": "坏速度", "transfer_enable": "10", "speed_limit": "abc"}),
                    "速度限制必须为非负整数(Mbps)",
                ),
                (
                    json!({"name": "坏价格", "transfer_enable": "10", "month_price": "abc"}),
                    "价格必须为非负整数(分)",
                ),
                (
                    json!({"id": "abc", "name": "坏ID", "transfer_enable": "10"}),
                    "订阅ID格式不正确",
                ),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body} -> {out}");
                assert_eq!(out["message"], message, "{body} -> {out}");
                assert_eq!(out["data"], Value::Null);
            }
            let total = db_query("SELECT count(*)::bigint FROM plans")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get::<i64, _>(0);
            assert_eq!(total, 1, "rejected saves must not insert");
            assert_eq!(audit_count(&pool, "plan.create").await, 1);
            assert_eq!(audit_count(&pool, "plan.update").await, 2);

            // 未知 id → 400「该订阅不存在」，不改任何行。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": 999_999, "name": "幽灵", "transfer_enable": "10"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该订阅不存在");
            assert_eq!(plan_row(&pool, compat).await.name, "改名套餐");

            // 权限：只有 payments.manage 的管理员被拒绝。
            let (status, out) = http_request(
                port,
                &path,
                &viewer,
                Some(json!({"name": "越权", "transfer_enable": "10"})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert_eq!(audit_count(&pool, "plan.create").await, 1);
            drop(server);

            // 跨租户：另一租户不能按本租户 compat id 更新。
            let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "plan-save-other",
                json!(["plans.manage"]),
            )
            .await;
            let (status, out) = http_request(
                port_b,
                &path,
                &other_owner,
                Some(json!({"id": compat, "name": "劫持", "transfer_enable": "10"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross tenant: {out}");
            assert_eq!(plan_row(&pool, compat).await.name, "改名套餐");
            assert_eq!(
                db_query("SELECT count(*)::bigint FROM plans")
                    .fetch_one(&other)
                    .await
                    .unwrap()
                    .get::<i64, _>(0),
                0
            );
            drop(server_b);
        },
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// #147 POST plan/drop
// ---------------------------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_drop_real_loopback_http_contract() {
    with_plan_env(
        "plan-drop",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            let free = seed_plan(&pool, "free-plan", 10 * GIB, &[("monthly", 500)]).await;
            let free_id = compat_of(&pool, free).await;
            let (port, server) = start_server(&schema).await;
            let path = api("plan/drop");

            // 缺 id → 422「订阅ID不能为空」。
            let (status, out) = http_request(port, &path, &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "订阅ID不能为空");

            // 正常删除：只删计划行，审计留痕。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": free_id}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert!(!plan_exists(&pool, free_id).await);
            assert_eq!(audit_count(&pool, "plan.drop").await, 1);

            // 再删同一条 → 400「该订阅不存在」。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": free_id}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该订阅不存在");
            assert_eq!(audit_count(&pool, "plan.drop").await, 1);

            // 有订单引用时拒绝，计划行保留。
            let ordered = seed_plan(&pool, "ordered-plan", 10 * GIB, &[]).await;
            let ordered_id = compat_of(&pool, ordered).await;
            let buyer = seed_user(&pool, 0).await;
            db_query(
                "INSERT INTO orders(id,user_id,plan_id,trade_no,amount_minor,status) \
                 VALUES($1,$2,$3,'drop-guard-1',1000,'pending')",
            )
            .bind(Uuid::new_v4())
            .bind(buyer)
            .bind(ordered)
            .execute(&pool)
            .await
            .unwrap();
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": ordered_id}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该订阅下存在订单无法删除");
            assert_eq!(out["data"], Value::Null);
            assert!(
                plan_exists(&pool, ordered_id).await,
                "order guard must keep the plan"
            );
            assert_eq!(audit_count(&pool, "plan.drop").await, 1);

            // 订阅与在用套餐绑定同样拒绝；清掉引用后才能删。
            let held = seed_plan(&pool, "held-plan", 10 * GIB, &[]).await;
            let held_id = compat_of(&pool, held).await;
            let member = seed_user(&pool, 0).await;
            let subscription = Uuid::new_v4();
            db_query(
                "INSERT INTO subscriptions(id,user_id,plan_id,status,starts_at,ends_at) \
                 VALUES($1,$2,$3,'active',now(),now()+interval '30 days')",
            )
            .bind(subscription)
            .bind(member)
            .bind(held)
            .execute(&pool)
            .await
            .unwrap();
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": held_id}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该订阅下存在用户无法删除");
            db_query("DELETE FROM subscriptions WHERE id=$1")
                .bind(subscription)
                .execute(&pool)
                .await
                .unwrap();
            db_query("UPDATE users SET current_plan_id=$2 WHERE id=$1")
                .bind(member)
                .bind(held)
                .execute(&pool)
                .await
                .unwrap();
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": held_id}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该订阅下存在用户无法删除");
            db_query("UPDATE users SET current_plan_id=NULL WHERE id=$1")
                .bind(member)
                .execute(&pool)
                .await
                .unwrap();
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": held_id}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert!(!plan_exists(&pool, held_id).await);
            assert_eq!(audit_count(&pool, "plan.drop").await, 2);

            // 无 plans.manage 权限 → 403，行不动。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"id": ordered_id}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert!(plan_exists(&pool, ordered_id).await);
            drop(server);

            // 跨租户：另一租户按本租户 id 删除 → 400，行不动。
            let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "plan-drop-other",
                json!(["plans.manage"]),
            )
            .await;
            let (status, out) =
                http_request(port_b, &path, &other_owner, Some(json!({"id": ordered_id}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross tenant: {out}");
            assert_eq!(out["message"], "该订阅不存在");
            assert!(plan_exists(&pool, ordered_id).await);
            assert_eq!(audit_count(&pool, "plan.drop").await, 2);
            drop(server_b);
        },
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// #150 POST plan/sort
// ---------------------------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_sort_real_loopback_http_contract() {
    with_plan_env(
        "plan-sort",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            let p1 = seed_plan(&pool, "sort-1", 10 * GIB, &[]).await;
            let p2 = seed_plan(&pool, "sort-2", 10 * GIB, &[]).await;
            let p3 = seed_plan(&pool, "sort-3", 10 * GIB, &[]).await;
            let (id1, id2, id3) = (
                compat_of(&pool, p1).await,
                compat_of(&pool, p2).await,
                compat_of(&pool, p3).await,
            );
            let (port, server) = start_server(&schema).await;
            let path = api("plan/sort");

            // 提交顺序即 sort：3、1、2 → 1、2、3。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"ids": [id3, id1, id2]}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success");
            assert_eq!(out["data"], json!(true));
            assert_eq!(plan_sorts(&pool).await, vec![(id1, 2), (id2, 3), (id3, 1)]);
            assert_eq!(listed_ids(&pool).await, vec![id3, id1, id2]);
            assert_eq!(audit_count(&pool, "plan.sort").await, 1);

            // 上游表单字段名 plan_ids 同样接受；JSON 字符串形式也接受。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"plan_ids": [id1, id2, id3]})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(plan_sorts(&pool).await, vec![(id1, 1), (id2, 2), (id3, 3)]);
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"ids": format!("[{id3},{id1}]")})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(plan_sorts(&pool).await, vec![(id1, 2), (id2, 2), (id3, 1)]);

            // 空、重复、非数字、超范围都是 422「参数有误」，不写任何行。
            for body in [
                json!({}),
                json!({"ids": []}),
                json!({"ids": [id1, id1]}),
                json!({"ids": ["abc"]}),
                json!({"ids": [0]}),
                json!({"ids": id1}),
            ] {
                let (status, out) = http_request(port, &path, &owner, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body} -> {out}");
                assert_eq!(out["message"], "参数有误", "{body} -> {out}");
            }
            assert_eq!(
                plan_sorts(&pool).await,
                vec![(id1, 2), (id2, 2), (id3, 1)],
                "rejected batches must not write"
            );

            // 批里有未知 id：整批回滚，前一条也不生效。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"ids": [id2, 999_999, id1]})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "排序保存失败");
            assert_eq!(
                plan_sorts(&pool).await,
                vec![(id1, 2), (id2, 2), (id3, 1)],
                "unknown id must roll the batch back"
            );
            assert_eq!(audit_count(&pool, "plan.sort").await, 3);

            // 权限拒绝。
            let (status, out) =
                http_request(port, &path, &viewer, Some(json!({"ids": [id1]}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            drop(server);

            // 跨租户：不能重排本租户计划，自己的可以。
            let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "plan-sort-other",
                json!(["plans.manage"]),
            )
            .await;
            let (status, out) = http_request(
                port_b,
                &path,
                &other_owner,
                Some(json!({"ids": [id1, id2]})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "cross tenant: {out}"
            );
            assert_eq!(
                plan_sorts(&pool).await,
                vec![(id1, 2), (id2, 2), (id3, 1)],
                "cross tenant must not write"
            );
            let own = seed_plan(&other, "other-only", 10 * GIB, &[]).await;
            let own_id = compat_of(&other, own).await;
            let (status, out) =
                http_request(port_b, &path, &other_owner, Some(json!({"ids": [own_id]}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(plan_sorts(&other).await, vec![(own_id, 1)]);
            drop(server_b);
        },
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// #151 POST plan/update
// ---------------------------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_update_real_loopback_http_contract() {
    with_plan_env(
        "plan-update",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            let plan = seed_plan(&pool, "toggle-plan", 10 * GIB, &[("monthly", 1200)]).await;
            let id = compat_of(&pool, plan).await;
            db_query(
                "UPDATE plans SET name='不改名', is_visible=true, sell=true, renew=true WHERE id=$1",
            )
            .bind(plan)
            .execute(&pool)
            .await
            .unwrap();
            let (port, server) = start_server(&schema).await;
            let path = api("plan/update");

            // 缺 id → 422「订阅ID不能为空」，不写库也不留审计。
            let (status, out) = http_request(port, &path, &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "订阅ID不能为空");
            assert_eq!(out["data"], Value::Null);
            assert_eq!(audit_count(&pool, "plan.status").await, 0);

            // 只带 id：上游 `$plan->update([])` 是成功空操作 → 200 data=true，字段不动。
            let (status, out) = http_request(port, &path, &owner, Some(json!({"id": id}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            let row = plan_row(&pool, id).await;
            assert!(row.show, "no-op must keep show");
            assert!(row.sell, "no-op must keep sell");
            assert!(row.renew, "no-op must keep renew");
            assert_eq!(row.name, "不改名");
            assert_eq!(audit_count(&pool, "plan.status").await, 1);

            // 只关 show：sell/renew 与其它列不受影响。
            let (status, out) =
                http_request(port, &path, &owner, Some(json!({"id": id, "show": false}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let row = plan_row(&pool, id).await;
            assert!(!row.show, "show must turn off");
            assert!(row.sell && row.renew, "untouched flags must survive");
            assert_eq!(row.price_minor, 1000, "price must not be rewritten");
            assert_eq!(row.interval_days, 30);

            // 表单风格的 "0"/"1" 字符串同样接受（parse_flag），且各字段独立。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": id, "sell": "0", "renew": "1"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let row = plan_row(&pool, id).await;
            assert!(!row.sell, "string '0' must clear sell");
            assert!(row.renew, "string '1' must keep renew");
            assert!(!row.show, "earlier show=false must persist");
            assert_eq!(audit_count(&pool, "plan.status").await, 3);

            // 非布尔值 → 422，行不动。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": id, "show": "maybe"})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "状态必须为布尔值");
            assert_eq!(out["data"], Value::Null);
            assert!(!plan_row(&pool, id).await.show);
            assert_eq!(audit_count(&pool, "plan.status").await, 3);

            // 不存在的 compat id → 400「该订阅不存在」，无审计。
            let (status, out) = http_request(
                port,
                &path,
                &owner,
                Some(json!({"id": 999_999, "show": true})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该订阅不存在");
            assert_eq!(out["data"], Value::Null);
            assert_eq!(audit_count(&pool, "plan.status").await, 3);

            // 无 plans.manage → 403 data=null，行不动。
            let (status, out) = http_request(
                port,
                &path,
                &viewer,
                Some(json!({"id": id, "show": true})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert!(!plan_row(&pool, id).await.show, "viewer must not write");
            assert_eq!(audit_count(&pool, "plan.status").await, 3);
            drop(server);

            // 跨租户：另一租户用同一个 compat id，只改自己的行。
            let own = seed_plan(&other, "other-toggle", 10 * GIB, &[]).await;
            db_query(
                "UPDATE plans SET compat_plan_id=$2, is_visible=true, sell=true, renew=true \
                 WHERE id=$1",
            )
            .bind(own)
            .bind(id)
            .execute(&other)
            .await
            .unwrap();
            let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "plan-update-other",
                json!(["plans.manage"]),
            )
            .await;
            let (status, out) = http_request(
                port_b,
                &path,
                &other_owner,
                Some(json!({"id": id, "renew": false})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "cross tenant: {out}");
            let theirs = plan_row(&other, id).await;
            assert!(!theirs.renew, "own tenant row must be updated");
            let ours = plan_row(&pool, id).await;
            assert!(ours.renew, "cross tenant must not touch this tenant");
            assert!(!ours.show && !ours.sell, "other columns unchanged");
            drop(server_b);
        },
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// C2: original bundled admin skin, not frontends/admin's replacement planForm.ts.
// Source: web/admin-skin/assets/index.js, `mh=h.object(...)` and `ba` form defaults.
// Decimal `prices` are major units; legacy *_price fields remain integer minor units.
// ---------------------------------------------------------------------------------------------
const SKIN_PERIODS: [(&str, &str); 8] = [
    ("monthly", "month_price"),
    ("quarterly", "quarter_price"),
    ("half_yearly", "half_year_price"),
    ("yearly", "year_price"),
    ("two_yearly", "two_year_price"),
    ("three_yearly", "three_year_price"),
    ("onetime", "onetime_price"),
    ("reset_traffic", "reset_price"),
];

/// The bundle's Zod object strips unknown keys. In particular, spreading the complete fetch
/// response would incorrectly send legacy prices together with `prices` and hide conflicts.
fn skin_plan_payload(fetched: &Value) -> Value {
    let bundle = include_str!("../web/admin-skin/assets/index.js");
    let schema = bundle
        .split_once("mh=h.object({")
        .expect("original skin plan schema")
        .1
        .split_once("}),Jn=")
        .expect("end of original skin plan schema")
        .0;
    let mut payload = serde_json::Map::new();
    for key in [
        "id",
        "group_id",
        "name",
        "tags",
        "content",
        "transfer_enable",
        "speed_limit",
        "capacity_limit",
        "device_limit",
        "reset_traffic_method",
        "users_count",
        "active_users_count",
    ] {
        assert!(
            schema.contains(&format!("{key}:h.")),
            "skin schema changed: {key}"
        );
        if let Some(value) = fetched.get(key) {
            payload.insert(key.into(), value.clone());
        }
    }
    assert!(schema.contains("prices:h.object({"));
    let mut prices = serde_json::Map::new();
    for (period, _) in SKIN_PERIODS {
        assert!(schema.contains(&format!("{period}:h.union(")));
        if let Some(value) = fetched["prices"].get(period) {
            prices.insert(period.into(), value.clone());
        }
    }
    payload.insert("prices".into(), Value::Object(prices));
    // The form resets this checkbox on opening, including when editing an existing plan.
    assert!(bundle.contains("force_update:!1,reset_traffic_method:null"));
    payload.insert("force_update".into(), json!(false));
    Value::Object(payload)
}

/// Every column, not a hand-picked subset: identity, flags, metadata, limits, primary-price
/// cache, timestamps and every plan_prices row. Rejected requests compare this exact snapshot.
async fn skin_db_snapshot(pool: &PgPool) -> Value {
    let row = db_query(
        "SELECT jsonb_build_object( \
           'plans', COALESCE((SELECT jsonb_agg(to_jsonb(p) ORDER BY p.compat_plan_id) \
               FROM plans AS p WHERE p.tenant_id = sevenboard_tenant_or_null()), '[]'::jsonb), \
           'plan_prices', COALESCE((SELECT jsonb_agg(to_jsonb(pp) ORDER BY pp.plan_id, pp.period) \
               FROM plan_prices AS pp WHERE pp.tenant_id = sevenboard_tenant_or_null()), '[]'::jsonb) \
         ) AS snapshot",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    row.get("snapshot")
}

/// Only successful writes may advance updated_at. All business columns and price rows remain
/// in the comparison, including unknown metadata keys and future added business columns.
fn skin_business_snapshot(mut snapshot: Value) -> Value {
    for row in snapshot["plans"].as_array_mut().unwrap() {
        row.as_object_mut().unwrap().remove("updated_at");
    }
    snapshot
}

async fn skin_group(pool: &PgPool, name: &str) -> i64 {
    db_query(
        "INSERT INTO node_groups (tenant_id, name) \
         SELECT sevenboard_tenant_or_null(), $1 RETURNING compat_group_id",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0)
}

async fn skin_fetch(port: u16, owner: &HeaderMap, compat: i64) -> Value {
    let (status, out) = http_request(
        port,
        &format!("{}?id={compat}", api("plan/fetch")),
        owner,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let plan = out["data"].clone();
    assert!(
        plan["prices"].is_object(),
        "original skin needs prices: {plan}"
    );
    for (period, legacy) in SKIN_PERIODS {
        match plan["prices"].get(period) {
            None | Some(Value::Null) => assert!(plan[legacy].is_null(), "{plan}"),
            Some(Value::String(_)) => assert!(plan[legacy].is_i64(), "{plan}"),
            other => panic!("skin price must be a decimal string or unset: {period}={other:?}"),
        }
    }
    plan
}

async fn skin_save(port: u16, owner: &HeaderMap, payload: Value) {
    let (status, out) = http_request(port, &api("plan/save"), owner, Some(payload)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["data"], json!(true));
}

async fn skin_reject_unchanged(pool: &PgPool, port: u16, owner: &HeaderMap, payload: Value) {
    let before = skin_db_snapshot(pool).await;
    let audits = audit_count(pool, "plan.update").await;
    let creates = audit_count(pool, "plan.create").await;
    let (status, out) = http_request(port, &api("plan/save"), owner, Some(payload.clone())).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{payload} -> {out}"
    );
    assert_eq!(out["data"], Value::Null, "{out}");
    assert_eq!(
        skin_db_snapshot(pool).await,
        before,
        "partial write: {payload}"
    );
    assert_eq!(audit_count(pool, "plan.update").await, audits);
    assert_eq!(audit_count(pool, "plan.create").await, creates);
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_skin_c2_roundtrip_rename_and_single_clear() {
    with_plan_env(
        "skin-c2-roundtrip",
        |schema, pool, _other, _tenant, owner, _viewer| async move {
            let prices: Vec<_> = SKIN_PERIODS
                .iter()
                .enumerate()
                .map(|(i, (period, _))| (*period, 101 + i as i64 * 101))
                .collect();
            let plan = seed_plan(&pool, "skin-c2-roundtrip", 123 * GIB, &prices).await;
            let compat = compat_of(&pool, plan).await;
            let group = skin_group(&pool, "C2 node group").await;
            db_query(
            "UPDATE plans SET description = '保留描述', speed_limit_bps = $2, device_limit = 3, \
                capacity_limit = 17, reset_traffic_method = 2, tags = $3, sort = 37, \
                is_active = false, is_visible = false, sell = false, renew = false, \
                price_minor = 101, metadata = $4 \
             WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
        ).bind(plan).bind(321 * BYTES_PER_SECOND_PER_MBPS).bind(json!(["原皮", "保留"]))
            .bind(json!({"c2_keep": {"nested": [1, "untouched"]}}))
            .execute(&pool).await.unwrap();
            let (port, server) = start_server(&schema).await;
            // Use the API to establish the group reference: its metadata key is implementation-defined.
            skin_save(
                port,
                &owner,
                json!({"id": compat, "name": "skin-c2-roundtrip",
            "transfer_enable": 123, "group_id": group}),
            )
            .await;
            // An old timestamp prevents a same-second save from masking an updated_at change.
            db_query("UPDATE plans SET updated_at = '2001-02-03 04:05:06+00'::timestamptz WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()")
                .bind(plan).execute(&pool).await.unwrap();
            let exact_initial = skin_db_snapshot(&pool).await;
            let initial = skin_business_snapshot(exact_initial.clone());
            assert_eq!(
                initial["plans"][0]["metadata"]["c2_keep"],
                json!({"nested": [1, "untouched"]})
            );
            assert_ne!(
                initial["plans"][0]["metadata"],
                json!({"c2_keep": {"nested": [1, "untouched"]}}),
                "group reference must be persisted in metadata"
            );
            let fetched = skin_fetch(port, &owner, compat).await;
            assert_eq!(fetched["group_id"], group);
            for ((period, legacy), (_, minor)) in SKIN_PERIODS.iter().zip(&prices) {
                assert_eq!(
                    fetched["prices"][period],
                    format!("{}.{:02}", minor / 100, minor % 100)
                );
                assert_eq!(fetched[legacy], *minor);
            }
            let payload = skin_plan_payload(&fetched);
            for stripped in [
                "group",
                "show",
                "sell",
                "renew",
                "sort",
                "created_at",
                "updated_at",
            ] {
                assert!(
                    payload.get(stripped).is_none(),
                    "must match Zod stripping: {stripped}"
                );
            }
            for (_, legacy) in SKIN_PERIODS {
                assert!(payload.get(legacy).is_none());
            }
            assert_eq!(payload["prices"].as_object().unwrap().len(), 8);
            // (a) Exact fetched form, then name-only edit: compare all DB business fields directly.
            skin_save(port, &owner, payload.clone()).await;
            assert_eq!(skin_db_snapshot(&pool).await, exact_initial,
                "unchanged form must preserve exact DB timestamp too");
            assert_eq!(skin_fetch(port, &owner, compat).await, fetched,
                "unchanged fetch/save/fetch must be exactly equal, including updated_at");
            assert_eq!(
                skin_business_snapshot(skin_db_snapshot(&pool).await),
                initial
            );
            let mut renamed = payload.clone();
            renamed["name"] = json!("只改名称");
            skin_save(port, &owner, renamed).await;
            let mut expected = initial.clone();
            expected["plans"][0]["name"] = json!("只改名称");
            assert_eq!(
                skin_business_snapshot(skin_db_snapshot(&pool).await),
                expected
            );
            // Sparse clients send only id/name: omitted limits, group, flags and prices survive.
            skin_save(port, &owner, json!({"id": compat, "name": "仅两字段改名"})).await;
            expected["plans"][0]["name"] = json!("仅两字段改名");
            assert_eq!(
                skin_business_snapshot(skin_db_snapshot(&pool).await),
                expected
            );
            // Sparse blanks with no Set are ambiguous/destructive even when other stored prices
            // exist. A genuine clear below retains the other filled prices from the original form.
            skin_reject_unchanged(&pool, port, &owner,
                json!({"id": compat, "name": "仅两字段改名", "prices": {"yearly": ""}})).await;
            // (b) Clear exactly one non-primary price. Remaining seven rows and metadata are untouched.
            let mut clear = skin_plan_payload(&skin_fetch(port, &owner, compat).await);
            clear["prices"]["yearly"] = json!("");
            skin_save(port, &owner, clear).await;
            expected["plan_prices"]
                .as_array_mut()
                .unwrap()
                .retain(|row| row["period"] != "yearly");
            assert_eq!(
                skin_business_snapshot(skin_db_snapshot(&pool).await),
                expected
            );
            let fetched = skin_fetch(port, &owner, compat).await;
            assert!(fetched["prices"].get("yearly").is_none_or(Value::is_null));
            assert_eq!(fetched["year_price"], Value::Null);
            drop(server);
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_skin_c2_decimal_boundaries_and_atomic_rejections() {
    with_plan_env("skin-c2-decimal", |schema, pool, _other, _tenant, owner, _viewer| async move {
        let plan = seed_plan(&pool, "skin-c2-decimal", 10 * GIB, &[("monthly", 1200), ("quarterly", 2400)]).await;
        let compat = compat_of(&pool, plan).await;
        let (port, server) = start_server(&schema).await;
        // (c) Exact integer conversion, including schema maximum; no floating point assertion.
        for (major, minor) in [("0.01", 1_i64), ("99.99", 9999), ("10000000000.00", 1_000_000_000_000)] {
            let mut expected = skin_business_snapshot(skin_db_snapshot(&pool).await);
            skin_save(port, &owner, json!({"id": compat, "name": "skin-c2-decimal", "transfer_enable": 10,
                "prices": {"monthly": major}})).await;
            expected["plans"][0]["price_minor"] = json!(minor);
            for row in expected["plan_prices"].as_array_mut().unwrap() {
                if row["period"] == "monthly" { row["amount_minor"] = json!(minor); }
            }
            assert_eq!(skin_business_snapshot(skin_db_snapshot(&pool).await), expected);
            assert_eq!(skin_fetch(port, &owner, compat).await["prices"]["monthly"], major);
        }
        // Missing prices, an empty object, and null per-period values all preserve existing prices.
        for prices in [None, Some(json!({})), Some(json!({"monthly": null, "yearly": null}))] {
            let before = skin_business_snapshot(skin_db_snapshot(&pool).await);
            let mut body = json!({"id": compat, "name": "skin-c2-decimal", "transfer_enable": 10});
            if let Some(prices) = prices { body["prices"] = prices; }
            skin_save(port, &owner, body).await;
            assert_eq!(skin_business_snapshot(skin_db_snapshot(&pool).await), before);
        }
        // A valid earlier price and changed business fields accompany every bad value, proving
        // rejection is atomic, not merely that the offending price row failed its CHECK.
        for invalid in [json!("-0.01"), json!(-0.01), json!("1e2"), json!("1E+2"),
            json!("0.001"), json!(0.001), json!("10000000000.01"), json!(10000000000.01_f64),
            json!("999999999999999999999999999999999999999999"), json!(true), json!([]), json!({})] {
            skin_reject_unchanged(&pool, port, &owner, json!({"id": compat, "name": "不能落库",
                "transfer_enable": 22, "content": "不能落库", "prices": {"monthly": "1.23", "yearly": invalid}})).await;
        }
        // Preserve the lexical JSON number: Value serialization would turn 1e2 into 100.0.
        for raw in ["-1", "1e2", "1E+2", "1e-2", "1.001", "10000000000.01", "999999999999999999999999999999999999999999"] {
            let before = skin_db_snapshot(&pool).await;
            let audits = audit_count(&pool, "plan.update").await;
            let body = format!(r#"{{"id":{compat},"name":"raw-must-not-write","transfer_enable":22,"prices":{{"monthly":"1.23","yearly":{raw}}}}}"#);
            let (status, out) = super::admin_plugin_tests::http_multipart(
                port, &api("plan/save"), &owner, "application/json", body.as_bytes(),
            ).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "raw {raw} -> {out}");
            assert_eq!(out["data"], Value::Null);
            assert_eq!(skin_db_snapshot(&pool).await, before, "raw {raw} partially wrote");
            assert_eq!(audit_count(&pool, "plan.update").await, audits);
        }
        let empty_prices: serde_json::Map<String, Value> = SKIN_PERIODS.iter()
            .map(|(period, _)| ((*period).into(), json!(""))).collect();
        // A full empty form cannot clear every sale period of an existing priced plan.
        skin_reject_unchanged(&pool, port, &owner, json!({"id": compat, "name": "不能清空",
            "transfer_enable": 10, "prices": empty_prices.clone()})).await;
        // With no prior row, the same empty prices are a valid new draft, not a destructive clear.
        let before_draft = skin_db_snapshot(&pool).await;
        let creates = audit_count(&pool, "plan.create").await;
        let updates = audit_count(&pool, "plan.update").await;
        skin_save(port, &owner, json!({"id": null, "group_id": null,
            "name": "新建空价格草稿", "transfer_enable": "10", "tags": [], "content": "",
            "prices": empty_prices, "speed_limit": "", "capacity_limit": "", "device_limit": "",
            "force_update": false, "reset_traffic_method": null})).await;
        let mut after_draft = skin_db_snapshot(&pool).await;
        assert_eq!(after_draft["plans"].as_array().unwrap().len(),
            before_draft["plans"].as_array().unwrap().len() + 1);
        let draft = after_draft["plans"].as_array().unwrap().iter()
            .find(|row| row["name"] == "新建空价格草稿").expect("new draft persisted").clone();
        let draft_compat = draft["compat_plan_id"].as_i64().unwrap();
        assert_ne!(draft_compat, compat);
        assert_eq!(draft["traffic_limit_bytes"], 10 * GIB);
        assert_eq!(draft["price_minor"], 0);
        assert!(!after_draft["plan_prices"].as_array().unwrap().iter()
            .any(|row| row["plan_id"] == draft["id"]), "draft must have no price rows");
        // Remove only the new row from the snapshot: every original column (even timestamps)
        // and every original price row must be byte-for-byte equivalent as JSON values.
        after_draft["plans"].as_array_mut().unwrap()
            .retain(|row| row["compat_plan_id"] != draft_compat);
        assert_eq!(after_draft, before_draft, "draft creation changed an existing plan or price");
        let fetched_draft = skin_fetch(port, &owner, draft_compat).await;
        for (period, legacy) in SKIN_PERIODS {
            assert!(fetched_draft["prices"].get(period).is_none_or(Value::is_null));
            assert_eq!(fetched_draft[legacy], Value::Null);
        }
        assert_eq!(audit_count(&pool, "plan.create").await, creates + 1);
        assert_eq!(audit_count(&pool, "plan.update").await, updates);
        drop(server);
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_skin_c2_legacy_cents_and_unset_prices() {
    with_plan_env("skin-c2-legacy", |schema, pool, _other, _tenant, owner, _viewer| async move {
        let prices: Vec<_> = SKIN_PERIODS.iter().enumerate()
            .map(|(i, (period, _))| (*period, 100 + i as i64)).collect();
        let plan = seed_plan(&pool, "skin-c2-legacy", 10 * GIB, &prices).await;
        let compat = compat_of(&pool, plan).await;
        db_query("UPDATE plans SET price_minor = 100 WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()")
            .bind(plan).execute(&pool).await.unwrap();
        let (port, server) = start_server(&schema).await;
        // (d) Each of the eight old fields is still cents, numeric or integer string, not yuan.
        for (i, (period, legacy)) in SKIN_PERIODS.iter().enumerate() {
            let minor = 1234 + i as i64;
            let mut expected = skin_business_snapshot(skin_db_snapshot(&pool).await);
            let mut body = json!({"id": compat, "name": "skin-c2-legacy", "transfer_enable": 10});
            body[*legacy] = if i % 2 == 0 { json!(minor) } else { json!(minor.to_string()) };
            skin_save(port, &owner, body).await;
            if *period == "monthly" { expected["plans"][0]["price_minor"] = json!(minor); }
            for row in expected["plan_prices"].as_array_mut().unwrap() {
                if row["period"] == *period { row["amount_minor"] = json!(minor); }
            }
            assert_eq!(skin_business_snapshot(skin_db_snapshot(&pool).await), expected);
            let fetched = skin_fetch(port, &owner, compat).await;
            assert_eq!(fetched[*legacy], minor);
            assert_eq!(fetched["prices"][*period], format!("{}.{:02}", minor / 100, minor % 100));
        }
        // Legacy null clears one non-primary period; fetch exposes null (never an empty string).
        let mut expected = skin_business_snapshot(skin_db_snapshot(&pool).await);
        skin_save(port, &owner, json!({"id": compat, "name": "skin-c2-legacy", "transfer_enable": 10,
            "year_price": null})).await;
        expected["plan_prices"].as_array_mut().unwrap().retain(|row| row["period"] != "yearly");
        assert_eq!(skin_business_snapshot(skin_db_snapshot(&pool).await), expected);
        let fetched = skin_fetch(port, &owner, compat).await;
        assert_eq!(fetched["year_price"], Value::Null);
        assert!(fetched["prices"].get("yearly").is_none_or(Value::is_null));
        // Neither omitted modern prices nor a form made from fetch resurrects the cleared row.
        skin_save(port, &owner, skin_plan_payload(&fetched)).await;
        assert_eq!(skin_business_snapshot(skin_db_snapshot(&pool).await), expected);
        drop(server);
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_skin_c2_null_id_group_and_authorization() {
    with_plan_env("skin-c2-group", |schema, pool, _other, _tenant, owner, viewer| async move {
        let group = skin_group(&pool, "C2 create group").await;
        let second_group = skin_group(&pool, "C2 changed group").await;
        let (port, server) = start_server(&schema).await;
        // Original bundle `ba` + one filled price, with the Zod-required nullable id.
        let mut create = json!({"id": null, "group_id": group, "name": "C2 原皮新建",
            "tags": ["原皮"], "content": "创建说明", "transfer_enable": "10",
            "prices": {"monthly": "0.01", "quarterly": "", "half_yearly": "", "yearly": "",
                "two_yearly": "", "three_yearly": "", "onetime": "", "reset_traffic": ""},
            "speed_limit": "", "capacity_limit": "", "device_limit": "", "force_update": false,
            "reset_traffic_method": null});
        create = skin_plan_payload(&create);
        skin_save(port, &owner, create.clone()).await;
        let snapshot = skin_db_snapshot(&pool).await;
        assert_eq!(snapshot["plans"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["plan_prices"].as_array().unwrap().len(), 1);
        let row = &snapshot["plans"][0];
        let compat = row["compat_plan_id"].as_i64().unwrap();
        assert_eq!(row["name"], "C2 原皮新建");
        assert_eq!(row["description"], "创建说明");
        assert_eq!(row["traffic_limit_bytes"], 10 * GIB);
        assert_eq!(row["speed_limit_bps"], 0);
        assert_eq!(row["price_minor"], 1);
        assert_eq!(row["interval_days"], 30);
        assert_eq!(row["tags"], json!(["原皮"]));
        for flag in ["is_active", "is_visible", "sell", "renew"] { assert_eq!(row[flag], true); }
        for limit in ["device_limit", "capacity_limit", "reset_traffic_method"] { assert!(row[limit].is_null()); }
        assert_eq!(row["sort"], 0);
        assert!(!row["metadata"].as_object().unwrap().is_empty(), "group reference not stored");
        assert_eq!(snapshot["plan_prices"][0]["amount_minor"], 1);
        assert_eq!(snapshot["plan_prices"][0]["period"], "monthly");
        // (e) Read/save the group, preserving every pre-existing metadata key.
        let fetched = skin_fetch(port, &owner, compat).await;
        assert_eq!(fetched["group_id"], group);
        let before = skin_business_snapshot(snapshot);
        skin_save(port, &owner, skin_plan_payload(&fetched)).await;
        assert_eq!(skin_business_snapshot(skin_db_snapshot(&pool).await), before);
        db_query("UPDATE plans SET metadata = metadata || $2 WHERE compat_plan_id = $1 AND tenant_id = sevenboard_tenant_or_null()")
            .bind(compat).bind(json!({"c2_keep": {"a": [true, 2]}})).execute(&pool).await.unwrap();
        let before = skin_business_snapshot(skin_db_snapshot(&pool).await);
        let mut change = skin_plan_payload(&fetched);
        change["group_id"] = json!(second_group.to_string());
        skin_save(port, &owner, change).await;
        let after = skin_business_snapshot(skin_db_snapshot(&pool).await);
        assert_ne!(after["plans"][0]["metadata"], before["plans"][0]["metadata"]);
        assert_eq!(after["plans"][0]["metadata"]["c2_keep"], before["plans"][0]["metadata"]["c2_keep"]);
        let mut expected = before.clone();
        expected["plans"][0]["metadata"] = after["plans"][0]["metadata"].clone();
        assert_eq!(after, expected, "group edit changed unrelated business fields");
        let fetched = skin_fetch(port, &owner, compat).await;
        assert_eq!(fetched["group_id"], second_group);
        let mut bad = skin_plan_payload(&fetched);
        bad["group_id"] = json!(i64::MAX);
        bad["name"] = json!("未知组不能落库");
        bad["prices"]["monthly"] = json!("99.99");
        skin_reject_unchanged(&pool, port, &owner, bad).await;
        let mut bad_create = create.clone();
        bad_create["group_id"] = json!(i64::MAX);
        skin_reject_unchanged(&pool, port, &owner, bad_create).await;
        // (f) Both a logged-in admin lacking plans.manage and an anonymous caller get 403.
        for headers in [&viewer, &HeaderMap::new()] {
            let before = skin_db_snapshot(&pool).await;
            let audits = audit_count(&pool, "plan.update").await;
            let creates = audit_count(&pool, "plan.create").await;
            for path in [api("plan/fetch"), format!("{}?id={compat}", api("plan/fetch"))] {
                let (status, out) = http_request(port, &path, headers, None).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            let mut update = skin_plan_payload(&fetched);
            update["name"] = json!("越权不能落库");
            for body in [update, create.clone()] {
                let (status, out) = http_request(port, &api("plan/save"), headers, Some(body)).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
                assert_eq!(skin_db_snapshot(&pool).await, before);
            }
            assert_eq!(audit_count(&pool, "plan.update").await, audits);
            assert_eq!(audit_count(&pool, "plan.create").await, creates);
        }
        drop(server);
    }).await;
}
