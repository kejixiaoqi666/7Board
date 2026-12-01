//! Admin payment configuration API (`/api/v2/{admin}/payment/*`) against a disposable PostgreSQL.
//!
//! Proves: getPaymentMethods lists only native drivers; getPaymentForm returns the upstream
//! keyed form shape, prefills saved values for `id` and never echoes `secret_ref`; save/show/
//! sort/drop persist in `payments` and leave audit rows; plaintext secrets are refused; a payment
//! with attempts cannot be dropped; non-payment admins and other tenants are refused. `drop` also
//! has a real loopback HTTP contract test against the fixed upstream `PaymentController::drop`
//! semantics (see the section comment at the end of this file).
use super::admin_notice_tests::{audit_count, body, json_body, second_admin, session, state};
use super::admin_plugin_tests::{http_request, start_server, start_server_for_tenant};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::payments::*;
use super::*;
use axum::body::Bytes;

async fn rows(pool: &PgPool) -> Vec<(i64, String, bool, i32, Value)> {
    db_query(
        "SELECT compat_payment_id,name,enable,sort,config FROM payments ORDER BY compat_payment_id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
    .collect()
}

fn form_query(payment: &str, id: Option<i64>) -> Query<PaymentFormQuery> {
    let mut q = format!("payment={payment}");
    if let Some(id) = id {
        q.push_str(&format!("&id={id}"));
    }
    Query::try_from_uri(&format!("/x?{q}").parse().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_payment_forms_crud_audit_and_isolate() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "payment-owner", json!(["owner"])).await;
    let st = state(&pool);

    let (status, methods) =
        body(xboard_admin_payment_methods(State(st.clone()), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(methods["data"], json!(["Manual", "EPay", "Stripe"]));

    let (status, form) = body(
        xboard_admin_payment_form(State(st.clone()), owner.clone(), form_query("EPay", None)).await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(form["data"]["url"]["type"], "string");
    assert_eq!(form["data"]["secret_ref"]["type"], "password");
    assert_eq!(form["data"]["pid"]["value"], "");
    let (status, _) = body(
        xboard_admin_payment_form(State(st.clone()), owner.clone(), form_query("Paypal", None))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Save an EPay channel with a secret reference and a Manual one.
    let epay = json!({"name": "易支付", "payment": "EPay", "enable": true, "handling_fee_percent": "1.5",
        "config": {"url": "https://pay.example.invalid", "pid": "1001", "type": "alipay",
                   "secret_ref": "env:SEVENBOARD_PAY_EPAY_TEST"}});
    let (status, saved) =
        body(xboard_admin_payment_save(State(st.clone()), owner.clone(), json_body(epay)).await)
            .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, _) = body(
        xboard_admin_payment_save(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "线下转账", "payment": "Manual", "config": {"instructions": "请转账"}})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let saved_rows = rows(&pool).await;
    assert_eq!(saved_rows.len(), 2);
    let (epay_id, manual_id) = (saved_rows[0].0, saved_rows[1].0);
    assert_eq!(
        saved_rows[0].4["secret_ref"],
        "env:SEVENBOARD_PAY_EPAY_TEST"
    );
    assert_eq!(audit_count(&pool, "payment.save").await, 2);

    // Plaintext key / bad driver / bad reference are refused without writes.
    for bad in [
        json!({"name": "x", "payment": "EPay", "config": {"url": "https://p.example.invalid", "pid": "1", "key": "plaintext"}}),
        json!({"name": "x", "payment": "Paypal", "config": {}}),
        json!({"name": "x", "payment": "EPay", "config": {"url": "https://p.example.invalid", "pid": "1", "secret_ref": "env:PATH"}}),
    ] {
        let (status, _) =
            body(xboard_admin_payment_save(State(st.clone()), owner.clone(), json_body(bad)).await)
                .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(rows(&pool).await.len(), 2);
    assert_eq!(audit_count(&pool, "payment.save").await, 2);

    // Form for the saved channel prefills public values and hides the secret reference.
    let (_, form) = body(
        xboard_admin_payment_form(
            State(st.clone()),
            owner.clone(),
            form_query("EPay", Some(epay_id)),
        )
        .await,
    )
    .await;
    assert_eq!(form["data"]["pid"]["value"], "1001");
    assert_eq!(form["data"]["secret_ref"]["value"], "");
    assert_eq!(form["data"]["secret_ref"]["configured"], true);
    assert!(!form.to_string().contains("SEVENBOARD_PAY_EPAY_TEST"));
    let (_, fetched) =
        body(xboard_admin_payment_fetch(State(st.clone()), owner.clone()).await).await;
    assert!(!fetched.to_string().contains("SEVENBOARD_PAY_EPAY_TEST"));
    assert_eq!(fetched["data"][0]["config"]["secret_configured"], true);

    // Edit without secret keeps the stored reference.
    let edit = json!({"id": epay_id, "name": "易支付2", "payment": "EPay",
        "config": {"url": "https://pay.example.invalid", "pid": "1002", "secret_configured": true}});
    let (status, _) =
        body(xboard_admin_payment_save(State(st.clone()), owner.clone(), json_body(edit)).await)
            .await;
    assert_eq!(status, StatusCode::OK);
    let after = rows(&pool).await;
    assert_eq!(after[0].1, "易支付2");
    assert_eq!(after[0].4["pid"], "1002");
    assert_eq!(after[0].4["secret_ref"], "env:SEVENBOARD_PAY_EPAY_TEST");

    // Show toggles, sort reorders; both audited.
    let (status, _) = body(
        xboard_admin_payment_show(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"id": epay_id})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!rows(&pool).await[0].2);
    let (status, _) = body(
        xboard_admin_payment_sort(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"ids": [manual_id, epay_id]})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let after = rows(&pool).await;
    assert_eq!((after[0].3, after[1].3), (2, 1));
    assert_eq!(audit_count(&pool, "payment.show").await, 1);
    assert_eq!(audit_count(&pool, "payment.sort").await, 1);

    // Permission and tenant negatives.
    let viewer = session(
        &pool,
        second_admin(&pool, "pay-viewer@example.invalid").await,
        "payment-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (status, _) =
        body(xboard_admin_payment_fetch(State(st.clone()), viewer.clone()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_payment_drop(State(st.clone()), viewer, json_body(json!({"id": epay_id})))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = body(
        xboard_admin_payment_drop(
            State(state(&other)),
            owner.clone(),
            json_body(json!({"id": epay_id})),
        )
        .await,
    )
    .await;
    assert!(!status.is_success());
    assert_eq!(rows(&pool).await.len(), 2);
    assert!(rows(&other).await.is_empty());

    // Drop removes the row and audits.
    let (status, _) = body(
        xboard_admin_payment_drop(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"id": manual_id})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&pool).await.len(), 1);
    assert_eq!(audit_count(&pool, "payment.drop").await, 1);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}

// ---------------------------------------------------------------------------------------------
// `POST /api/v2/{secure_path}/payment/drop` over real loopback HTTP.
//
// Contract target is the fixed upstream `V2/Admin/PaymentController::drop`:
//
//     $payment = Payment::find($request->input('id'));
//     if (!$payment) return $this->fail([400202, '支付方式不存在']);
//     return $this->success($payment->delete());
//
// There is no FormRequest, so a missing / `null` / empty / non-numeric / unknown `id` is not a
// validation error: `find()` returns null and the response is HTTP 400 (the leading three digits
// of `400202`) with `status=fail`, `message='支付方式不存在'` and `data=null`. A successful delete
// returns HTTP 200 with `status=success`, `message='操作成功'` and `data=true`.
//
// Deliberate divergence (already documented in the `payments` module header): upstream `v2_order`
// keeps a nullable `payment_id` with no foreign key, so dropping a referenced gateway leaves
// dangling references; 7Board refuses the delete with the same 400/`fail`/`data=null` envelope and
// keeps the row, and it writes `payment.drop` into `audit_events` on success only (upstream's
// `log` middleware records every POST, including failures).
async fn payment_ids(pool: &PgPool) -> Vec<i64> {
    db_query("SELECT compat_payment_id FROM payments ORDER BY compat_payment_id")
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// Seeds an enabled EPay gateway plus a second, unreferenced Manual gateway.
async fn seed_payments(pool: &PgPool) -> (i64, i64) {
    let mut ids = Vec::new();
    for (name, driver) in [("易支付", "EPay"), ("线下转账", "Manual")] {
        let id: i64 = db_query(
            "INSERT INTO payments (tenant_id,name,driver,config,enable,sort) \
             SELECT sevenboard_tenant_or_null(),$1,$2,'{}'::jsonb,true,1 \
             WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING compat_payment_id",
        )
        .bind(name)
        .bind(driver)
        .fetch_one(pool)
        .await
        .unwrap()
        .get(0);
        ids.push(id);
    }
    (ids[0], ids[1])
}

/// An order plus a `payment_attempts` row pointing at `payment_id`, i.e. a real checkout reference.
async fn reference_payment(pool: &PgPool, payment_id: i64) {
    let user = seed_user(pool, 0).await;
    let plan = seed_plan(pool, "drop-http-basic", 1024, &[("monthly", 1200)]).await;
    let order = Uuid::new_v4();
    db_query(
        "INSERT INTO orders (id,tenant_id,user_id,plan_id,trade_no,amount_minor,status) \
         VALUES ($1,sevenboard_tenant_or_null(),$2,$3,$4,1200,'pending')",
    )
    .bind(order)
    .bind(user)
    .bind(plan)
    .bind(format!("drop-{order}"))
    .execute(pool)
    .await
    .unwrap();
    let native: Uuid = db_query(
        "SELECT id FROM payments WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(payment_id)
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0);
    db_query(
        "INSERT INTO payment_attempts (id,tenant_id,order_id,payment_id,provider,provider_trade_no,amount_minor,currency,status) \
         VALUES ($1,sevenboard_tenant_or_null(),$2,$3,'EPay',$4,1200,'CNY','pending')",
    )
    .bind(Uuid::new_v4())
    .bind(order)
    .bind(native)
    .bind(format!("attempt-{order}"))
    .execute(pool)
    .await
    .unwrap();
}

async fn drop_audits(pool: &PgPool) -> Vec<(String, String)> {
    db_query(
        "SELECT action, resource_id FROM audit_events \
         WHERE tenant_id=sevenboard_tenant_or_null() AND action='payment.drop' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_payment_drop_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let result = tokio::task::spawn_local(payment_drop_contract(
                schema.clone(),
                pool.clone(),
                other.clone(),
                tenant_b,
            ))
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(
                result.is_ok(),
                "payment drop contract task failed: {result:?}"
            );
        })
        .await;
}

async fn payment_drop_contract(schema: String, pool: PgPool, other: PgPool, tenant_b: Uuid) {
    let admin = seed_admin(&pool).await;
    let owner = session(
        &pool,
        admin,
        "payment-drop-owner",
        json!(["payments.manage"]),
    )
    .await;
    let viewer = session(
        &pool,
        second_admin(&pool, "payment-drop-viewer@example.invalid").await,
        "payment-drop-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (referenced, free) = seed_payments(&pool).await;
    reference_payment(&pool, referenced).await;

    let (port, server) = start_server(&schema).await;
    let api = |p: &str| format!("/api/v2/plugintest/{p}");

    // 1. 缺参/非法 id/未知 id：上游没有 FormRequest，`find()` 落空即 400「支付方式不存在」。
    for absent in [
        json!({}),
        json!({"id": null}),
        json!({"id": ""}),
        json!({"id": "   "}),
        json!({"id": "abc"}),
        json!({"id": 999_999}),
        json!({"id": 0}),
    ] {
        let (status, out) =
            http_request(port, &api("payment/drop"), &owner, Some(absent.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "id={absent}: {out}");
        assert_eq!(out["status"], "fail", "id={absent}: {out}");
        assert_eq!(out["message"], "支付方式不存在", "id={absent}: {out}");
        assert_eq!(out["data"], Value::Null, "id={absent}: {out}");
    }
    assert_eq!(payment_ids(&pool).await, vec![referenced, free]);
    assert!(drop_audits(&pool).await.is_empty());

    // 2. 被结账引用：本项目拒绝删除并保留行（上游无此分支，见文件头说明）。
    let (status, out) = http_request(
        port,
        &api("payment/drop"),
        &owner,
        Some(json!({"id": referenced})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "in use: {out}");
    assert_eq!(out["status"], "fail", "in use: {out}");
    assert_eq!(out["data"], Value::Null, "in use: {out}");
    assert_eq!(payment_ids(&pool).await, vec![referenced, free]);
    assert!(drop_audits(&pool).await.is_empty());

    // 3. 无权限：403 且 data=null，行不动。
    let (status, out) = http_request(
        port,
        &api("payment/drop"),
        &viewer,
        Some(json!({"id": free})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "permission: {out}");
    assert_eq!(out["status"], "fail", "permission: {out}");
    assert_eq!(out["data"], Value::Null, "permission: {out}");
    assert_eq!(payment_ids(&pool).await, vec![referenced, free]);

    // 4. 未引用：200/data=true，行消失、其它行保留、一条 payment.drop 审计。
    let (status, out) = http_request(
        port,
        &api("payment/drop"),
        &owner,
        Some(json!({"id": free})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "drop: {out}");
    assert_eq!(out["status"], "success", "drop: {out}");
    assert_eq!(out["message"], "操作成功", "drop: {out}");
    assert_eq!(out["data"], true, "drop: {out}");
    assert_eq!(payment_ids(&pool).await, vec![referenced]);
    assert_eq!(
        drop_audits(&pool).await,
        vec![("payment.drop".to_owned(), free.to_string())]
    );
    // 重复删除同一 id：上游 `find()` 落空，仍为 400「支付方式不存在」且不新增审计。
    let (status, out) = http_request(
        port,
        &api("payment/drop"),
        &owner,
        Some(json!({"id": free})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "repeat: {out}");
    assert_eq!(out["message"], "支付方式不存在", "repeat: {out}");
    assert_eq!(drop_audits(&pool).await.len(), 1);

    drop(server);

    // 5. 跨租户：另一租户用同一 id 删除只得到「支付方式不存在」，A 的行与 B 的行都不动。
    let (other_port, other_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
    let other_owner = session(
        &other,
        seed_admin(&other).await,
        "payment-drop-other",
        json!(["payments.manage"]),
    )
    .await;
    let (status, out) = http_request(
        other_port,
        &api("payment/drop"),
        &other_owner,
        Some(json!({"id": referenced})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "cross tenant: {out}");
    assert_eq!(out["message"], "支付方式不存在", "cross tenant: {out}");
    assert_eq!(payment_ids(&pool).await, vec![referenced]);
    assert!(payment_ids(&other).await.is_empty());
    drop(other_server);
}

// ---------------------------------------------------------------------------------------------
// fetch / getPaymentMethods / getPaymentForm / show / save over real loopback HTTP.
//
// Contract target: fixed upstream `V2/Admin/PaymentController`. Intentional divergences, all
// asserted below: `config` is redacted to `secret_configured` (no plaintext/`secret_ref`);
// `notify_url` uses `SEVENBOARD_PUBLIC_URL` (relative when unset) with the native payment UUID
// and `notify_domain` is not persisted (always null); `save` does not require `app_url`;
// `getPaymentMethods` lists native drivers; every write is audited.
async fn payment_http_env(
    name: &'static str,
) -> (PgPool, String, PgPool, PgPool, Uuid, HeaderMap, HeaderMap) {
    let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
    let owner = session(
        &pool,
        seed_admin(&pool).await,
        &format!("{name}-owner"),
        json!(["payments.manage"]),
    )
    .await;
    let viewer = session(
        &pool,
        second_admin(&pool, &format!("{name}-viewer@example.invalid")).await,
        &format!("{name}-viewer"),
        json!(["plans.manage"]),
    )
    .await;
    (admin_pool, schema, pool, other, tenant_b, owner, viewer)
}

async fn seed_payment_row(
    pool: &PgPool,
    name: &str,
    driver: &str,
    sort: i32,
    config: Value,
    fee: (i64, i32),
) -> (i64, String) {
    let row = db_query(
        "INSERT INTO payments (tenant_id,name,driver,config,enable,sort,handling_fee_fixed,handling_fee_percent_milli) \
         SELECT sevenboard_tenant_or_null(),$1,$2,$3,true,$4,$5,$6 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING compat_payment_id, id::text AS uuid",
    )
    .bind(name)
    .bind(driver)
    .bind(config)
    .bind(sort)
    .bind(fee.0)
    .bind(fee.1)
    .fetch_one(pool)
    .await
    .unwrap();
    (row.get(0), row.get(1))
}

async fn payment_audit_count(pool: &PgPool, action: &str) -> i64 {
    db_query(
        "SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND action=$1",
    )
    .bind(action)
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0)
}

/// Runs `body` on a LocalSet, always dropping the schema afterwards.
async fn with_payment_env<F, Fut>(name: &'static str, body: F)
where
    F: FnOnce(String, PgPool, PgPool, Uuid, HeaderMap, HeaderMap) -> Fut + 'static,
    Fut: std::future::Future<Output = ()> + 'static,
{
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b, owner, viewer) =
                payment_http_env(name).await;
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

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_payment_fetch_real_loopback_http_contract() {
    with_payment_env("pay-fetch", |schema, pool, other, tenant_b, owner, viewer| async move {
        let (b_id, b_uuid) = seed_payment_row(
            &pool, "线下转账", "Manual", 2, json!({"instructions": "请转账"}), (0, 0),
        )
        .await;
        let (a_id, a_uuid) = seed_payment_row(
            &pool,
            "易支付",
            "EPay",
            1,
            json!({"url": "https://pay.example.invalid", "pid": "1001", "secret_ref": "env:SEVENBOARD_PAY_FETCH_TEST"}),
            (50, 1500),
        )
        .await;
        let (port, server) = start_server(&schema).await;
        let path = "/api/v2/plugintest/payment/fetch";

        let (status, out) = http_request(port, path, &owner, None).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["status"], "success");
        let rows = out["data"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{out}");
        assert_eq!((rows[0]["id"].as_i64(), rows[1]["id"].as_i64()), (Some(a_id), Some(b_id)));
        assert_eq!(rows[0]["name"], "易支付");
        assert_eq!(rows[0]["payment"], "EPay");
        assert_eq!(rows[0]["enable"], true);
        assert_eq!(rows[0]["sort"], 1);
        assert_eq!(rows[0]["handling_fee_fixed"], 50);
        assert_eq!(rows[0]["handling_fee_percent"], 1.5);
        assert_eq!(rows[1]["sort"], 2);
        assert_eq!(rows[0]["uuid"], a_uuid);
        assert_eq!(rows[1]["uuid"], b_uuid);
        assert!(
            rows[0]["notify_url"]
                .as_str()
                .unwrap()
                .ends_with(&format!("/api/v1/guest/payment/notify/EPay/{a_uuid}")),
            "{out}"
        );
        assert!(rows[0]["notify_domain"].is_null());
        assert_eq!(rows[0]["config"]["pid"], "1001");
        assert_eq!(rows[0]["config"]["secret_configured"], true);
        assert_eq!(rows[1]["config"]["secret_configured"], false);
        assert!(!out.to_string().contains("SEVENBOARD_PAY_FETCH_TEST"), "secret ref leaked");

        // 排序跟随 sort：交换后顺序翻转。
        db_query("UPDATE payments SET sort=CASE compat_payment_id WHEN $1 THEN 9 ELSE 3 END WHERE tenant_id=sevenboard_tenant_or_null()")
            .bind(a_id).execute(&pool).await.unwrap();
        let (_, out) = http_request(port, path, &owner, None).await;
        assert_eq!(out["data"][0]["id"].as_i64(), Some(b_id));

        let (status, out) = http_request(port, path, &viewer, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
        assert_eq!(out["data"], Value::Null);
        let (status, out) = http_request(port, path, &HeaderMap::new(), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
        drop(server);

        let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
        let other_owner = session(&other, seed_admin(&other).await, "pay-fetch-other", json!(["payments.manage"])).await;
        let (status, out) = http_request(port_b, path, &other_owner, None).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["data"], json!([]), "tenant leak: {out}");
        drop(server_b);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_payment_methods_real_loopback_http_contract() {
    with_payment_env(
        "pay-methods",
        |schema, _pool, _other, _tb, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = "/api/v2/plugintest/payment/getPaymentMethods";
            let (status, out) = http_request(port, path, &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success");
            assert_eq!(out["data"], json!(["Manual", "EPay", "Stripe"]));
            let (status, out) = http_request(port, path, &viewer, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, _) = http_request(port, path, &HeaderMap::new(), None).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            drop(server);
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_payment_form_real_loopback_http_contract() {
    with_payment_env("pay-form", |schema, pool, _other, _tb, owner, viewer| async move {
        let (id, _) = seed_payment_row(
            &pool, "易支付", "EPay", 1,
            json!({"url": "https://pay.example.invalid", "pid": "1001", "secret_ref": "env:SEVENBOARD_PAY_FORM_TEST"}),
            (0, 0),
        )
        .await;
        let (port, server) = start_server(&schema).await;
        let path = "/api/v2/plugintest/payment/getPaymentForm";

        // 上游为 POST（input 同时读 query），7Board 额外接受 GET。
        let (status, out) = http_request(port, path, &owner, Some(json!({"payment": "EPay"}))).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        for key in ["url", "pid", "secret_ref", "type", "currency"] {
            assert!(out["data"][key]["label"].is_string(), "{key}: {out}");
        }
        assert_eq!(out["data"]["pid"]["value"], "");
        let (status, got) = http_request(port, &format!("{path}?payment=EPay"), &owner, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(got["data"], out["data"]);

        let (_, out) = http_request(port, path, &owner, Some(json!({"payment": "EPay", "id": id}))).await;
        assert_eq!(out["data"]["pid"]["value"], "1001");
        assert_eq!(out["data"]["secret_ref"]["value"], "");
        assert_eq!(out["data"]["secret_ref"]["configured"], true);
        assert!(!out.to_string().contains("SEVENBOARD_PAY_FORM_TEST"), "secret ref leaked");

        for bad in [json!({}), json!({"payment": "Paypal"}), json!({"payment": "EPay", "id": 999_999}), json!({"payment": "EPay", "id": "abc"})] {
            let (status, out) = http_request(port, path, &owner, Some(bad.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {out}");
            assert_eq!(out["message"], "支付方式不存在或未启用", "{bad}: {out}");
            assert_eq!(out["data"], Value::Null);
        }
        let (status, out) = http_request(port, path, &viewer, Some(json!({"payment": "EPay"}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
        assert_eq!(out["data"], Value::Null);
        drop(server);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_payment_show_real_loopback_http_contract() {
    with_payment_env(
        "pay-show",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            let (id, _) = seed_payment_row(&pool, "线下转账", "Manual", 1, json!({}), (0, 0)).await;
            let enabled = |pool: PgPool| async move {
                let r: Vec<bool> =
                    db_query("SELECT enable FROM payments ORDER BY compat_payment_id")
                        .fetch_all(&pool)
                        .await
                        .unwrap()
                        .iter()
                        .map(|r| r.get(0))
                        .collect();
                r
            };
            let (port, server) = start_server(&schema).await;
            let path = "/api/v2/plugintest/payment/show";

            for absent in [
                json!({}),
                json!({"id": null}),
                json!({"id": ""}),
                json!({"id": "abc"}),
                json!({"id": 999_999}),
            ] {
                let (status, out) = http_request(port, path, &owner, Some(absent.clone())).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{absent}: {out}");
                assert_eq!(out["message"], "支付方式不存在", "{absent}: {out}");
                assert_eq!(out["data"], Value::Null);
            }
            assert_eq!(enabled(pool.clone()).await, vec![true]);
            assert_eq!(payment_audit_count(&pool, "payment.show").await, 0);

            let (status, out) = http_request(port, path, &viewer, Some(json!({"id": id}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            assert_eq!(enabled(pool.clone()).await, vec![true]);

            for (round, expect) in [(1, false), (2, true)] {
                let (status, out) = http_request(port, path, &owner, Some(json!({"id": id}))).await;
                assert_eq!(status, StatusCode::OK, "{out}");
                assert_eq!(out["status"], "success");
                assert_eq!(out["message"], "操作成功");
                assert_eq!(out["data"], true);
                assert_eq!(enabled(pool.clone()).await, vec![expect], "round {round}");
                assert_eq!(payment_audit_count(&pool, "payment.show").await, round);
            }
            drop(server);

            let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "pay-show-other",
                json!(["payments.manage"]),
            )
            .await;
            let (status, out) =
                http_request(port_b, path, &other_owner, Some(json!({"id": id}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(out["message"], "支付方式不存在");
            assert_eq!(enabled(pool.clone()).await, vec![true]);
            drop(server_b);
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_payment_save_real_loopback_http_contract() {
    with_payment_env("pay-save", |schema, pool, other, tenant_b, owner, viewer| async move {
        let snapshot = |pool: PgPool| async move {
            db_query("SELECT compat_payment_id,name,driver,config,handling_fee_fixed,handling_fee_percent_milli FROM payments ORDER BY compat_payment_id")
                .fetch_all(&pool).await.unwrap()
                .iter().map(|r| (r.get::<i64,_>(0), r.get::<String,_>(1), r.get::<String,_>(2), r.get::<Value,_>(3), r.get::<i64,_>(4), r.get::<i32,_>(5)))
                .collect::<Vec<_>>()
        };
        let (port, server) = start_server(&schema).await;
        let path = "/api/v2/plugintest/payment/save";
        let epay = |extra: Value| {
            let mut v = json!({"name": "易支付", "payment": "EPay",
                "config": {"url": "https://pay.example.invalid", "pid": "1001", "secret_ref": "env:SEVENBOARD_PAY_SAVE_TEST"}});
            for (k, val) in extra.as_object().unwrap() { v[k] = val.clone(); }
            v
        };

        // 上游 validate()：422 + 首个失败规则的中文消息，不写行不审计。
        let cases = [
            (json!({"payment": "EPay", "config": {}}), "显示名称不能为空"),
            (json!({"name": "  ", "payment": "EPay", "config": {"a": 1}}), "显示名称不能为空"),
            (json!({"name": "x", "config": {"a": 1}}), "网关参数不能为空"),
            (json!({"name": "x", "payment": "EPay"}), "配置参数不能为空"),
            (epay(json!({"notify_domain": "not-a-url"})), "自定义通知域名格式有误"),
            (epay(json!({"handling_fee_fixed": "1.5"})), "固定手续费格式有误"),
            (epay(json!({"handling_fee_percent": 100.5})), "百分比手续费范围须在0-100之间"),
            (epay(json!({"handling_fee_percent": -1})), "百分比手续费范围须在0-100之间"),
        ];
        for (body, message) in cases {
            let (status, out) = http_request(port, path, &owner, Some(body.clone())).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
            assert_eq!(out["status"], "fail", "{body}: {out}");
            assert_eq!(out["message"], message, "{body}: {out}");
            assert_eq!(out["data"], Value::Null);
        }
        // 7Board 额外拒绝：明文密钥/未知驱动 -> 400，不写行。
        for body in [
            json!({"name": "x", "payment": "EPay", "config": {"url": "https://p.example.invalid", "pid": "1", "key": "plaintext"}}),
            json!({"name": "x", "payment": "Paypal", "config": {"a": "b"}}),
        ] {
            let (status, out) = http_request(port, path, &owner, Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {out}");
            assert_eq!(out["data"], Value::Null);
        }
        assert!(snapshot(pool.clone()).await.is_empty());
        assert_eq!(payment_audit_count(&pool, "payment.save").await, 0);

        let (status, out) = http_request(port, path, &viewer, Some(epay(json!({})))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
        assert_eq!(out["data"], Value::Null);
        assert!(snapshot(pool.clone()).await.is_empty());

        // 新建：200/data=true；手续费 1.5% 落 1500 milli；新网关默认停用。
        let (status, out) = http_request(port, path, &owner, Some(epay(json!({"handling_fee_fixed": 30, "handling_fee_percent": "1.5"})))).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["message"], "操作成功");
        assert_eq!(out["data"], true);
        let rows = snapshot(pool.clone()).await;
        assert_eq!(rows.len(), 1);
        let id = rows[0].0;
        assert_eq!((rows[0].1.as_str(), rows[0].2.as_str(), rows[0].4, rows[0].5), ("易支付", "EPay", 30, 1500));
        assert_eq!(rows[0].3["secret_ref"], "env:SEVENBOARD_PAY_SAVE_TEST");
        let enable: bool = db_query("SELECT enable FROM payments").fetch_one(&pool).await.unwrap().get(0);
        assert!(!enable);
        assert_eq!(payment_audit_count(&pool, "payment.save").await, 1);

        // 更新：未提交 secret_ref 保持原引用；notify_domain 合法值通过校验但不落库。
        let (status, out) = http_request(port, path, &owner, Some(json!({
            "id": id, "name": "易支付2", "payment": "EPay", "notify_domain": "https://notify.example.invalid",
            "config": {"url": "https://pay.example.invalid", "pid": "1002", "secret_configured": true}}))).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let rows = snapshot(pool.clone()).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, "易支付2");
        assert_eq!(rows[0].3["pid"], "1002");
        assert_eq!(rows[0].3["secret_ref"], "env:SEVENBOARD_PAY_SAVE_TEST");
        assert_eq!(payment_audit_count(&pool, "payment.save").await, 2);
        let audit = db_query("SELECT details::text FROM audit_events WHERE action='payment.save' AND tenant_id=sevenboard_tenant_or_null()")
            .fetch_all(&pool).await.unwrap();
        assert!(audit.iter().all(|r| !r.get::<String, _>(0).contains("SEVENBOARD_PAY_SAVE_TEST")));

        // id 不存在：上游 400202「支付方式不存在」。
        let (status, out) = http_request(port, path, &owner, Some(epay(json!({"id": 999_999})))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
        assert_eq!(out["data"], Value::Null);
        assert_eq!(snapshot(pool.clone()).await.len(), 1);
        drop(server);

        let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
        let other_owner = session(&other, seed_admin(&other).await, "pay-save-other", json!(["payments.manage"])).await;
        let (status, out) = http_request(port_b, path, &other_owner, Some(epay(json!({"id": id, "name": "劫持"})))).await;
        assert!(!status.is_success(), "{out}");
        assert_eq!(snapshot(pool.clone()).await[0].1, "易支付2");
        assert!(snapshot(other.clone()).await.is_empty());
        drop(server_b);
    })
    .await;
}

// ---------------------------------------------------------------------------------------------
// sort over real loopback HTTP.
//
// Contract target: fixed upstream `V2/Admin/PaymentController::sort`. `ids` is validated as a
// required array and each id is written with `sort = index + 1` inside one transaction; any
// missing id rolls the whole batch back and answers 500「保存失败」. Divergences asserted below:
// the batch is refused with HTTP 400 `支付配置无效或操作不可用` (the file's existing failure
// envelope), duplicate ids are rejected instead of silently double-written, form-encoded
// `ids[]=…` is not accepted (upstream's Laravel array binding; the native admin UI sends JSON),
// and the batch is audited as `payment.sort`.
async fn payment_sorts(pool: &PgPool) -> Vec<(i64, i32)> {
    db_query("SELECT compat_payment_id, sort FROM payments ORDER BY compat_payment_id")
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_payment_sort_real_loopback_http_contract() {
    with_payment_env(
        "pay-sort",
        |schema, pool, other, tenant_b, owner, viewer| async move {
            let (a_id, _) = seed_payment_row(&pool, "易支付", "EPay", 3, json!({}), (0, 0)).await;
            let (b_id, _) =
                seed_payment_row(&pool, "线下转账", "Manual", 1, json!({}), (0, 0)).await;
            let (c_id, _) = seed_payment_row(&pool, "卡支付", "Stripe", 2, json!({}), (0, 0)).await;
            let (port, server) = start_server(&schema).await;
            let path = "/api/v2/plugintest/payment/sort";
            let before = payment_sorts(&pool).await;
            assert_eq!(before, vec![(a_id, 3), (b_id, 1), (c_id, 2)]);

            // 提交顺序即 sort 值：1、2、3。
            let (status, out) =
                http_request(port, path, &owner, Some(json!({"ids": [c_id, a_id, b_id]}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], "success");
            assert_eq!(out["data"], json!(true));
            assert_eq!(
                payment_sorts(&pool).await,
                vec![(a_id, 2), (b_id, 3), (c_id, 1)]
            );
            assert_eq!(payment_audit_count(&pool, "payment.sort").await, 1);

            // 缺字段、非数组、空数组、重复 id 都整批拒绝，且不写审计。
            for bad_body in [
                json!({}),
                json!({"ids": "1,2"}),
                json!({"ids": []}),
                json!({"ids": [a_id, a_id]}),
            ] {
                let (status, out) = http_request(port, path, &owner, Some(bad_body.clone())).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_body} -> {out}");
                assert_eq!(out["data"], Value::Null, "{bad_body} -> {out}");
            }
            assert_eq!(
                payment_sorts(&pool).await,
                vec![(a_id, 2), (b_id, 3), (c_id, 1)],
                "invalid batches must not write"
            );

            // 未知 id 混在批里：整批回滚，前面的写入也不保留。
            let (status, out) = http_request(
                port,
                path,
                &owner,
                Some(json!({"ids": [b_id, 999_999, a_id]})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
            assert_eq!(
                payment_sorts(&pool).await,
                vec![(a_id, 2), (b_id, 3), (c_id, 1)],
                "unknown id must roll the batch back"
            );
            assert_eq!(payment_audit_count(&pool, "payment.sort").await, 1);

            // 无 payments.manage 权限与未登录都被拒绝。
            let (status, out) =
                http_request(port, path, &viewer, Some(json!({"ids": [a_id, b_id]}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(out["data"], Value::Null);
            let (status, out) = http_request(
                port,
                path,
                &HeaderMap::new(),
                Some(json!({"ids": [a_id, b_id]})),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
            assert_eq!(
                payment_sorts(&pool).await,
                vec![(a_id, 2), (b_id, 3), (c_id, 1)]
            );
            drop(server);

            // 跨租户：另一租户不能重排本租户的支付方式，只能重排自己的。
            let (port_b, server_b) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "pay-sort-other",
                json!(["payments.manage"]),
            )
            .await;
            let (status, out) = http_request(
                port_b,
                path,
                &other_owner,
                Some(json!({"ids": [a_id, b_id]})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "cross tenant: {out}");
            assert_eq!(
                payment_sorts(&pool).await,
                vec![(a_id, 2), (b_id, 3), (c_id, 1)],
                "cross tenant must not write"
            );
            let (own_id, _) =
                seed_payment_row(&other, "本租户支付", "Manual", 7, json!({}), (0, 0)).await;
            let (status, out) =
                http_request(port_b, path, &other_owner, Some(json!({"ids": [own_id]}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(payment_sorts(&other).await, vec![(own_id, 1)]);
            drop(server_b);
        },
    )
    .await;
}

// The snapshot stays inside the test process. Equality failures print only a bool, never config.
async fn skin_payment_snapshot(pool: &PgPool, id: i64) -> Value {
    db_query("SELECT to_jsonb(p) - 'updated_at' AS snapshot FROM payments AS p WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(id).fetch_one(pool).await.unwrap().get("snapshot")
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_payment_skin_roundtrip_sparse_atomic_and_permissions() {
    with_payment_env("pay-skin", |schema, pool, other, _, owner, viewer| async move {
        let (port, server) = start_server(&schema).await;
        let save = "/api/v2/plugintest/payment/save";
        let fetch = "/api/v2/plugintest/payment/fetch";
        let form_path = "/api/v2/plugintest/payment/getPaymentForm";
        for driver in ["Manual", "EPay", "Stripe"] {
            // Generated fake references; never resolve env/files or print the fixture.
            let fake = format!("env:SEVENBOARD_PAY_FAKE_{}", Uuid::new_v4().simple().to_string().to_uppercase());
            let fake_api = format!("env:SEVENBOARD_PAY_FAKE_{}", Uuid::new_v4().simple().to_string().to_uppercase());
            let config = match driver {
                "Manual" => json!({"currency":"USD", "instructions":"fixture instructions"}),
                "EPay" => json!({"currency":"USD", "url":"https://fixture.example.invalid", "pid":"fixture_123", "type":"alipay", "secret_ref":fake}),
                _ => json!({"currency":"USD", "checkout_url":"https://fixture.example.invalid/checkout", "secret_ref":fake,
                    "api_secret_ref":fake_api,"payment_link_id":"plink_fixture123", "tolerance_secs":345}),
            };
            let (status, _) = http_request(port, save, &owner, Some(json!({
                "id":null,"name":driver,"payment":driver,"config":config,"icon":"fixture-icon",
                "handling_fee_fixed":123,"handling_fee_percent":"1.234","notify_domain":""
            }))).await;
            assert_eq!(status, StatusCode::OK);
            let (status, listed) = http_request(port, fetch, &owner, None).await;
            assert_eq!(status, StatusCode::OK);
            let row = listed["data"].as_array().unwrap().iter().find(|r| r["payment"] == driver).unwrap().clone();
            let id = row["id"].as_i64().unwrap();
            let original = skin_payment_snapshot(&pool, id).await;
            assert_eq!(row["enable"], false); // Skin's add form has no enable: new defaults disabled.
            assert!(row["config"].is_object());
            assert_eq!(row["config"]["secret_configured"], driver != "Manual");
            assert_eq!(row["skin_handling_fee_percent"], "1.234");
            assert!(row["skin_config"].as_object().unwrap().values().all(Value::is_string));
            assert!(!listed.to_string().contains(&fake));
            assert!(!listed.to_string().contains(&fake_api));
            if driver == "Stripe" {
                assert_eq!(row["config"]["tolerance_secs"], 345); // Old number stays a number.
                assert_eq!(row["skin_config"]["tolerance_secs"], "345");
            }
            let (status, form) = http_request(port, form_path, &owner, Some(json!({"payment":driver,"id":id}))).await;
            assert_eq!(status, StatusCode::OK);
            assert!(!form.to_string().contains(&fake));
            assert!(!form.to_string().contains(&fake_api));
            assert!(form["data"].as_object().unwrap().values().all(|v| v["skin_value"].is_string()));
            if driver == "Stripe" {
                assert_eq!(form["data"]["tolerance_secs"]["value"], 345);
                assert_eq!(form["data"]["tolerance_secs"]["skin_value"], "345");
            }
            // Submit the original skin payload using additive string values; no enable field.
            let values: serde_json::Map<String,Value> = form["data"].as_object().unwrap().iter()
                .map(|(k,v)| (k.clone(),v["skin_value"].clone())).collect();
            let (status, _) = http_request(port, save, &owner, Some(json!({
                "id":id,"name":driver,"payment":driver,"config":values,"icon":row["icon"],
                "notify_domain":row["notify_domain"],"handling_fee_fixed":row["handling_fee_fixed"],
                "handling_fee_percent":row["skin_handling_fee_percent"]
            }))).await;
            assert_eq!(status, StatusCode::OK);
            assert!(skin_payment_snapshot(&pool,id).await == original);
            let (_, reread) = http_request(port, fetch, &owner, None).await;
            let reread = reread["data"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap();
            let mut reread = reread.clone();
            let mut first_read = row.clone();
            reread.as_object_mut().unwrap().remove("updated_at");
            first_read.as_object_mut().unwrap().remove("updated_at");
            assert!(reread == first_read);

            // A sparse rename may omit config/fees/icon without replacing them with defaults.
            let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver}))).await;
            assert_eq!(status,StatusCode::OK);
            assert!(skin_payment_snapshot(&pool,id).await == original);
            // Old callers can still submit original typed/redacted config and numeric fees.
            let (status, _) = http_request(port, save, &owner, Some(json!({
                "id":id,"name":driver,"payment":driver,"config":row["config"],
                "handling_fee_fixed":123,"handling_fee_percent":1.234,"enable":true
            }))).await;
            assert_eq!(status, StatusCode::OK);
            let enabled = skin_payment_snapshot(&pool,id).await;
            assert_eq!(enabled["enable"], true);
            assert!(enabled["config"] == original["config"]);
            // Missing, blank, null, boolean configured and known mask values are all keep.
            for marker in [json!(""),Value::Null,json!(true),json!(false),json!("********"),json!("[REDACTED]")] {
                let patch = if driver == "Manual" { json!({"instructions":marker}) }
                    else if driver == "EPay" { json!({"secret_ref":marker,"url":"", "pid":true}) }
                    else { json!({"secret_ref":marker,"api_secret_ref":true,"checkout_url":"", "payment_link_id":"********", "tolerance_secs":""}) };
                let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":patch}))).await;
                assert_eq!(status,StatusCode::OK);
                assert!(skin_payment_snapshot(&pool,id).await == enabled);
            }
            // Explicit new public value and explicit optional clear (never implicit blank clear).
            let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{"currency":"CNY"},"config_clear":["currency"],"icon":null}))).await;
            assert_eq!(status,StatusCode::BAD_REQUEST); // conflicting patch/clear is atomic.
            assert!(skin_payment_snapshot(&pool,id).await == enabled);
            let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{"currency":"CNY"}}))).await;
            assert_eq!(status,StatusCode::OK);
            let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{},"config_clear":["currency"],"icon":null}))).await;
            assert_eq!(status,StatusCode::OK);
            let cleared = skin_payment_snapshot(&pool,id).await;
            assert!(cleared["config"].get("currency").is_none());
            assert!(cleared["icon"].is_null());
            assert_eq!(cleared["handling_fee_fixed"],123);
            assert_eq!(cleared["handling_fee_percent_milli"],1234);
            assert!(cleared["config"].get("secret_ref") == original["config"].get("secret_ref"));
            if driver != "Manual" {
                let replacement = format!("env:SEVENBOARD_PAY_FAKE_{}",Uuid::new_v4().simple().to_string().to_uppercase());
                let (status,_) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{"secret_ref":replacement}}))).await;
                assert_eq!(status,StatusCode::OK);
                let updated = skin_payment_snapshot(&pool,id).await;
                assert!(updated["config"].get("secret_ref").and_then(Value::as_str) == Some(replacement.as_str()));
                assert!(updated["config"].get("secret_ref") != cleared["config"].get("secret_ref"));
                let (status,_) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{"secret_ref":"env:PATH"}}))).await;
                assert_eq!(status,StatusCode::BAD_REQUEST);
                assert!(skin_payment_snapshot(&pool,id).await == updated);
                let (status,_) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{"secret_ref":fake}}))).await;
                assert_eq!(status,StatusCode::OK);
                assert!(skin_payment_snapshot(&pool,id).await == cleared);
            }

            // New preview query contract explicitly refuses nonempty custom-domain changes.
            let strict_save = format!("{save}?admin_skin_contract=3");
            let before_strict = skin_payment_snapshot(&pool,id).await;
            let strict_audits = payment_audit_count(&pool,"payment.save").await;
            let (status,out) = http_request(port,&strict_save,&owner,Some(json!({"id":id,"name":"must not change","payment":driver,"config":{},"notify_domain":"https://notify.example.invalid"}))).await;
            assert_eq!(status,StatusCode::UNPROCESSABLE_ENTITY);
            assert!(out["message"].as_str().unwrap().contains("notify_url"));
            assert!(skin_payment_snapshot(&pool,id).await == before_strict);
            assert_eq!(payment_audit_count(&pool,"payment.save").await,strict_audits);
            // Real notify_domain storage: read/save/read and sparse keep/explicit clear.
            let (_, before_domain) = http_request(port,fetch,&owner,None).await;
            let callback_before = before_domain["data"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap()["notify_url"].clone();
            let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{},"notify_domain":"https://notify.example.invalid"}))).await;
            assert_eq!(status,StatusCode::OK);
            let domain_stored = skin_payment_snapshot(&pool,id).await;
            assert_eq!(domain_stored["config"]["_admin_notify_domain"],"https://notify.example.invalid");
            let (_, domain_fetch) = http_request(port,fetch,&owner,None).await;
            let domain_row = domain_fetch["data"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap();
            assert_eq!(domain_row["notify_domain"],"https://notify.example.invalid");
            assert_eq!(domain_row["notify_domain_effective"],false);
            assert_eq!(domain_row["notify_url"],callback_before); // Public checkout semantics unchanged.
            assert!(domain_row["config"].get("_admin_notify_domain").is_none());
            assert!(domain_row["skin_config"].get("_admin_notify_domain").is_none());
            let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{}}))).await;
            assert_eq!(status,StatusCode::OK);
            assert!(skin_payment_snapshot(&pool,id).await == domain_stored);
            let (status, _) = http_request(port,&strict_save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{},"notify_domain":"https://notify.example.invalid"}))).await;
            assert_eq!(status,StatusCode::OK); // Identical existing metadata may roundtrip.
            assert!(skin_payment_snapshot(&pool,id).await == domain_stored);
            let (status, _) = http_request(port,&strict_save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{}}))).await;
            assert_eq!(status,StatusCode::OK); // Omission keeps metadata.
            assert!(skin_payment_snapshot(&pool,id).await == domain_stored);
            let (status, _) = http_request(port,&strict_save,&owner,Some(json!({"id":id,"name":"must not change","payment":driver,"config":{},"notify_domain":"https://another.example.invalid"}))).await;
            assert_eq!(status,StatusCode::UNPROCESSABLE_ENTITY);
            assert!(skin_payment_snapshot(&pool,id).await == domain_stored);
            let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{"_admin_notify_domain":"https://smuggled.example.invalid"}}))).await;
            assert_eq!(status,StatusCode::BAD_REQUEST);
            assert!(skin_payment_snapshot(&pool,id).await == domain_stored);
            let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":{},"notify_domain":null}))).await;
            assert_eq!(status,StatusCode::OK);
            assert!(skin_payment_snapshot(&pool,id).await == cleared);
            let audits = payment_audit_count(&pool,"payment.save").await;
            let updated_before: String = db_query("SELECT updated_at::text FROM payments WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(id).fetch_one(&pool).await.unwrap().get(0);
            for (key,bad) in [
                ("handling_fee_fixed",json!("1.5")), ("handling_fee_fixed",json!("1e2")),
                ("handling_fee_fixed",json!(-1)), ("handling_fee_fixed",json!("9223372036854775808")),
                ("handling_fee_fixed",json!(true)), ("handling_fee_fixed",Value::Null),
                ("handling_fee_fixed",json!("")), ("handling_fee_fixed",json!("+1")),
                ("handling_fee_fixed",json!("1000000000001")),
                ("handling_fee_percent",json!("-0.5")), ("handling_fee_percent",json!("1.2345")),
                ("handling_fee_percent",json!("NaN")), ("handling_fee_percent",json!("1e1")),
                ("handling_fee_percent",json!("1.")), ("handling_fee_percent",json!("100.001")),
                ("handling_fee_percent",json!(true)), ("handling_fee_percent",Value::Null),
                ("notify_domain",json!("not-a-domain")), ("enable",json!(2)),
            ] {
                let mut invalid = json!({"id":id,"name":"must not change","payment":driver,"config":{"currency":"EUR"}});
                invalid[key]=bad;
                let (status, _) = http_request(port,save,&owner,Some(invalid)).await;
                assert_eq!(status,StatusCode::UNPROCESSABLE_ENTITY);
                assert!(skin_payment_snapshot(&pool,id).await == cleared);
                assert_eq!(payment_audit_count(&pool,"payment.save").await,audits);
                let updated_after: String = db_query("SELECT updated_at::text FROM payments WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(id).fetch_one(&pool).await.unwrap().get(0);
                assert_eq!(updated_after,updated_before);
            }
            // Invalid explicit config and denied role cannot mutate even valid simultaneous fees.
            for bad_config in [json!({"currency":"invalid"}),json!({"key":"plaintext-fake"})] {
                let (status, _) = http_request(port,save,&owner,Some(json!({"id":id,"name":driver,"payment":driver,"config":bad_config,"handling_fee_fixed":7}))).await;
                assert_eq!(status,StatusCode::BAD_REQUEST);
                assert!(skin_payment_snapshot(&pool,id).await == cleared);
            }
            let (status, _) = http_request(port,save,&viewer,Some(json!({"id":id,"name":driver,"payment":driver,"config":{},"handling_fee_fixed":7}))).await;
            assert_eq!(status,StatusCode::FORBIDDEN);
            let (status, _) = http_request(port,form_path,&viewer,Some(json!({"id":id,"payment":driver}))).await;
            assert_eq!(status,StatusCode::FORBIDDEN);
            let (status, _) = http_request(port,fetch,&viewer,None).await;
            assert_eq!(status,StatusCode::FORBIDDEN);
            assert!(skin_payment_snapshot(&pool,id).await == cleared);
            assert!(rows(&other).await.is_empty());
        }
        drop(server);
    }).await;
}

#[test]
fn payment_skin_exact_fee_tokens_and_duplicate_fields() {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    for (raw, expected) in [
        (r#"{"handling_fee_percent":1.234}"#, "1.234"),
        (
            r#"{"handling_fee_percent":1.23400000000000001}"#,
            "1.23400000000000001",
        ),
        (r#"{"handling_fee_percent":1e1}"#, "1e1"),
        (
            r#"{"handling_fee_percent":-0.00000000000000001}"#,
            "-0.00000000000000001",
        ),
        (
            r#"{"config":{"nested":[{"value":"comma, braces}"}]},"handling_fee_percent":1.234}"#,
            "1.234",
        ),
    ] {
        let map = admin_payment_save_body(&headers, &Bytes::from(raw)).unwrap();
        assert_eq!(map["handling_fee_percent"], expected);
        assert_eq!(
            admin_percent(map.get("handling_fee_percent")).is_some(),
            expected == "1.234"
        );
    }
    assert!(
        admin_payment_save_body(
            &headers,
            &Bytes::from_static(br#"{"handling_fee_fixed":1,"handling_fee_fixed":2}"#)
        )
        .is_none()
    );
    assert!(
        admin_payment_save_body(
            &headers,
            &Bytes::from_static(br#"{"handling_fee_percent":1,"handling_fee_\u0070ercent":2}"#)
        )
        .is_none()
    );
    let map = admin_payment_save_body(
        &headers,
        &Bytes::from_static(br#"{"handling_fee_fixed":123,"handling_fee_percent":0.001}"#),
    )
    .unwrap();
    assert_eq!(map["handling_fee_fixed"], "123");
    assert_eq!(admin_percent(map.get("handling_fee_percent")), Some(1));
}
