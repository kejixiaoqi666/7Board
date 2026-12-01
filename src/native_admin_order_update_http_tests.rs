//! `POST /api/v2/{secure_path}/order/update` over real loopback HTTP.
//!
//! Contract target is the fixed upstream `V2/Admin/OrderController::update` with
//! `Admin/OrderUpdate`. Upstream validates `status` (`in:0,1,2,3`) and `commission_status`
//! (`in:0,1,3`) but only ever writes `commission_status` (`$request->only(['commission_status'])`),
//! so a valid `status` is accepted and ignored. Neither field is `required`: an absent
//! `commission_status` is a successful no-op, while an explicitly `null`/empty value fails the
//! `in` rule. Laravel runs the global `TrimStrings` + `ConvertEmptyStringsToNull` middleware
//! first and `in` compares `(string) $value` against the parameter list, so `true` and `1.0`
//! are the string `"1"` (accepted) while `"01"`/`1.5`/`false`/`null` are not.
use super::admin_notice_tests::{second_admin, session};
use super::admin_plugin_tests::{
    http_form_request, http_request, start_server, start_server_for_tenant,
};
use super::commerce::{CreateOrder, create_order};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;

const UPDATE: &str = "order/update";

async fn order(pool: &PgPool, user: Uuid, plan: Uuid, key: &str) -> String {
    create_order(
        pool,
        CreateOrder {
            user_id: user,
            plan_id: plan,
            period: "monthly".into(),
            coupon_code: None,
            idempotency_key: key.into(),
        },
    )
    .await
    .unwrap()["trade_no"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Everything except the two columns this endpoint is allowed to touch.
async fn snapshot(pool: &PgPool, trade: &str) -> Value {
    db_query(
        "SELECT to_jsonb(o) - 'commission_status' - 'updated_at' AS snapshot
         FROM orders o WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1",
    )
    .bind(trade)
    .fetch_one(pool)
    .await
    .unwrap()
    .get::<Value, _>("snapshot")
}

async fn state(pool: &PgPool, trade: &str) -> (i16, String, bool) {
    db_query(
        "SELECT commission_status, status, (updated_at > created_at) AS touched
         FROM orders WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1",
    )
    .bind(trade)
    .fetch_one(pool)
    .await
    .map(|row| {
        (
            row.get::<i16, _>("commission_status"),
            row.get::<String, _>("status"),
            row.get::<bool, _>("touched"),
        )
    })
    .unwrap()
}

async fn commission_audits(pool: &PgPool) -> i64 {
    db_query(
        "SELECT count(*)::bigint AS n FROM audit_events
         WHERE tenant_id=sevenboard_tenant_or_null() AND action='order.commission.update'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
    .get("n")
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_order_update_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(&pool, admin, "update-http-owner", json!(["orders.manage"])).await;
            let viewer = session(
                &pool,
                second_admin(&pool, "update-http-viewer@example.invalid").await,
                "update-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let plan = seed_plan(&pool, "update-http-basic", 5_000, &[("monthly", 1200)]).await;
            let user = seed_user(&pool, 0).await;

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // 1. 订单不存在：上游先过 FormRequest 再 `Order::where('trade_no', …)` 查库，查不到即
            //    `fail([400202, '订单不存在'])` -> HTTP 400。缺键 / null / 空串 / 仅空白 / 超长
            //    都不是校验错误（`trade_no` 没有规则），一律 400 且不写。
            for absent in [json!(null), json!(""), json!("   "), json!("no-such-order")] {
                let (status, out) = http_request(
                    port,
                    &api(UPDATE),
                    &owner,
                    Some(json!({"trade_no": absent, "commission_status": 1})),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "trade_no={absent}: {out}");
                assert_eq!(out["status"], "fail", "trade_no={absent}: {out}");
                assert_eq!(out["message"], "订单不存在", "trade_no={absent}: {out}");
                assert_eq!(out["data"], Value::Null, "trade_no={absent}: {out}");
            }
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"commission_status": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "missing trade_no: {out}");
            assert_eq!(out["message"], "订单不存在", "missing trade_no: {out}");
            let long = "t".repeat(400);
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"trade_no": long, "commission_status": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "over-long trade_no: {out}");
            assert_eq!(out["message"], "订单不存在", "over-long trade_no: {out}");
            assert_eq!(commission_audits(&pool).await, 0, "lookups must not audit");

            // 2. 校验先于查库：非法 `commission_status` / `status` 一律 422 与上游文案，
            //    即使订单不存在也不改判成 400。
            let trade = order(&pool, user, plan, "update-http-ok").await;
            let before = snapshot(&pool, &trade).await;
            for bad in [
                json!(2),
                json!("2"),
                json!("abc"),
                json!("01"),
                json!(1.5),
                json!("1.5"),
                json!(false),
                json!(null),
                json!(""),
                json!("   "),
                json!([]),
            ] {
                let (status, out) = http_request(
                    port,
                    &api(UPDATE),
                    &owner,
                    Some(json!({"trade_no": trade, "commission_status": bad})),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "commission_status={bad}: {out}"
                );
                assert_eq!(
                    out["message"], "佣金状态格式不正确",
                    "commission_status={bad}: {out}"
                );
                assert_eq!(out["data"], Value::Null, "commission_status={bad}: {out}");
            }
            for bad in [json!(4), json!("4"), json!("abc"), json!("01"), json!(1.5), json!(false)] {
                let (status, out) = http_request(
                    port,
                    &api(UPDATE),
                    &owner,
                    Some(json!({"trade_no": trade, "status": bad, "commission_status": 1})),
                )
                .await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "status={bad}: {out}");
                assert_eq!(out["message"], "销售状态格式不正确", "status={bad}: {out}");
            }
            // 两个字段同时非法时上游按规则顺序先报 `status`。
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"trade_no": trade, "status": 9, "commission_status": 9})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "销售状态格式不正确", "{out}");
            // 非法 + 订单不存在仍是 422（校验先于查库）。
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"trade_no": "no-such-order", "commission_status": 9})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["message"], "佣金状态格式不正确", "{out}");
            assert_eq!(state(&pool, &trade).await.0, 0, "refusals must not write");
            assert_eq!(snapshot(&pool, &trade).await, before, "refusals must not write");
            assert_eq!(commission_audits(&pool).await, 0, "refusals must not audit");

            // 3. 缺省 `commission_status`：上游 `only()` 得到空数组，`update([])` 仍返回
            //    success(true) —— 200 且一行不动。`status` 只被校验、从不写入。
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"trade_no": trade, "status": 3})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "no commission_status: {out}");
            assert_eq!(out["data"], json!(true), "no commission_status: {out}");
            assert_eq!(state(&pool, &trade).await.1, "pending", "status is never applied");
            assert_eq!(snapshot(&pool, &trade).await, before, "no-op must not write");
            assert_eq!(commission_audits(&pool).await, 0, "no-op must not audit");

            // 4. 成功：200/success/操作成功/error=null/data=true，只有 commission_status 与
            //    updated_at 变化，金额与权益快照逐列不变，留 1 条审计。
            std::thread::sleep(std::time::Duration::from_millis(5));
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"trade_no": trade, "commission_status": 1, "status": 3})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success", "{out}");
            assert_eq!(out["message"], "操作成功", "{out}");
            assert_eq!(out["error"], Value::Null, "{out}");
            assert_eq!(out["data"], json!(true), "{out}");
            let (commission, order_status, touched) = state(&pool, &trade).await;
            assert_eq!(commission, 1, "commission_status applied");
            assert_eq!(order_status, "pending", "upstream never writes status");
            assert!(touched, "updated_at trigger must fire");
            assert_eq!(
                snapshot(&pool, &trade).await,
                before,
                "amounts and entitlement snapshot must stay identical"
            );
            assert_eq!(commission_audits(&pool).await, 1, "one audit row");
            let audit = db_query(
                "SELECT actor_admin_id, resource_type, resource_id, outcome, details
                 FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null()
                   AND action='order.commission.update'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(audit.get::<Option<i64>, _>("actor_admin_id"), Some(admin));
            assert_eq!(audit.get::<String, _>("resource_type"), "order");
            assert_eq!(audit.get::<String, _>("resource_id"), trade);
            assert_eq!(audit.get::<String, _>("outcome"), "success");
            let details = audit.get::<Value, _>("details");
            assert_eq!(details["from"], json!(0), "{details}");
            assert_eq!(details["to"], json!(1), "{details}");
            assert_eq!(details["fields"], json!(["commission_status"]), "{details}");

            // 5. 同值重放：上游 `update()` 无脏字段即返回 true，200 且不再审计。
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"trade_no": trade, "commission_status": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "same value: {out}");
            assert_eq!(out["data"], json!(true), "same value: {out}");
            assert_eq!(commission_audits(&pool).await, 1, "no second audit");

            // 6. Laravel `in` 按 `(string)` 比较：`true`/`1.0` 就是 "1"，`" 1 "` 被 TrimStrings
            //    修剪后也是 "1"，三者都必须被接受；`"3.0"` 是字符串 "3.0" 仍被拒绝。
            for accepted in [json!(true), json!(1.0), json!(" 1 "), json!(1)] {
                let target = order(&pool, seed_user(&pool, 0).await, plan, "update-http-cast").await;
                let (status, out) = http_request(
                    port,
                    &api(UPDATE),
                    &owner,
                    Some(json!({"trade_no": target, "commission_status": accepted})),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "commission_status={accepted}: {out}");
                assert_eq!(out["data"], json!(true), "commission_status={accepted}: {out}");
                assert_eq!(
                    state(&pool, &target).await.0,
                    1,
                    "commission_status={accepted} must land as 1"
                );
            }
            let cast_trade = order(&pool, seed_user(&pool, 0).await, plan, "update-http-cast3").await;
            for (value, expected) in [(json!(3.0), 3_i16), (json!("3"), 3)] {
                let (status, out) = http_request(
                    port,
                    &api(UPDATE),
                    &owner,
                    Some(json!({"trade_no": cast_trade, "commission_status": value})),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "commission_status={value}: {out}");
                assert_eq!(state(&pool, &cast_trade).await.0, expected);
            }
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"trade_no": cast_trade, "commission_status": "3.0"})),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "string 3.0: {out}");
            assert_eq!(out["message"], "佣金状态格式不正确", "string 3.0: {out}");
            // `status` 同样按 `(string)` 比较：`3.0` 与 `true` 是 "3"/"1"，都通过校验。
            for accepted in [json!(3.0), json!(true), json!("3")] {
                let target = order(&pool, seed_user(&pool, 0).await, plan, "update-http-statuscast").await;
                let (status, out) = http_request(
                    port,
                    &api(UPDATE),
                    &owner,
                    Some(json!({"trade_no": target, "status": accepted, "commission_status": 1})),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "status={accepted}: {out}");
                assert_eq!(state(&pool, &target).await.1, "pending", "status is ignored");
            }

            // 7. 真实主题的表单编码同样走通；空白值经 TrimStrings+ConvertEmptyStringsToNull
            //    变成 null 后被 `in` 拒绝。
            let form_trade = order(&pool, seed_user(&pool, 0).await, plan, "update-http-form").await;
            let (status, out) = http_form_request(
                port,
                &api(UPDATE),
                &owner,
                format!("trade_no={form_trade}&commission_status=1"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "form: {out}");
            assert_eq!(out["data"], json!(true), "form: {out}");
            assert_eq!(state(&pool, &form_trade).await.0, 1);
            let (status, out) =
                http_form_request(port, &api(UPDATE), &owner, format!("trade_no={form_trade}&commission_status=+")).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "form blank: {out}");
            assert_eq!(out["message"], "佣金状态格式不正确", "form blank: {out}");

            // 8. 权限硬门：`orders.manage` 之外与无会话都是 403「无权访问」，data=null，不写。
            let guarded = order(&pool, seed_user(&pool, 0).await, plan, "update-http-guard").await;
            let audits_before = commission_audits(&pool).await;
            for headers in [viewer.clone(), HeaderMap::new()] {
                let (status, out) = http_request(
                    port,
                    &api(UPDATE),
                    &headers,
                    Some(json!({"trade_no": guarded, "commission_status": 1})),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["message"], "无权访问", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(state(&pool, &guarded).await.0, 0, "403 must not write");
            assert_eq!(commission_audits(&pool).await, audits_before, "403 must not audit");

            // 9. 有意差异（安全）：已发放(2) 与退款作废(3+refunded) 不可回退，返回 409；
            //    上游无此守卫会直接写回。
            db_query(
                "UPDATE orders SET commission_status=2
                 WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1",
            )
            .bind(&guarded)
            .execute(&pool)
            .await
            .unwrap();
            let paid_out = snapshot(&pool, &guarded).await;
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"trade_no": guarded, "commission_status": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "paid out: {out}");
            assert_eq!(state(&pool, &guarded).await.0, 2, "paid out must stay");
            assert_eq!(snapshot(&pool, &guarded).await, paid_out);
            db_query(
                "UPDATE orders SET status='refunded', commission_status=3
                 WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1",
            )
            .bind(&guarded)
            .execute(&pool)
            .await
            .unwrap();
            let voided = snapshot(&pool, &guarded).await;
            let (status, out) = http_request(
                port,
                &api(UPDATE),
                &owner,
                Some(json!({"trade_no": guarded, "commission_status": 0})),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "refund void: {out}");
            assert_eq!(state(&pool, &guarded).await.0, 3, "void must stay");
            assert_eq!(snapshot(&pool, &guarded).await, voided);

            // 10. 租户隔离：B 的管理员改不到 A 的订单，自己的可以。
            let other_admin = session(
                &other,
                second_admin(&other, "update-http-other@example.invalid").await,
                "update-http-other",
                json!(["orders.manage"]),
            )
            .await;
            let (other_port, other_server) =
                start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let (status, out) = http_request(
                other_port,
                &api(UPDATE),
                &other_admin,
                Some(json!({"trade_no": trade, "commission_status": 0})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross tenant: {out}");
            assert_eq!(out["message"], "订单不存在", "cross tenant: {out}");
            assert_eq!(state(&pool, &trade).await.0, 1, "tenant A is untouched");
            let other_plan = seed_plan(&other, "update-http-other-plan", 3_000, &[("monthly", 800)]).await;
            let other_user = seed_user(&other, 0).await;
            let other_trade = order(&other, other_user, other_plan, "update-http-other").await;
            let (status, out) = http_request(
                other_port,
                &api(UPDATE),
                &other_admin,
                Some(json!({"trade_no": other_trade, "commission_status": 3})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "own tenant: {out}");
            assert_eq!(state(&other, &other_trade).await.0, 3);

            drop(other_server);
            drop(server);
            let dropped_schema = schema.clone();
            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let remaining: bool = db_query("SELECT to_regnamespace($1) IS NOT NULL AS present")
                .bind(&dropped_schema)
                .fetch_one(&cleanup)
                .await
                .unwrap()
                .get("present");
            assert!(!remaining, "disposable schema must be gone");
            let leftover: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get("n");
            assert_eq!(leftover, 0, "no sevenboard_test_% schema may remain");
            cleanup.close().await;
        })
        .await;
}
