//! Payment driver tests. The unit tests are pure; the PostgreSQL test is `#[ignore]` and needs a
//! loopback-only disposable database:
//!
//! ```text
//! SEVENBOARD_TEST_DATABASE_URL=postgres://user@127.0.0.1/sevenboard_test \
//!     cargo test --ignored postgres_payment_
//! ```
use super::commerce::{CreateOrder, create_order};
use super::migrations::run_migrations;
use super::payments::*;
use super::*;
use std::collections::BTreeMap;

const NOW: i64 = 1_800_000_000;

#[test]
fn payment_admin_configuration_redaction_and_fee_contract() {
    assert_eq!(admin_percent(Some(&json!("1.234"))), Some(1234));
    assert!(admin_percent(Some(&json!("1.2345"))).is_none());
    assert!(admin_percent(Some(&json!(101))).is_none());
    assert!(valid_public_payment_config(
        "Manual",
        &json!({"currency":"CNY"})
    ));
    assert!(!valid_public_payment_config(
        "EPay",
        &json!({"secret":"must-reject"})
    ));
    let redacted =
        redacted_payment_config(&json!({"secret_ref":"env:TEST_REFERENCE","currency":"CNY"}));
    assert!(redacted.get("secret_ref").is_none());
    assert_eq!(redacted["secret_configured"], true);
    assert_eq!(handling_fee_minor(105, 2, 1000), 3);
    let normalized = normalized_admin_payment_config(&redacted).unwrap();
    assert!(normalized.get("secret_configured").is_none());
    assert!(valid_public_payment_config("Manual", &normalized));
    assert!(valid_secret_ref("env:SEVENBOARD_PAY_TEST"));
    assert!(!valid_secret_ref("env:PATH"));
    assert!(!valid_secret_ref("env:SEVENBOARD_PAY_lower"));
    assert!(!valid_secret_ref(&format!(
        "env:SEVENBOARD_PAY_{}",
        "A".repeat(100)
    )));
    let epay = json!({"url":"https://pay.example.invalid","pid":"1","secret_ref":"env:PATH"});
    assert!(!valid_public_payment_config("EPay", &epay));
}
#[test]
fn manual_fixture_verifies_only_when_explicitly_enabled() {
    // A database row can never enable this: the flag comes from the acceptance process env only.
    assert!(!manual_fixture_enabled());
    let default_driver =
        build_driver("Manual", &json!({"currency": "CNY"}), &|_| None).expect("manual driver");
    assert_eq!(
        default_driver
            .verify_notify(
                &Notification {
                    params: BTreeMap::from([
                        ("trade_no".into(), "fixture-trade".into()),
                        ("amount".into(), "10.00".into()),
                        ("currency".into(), "CNY".into()),
                        ("callback_no".into(), "fixture-callback".into()),
                    ]),
                    ..Default::default()
                },
                NOW
            )
            .err(),
        Some(PaymentError::Unsupported)
    );
    let driver = ManualDriver {
        instructions: String::new(),
        currency: "CNY".into(),
        fixture_callback: true,
    };
    let notification = Notification {
        params: BTreeMap::from([
            ("trade_no".into(), "fixture-trade".into()),
            ("amount".into(), "10.00".into()),
            ("currency".into(), "CNY".into()),
            ("callback_no".into(), "fixture-callback".into()),
        ]),
        ..Default::default()
    };
    let verified = driver
        .verify_notify(&notification, NOW)
        .expect("fixture callback");
    assert_eq!(verified.trade_no, "fixture-trade");
    assert_eq!(verified.amount_minor, 1000);
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_payment_admin_crud_plaintext_constraint_sort_methods_and_tenants() {
    use super::commerce_tests::{domain_env, drop_env};
    let (admin, schema, pool, other, _) = domain_env().await;
    let first=save_admin_payment(&pool,json!({"name":"First","payment":"Manual","config":{"currency":"CNY"},"enable":true,"sort":2,"handling_fee_fixed":3,"handling_fee_percent":"1.250"}).as_object().unwrap()).await.unwrap();
    let second = save_admin_payment(
        &pool,
        json!({"name":"Second","payment":"Manual","config":{},"enable":true,"sort":1})
            .as_object()
            .unwrap(),
    )
    .await
    .unwrap();
    let user = Uuid::new_v4();
    db_query("INSERT INTO users(tenant_id,id,email,email_normalized,password_hash) SELECT sevenboard_tenant_or_null(),$1,'payadmin-test@example.invalid','payadmin-test@example.invalid','x' WHERE sevenboard_tenant_or_null() IS NOT NULL").bind(user).execute(&pool).await.unwrap();
    let token = "isolated-payment-method-test";
    db_query("INSERT INTO user_sessions(tenant_id,id,user_id,token_hash,expires_at) SELECT sevenboard_tenant_or_null(),$1,$2,$3,now()+interval '1 hour' WHERE sevenboard_tenant_or_null() IS NOT NULL").bind(Uuid::new_v4()).bind(user).bind(Sha256::digest(token.as_bytes()).to_vec()).execute(&pool).await.unwrap();
    let mut h = HeaderMap::new();
    h.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let state = AppState {
        pool: Some(pool.clone()),
        build_id: Arc::from("test"),
        db_error: None,
        migration_applied: true,
    };
    let response = xboard_order_payment_methods(State(state), h).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let result: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(result["data"][0]["id"], second);
    let methods = list_payment_methods(&pool).await.unwrap();
    assert_eq!(methods[0]["id"], second);
    assert_eq!(methods[1]["handling_fee_fixed"], 3);
    assert_eq!(methods[1]["handling_fee_percent"], 1.25);
    sort_admin_payments(&pool, &[first, second]).await.unwrap();
    assert_eq!(list_payment_methods(&pool).await.unwrap()[0]["id"], first);
    // 读取脱敏config后原样保存只改名称，保持排序且只读标识不得落库。
    let current=db_query("SELECT config FROM payments WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(second).fetch_one(&pool).await.unwrap().get::<Value,_>("config");
    let roundtrip = json!({"id":second,"name":"Renamed","payment":"Manual","config":redacted_payment_config(&current)});
    save_admin_payment(&pool, roundtrip.as_object().unwrap())
        .await
        .unwrap();
    let row=db_query("SELECT sort,config FROM payments WHERE compat_payment_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(second).fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<i32, _>("sort"), 2);
    assert!(
        row.get::<Value, _>("config")
            .get("secret_configured")
            .is_none()
    );
    assert!(action_admin_payment(&other, first, false).await.is_err());
    assert!(sort_admin_payments(&other, &[first]).await.is_err());
    assert!(
        save_admin_payment(
            &other,
            json!({"id":first,"name":"Foreign","payment":"Manual","config":{}})
                .as_object()
                .unwrap()
        )
        .await
        .is_err()
    );
    assert_eq!(list_payment_methods(&other).await.unwrap(), json!([]));
    action_admin_payment(&pool, first, false).await.unwrap();
    assert_eq!(
        list_payment_methods(&pool)
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let bad=db_query("INSERT INTO payments(tenant_id,name,driver,config) SELECT sevenboard_tenant_or_null(),'Bad','EPay',$1 WHERE sevenboard_tenant_or_null() IS NOT NULL").bind(json!({"key":"isolated-test"})).execute(&pool).await;
    assert!(bad.is_err());
    action_admin_payment(&pool, second, true).await.unwrap();
    assert_eq!(list_payment_methods(&pool).await.unwrap(), json!([]));
    drop_env(admin, schema, vec![pool, other]).await;
}

fn resolver(reference: &str) -> Option<String> {
    (reference == "env:SEVENBOARD_PAY_TEST").then(|| "unit-test-secret".to_owned())
}

fn epay_driver() -> Box<dyn PaymentDriver> {
    build_driver(
        "EPay",
        &json!({"url":"https://pay.example.invalid","pid":"1001","secret_ref":"env:SEVENBOARD_PAY_TEST","type":"alipay"}),
        &resolver,
    )
    .unwrap()
}

fn stripe_driver() -> Box<dyn PaymentDriver> {
    // The replay guard is process-global; every test uses its own unique event id.
    build_driver(
        "Stripe",
        &json!({"checkout_url":"https://pay.example.invalid/c/abc","secret_ref":"env:SEVENBOARD_PAY_TEST","currency":"CNY"}),
        &resolver,
    )
    .unwrap()
}

fn signed_epay(money: &str, trade_no: &str, status: &str) -> Notification {
    let mut params: BTreeMap<String, String> = [
        ("pid", "1001"),
        ("trade_no", "GW-1"),
        ("out_trade_no", trade_no),
        ("type", "alipay"),
        ("name", trade_no),
        ("money", money),
        ("trade_status", status),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let joined = params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let sign = hex_encode(&md5_digest(&format!("{joined}unit-test-secret")));
    params.insert("sign".into(), sign);
    params.insert("sign_type".into(), "MD5".into());
    Notification {
        params,
        ..Notification::default()
    }
}

fn md5_digest(input: &str) -> Vec<u8> {
    use md5::{Digest, Md5};
    Md5::digest(input.as_bytes()).to_vec()
}

#[test]
fn money_and_fee_math_is_exact() {
    assert_eq!(parse_money_minor("10"), Some(1000));
    assert_eq!(parse_money_minor("10.5"), Some(1050));
    assert_eq!(parse_money_minor("10.05"), Some(1005));
    assert_eq!(parse_money_minor("10.50"), Some(1050));
    assert_eq!(parse_money_minor("10.055"), None);
    assert_eq!(parse_money_minor("-1"), None);
    assert_eq!(parse_money_minor("1e3"), None);
    assert_eq!(parse_money_minor(""), None);
    assert_eq!(format_money_minor(1000), "10");
    assert_eq!(format_money_minor(1050), "10.5");
    assert_eq!(format_money_minor(1005), "10.05");
    // 2.5% of 1000 + 30 fixed
    assert_eq!(handling_fee_minor(1000, 30, 2500), 55);
    assert_eq!(handling_fee_minor(1000, 0, 0), 0);
}

#[test]
fn constant_time_compare_rejects_length_and_content() {
    assert!(ct_eq(b"abc", b"abc"));
    assert!(!ct_eq(b"abc", b"abd"));
    assert!(!ct_eq(b"abc", b"abcd"));
    assert!(!ct_eq(b"", b"a"));
    assert!(ct_eq(b"", b""));
}

#[test]
fn secret_refs_are_restricted() {
    assert!(resolve_secret_ref("plaintext-secret").is_none());
    assert!(resolve_secret_ref("env:PATH").is_none());
    assert!(resolve_secret_ref("env:SEVENBOARD_PAY_does_not_exist").is_none());
    assert!(resolve_secret_ref("file:relative/path").is_none());
    assert!(resolve_secret_ref("env:SEVENBOARD_PAY_SURELY_UNSET_7B").is_none());
    // A driver whose secret cannot be resolved is a configuration error, not a pass.
    let error = build_driver(
        "EPay",
        &json!({"url":"https://pay.example.invalid","pid":"1","secret_ref":"inline-secret"}),
        &resolver,
    )
    .err();
    assert_eq!(error, Some(PaymentError::Misconfigured));
}

#[test]
fn manual_driver_never_confirms() {
    let driver = build_driver("Manual", &json!({"instructions":"转账到 X"}), &resolver).unwrap();
    let response = driver
        .pay(&PayRequest {
            trade_no: "T1".into(),
            amount_minor: 100,
            currency: "CNY".into(),
            notify_url: String::new(),
            return_url: String::new(),
        })
        .unwrap();
    assert_eq!((response.kind, response.data), (0, json!("转账到 X")));
    assert_eq!(
        driver.verify_notify(&Notification::default(), NOW).err(),
        Some(PaymentError::Unsupported)
    );
}

#[test]
fn epay_pay_url_is_signed_and_verifiable() {
    let driver = epay_driver();
    let response = driver
        .pay(&PayRequest {
            trade_no: "T1".into(),
            amount_minor: 1050,
            currency: "CNY".into(),
            notify_url: "https://panel.example.invalid/n".into(),
            return_url: "https://panel.example.invalid/#/order/T1".into(),
        })
        .unwrap();
    assert_eq!(response.kind, 1);
    let link = url::Url::parse(response.data.as_str().unwrap()).unwrap();
    assert_eq!(link.path(), "/submit.php");
    let query: BTreeMap<String, String> = link.query_pairs().into_owned().collect();
    assert_eq!(query["money"], "10.5");
    assert_eq!(query["sign_type"], "MD5");
    assert_eq!(query["sign"].len(), 32);
}

#[test]
fn epay_accepts_valid_and_rejects_tampering() {
    let driver = epay_driver();
    let good = signed_epay("10.5", "T1", "TRADE_SUCCESS");
    let verified = driver.verify_notify(&good, NOW).unwrap();
    assert_eq!(
        (
            verified.trade_no.as_str(),
            verified.callback_no.as_str(),
            verified.amount_minor
        ),
        ("T1", "GW-1", 1050)
    );
    assert_eq!(verified.currency, "CNY");

    // Amount tampered after signing.
    let mut tampered = good.clone();
    tampered.params.insert("money".into(), "0.01".into());
    assert_eq!(
        driver.verify_notify(&tampered, NOW).err(),
        Some(PaymentError::BadSignature)
    );
    // Order number tampered.
    let mut other_order = good.clone();
    other_order
        .params
        .insert("out_trade_no".into(), "T2".into());
    assert_eq!(
        driver.verify_notify(&other_order, NOW).err(),
        Some(PaymentError::BadSignature)
    );
    // Missing and malformed signatures.
    let mut unsigned = good.clone();
    unsigned.params.remove("sign");
    assert_eq!(
        driver.verify_notify(&unsigned, NOW).err(),
        Some(PaymentError::BadSignature)
    );
    let mut garbage = good.clone();
    garbage.params.insert("sign".into(), "0".repeat(32));
    assert_eq!(
        driver.verify_notify(&garbage, NOW).err(),
        Some(PaymentError::BadSignature)
    );
    // Correctly signed but not a success status.
    let pending = signed_epay("10.5", "T1", "WAIT_BUYER_PAY");
    assert_eq!(
        driver.verify_notify(&pending, NOW).err(),
        Some(PaymentError::Mismatch)
    );
    // Signed with a different key.
    let other_key = build_driver(
        "EPay",
        &json!({"url":"https://pay.example.invalid","pid":"1001","secret_ref":"env:SEVENBOARD_PAY_TEST"}),
        &|_| Some("another-secret".to_owned()),
    )
    .unwrap();
    assert_eq!(
        other_key.verify_notify(&good, NOW).err(),
        Some(PaymentError::BadSignature)
    );
}

#[test]
fn epay_rejects_wrong_merchant_and_currency() {
    let wrong_pid = build_driver(
        "EPay",
        &json!({"url":"https://pay.example.invalid","pid":"2002","secret_ref":"env:SEVENBOARD_PAY_TEST"}),
        &resolver,
    )
    .unwrap();
    let good = signed_epay("1", "T1", "TRADE_SUCCESS");
    assert_eq!(
        wrong_pid.verify_notify(&good, NOW).err(),
        Some(PaymentError::Mismatch)
    );
    // Asking for a different currency than the gateway is configured for is refused up front.
    let driver = epay_driver();
    let request = PayRequest {
        trade_no: "T1".into(),
        amount_minor: 100,
        currency: "USD".into(),
        notify_url: String::new(),
        return_url: String::new(),
    };
    assert_eq!(driver.pay(&request).err(), Some(PaymentError::Mismatch));
}

fn stripe_event(id: &str, trade_no: &str, amount: i64, currency: &str) -> Vec<u8> {
    json!({
        "id": id,
        "type": "checkout.session.completed",
        "data": {"object": {
            "id": "cs_1", "payment_intent": "pi_1", "client_reference_id": trade_no,
            "amount_total": amount, "currency": currency, "payment_status": "paid"
        }}
    })
    .to_string()
    .into_bytes()
}

fn stripe_notification(body: Vec<u8>, timestamp: i64, secret: &str) -> Notification {
    Notification {
        signature_header: Some(stripe_signature_header(secret, timestamp, &body)),
        body,
        ..Notification::default()
    }
}

#[test]
fn stripe_accepts_valid_signature() {
    let driver = stripe_driver();
    let note = stripe_notification(
        stripe_event("evt_ok", "T1", 1050, "cny"),
        NOW,
        "unit-test-secret",
    );
    let verified = driver.verify_notify(&note, NOW + 10).unwrap();
    assert_eq!(
        (
            verified.trade_no.as_str(),
            verified.callback_no.as_str(),
            verified.amount_minor
        ),
        ("T1", "pi_1", 1050)
    );
    assert_eq!(verified.currency, "CNY");
    assert_eq!(verified.event_id.as_deref(), Some("evt_ok"));
}

#[test]
fn stripe_rejects_tampering_wrong_secret_and_missing_header() {
    let driver = stripe_driver();
    let body = stripe_event("evt_t1", "T1", 1050, "cny");
    let note = stripe_notification(body.clone(), NOW, "unit-test-secret");
    // Body altered after signing.
    let mut tampered = note.clone();
    tampered.body = stripe_event("evt_t1", "T1", 1, "cny");
    assert_eq!(
        driver.verify_notify(&tampered, NOW).err(),
        Some(PaymentError::BadSignature)
    );
    // Signed with another secret.
    let forged = stripe_notification(body.clone(), NOW, "not-the-secret");
    assert_eq!(
        driver.verify_notify(&forged, NOW).err(),
        Some(PaymentError::BadSignature)
    );
    // Timestamp altered without re-signing.
    let mut shifted = note.clone();
    let header = shifted.signature_header.take().unwrap();
    shifted.signature_header =
        Some(header.replacen(&format!("t={NOW}"), &format!("t={}", NOW + 5), 1));
    assert_eq!(
        driver.verify_notify(&shifted, NOW).err(),
        Some(PaymentError::BadSignature)
    );
    // Missing / malformed headers.
    let mut none = note.clone();
    none.signature_header = None;
    assert_eq!(
        driver.verify_notify(&none, NOW).err(),
        Some(PaymentError::BadSignature)
    );
    for header in ["", "garbage", "t=abc,v1=00", "v1=abcd", "t=1"] {
        let mut bad = note.clone();
        bad.signature_header = Some(header.to_owned());
        assert_eq!(
            driver.verify_notify(&bad, NOW).err(),
            Some(PaymentError::BadSignature),
            "{header}"
        );
    }
}

#[test]
fn stripe_enforces_tolerance_window() {
    let driver = stripe_driver();
    let note = stripe_notification(
        stripe_event("evt_w", "T1", 100, "cny"),
        NOW,
        "unit-test-secret",
    );
    assert_eq!(
        driver.verify_notify(&note, NOW + 301).err(),
        Some(PaymentError::Stale)
    );
    assert_eq!(
        driver.verify_notify(&note, NOW - 301).err(),
        Some(PaymentError::Stale)
    );
    assert!(driver.verify_notify(&note, NOW + 299).is_ok());
}

#[test]
fn stripe_replay_is_rejected_only_after_commit() {
    let driver = stripe_driver();
    let note = stripe_notification(
        stripe_event("evt_replay", "T1", 100, "cny"),
        NOW,
        "unit-test-secret",
    );
    let first = driver.verify_notify(&note, NOW).unwrap();
    // Not processed yet (e.g. a transient database failure): the gateway's retry must still work.
    assert!(driver.verify_notify(&note, NOW + 1).is_ok());
    driver.commit_event(&first, NOW);
    assert_eq!(
        driver.verify_notify(&note, NOW + 2).err(),
        Some(PaymentError::Replay)
    );
    // Once the window has passed the timestamp check rejects it anyway.
    assert_eq!(
        driver.verify_notify(&note, NOW + 10_000).err(),
        Some(PaymentError::Stale)
    );
}

#[test]
fn stripe_rejects_unrelated_or_unpaid_events() {
    let driver = stripe_driver();
    let body = json!({"id":"evt_x","type":"charge.refunded","data":{"object":{}}})
        .to_string()
        .into_bytes();
    assert_eq!(
        driver
            .verify_notify(&stripe_notification(body, NOW, "unit-test-secret"), NOW)
            .err(),
        Some(PaymentError::Mismatch)
    );
    let unpaid = json!({"id":"evt_u","type":"checkout.session.completed","data":{"object":{
        "client_reference_id":"T1","amount_total":100,"currency":"cny","payment_status":"unpaid"}}})
    .to_string()
    .into_bytes();
    assert_eq!(
        driver
            .verify_notify(&stripe_notification(unpaid, NOW, "unit-test-secret"), NOW)
            .err(),
        Some(PaymentError::Mismatch)
    );
    assert_eq!(
        driver
            .verify_notify(
                &stripe_notification(b"not json".to_vec(), NOW, "unit-test-secret"),
                NOW
            )
            .err(),
        Some(PaymentError::Malformed)
    );
}

#[test]
fn stripe_pay_links_the_trade_number_and_checks_currency() {
    let driver = stripe_driver();
    let mut request = PayRequest {
        trade_no: "T9".into(),
        amount_minor: 100,
        currency: "CNY".into(),
        notify_url: String::new(),
        return_url: String::new(),
    };
    let response = driver.pay(&request).unwrap();
    assert!(
        response
            .data
            .as_str()
            .unwrap()
            .contains("client_reference_id=T9")
    );
    request.currency = "USD".into();
    assert_eq!(driver.pay(&request).err(), Some(PaymentError::Mismatch));
}

#[test]
fn unknown_driver_and_insecure_urls_are_refused() {
    assert_eq!(
        build_driver("Nope", &json!({}), &resolver).err(),
        Some(PaymentError::Unavailable)
    );
    let insecure = build_driver(
        "EPay",
        &json!({"url":"http://pay.example.invalid","pid":"1","secret_ref":"env:SEVENBOARD_PAY_TEST"}),
        &resolver,
    );
    assert_eq!(insecure.err(), Some(PaymentError::Misconfigured));
}

#[test]
fn migration_forbids_plaintext_secrets_and_registers_version_13() {
    let sql = include_str!("../deploy/postgres/migrations/0013_payments.sql");
    assert!(sql.contains("payments_no_plaintext_secret"));
    assert!(sql.contains("FORCE ROW LEVEL SECURITY"));
    assert!(sql.contains("\"version\":13"));
    const { assert!(CURRENT_SCHEMA_VERSION == 21) };
}

// ---------------------------------------------------------------------------------------------
// PostgreSQL (explicit, ignored by default)
// ---------------------------------------------------------------------------------------------

fn test_database_url() -> String {
    let url = env::var("SEVENBOARD_TEST_DATABASE_URL").expect("explicit test URL required");
    let parsed = url::Url::parse(&url).unwrap();
    assert!(
        matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        "test database must be loopback-only"
    );
    assert!(
        parsed.path().starts_with("/sevenboard_test"),
        "test database name must start with sevenboard_test"
    );
    assert!(
        parsed.query().is_none(),
        "test URL must not carry query parameters"
    );
    url
}

async fn scoped_pool(url: &str, schema: &str, tenant: Uuid, max: u32) -> PgPool {
    let options = url
        .parse::<sqlx_postgres::PgConnectOptions>()
        .unwrap()
        .options([
            ("search_path".to_owned(), schema.to_owned()),
            ("sevenboard.tenant_id".to_owned(), tenant.to_string()),
        ]);
    PgPoolOptions::new()
        .max_connections(max)
        .connect_with(options)
        .await
        .unwrap()
}

async fn scalar(pool: &PgPool, sql: &str) -> i64 {
    db_query(sql)
        .fetch_one(pool)
        .await
        .unwrap()
        .get::<i64, _>("n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_payment_callback_replayed_six_times_settles_once() {
    let url = test_database_url();
    let admin = connect_pool(&url, 1).await.unwrap();
    let privileged: bool = db_query(
        "SELECT rolsuper OR rolbypassrls AS privileged FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&admin)
    .await
    .unwrap()
    .get("privileged");
    assert!(!privileged, "test role must not bypass row level security");
    let schema = format!("payments_{}", Uuid::new_v4().simple());
    db_query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let tenant = Uuid::parse_str(DEFAULT_TENANT_ID).unwrap();
    let pool = scoped_pool(&url, &schema, tenant, 7).await;
    run_migrations(&pool, false).await.unwrap();
    use futures_util::FutureExt;
    let outcome = std::panic::AssertUnwindSafe(async {

    let user = Uuid::new_v4();
    db_query("INSERT INTO users(id,email,email_normalized,password_hash) VALUES($1,$2,$2,'x')")
        .bind(user)
        .bind(format!("{user}@example.invalid"))
        .execute(&pool)
        .await
        .unwrap();
    let plan = Uuid::new_v4();
    db_query(
        "INSERT INTO plans(id,slug,name,interval_days,price_minor,traffic_limit_bytes,reset_traffic_method) \
         VALUES($1,'basic','basic',30,1000,1000,1)",
    )
    .bind(plan)
    .execute(&pool)
    .await
    .unwrap();
    db_query("INSERT INTO plan_prices(plan_id,period,amount_minor) VALUES($1,'monthly',1000)")
        .bind(plan)
        .execute(&pool)
        .await
        .unwrap();
    let order = create_order(
        &pool,
        CreateOrder {
            user_id: user,
            plan_id: plan,
            period: "monthly".into(),
            coupon_code: None,
            idempotency_key: "pay-1".into(),
        },
    )
    .await
    .unwrap();
    let trade_no = order["trade_no"].as_str().unwrap().to_owned();

    let payment_id = Uuid::new_v4();
    db_query(
        "INSERT INTO payments(id,name,driver,config,enable,handling_fee_fixed,handling_fee_percent_milli) \
         VALUES($1,'epay','EPay',$2,true,50,0)",
    )
    .bind(payment_id)
    .bind(json!({"url":"https://pay.example.invalid","pid":"1001","secret_ref":"env:SEVENBOARD_PAY_TEST"}))
    .execute(&pool)
    .await
    .unwrap();
    // Plaintext secrets are rejected by the table itself.
    let plaintext = db_query(
        "INSERT INTO payments(name,driver,config) VALUES('bad','EPay','{\"key\":\"s3cret\"}')",
    )
    .execute(&pool)
    .await;
    assert!(plaintext.is_err());

    let compat: i64 = db_query("SELECT compat_payment_id FROM payments WHERE id=$1")
        .bind(payment_id)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("compat_payment_id");
    let mut plugin_guard = pool.begin().await.unwrap();
    db_query("SELECT pg_advisory_xact_lock(hashtextextended(sevenboard_tenant_or_null()::text || ':epay', 0))")
        .execute(&mut *plugin_guard).await.unwrap();
    let pending = tokio::time::timeout(Duration::from_millis(150),
        create_checkout(&pool, user, &trade_no, Some(compat), &resolver)).await;
    plugin_guard.rollback().await.unwrap();
    assert!(pending.is_err(), "checkout must serialize with plugin disable before creating attempts");
    let (kind, link) = create_checkout(&pool, user, &trade_no, Some(compat), &resolver)
        .await
        .unwrap();
    assert_eq!(kind, 1);
    assert!(link.as_str().unwrap().contains("money=10.5"));
    // Re-opening checkout reuses the pending attempt.
    create_checkout(&pool, user, &trade_no, Some(compat), &resolver)
        .await
        .unwrap();
    assert_eq!(
        scalar(&pool, "SELECT count(*)::bigint AS n FROM payment_attempts").await,
        1
    );

    let methods = list_payment_methods(&pool).await.unwrap();
    assert_eq!(methods[0]["handling_fee_fixed"], 50);

    // Disabling the plugin blocks new/reopened checkout, but must not lose an
    // already-created payment callback (the concurrent callback checks below still run).
    db_query("INSERT INTO plugin_states(code,installed,enabled,version) VALUES('epay',true,false,'1.0.0')")
        .execute(&pool).await.unwrap();
    assert!(matches!(
        create_checkout(&pool, user, &trade_no, Some(compat), &resolver).await,
        Err(CheckoutError::PaymentUnavailable)
    ), "disabled EPay plugin must prevent new checkout instructions");
    assert!(list_payment_methods(&pool).await.unwrap().as_array().unwrap().is_empty(),
        "disabled EPay must disappear from available payment methods");
    assert_eq!(scalar(&pool, "SELECT count(*)::bigint AS n FROM payment_attempts").await, 1);

    // Wrong amount never settles.
    let wrong = signed_epay("10", &trade_no, "TRADE_SUCCESS");
    let result = process_notification(&pool, payment_id, "EPay", &wrong, NOW, &resolver).await;
    assert_eq!(result.err(), Some(PaymentError::Mismatch));
    assert_eq!(
        scalar(
            &pool,
            "SELECT count(*)::bigint AS n FROM subscriptions WHERE order_id IS NOT NULL"
        )
        .await,
        0
    );

    let good = signed_epay("10.5", &trade_no, "TRADE_SUCCESS");
    let mut handles = Vec::new();
    for _ in 0..6 {
        let (pool, good) = (pool.clone(), good.clone());
        handles.push(tokio::spawn(async move {
            process_notification(&pool, payment_id, "EPay", &good, NOW, &resolver).await
        }));
    }
    for handle in handles {
        assert_eq!(handle.await.unwrap().unwrap(), NotifyOutcome::Settled);
    }
    assert_eq!(
        scalar(
            &pool,
            "SELECT count(*)::bigint AS n FROM subscriptions WHERE order_id IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(
        scalar(
            &pool,
            "SELECT count(*)::bigint AS n FROM audit_events WHERE action='order.paid'"
        )
        .await,
        1
    );
    assert_eq!(
        scalar(
            &pool,
            "SELECT count(*)::bigint AS n FROM payment_attempts WHERE status='succeeded'"
        )
        .await,
        1
    );
    }).catch_unwind().await;

    pool.close().await;
    db_query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    assert!(
        outcome.is_ok(),
        "payment contract failed after disposable schema cleanup"
    );
}

#[path = "native_payment_reconcile_tests.rs"]
mod reconcile_tests;
