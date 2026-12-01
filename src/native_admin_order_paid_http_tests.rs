//! `POST /api/v2/{secure_path}/order/paid` over real loopback HTTP.
//!
//! Contract target is the fixed upstream `V2/Admin/OrderController::paid`. Unlike `assign`
//! and `update` it takes **no FormRequest**, so the request is never validated: a missing,
//! empty, whitespace-only or over-long `trade_no` is simply a lookup miss and upstream answers
//! `fail([400202, '订单不存在'])` -> HTTP 400. The handler also rejects any order whose status
//! is not `STATUS_PENDING` with `fail([400, '只能对待支付的订单进行操作'])` -> HTTP 400, so a
//! second call on an already settled order is an error, not an idempotent success. Settlement
//! itself is `OrderService::paid('manual_operation')` + the synchronous `OrderHandleJob`, i.e.
//! `status -> paid`, `paid_at`, the entitlement, the commission and one audit row.
use super::admin_notice_tests::{second_admin, session};
use super::admin_plugin_tests::{
    http_form_request, http_request, start_server, start_server_for_tenant,
};
use super::commerce::{CreateOrder, act_order, create_order};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;

const PAID: &str = "order/paid";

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

async fn order_state(pool: &PgPool, trade: &str) -> Value {
    db_query(
        "SELECT status, payment_method, callback_no, (paid_at IS NOT NULL) AS has_paid_at,
                (settled_at IS NOT NULL) AS has_settled_at, amount_minor,
                invite_user_id, commission_balance_minor,
                (reservation_released_at IS NOT NULL) AS reservation_released
         FROM orders WHERE trade_no=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(trade)
    .fetch_one(pool)
    .await
    .map(|row| {
        json!({
            "status": row.get::<String, _>("status"),
            "payment_method": row.get::<Option<String>, _>("payment_method"),
            "callback_no": row.get::<Option<String>, _>("callback_no"),
            "paid_at": row.get::<bool, _>("has_paid_at"),
            "settled_at": row.get::<bool, _>("has_settled_at"),
            "amount": row.get::<i64, _>("amount_minor"),
            "invite_user_id": row.get::<Option<Uuid>, _>("invite_user_id"),
            "commission_balance": row.get::<i64, _>("commission_balance_minor"),
            "reservation_released": row.get::<bool, _>("reservation_released"),
        })
    })
    .unwrap()
}

async fn paid_audits(pool: &PgPool) -> i64 {
    db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE action='order.paid'")
        .fetch_one(pool)
        .await
        .unwrap()
        .get("n")
}

async fn subscriptions(pool: &PgPool, user: Uuid) -> i64 {
    db_query("SELECT count(*)::bigint AS n FROM subscriptions WHERE user_id=$1")
        .bind(user)
        .fetch_one(pool)
        .await
        .unwrap()
        .get("n")
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_order_paid_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(&pool, admin, "paid-http-owner", json!(["orders.manage"])).await;
            let viewer = session(
                &pool,
                second_admin(&pool, "paid-http-viewer@example.invalid").await,
                "paid-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let plan = seed_plan(&pool, "paid-http-basic", 5_000, &[("monthly", 1200)]).await;
            // 25% referral commission proves the settlement path, not just the status column.
            let inviter = seed_user(&pool, 0).await;
            db_query("UPDATE users SET commission_rate=25 WHERE id=$1")
                .bind(inviter)
                .execute(&pool)
                .await
                .unwrap();
            let buyer = seed_user(&pool, 0).await;
            db_query("UPDATE users SET invite_user_id=$2 WHERE id=$1")
                .bind(buyer)
                .bind(inviter)
                .execute(&pool)
                .await
                .unwrap();

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // 1. 上游 `paid` 没有 FormRequest：缺省 / null / 空串 / 仅空白 / 超长都不是校验错误，
            //    而是查不到订单，返回 400202「订单不存在」(HTTP 400)。
            for absent in [json!(null), json!(""), json!("   ")] {
                let (status, out) =
                    http_request(port, &api(PAID), &owner, Some(json!({"trade_no": absent}))).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "trade_no={absent}: {out}");
                assert_eq!(out["message"], "订单不存在", "trade_no={absent}: {out}");
                assert_eq!(out["data"], Value::Null, "trade_no={absent}: {out}");
            }
            let (status, out) = http_request(port, &api(PAID), &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "missing key: {out}");
            assert_eq!(out["message"], "订单不存在", "missing key: {out}");
            let long = "t".repeat(400);
            let (status, out) =
                http_request(port, &api(PAID), &owner, Some(json!({"trade_no": long}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "over-long trade_no: {out}");
            assert_eq!(out["message"], "订单不存在", "over-long trade_no: {out}");
            let (status, out) = http_request(
                port,
                &api(PAID),
                &owner,
                Some(json!({"trade_no": "no-such-order"})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "unknown: {out}");
            assert_eq!(out["message"], "订单不存在", "unknown: {out}");
            assert_eq!(paid_audits(&pool).await, 0, "refused lookups must not audit");

            // 2. 成功：待支付订单 -> 200/data=true，订单、权益、佣金与审计一次落库。
            let trade = order(&pool, buyer, plan, "paid-http-ok").await;
            let (status, out) =
                http_request(port, &api(PAID), &owner, Some(json!({"trade_no": trade}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success", "{out}");
            assert_eq!(out["message"], "操作成功", "{out}");
            assert_eq!(out["error"], Value::Null, "{out}");
            assert_eq!(out["data"], json!(true), "{out}");
            let state = order_state(&pool, &trade).await;
            assert_eq!(state["status"], "paid", "{state}");
            assert_eq!(state["payment_method"], "manual", "{state}");
            assert_eq!(state["paid_at"], json!(true), "paid_at is set: {state}");
            assert_eq!(state["settled_at"], json!(true), "settled_at is set: {state}");
            // 有意差异：上游把 callback_no 写成 'manual_operation'；本项目 `callback_no` 只承载
            // 网关回调号（`orders_callback_idx` 唯一索引），人工结算用 payment_method+审计表达。
            assert_eq!(state["callback_no"], Value::Null, "{state}");
            assert_eq!(state["amount"], 1200, "{state}");
            // 佣金按邀请人 25% 计提，绑定到该订单。
            assert_eq!(state["invite_user_id"], json!(inviter), "{state}");
            assert_eq!(state["commission_balance"], 300, "{state}");
            let user = db_query(
                "SELECT current_plan_id, traffic_limit_bytes FROM users WHERE id=$1",
            )
            .bind(buyer)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(user.get::<Option<Uuid>, _>("current_plan_id"), Some(plan));
            assert_eq!(user.get::<i64, _>("traffic_limit_bytes"), 5_000);
            assert_eq!(subscriptions(&pool, buyer).await, 1, "one entitlement");
            let sub = db_query(
                "SELECT plan_id, status, traffic_limit_bytes FROM subscriptions WHERE user_id=$1",
            )
            .bind(buyer)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(sub.get::<Uuid, _>("plan_id"), plan);
            assert_eq!(sub.get::<String, _>("status"), "active");
            assert_eq!(sub.get::<i64, _>("traffic_limit_bytes"), 5_000);
            assert_eq!(paid_audits(&pool).await, 1, "one order.paid audit row");
            let audit = db_query(
                "SELECT actor_admin_id, resource_type, resource_id, details
                 FROM audit_events WHERE action='order.paid'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(audit.get::<Option<i64>, _>("actor_admin_id"), Some(admin));
            assert_eq!(audit.get::<String, _>("resource_type"), "order");
            assert_eq!(audit.get::<Value, _>("details")["payment_method"], "manual");

            // 3. 已支付订单：上游 `status !== STATUS_PENDING` -> 400「只能对待支付的订单进行操作」，
            //    不改行、不重复发权益、不再审计。
            let (status, out) =
                http_request(port, &api(PAID), &owner, Some(json!({"trade_no": trade}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "replay: {out}");
            assert_eq!(
                out["message"], "只能对待支付的订单进行操作",
                "replay: {out}"
            );
            assert_eq!(out["data"], Value::Null, "replay: {out}");
            assert_eq!(order_state(&pool, &trade).await["status"], "paid");
            assert_eq!(subscriptions(&pool, buyer).await, 1, "no second entitlement");
            assert_eq!(paid_audits(&pool).await, 1, "no second audit");

            // 4. 已取消订单：同一上游文案，且余额/优惠券不重复释放。
            let cancelled = order(&pool, seed_user(&pool, 0).await, plan, "paid-http-cancelled").await;
            act_order(&pool, &cancelled, None, "cancel", Some(admin), None, None, None)
                .await
                .unwrap();
            let released = order_state(&pool, &cancelled).await;
            assert_eq!(released["status"], "cancelled", "{released}");
            let (status, out) =
                http_request(port, &api(PAID), &owner, Some(json!({"trade_no": cancelled}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cancelled: {out}");
            assert_eq!(
                out["message"], "只能对待支付的订单进行操作",
                "cancelled: {out}"
            );
            assert_eq!(
                order_state(&pool, &cancelled).await, released,
                "a refused cancel must not touch the row"
            );
            assert_eq!(paid_audits(&pool).await, 1);

            // 5. 已退款订单：同一上游文案，且不重新开通权益。
            let refunded = order(&pool, seed_user(&pool, 0).await, plan, "paid-http-refunded").await;
            act_order(&pool, &refunded, None, "paid", Some(admin), None, None, None)
                .await
                .unwrap();
            act_order(
                &pool,
                &refunded,
                None,
                "refund",
                Some(admin),
                None,
                Some(1200),
                Some("paid-http-refund"),
            )
            .await
            .unwrap();
            let after_refund = order_state(&pool, &refunded).await;
            assert_eq!(after_refund["status"], "refunded", "{after_refund}");
            let (status, out) =
                http_request(port, &api(PAID), &owner, Some(json!({"trade_no": refunded}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "refunded: {out}");
            assert_eq!(
                out["message"], "只能对待支付的订单进行操作",
                "refunded: {out}"
            );
            assert_eq!(order_state(&pool, &refunded).await, after_refund);

            // 6. 真实主题的表单编码同样走通（上游主题用 form-data）。
            let form_trade = order(&pool, seed_user(&pool, 0).await, plan, "paid-http-form").await;
            let (status, out) = http_form_request(
                port,
                &api(PAID),
                &owner,
                format!("trade_no={form_trade}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "form paid: {out}");
            assert_eq!(out["data"], json!(true), "form paid: {out}");
            assert_eq!(order_state(&pool, &form_trade).await["status"], "paid");
            let (status, out) =
                http_form_request(port, &api(PAID), &owner, "trade_no=+".to_owned()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "form blank: {out}");
            assert_eq!(out["message"], "订单不存在", "form blank: {out}");

            // 7. 权限硬门：`orders.manage` 之外与无会话都是 403「无权访问」，data=null，不写。
            let audits_before = paid_audits(&pool).await;
            let viewer_trade = order(&pool, seed_user(&pool, 0).await, plan, "paid-http-viewer").await;
            for headers in [viewer.clone(), HeaderMap::new()] {
                let (status, out) = http_request(
                    port,
                    &api(PAID),
                    &headers,
                    Some(json!({"trade_no": viewer_trade})),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["message"], "无权访问", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(order_state(&pool, &viewer_trade).await["status"], "pending");
            assert_eq!(paid_audits(&pool).await, audits_before);

            // 8. 租户隔离：B 的管理员看不到 A 的订单，B 自己的订单可正常结算。
            let other_admin = session(
                &other,
                second_admin(&other, "paid-http-other@example.invalid").await,
                "paid-http-other",
                json!(["orders.manage"]),
            )
            .await;
            let (other_port, other_server) =
                start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let (status, out) =
                http_request(other_port, &api(PAID), &other_admin, Some(json!({"trade_no": viewer_trade}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross tenant: {out}");
            assert_eq!(out["message"], "订单不存在", "cross tenant: {out}");
            assert_eq!(order_state(&pool, &viewer_trade).await["status"], "pending");
            let other_plan = seed_plan(&other, "paid-http-other-plan", 3_000, &[("monthly", 800)]).await;
            let other_user = seed_user(&other, 0).await;
            let other_trade = order(&other, other_user, other_plan, "paid-http-other").await;
            let (status, out) =
                http_request(other_port, &api(PAID), &other_admin, Some(json!({"trade_no": other_trade}))).await;
            assert_eq!(status, StatusCode::OK, "own tenant: {out}");
            assert_eq!(out["data"], json!(true), "own tenant: {out}");
            assert_eq!(order_state(&other, &other_trade).await["status"], "paid");
            assert_eq!(subscriptions(&other, other_user).await, 1);
            assert_eq!(
                order_state(&pool, &viewer_trade).await["status"],
                "pending",
                "tenant A is untouched"
            );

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
