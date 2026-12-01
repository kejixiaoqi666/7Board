//! `POST /api/v2/{secure_path}/order/assign` over real loopback HTTP.
//!
//! Contract target is the fixed upstream `V2/Admin/OrderController::assign` with
//! `Admin/OrderAssign`. Laravel runs the global `TrimStrings` +
//! `ConvertEmptyStringsToNull` middleware before `required` validation, so a
//! whitespace-only `plan_id` / `email` / `total_amount` / `period` is *missing*
//! (422 with the upstream message), not a lookup miss (400). The success body is the
//! new `trade_no`, and `period` is limited to the eight legacy period names.
use super::admin_notice_tests::{second_admin, session};
use super::admin_plugin_tests::{
    http_form_request, http_request, start_server, start_server_for_tenant,
};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;

async fn compat_plan(pool: &PgPool, id: Uuid) -> i64 {
    db_query("SELECT compat_plan_id FROM plans WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        .get(0)
}

async fn order_count(pool: &PgPool) -> i64 {
    db_query("SELECT count(*)::bigint AS n FROM orders")
        .fetch_one(pool)
        .await
        .unwrap()
        .get("n")
}

async fn assign_audits(pool: &PgPool) -> i64 {
    db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE action='order.assign'")
        .fetch_one(pool)
        .await
        .unwrap()
        .get("n")
}

async fn order_row(pool: &PgPool, trade_no: &str) -> Option<Value> {
    db_query(
        "SELECT user_id, plan_id, amount_minor, status, period, order_type,
                invite_user_id, commission_balance_minor
         FROM orders WHERE trade_no=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(trade_no)
    .fetch_optional(pool)
    .await
    .unwrap()
    .map(|row| {
        json!({
            "user_id": row.get::<Uuid, _>("user_id"),
            "plan_id": row.get::<Option<Uuid>, _>("plan_id"),
            "amount": row.get::<i64, _>("amount_minor"),
            "status": row.get::<String, _>("status"),
            "period": row.get::<String, _>("period"),
            "order_type": row.get::<i16, _>("order_type"),
            "invite_user_id": row.get::<Option<Uuid>, _>("invite_user_id"),
            "commission_balance": row.get::<i64, _>("commission_balance_minor"),
        })
    })
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_order_assign_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(&pool, admin, "assign-http-owner", json!(["orders.manage"])).await;
            let viewer = session(
                &pool,
                second_admin(&pool, "assign-http-viewer@example.invalid").await,
                "assign-http-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let basic = seed_plan(&pool, "assign-http-basic", 7_000, &[("monthly", 1200)]).await;
            let basic_id = compat_plan(&pool, basic).await;
            let ok_user = seed_user(&pool, 0).await;
            let ok_email = format!("{ok_user}@example.invalid");

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // 1. 上游 `required` 在全局 TrimStrings/ConvertEmptyStringsToNull 之后执行：
            //    缺省、null、空串、仅空白、空数组都算“未提交”，返回上游文案。
            for (key, message) in [
                ("email", "邮箱不能为空"),
                ("plan_id", "订阅不能为空"),
                ("total_amount", "支付金额不能为空"),
                ("period", "订阅周期不能为空"),
            ] {
                for absent in [json!(null), json!(""), json!("   "), json!([])] {
                    let mut payload = json!({
                        "email": ok_email,
                        "plan_id": basic_id,
                        "total_amount": 100,
                        "period": "month_price"
                    });
                    payload[key] = absent.clone();
                    let (status, out) = http_request(port, &api("order/assign"), &owner, Some(payload.clone())).await;
                    assert_eq!(
                        status,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "{key}={absent}: {out}"
                    );
                    assert_eq!(out["message"], message, "{payload}: {out}");
                    assert_eq!(out["data"], Value::Null, "{payload}: {out}");
                }
                let mut payload = json!({
                    "email": ok_email,
                    "plan_id": basic_id,
                    "total_amount": 100,
                    "period": "month_price"
                });
                payload.as_object_mut().unwrap().remove(key);
                let (status, out) = http_request(port, &api("order/assign"), &owner, Some(payload.clone())).await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "missing {key}: {out}"
                );
                assert_eq!(out["message"], message, "{payload}: {out}");
            }
            assert_eq!(order_count(&pool).await, 0, "refused payloads must not create orders");
            assert_eq!(assign_audits(&pool).await, 0, "and must not audit");

            // 2. `period` 只接受上游 `in:` 的八个旧版周期名（区分大小写）。
            for period in ["monthly", "reset_traffic", "quarter", "MONTH_PRICE", "year"] {
                let (status, out) = http_request(
                    port,
                    &api("order/assign"),
                    &owner,
                    Some(json!({
                        "email": ok_email,
                        "plan_id": basic_id,
                        "total_amount": 100,
                        "period": period
                    })),
                )
                .await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{period}: {out}");
                assert_eq!(out["message"], "订阅周期格式有误", "{period}: {out}");
            }
            assert_eq!(order_count(&pool).await, 0);

            // 3. 上游先查用户再查订阅，两条失败分支都是 400202（HTTP 400）。
            let (status, out) = http_request(
                port,
                &api("order/assign"),
                &owner,
                Some(json!({
                    "email": "nobody@example.invalid",
                    "plan_id": basic_id,
                    "total_amount": 100,
                    "period": "month_price"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该用户不存在", "{out}");
            assert_eq!(out["data"], Value::Null, "{out}");
            let (status, out) = http_request(
                port,
                &api("order/assign"),
                &owner,
                Some(json!({
                    "email": "nobody@example.invalid",
                    "plan_id": 999_999,
                    "total_amount": 100,
                    "period": "month_price"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该用户不存在", "user is resolved first: {out}");
            let (status, out) = http_request(
                port,
                &api("order/assign"),
                &owner,
                Some(json!({
                    "email": ok_email,
                    "plan_id": 999_999,
                    "total_amount": 100,
                    "period": "month_price"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该订阅不存在", "{out}");
            // 上游先 `$user` 再 `$plan` 判断（`if (!$user)` 在前），所以用户不存在时
            // 无论 plan_id 是什么都报「该用户不存在」——即使 plan_id 无法解析。
            // （`plan_id` 缺省/空白仍由 FormRequest 的 `required` 先拦下，那是另一层。）
            for plan in [json!("abc"), json!(0), json!(-1), json!(1.5)] {
                let (status, out) = http_request(
                    port,
                    &api("order/assign"),
                    &owner,
                    Some(json!({
                        "email": "nobody@example.invalid",
                        "plan_id": plan,
                        "total_amount": 100,
                        "period": "month_price"
                    })),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::BAD_REQUEST,
                    "user is resolved before the plan (plan_id={plan}): {out}"
                );
                assert_eq!(
                    out["message"], "该用户不存在",
                    "plan_id={plan}: {out}"
                );
            }
            assert_eq!(order_count(&pool).await, 0, "lookup misses must not create orders");

            // 4. 成功：空白被修剪（含大写邮箱），data 是 trade_no，落库为待支付订单。
            let (status, out) = http_request(
                port,
                &api("order/assign"),
                &owner,
                Some(json!({
                    "email": format!("  {}  ", ok_email.to_uppercase()),
                    "plan_id": format!(" {basic_id} "),
                    "total_amount": " 555 ",
                    "period": " month_price "
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success", "{out}");
            assert_eq!(out["message"], "操作成功", "{out}");
            assert_eq!(out["error"], Value::Null, "{out}");
            let trade_no = out["data"].as_str().expect("data is the trade_no").to_owned();
            assert!(!trade_no.is_empty(), "{out}");
            let row = order_row(&pool, &trade_no).await.expect("order row");
            assert_eq!(row["user_id"], json!(ok_user), "assigned to the looked-up user");
            assert_eq!(row["plan_id"], json!(basic));
            assert_eq!(row["amount"], 555, "admin price is stored as given");
            assert_eq!(row["status"], "pending");
            assert_eq!(row["period"], "monthly", "legacy period stored canonically");
            assert_eq!(row["order_type"], 1, "new purchase");
            // 有意差异：上游在 assign 时就写 invite_user_id/commission_balance，
            // 本项目在结算时经 invite 服务写入；未结算的订单两者都为空。
            assert_eq!(row["invite_user_id"], Value::Null);
            assert_eq!(row["commission_balance"], 0);
            assert_eq!(assign_audits(&pool).await, 1, "one order.assign audit row");
            let actor: Option<i64> = db_query(
                "SELECT actor_admin_id FROM audit_events WHERE action='order.assign' LIMIT 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            assert_eq!(actor, Some(admin));

            // 5. 待支付订单拦截（上游 `isNotCompleteOrderByUserId`，文案一致）。
            let (status, out) = http_request(
                port,
                &api("order/assign"),
                &owner,
                Some(json!({
                    "email": ok_email,
                    "plan_id": basic_id,
                    "total_amount": 100,
                    "period": "month_price"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "该用户还有待支付的订单，无法分配", "{out}");
            assert_eq!(order_count(&pool).await, 1, "the guard writes nothing");
            assert_eq!(assign_audits(&pool).await, 1);

            // 6. `total_amount` 0 是合法值（上游 `required` 不拒绝 "0"/0）。
            let zero_user = seed_user(&pool, 0).await;
            let (status, out) = http_request(
                port,
                &api("order/assign"),
                &owner,
                Some(json!({
                    "email": format!("{zero_user}@example.invalid"),
                    "plan_id": basic_id,
                    "total_amount": 0,
                    "period": "month_price"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            let zero_trade = out["data"].as_str().unwrap().to_owned();
            assert_eq!(order_row(&pool, &zero_trade).await.unwrap()["amount"], 0);

            // 7. 真实主题按表单编码提交。
            let form_user = seed_user(&pool, 0).await;
            let form_email = format!("{form_user}@example.invalid");
            let (status, out) = http_form_request(
                port,
                &api("order/assign"),
                &owner,
                format!(
                    "email={form_email}&plan_id={basic_id}&total_amount=1200&period=year_price"
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "form assign: {out}");
            let form_trade = out["data"].as_str().unwrap().to_owned();
            let form_row = order_row(&pool, &form_trade).await.unwrap();
            assert_eq!(form_row["period"], "yearly", "{form_row}");
            assert_eq!(form_row["amount"], 1200, "{form_row}");
            let (status, out) = http_form_request(
                port,
                &api("order/assign"),
                &owner,
                format!("email=+&plan_id={basic_id}&total_amount=1200&period=month_price"),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "form whitespace email: {out}");
            assert_eq!(out["message"], "邮箱不能为空", "{out}");
            assert_eq!(order_count(&pool).await, 3);

            // 8. 权限硬门：orders.manage 之外与无会话都是 403，data=null，不写。
            for headers in [viewer.clone(), HeaderMap::new()] {
                let (status, out) = http_request(
                    port,
                    &api("order/assign"),
                    &headers,
                    Some(json!({
                        "email": ok_email,
                        "plan_id": basic_id,
                        "total_amount": 100,
                        "period": "month_price"
                    })),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["message"], "无权访问", "{out}");
                assert_eq!(out["data"], Value::Null, "{out}");
            }
            assert_eq!(order_count(&pool).await, 3, "a refused assign writes nothing");
            assert_eq!(assign_audits(&pool).await, 3);

            // 9. 租户隔离：B 看不到 A 的用户与订阅，只能给自有用例建单。
            let other_admin = session(
                &other,
                second_admin(&other, "assign-http-other@example.invalid").await,
                "assign-http-other",
                json!(["orders.manage"]),
            )
            .await;
            let (other_port, other_server) =
                start_server_for_tenant(&schema, &other_tenant.to_string()).await;
            let (status, out) = http_request(
                other_port,
                &api("order/assign"),
                &other_admin,
                Some(json!({
                    "email": ok_email,
                    "plan_id": basic_id,
                    "total_amount": 100,
                    "period": "month_price"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross-tenant user: {out}");
            assert_eq!(out["message"], "该用户不存在", "{out}");
            assert_eq!(order_count(&other).await, 0);
            let other_user = seed_user(&other, 0).await;
            let (status, out) = http_request(
                other_port,
                &api("order/assign"),
                &other_admin,
                Some(json!({
                    "email": format!("{other_user}@example.invalid"),
                    "plan_id": basic_id,
                    "total_amount": 100,
                    "period": "month_price"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross-tenant plan: {out}");
            assert_eq!(out["message"], "该订阅不存在", "{out}");
            let other_plan = seed_plan(&other, "assign-http-other-plan", 5_000, &[("monthly", 800)]).await;
            let other_plan_id = compat_plan(&other, other_plan).await;
            let (status, out) = http_request(
                other_port,
                &api("order/assign"),
                &other_admin,
                Some(json!({
                    "email": format!("{other_user}@example.invalid"),
                    "plan_id": other_plan_id,
                    "total_amount": 800,
                    "period": "month_price"
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "own tenant assign: {out}");
            let other_trade = out["data"].as_str().unwrap().to_owned();
            assert_eq!(
                order_row(&other, &other_trade).await.unwrap()["plan_id"],
                json!(other_plan)
            );
            assert_eq!(order_count(&other).await, 1);
            assert_eq!(order_count(&pool).await, 3, "tenant A is unaffected");
            assert_eq!(assign_audits(&pool).await, 3);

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

/// Run alone: the existing authentic-server helper temporarily owns process environment.
/// Fixture setup writes are explicit; the assertions below exercise the actual mounted routes.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; exact test filter and one test thread"]
async fn postgres_admin_order_c3_fetch_detail_assign_real_routes() {
    use futures_util::FutureExt;
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, other_tenant) = domain_env().await;
        let result = std::panic::AssertUnwindSafe(async {
            let owner = session(&pool, seed_admin(&pool).await, "c3-order-owner", json!(["orders.manage"])).await;
            let viewer = session(&pool, second_admin(&pool, "c3-order-viewer@example.invalid").await,
                "c3-order-viewer", json!(["plans.manage"])).await;
            let plan = seed_plan(&pool, "c3-orders", 7000,
                &[("monthly",9999),("quarterly",1),("onetime",0),("yearly",1_000_000_000_000)]).await;
            let plan_id = compat_plan(&pool, plan).await;
            let a = seed_user(&pool, 0).await;
            let b = seed_user(&pool, 0).await;
            let trade_b = super::admin_orders_tests::order(&pool,b,plan,"c3-b").await;
            let (port, server) = start_server(&schema).await;
            let api = |path: &str| format!("/api/v2/plugintest/order/{path}");
            // Create the 1-minor fixture through the authentic assign route, so its accounting
            // columns and frozen price snapshot agree, without violating order_price_immutable.
            let (status, assigned) = http_request(port, &api("assign"), &owner, Some(json!({
                "email":format!("{a}@example.invalid"), "plan_id":plan_id,
                "period":"month_price", "total_amount":1
            }))).await;
            assert_eq!(status, StatusCode::OK, "{assigned}");
            let trade_a = assigned["data"].as_str().unwrap().to_owned();
            let (status, updated) = http_request(port, &api("update"), &owner,
                Some(json!({"trade_no":trade_a, "commission_status":1}))).await;
            assert_eq!(status, StatusCode::OK, "{updated}");
            let before = c3_order_snapshot(&pool).await;
            // Multi-sort, both directions, count/pagination and stable tie-breaks.
            for (desc, first) in [(false,&trade_a),(true,&trade_b)] {
                let (status,out)=http_request(port,&api("fetch"),&owner,Some(json!({
                    "current":1,"pageSize":1,"sort":[{"id":"total_amount","desc":desc},
                    {"id":"created_at","desc":false}]}))).await;
                assert_eq!(status,StatusCode::OK,"{out}");
                assert_eq!(out["total"],2);
                assert_eq!(out["data"][0]["trade_no"],first.as_str());
            }
            let id_a = db_query("SELECT compat_order_id FROM orders WHERE trade_no=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(&trade_a).fetch_one(&pool).await.unwrap().get::<i64,_>(0);
            let user_a = db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(a).fetch_one(&pool).await.unwrap().get::<i64,_>(0);
            for filter in [json!([{"id":"type","value":[1,2]}]),
                json!([{"id":"period","value":["month_price","year_price"]}]),
                json!([{"id":"status","value":[0,3]}])] {
                let (status,out)=http_request(port,&api("fetch"),&owner,Some(json!({"filter":filter}))).await;
                assert_eq!(status,StatusCode::OK,"{out}");assert_eq!(out["total"],2);
            }
            for filter in [json!([{"id":"commission_status","value":[1,3]}]),
                json!([{"id":"user_id","value":user_a}]),
                json!([{"id":"order_id","value":id_a}]),
                json!([{"id":"trade_no","value":format!("eq:{trade_a}")}]),
                json!([{"id":"trade_no","value":format!("like:{}",&trade_a[3..12])}])] {
                let (status,out)=http_request(port,&api("fetch"),&owner,Some(json!({"filter":filter}))).await;
                assert_eq!(status,StatusCode::OK,"{out}");assert_eq!(out["total"],1);
                assert_eq!(out["data"][0]["trade_no"],trade_a);
            }
            for filter in [json!([{"id":"trade_no","value":format!("eq:{}",&trade_a[3..12])}]),
                json!([{"id":"status","value":[]}]),
                json!([{"id":"trade_no","value":trade_a},{"id":"trade_no","value":trade_b}]),
                json!([{"id":"email","value":"like:%"}])] {
                let (status,out)=http_request(port,&api("fetch"),&owner,Some(json!({"filter":filter}))).await;
                assert_eq!(status,StatusCode::OK,"{out}");assert_eq!(out["total"],0);
            }
            for invalid in [json!({"filter":null}),json!({"filter":[{"id":"unknown","value":"x"}]}),
                json!({"filter":[{"id":"status","value":[0,null]}]}),
                json!({"filter":[{"id":"trade_no","value":"evil:x"}]}),
                json!({"sort":[{"id":"unknown","desc":false}]}),
                json!({"sort":[{"id":"total_amount","desc":"false"}]}),
                json!({"sort":"created_at"}),json!({"pageSize":"oops"}),
                json!({"current":9223372036854775807i64,"pageSize":200}),
                json!({"is_commission":"oops"}),json!({"unknown_filter":3})] {
                let (status,_)=http_request(port,&api("fetch"),&owner,Some(invalid)).await;
                assert_eq!(status,StatusCode::UNPROCESSABLE_ENTITY);
            }
            let (status, detail) = http_request(port,&api("detail"),&owner,Some(json!({"id":id_a}))).await;
            assert_eq!(status,StatusCode::OK,"{detail}");
            let d=&detail["data"];
            assert_eq!(d["plan"]["prices"],json!({"monthly":"99.99","quarterly":"0.01",
                "half_yearly":null,"yearly":"10000000000.00","two_yearly":null,
                "three_yearly":null,"onetime":"0.00","reset_traffic":null}));
            assert_eq!(d["plan"]["month_price"],9999);assert_eq!(d["total_amount"],1);
            assert_eq!(d["period"],"month_price");assert_eq!(d["status"],0);
            for field in ["payment_id","payment","payment_method","handling_amount","surplus_order_ids"] {
                assert!(d[field].is_null());
            }
            // Listing's old plan resource and minor amounts remain unchanged.
            let (_,list)=http_request(port,&api("fetch"),&owner,Some(json!({"order_id":id_a}))).await;
            assert_eq!(list["data"][0]["plan"]["month_price"],9999);
            assert_eq!(list["data"][0]["total_amount"],1);
            assert_eq!(c3_order_snapshot(&pool).await,before,"read/invalid requests cannot mutate");
            for path in ["fetch","detail","assign"] {
                let payload=Some(json!({"id":id_a}));
                let (status,_)=http_request(port,&api(path),&viewer,payload.clone()).await;
                assert_eq!(status,StatusCode::FORBIDDEN);
                let (status,_)=http_request(port,&api(path),&HeaderMap::new(),payload).await;
                assert_eq!(status,StatusCode::FORBIDDEN);
            }
            c3_assign_raw_and_payment_detail(port,&pool,&owner,plan_id,&trade_a,&trade_b).await;
            // The same authenticated session cannot be reused in another tenant.
            drop(server);
            let (other_port,other_server)=start_server_for_tenant(&schema,&other_tenant.to_string()).await;
            for path in ["fetch","detail"] {
                let (status,_)=http_request(other_port,&api(path),&owner,Some(json!({"id":id_a}))).await;
                assert_eq!(status,StatusCode::FORBIDDEN);
            }
            drop(other_server);
        }).catch_unwind().await;
        drop_env(admin_pool,schema,vec![pool,other]).await;
        if let Err(panic)=result { std::panic::resume_unwind(panic); }
    }).await;
}

async fn c3_order_snapshot(pool: &PgPool) -> Value {
    let rows=db_query("SELECT jsonb_build_object('orders',(SELECT jsonb_agg(to_jsonb(o) ORDER BY o.id) FROM orders AS o WHERE o.tenant_id=sevenboard_tenant_or_null()), 'audit_count',(SELECT count(*) FROM audit_events AS e WHERE e.tenant_id=sevenboard_tenant_or_null()), 'users',(SELECT jsonb_agg(jsonb_build_array(u.id,u.current_plan_id,u.balance_minor,u.traffic_limit_bytes) ORDER BY u.id) FROM users AS u WHERE u.tenant_id=sevenboard_tenant_or_null()), 'subscriptions',(SELECT count(*) FROM subscriptions AS s WHERE s.tenant_id=sevenboard_tenant_or_null())) AS snapshot")
        .fetch_one(pool).await.unwrap();
    rows.get("snapshot")
}

async fn c3_assign_raw_and_payment_detail(
    port: u16,
    pool: &PgPool,
    owner: &HeaderMap,
    plan_id: i64,
    trade_a: &str,
    trade_b: &str,
) {
    use super::admin_plugin_tests::http_multipart;
    let api = |path: &str| format!("/api/v2/plugintest/order/{path}");
    let user = seed_user(pool, 0).await;
    let email = format!("{user}@example.invalid");
    let before = c3_order_snapshot(pool).await;
    // These are raw HTTP JSON numbers, not json!(f64) (which would already lose precision).
    for token in [
        "null",
        r#""""#,
        r#""   ""#,
        "-1",
        "-0",
        "true",
        "false",
        "[]",
        "{}",
        "0.01",
        "1.0",
        "1.00000000000000001",
        "999999999999.99999",
        "1e2",
        "1E2",
        "1000000000001",
        "9223372036854775807",
        "9223372036854775808",
        "18446744073709551616",
        "1e100",
    ] {
        let raw = format!(
            r#"{{"email":"{email}","plan_id":{plan_id},"period":"month_price","total_amount":{token}}}"#
        );
        let (status, _) = http_multipart(
            port,
            &api("assign"),
            owner,
            "application/json",
            raw.as_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "token {token}");
    }
    for key in ["total_amount", "period", "email", "plan_id"] {
        let mut value =
            json!({"email":email,"plan_id":plan_id,"period":"month_price","total_amount":1});
        value.as_object_mut().unwrap().remove(key);
        let (status, _) = http_request(port, &api("assign"), owner, Some(value)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    for period in ["monthly", "reset_traffic", "MONTH_PRICE", "unknown"] {
        let (status, _) = http_request(
            port,
            &api("assign"),
            owner,
            Some(json!({
            "email":email,"plan_id":plan_id,"period":period,"total_amount":1})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let dup = format!(
        r#"{{"email":"{email}","plan_id":{plan_id},"period":"month_price","total_amount":1,"total_amount":2}}"#
    );
    assert_eq!(
        http_multipart(
            port,
            &api("assign"),
            owner,
            "application/json",
            dup.as_bytes()
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        c3_order_snapshot(pool).await,
        before,
        "invalid assign cannot write orders, users, subscriptions or audit"
    );
    // All legacy periods and integer boundary values, with raw numeric and legacy form inputs.
    for (period, canonical, amount) in [
        ("month_price", "monthly", 9999i64),
        ("quarter_price", "quarterly", 1),
        ("half_year_price", "half_yearly", 0),
        ("year_price", "yearly", 1_000_000_000_000),
        ("two_year_price", "two_yearly", 12),
        ("three_year_price", "three_yearly", 13),
        ("onetime_price", "onetime", 14),
        ("reset_price", "reset_traffic", 15),
    ] {
        let user = seed_user(pool, 0).await;
        let email = format!("{user}@example.invalid");
        if period == "reset_price" {
            db_query("UPDATE users SET current_plan_id=(SELECT id FROM plans WHERE compat_plan_id=$2 AND tenant_id=sevenboard_tenant_or_null()) WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(user).bind(plan_id).execute(pool).await.unwrap();
        }
        let (status, out) = if period == "month_price" {
            http_form_request(
                port,
                &api("assign"),
                owner,
                format!("email={email}&plan_id={plan_id}&period={period}&total_amount={amount}"),
            )
            .await
        } else {
            let raw = format!(
                r#"{{"email":"{email}","plan_id":{plan_id},"period":"{period}","total_amount":{amount}}}"#
            );
            http_multipart(
                port,
                &api("assign"),
                owner,
                "application/json",
                raw.as_bytes(),
            )
            .await
        };
        assert_eq!(status, StatusCode::OK, "{period}: {out}");
        let trade = out["data"].as_str().unwrap();
        let stored = order_row(pool, trade).await.unwrap();
        assert_eq!(stored["amount"], amount);
        assert_eq!(stored["period"], canonical);
        assert_eq!(stored["status"], "pending");
        let (status, read) =
            http_request(port, &api("detail"), owner, Some(json!({"trade_no":trade}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(read["data"]["total_amount"], amount);
        assert_eq!(read["data"]["period"], period);
    }
    c3_payment_projection_fixture(port, pool, owner, trade_a, trade_b).await;
}

/// Projection fixtures, not external gateway integration: no credentials, no callbacks/network.
/// Business transition is still the authentic existing paid route; the attempt/audit facts below
/// deliberately model the atomic payment.settled transaction for read-contract assertions.
async fn c3_payment_projection_fixture(
    port: u16,
    pool: &PgPool,
    owner: &HeaderMap,
    trade_a: &str,
    trade_b: &str,
) {
    use sha2::{Digest, Sha256};
    let api = |path: &str| format!("/api/v2/plugintest/order/{path}");
    let payment = Uuid::new_v4();
    let payment_id=db_query("INSERT INTO payments(id,name,driver,handling_fee_fixed,enable) SELECT $1,'C3 fixture','Manual',99,true WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING compat_payment_id")
        .bind(payment).fetch_one(pool).await.unwrap().get::<i64,_>(0);
    let pending = Uuid::new_v4();
    db_query("INSERT INTO payment_attempts(id,order_id,payment_id,provider,provider_trade_no,amount_minor,status,request_payload) SELECT $1,o.id,$2,'Manual',$1::text,1,'pending',jsonb_build_object('order_amount_minor',1,'handling_minor',0) FROM orders AS o WHERE o.trade_no=$3 AND o.tenant_id=sevenboard_tenant_or_null()")
        .bind(pending).bind(payment).bind(trade_a).execute(pool).await.unwrap();
    let (_, pending_detail) = http_request(
        port,
        &api("detail"),
        owner,
        Some(json!({"trade_no":trade_a})),
    )
    .await;
    assert!(pending_detail["data"]["payment_id"].is_null());
    assert!(pending_detail["data"]["handling_amount"].is_null());
    for trade in [trade_a, trade_b] {
        let (status, _) =
            http_request(port, &api("paid"), owner, Some(json!({"trade_no":trade}))).await;
        assert_eq!(status, StatusCode::OK);
    }
    let order_id = db_query(
        "SELECT id FROM orders WHERE trade_no=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(trade_a)
    .fetch_one(pool)
    .await
    .unwrap()
    .get::<Uuid, _>(0);
    let attempt = Uuid::new_v4();
    db_query("INSERT INTO payment_attempts(id,order_id,payment_id,provider,provider_trade_no,amount_minor,status,request_payload,response_payload) SELECT $1,$2,$3,'Manual',$1::text,4,'succeeded',jsonb_build_object('order_amount_minor',1,'handling_minor',3),jsonb_build_object('callback_no','c3-receipt') WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(attempt).bind(order_id).bind(payment).execute(pool).await.unwrap();
    // A successful attempt alone is not proof that it paid the order.
    let (_, unattributed) = http_request(
        port,
        &api("detail"),
        owner,
        Some(json!({"trade_no":trade_a})),
    )
    .await;
    assert!(unattributed["data"]["payment_id"].is_null());
    db_query("INSERT INTO audit_events(action,resource_type,resource_id,outcome,details) SELECT 'payment.settled','order',$1::text,'success',jsonb_build_object('attempt_id',$2::text,'payment_id',$3::text,'callback_no','c3-receipt') WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(order_id.to_string()).bind(attempt.to_string()).bind(payment.to_string()).execute(pool).await.unwrap();
    db_query("UPDATE payment_attempts SET created_at=now()+interval '1 minute' WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(pending).execute(pool).await.unwrap();
    let before = c3_order_snapshot(pool).await;
    let (status, detail) = http_request(
        port,
        &api("detail"),
        owner,
        Some(json!({"trade_no":trade_a})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["data"]["payment_id"], payment_id);
    assert_eq!(detail["data"]["payment_method"], "Manual");
    assert_eq!(detail["data"]["payment"]["name"], "Manual");
    assert_eq!(
        detail["data"]["handling_amount"], 3,
        "snapshot fee, not current 99"
    );
    assert_eq!(
        detail["data"]["total_amount"], 1,
        "cash amount must not include fee"
    );
    assert!(detail.to_string().find("request_payload").is_none());
    assert!(detail.to_string().find("config").is_none());
    let (_, manual) = http_request(
        port,
        &api("detail"),
        owner,
        Some(json!({"trade_no":trade_b})),
    )
    .await;
    assert!(manual["data"]["payment_id"].is_null());
    assert!(manual["data"]["handling_amount"].is_null());
    assert_eq!(c3_order_snapshot(pool).await, before);
    // User detail keeps its existing serialization even for the same attributed payment.
    let user_id = db_query(
        "SELECT user_id FROM orders WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(order_id)
    .fetch_one(pool)
    .await
    .unwrap()
    .get::<Uuid, _>(0);
    let token = "c3-synthetic-user-session";
    db_query("INSERT INTO user_sessions(id,user_id,token_hash,expires_at) SELECT $1,$2,$3,now()+interval '1 hour' WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(Uuid::new_v4()).bind(user_id).bind(Sha256::digest(token.as_bytes()).to_vec()).execute(pool).await.unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let (status, user) = http_request(
        port,
        &format!("/api/v1/user/order/detail?trade_no={trade_a}"),
        &headers,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(user["data"]["plan"].get("prices").is_none());
    assert!(user["data"]["payment_id"].is_null());
    assert!(user["data"]["handling_amount"].is_null());
    assert_eq!(user["data"]["total_amount"], 1);
    // Bad fee snapshot must not be recalculated from today's rates.
    db_query("UPDATE payment_attempts SET request_payload=jsonb_build_object('order_amount_minor',1,'handling_minor',2) WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(attempt).execute(pool).await.unwrap();
    let (_, bad_fee) = http_request(
        port,
        &api("detail"),
        owner,
        Some(json!({"trade_no":trade_a})),
    )
    .await;
    assert_eq!(bad_fee["data"]["payment_id"], payment_id);
    assert!(bad_fee["data"]["handling_amount"].is_null());
    // Even a second succeeded attempt without a payment_id makes attribution ambiguous.
    db_query("INSERT INTO payment_attempts(id,order_id,provider,amount_minor,status) SELECT $1,$2,'Manual',1,'succeeded' WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(Uuid::new_v4()).bind(order_id).execute(pool).await.unwrap();
    let (_, ambiguous) = http_request(
        port,
        &api("detail"),
        owner,
        Some(json!({"trade_no":trade_a})),
    )
    .await;
    for key in ["payment_id", "payment", "payment_method", "handling_amount"] {
        assert!(ambiguous["data"][key].is_null());
    }
}
