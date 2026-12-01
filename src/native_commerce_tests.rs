//! Commerce migration (0012) regression tests against a disposable PostgreSQL.
//!
//! These tests build a legacy schema at version 11 from the frozen historical
//! migration sources, seed tenant-owned rows, and then drive the real migration
//! runner onto the commerce schema. They assert database-level behaviour only:
//! the order domain services are not exercised here, and the migration itself is
//! never changed to make a failing case pass.
//!
//! Run explicitly with a loopback-only, disposable database:
//!
//! ```text
//! SEVENBOARD_TEST_DATABASE_URL=postgres://user@127.0.0.1/sevenboard_test \
//!     cargo test --ignored postgres_commerce_migration_
//! ```

use super::migrations::{run_migrations, validate_migration_history};
use super::*;

/// The migration runner must land on the current registered schema version.
const TARGET_SCHEMA_VERSION: i64 = 21;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_coupon_admin_crud_shared_check_and_concurrent_reservations() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let u = seed_user(&pool, 0).await;
    let v = seed_user(&pool, 0).await;
    let plan = seed_plan(&pool, "coupon-admin", 1000, &[("monthly", 1000)]).await;
    let map = json!({"name":"Admin coupon","code":"ADMINCOUPON","type":1,"value":50,"started_at":1,"ended_at":4102444800_i64,"limit_use":1});
    let saved = admin_save_coupon(&pool, map.as_object().unwrap())
        .await
        .unwrap();
    let id = saved[0]["id"].as_i64().unwrap();
    let mut tx = pool.begin().await.unwrap();
    let row = commerce::lock_coupon(&mut tx, "ADMINCOUPON").await.unwrap();
    commerce::validate_coupon(&mut tx, &row, u, Some(plan), Some("monthly"))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(admin_coupon_action(&other, id, "show", None).await.is_err());
    admin_coupon_action(&pool, id, "show", None).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let row = commerce::lock_coupon(&mut tx, "ADMINCOUPON").await.unwrap();
    assert!(
        commerce::validate_coupon(&mut tx, &row, u, Some(plan), Some("monthly"))
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    admin_coupon_action(&pool, id, "update", Some(true))
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for user_id in [u, v] {
        let p = pool.clone();
        tasks.push(tokio::spawn(async move {
            create_order(
                &p,
                CreateOrder {
                    user_id,
                    plan_id: plan,
                    period: "monthly".into(),
                    coupon_code: Some("ADMINCOUPON".into()),
                    idempotency_key: format!("coupon-{user_id}"),
                },
            )
            .await
            .is_ok()
        }));
    }
    let mut wins = 0;
    for task in tasks {
        wins += i32::from(task.await.unwrap());
    }
    assert_eq!(wins, 1);
    assert!(admin_coupon_action(&pool, id, "drop", None).await.is_err());
    let mut update = map.as_object().unwrap().clone();
    update.insert("id".into(), json!(id));
    update.insert("limit_use".into(), json!(2));
    admin_save_coupon(&pool, &update).await.unwrap();
    let row=db_query("SELECT redeemed_count,max_redemptions FROM coupons WHERE compat_coupon_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(id).fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<i32, _>("redeemed_count"), 1);
    assert_eq!(row.get::<i32, _>("max_redemptions"), 3);
    let mut tx = other.begin().await.unwrap();
    assert!(commerce::lock_coupon(&mut tx, "ADMINCOUPON").await.is_err());
    tx.rollback().await.unwrap();
    assert!(admin_save_coupon(&other, &update).await.is_err());
    let clean = json!({"name":"Delete me","code":"DELETECOUPON","type":2,"value":10,"started_at":1,"ended_at":4102444800_i64});
    let saved = admin_save_coupon(&pool, clean.as_object().unwrap())
        .await
        .unwrap();
    admin_coupon_action(&pool, saved[0]["id"].as_i64().unwrap(), "drop", None)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        commerce::lock_coupon(&mut tx, "DELETECOUPON")
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    drop_env(admin, schema, vec![pool, other]).await;
}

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

/// A privileged role would bypass row level security and void the isolation
/// assertions, so the database must be disposable and run as an unprivileged
/// application role.
async fn admin_pool(url: &str) -> PgPool {
    let admin = connect_pool(url, 1).await.unwrap();
    let privileged: bool = db_query(
        "SELECT rolsuper OR rolbypassrls AS privileged FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&admin)
    .await
    .unwrap()
    .get("privileged");
    assert!(!privileged, "test role must not bypass row level security");
    admin
}

/// Each pooled connection is bound to one search_path and one tenant at startup,
/// mirroring how the running process scopes every statement.
async fn commerce_pool(url: &str, schema: &str, tenant: Option<Uuid>) -> PgPool {
    let mut settings = vec![("search_path".to_owned(), schema.to_owned())];
    if let Some(tenant) = tenant {
        settings.push(("sevenboard.tenant_id".to_owned(), tenant.to_string()));
    }
    let options = url
        .parse::<sqlx_postgres::PgConnectOptions>()
        .unwrap()
        .options(settings);
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap()
}

async fn create_schema(admin: &PgPool) -> String {
    let schema = format!("commerce_{}", Uuid::new_v4().simple());
    db_query(&format!("CREATE SCHEMA {schema}"))
        .execute(admin)
        .await
        .unwrap();
    schema
}

/// Build the historical version-11 schema from the frozen migration sources.
/// Each source keeps its own BEGIN/COMMIT wrapper and its original checksum, so
/// the result is exactly the legacy shape that baseline adoption verifies.
async fn seed_legacy_11(pool: &PgPool) {
    for sql in [
        INITIAL_MIGRATION,
        MIGRATION_SUPPORT,
        MIGRATION_NODE_COMPAT,
        MIGRATION_TRAFFIC_MODE,
        MIGRATION_SUBSCRIPTION_GENERATION,
        MIGRATION_TENANT_ISOLATION,
        MIGRATION_PASSPORT,
        MIGRATION_TENANT_SETTINGS,
        MIGRATION_CONTENT,
        MIGRATION_TICKETS,
        MIGRATION_AUTH_ATTEMPTS,
    ] {
        raw_sql(sql).execute(pool).await.unwrap();
    }
}

fn postgres_code(error: &SqlxError) -> Option<String> {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
}

/// Failures must surface their SQLSTATE instead of being swallowed.
fn assert_sqlstate(error: &SqlxError, allowed: &[&str], context: &str) {
    let code = postgres_code(error)
        .unwrap_or_else(|| panic!("{context}: error without SQLSTATE: {error}"));
    assert!(
        allowed.contains(&code.as_str()),
        "{context}: unexpected SQLSTATE {code}"
    );
}

struct Seeded {
    user: Uuid,
    plan_monthly: Uuid,
    plan_quarterly: Uuid,
    order: Uuid,
}

/// Seed one tenant with the same slug, compat user id, and trade number used by
/// the other tenant, plus a paid order whose historical amount differs from the
/// current plan price. No traffic ledger rows are written, so every counter
/// stays at zero and the legacy traffic mapping is exact.
async fn seed_tenant(pool: &PgPool, label: &str) -> Seeded {
    let user = Uuid::new_v4();
    let plan_monthly = Uuid::new_v4();
    let plan_quarterly = Uuid::new_v4();
    let order = Uuid::new_v4();
    db_query(
        "INSERT INTO users(id,email,email_normalized,password_hash,compat_user_id) \
         VALUES($1,'same@example.invalid','same@example.invalid','seed-not-a-password',7)",
    )
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    db_query(
        "INSERT INTO plans(id,slug,name,interval_days,price_minor) VALUES($1,'basic',$2,30,1000)",
    )
    .bind(plan_monthly)
    .bind(format!("Basic {label}"))
    .execute(pool)
    .await
    .unwrap();
    db_query(
        "INSERT INTO plans(id,slug,name,interval_days,price_minor) VALUES($1,'quarterly',$2,90,2710)",
    )
    .bind(plan_quarterly)
    .bind(format!("Quarterly {label}"))
    .execute(pool)
    .await
    .unwrap();
    db_query(
        "INSERT INTO orders(id,user_id,plan_id,trade_no,amount_minor,status,payment_method,paid_at) \
         VALUES($1,$2,$3,'T-HIST-1',999,'paid','manual',now())",
    )
    .bind(order)
    .bind(user)
    .bind(plan_monthly)
    .execute(pool)
    .await
    .unwrap();
    db_query(
        "INSERT INTO subscriptions(id,user_id,plan_id,status,starts_at,ends_at) \
         VALUES($1,$2,$3,'active',now() - interval '1 hour',now() + interval '30 days')",
    )
    .bind(Uuid::new_v4())
    .bind(user)
    .bind(plan_monthly)
    .execute(pool)
    .await
    .unwrap();
    Seeded {
        user,
        plan_monthly,
        plan_quarterly,
        order,
    }
}

// ---------------------------------------------------------------------------
// Order domain service tests (src/native/commerce.rs).
// ---------------------------------------------------------------------------

use super::commerce::{CommerceError, CreateOrder, act_order, create_order};

/// The role is limited to 8 connections in total.  Budget: admin 1 + tenant A
/// `PRIMARY_CONNECTIONS` + tenant B `SECONDARY_CONNECTIONS` must stay <= 7 so
/// a pool never waits on a connection the server will refuse.
const PRIMARY_CONNECTIONS: u32 = 4;
const SECONDARY_CONNECTIONS: u32 = 1;
const _: () = assert!(1 + PRIMARY_CONNECTIONS + SECONDARY_CONNECTIONS <= 7);

async fn wide_pool(url: &str, schema: &str, tenant: Uuid, max_connections: u32) -> PgPool {
    let options = url
        .parse::<sqlx_postgres::PgConnectOptions>()
        .unwrap()
        .options([
            ("search_path".to_owned(), schema.to_owned()),
            ("sevenboard.tenant_id".to_owned(), tenant.to_string()),
        ]);
    PgPoolOptions::new()
        .max_connections(max_connections)
        .connect_with(options)
        .await
        .unwrap()
}

/// Fresh schema migrated to the current version, with two tenants.
pub(super) async fn domain_env() -> (PgPool, String, PgPool, PgPool, Uuid) {
    let url = test_database_url();
    let admin = admin_pool(&url).await;
    let schema = create_schema(&admin).await;
    let tenant_a = Uuid::parse_str(DEFAULT_TENANT_ID).unwrap();
    let pool_a = wide_pool(&url, &schema, tenant_a, PRIMARY_CONNECTIONS).await;
    run_migrations(&pool_a, false).await.unwrap();
    let tenant_b = Uuid::new_v4();
    db_query("INSERT INTO tenants(id,slug,name) VALUES($1,'other','Other tenant')")
        .bind(tenant_b)
        .execute(&pool_a)
        .await
        .unwrap();
    let pool_b = wide_pool(&url, &schema, tenant_b, SECONDARY_CONNECTIONS).await;
    (admin, schema, pool_a, pool_b, tenant_b)
}

pub(super) async fn drop_env(admin: PgPool, schema: String, pools: Vec<PgPool>) {
    for pool in pools {
        pool.close().await;
    }
    db_query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

pub(super) async fn seed_user(pool: &PgPool, balance: i64) -> Uuid {
    let id = Uuid::new_v4();
    db_query(
        "INSERT INTO users(id,email,email_normalized,password_hash,balance_minor) \
         VALUES($1,$2,$2,'x',$3)",
    )
    .bind(id)
    .bind(format!("{id}@example.invalid"))
    .bind(balance)
    .execute(pool)
    .await
    .unwrap();
    id
}

pub(super) async fn seed_admin(pool: &PgPool) -> i64 {
    db_query(
        "INSERT INTO admin_users(email,email_normalized,password_hash) \
         VALUES('admin@example.invalid','admin@example.invalid','x') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap()
    .get::<i64, _>("id")
}

pub(super) async fn seed_plan(
    pool: &PgPool,
    slug: &str,
    traffic: i64,
    prices: &[(&str, i64)],
) -> Uuid {
    let id = Uuid::new_v4();
    db_query(
        "INSERT INTO plans(id,slug,name,interval_days,price_minor,traffic_limit_bytes,reset_traffic_method) \
         VALUES($1,$2,$2,30,1000,$3,1)",
    )
    .bind(id)
    .bind(slug)
    .bind(traffic)
    .execute(pool)
    .await
    .unwrap();
    for (period, amount) in prices {
        db_query("INSERT INTO plan_prices(plan_id,period,amount_minor) VALUES($1,$2,$3)")
            .bind(id)
            .bind(*period)
            .bind(*amount)
            .execute(pool)
            .await
            .unwrap();
    }
    id
}

fn request(user: Uuid, plan: Uuid, period: &str, key: &str, coupon: Option<&str>) -> CreateOrder {
    CreateOrder {
        user_id: user,
        plan_id: plan,
        period: period.to_owned(),
        coupon_code: coupon.map(str::to_owned),
        idempotency_key: key.to_owned(),
    }
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    db_query(sql)
        .fetch_one(pool)
        .await
        .unwrap()
        .get::<i64, _>("n")
}

fn trade_no(order: &Value) -> String {
    order["trade_no"].as_str().unwrap().to_owned()
}

async fn pay(pool: &PgPool, trade: &str) -> Result<Value, CommerceError> {
    act_order(pool, trade, None, "paid", None, None, None, None).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_concurrent_settlement_credits_once() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = seed_user(&pool, 0).await;
    let plan = seed_plan(&pool, "basic", 1000, &[("monthly", 500)]).await;
    let order = create_order(&pool, request(user, plan, "monthly", "k1", None))
        .await
        .unwrap();
    let trade = trade_no(&order);

    let mut handles = Vec::new();
    for _ in 0..PRIMARY_CONNECTIONS {
        let pool = pool.clone();
        let trade = trade.clone();
        handles.push(tokio::spawn(async move { pay(&pool, &trade).await }));
    }
    for handle in handles {
        let result = handle.await.unwrap().unwrap();
        assert_eq!(result["status"], "paid");
    }
    assert_eq!(
        count(
            &pool,
            "SELECT count(*)::bigint AS n FROM subscriptions WHERE order_id IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*)::bigint AS n FROM audit_events WHERE action='order.paid'"
        )
        .await,
        1
    );
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_create_is_idempotent_and_rolls_back() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = seed_user(&pool, 300).await;
    let plan = seed_plan(&pool, "basic", 1000, &[("monthly", 1000)]).await;

    let first = create_order(&pool, request(user, plan, "monthly", "same", None))
        .await
        .unwrap();
    let replay = create_order(&pool, request(user, plan, "monthly", "same", None))
        .await
        .unwrap();
    assert_eq!(first["trade_no"], replay["trade_no"]);
    assert_eq!(first["amount_minor"], 700);
    let mismatch = create_order(&pool, request(user, plan, "monthly", "same", Some("X"))).await;
    assert_eq!(mismatch.unwrap_err().code(), "idempotency_payload_mismatch");
    assert_eq!(
        count(&pool, "SELECT count(*)::bigint AS n FROM orders").await,
        1
    );
    assert_eq!(
        count(&pool, "SELECT count(*)::bigint AS n FROM wallet_entries").await,
        1,
        "replay must not reserve the balance again"
    );

    // Cancelling gives the reservation back exactly once.
    let cancelled = act_order(
        &pool,
        &trade_no(&first),
        None,
        "cancel",
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    act_order(
        &pool,
        &trade_no(&first),
        None,
        "cancel",
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let balance: i64 = db_query("SELECT balance_minor FROM users WHERE id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("balance_minor");
    assert_eq!(balance, 300);

    // A failure after the balance was reserved (inactive coupon) rolls everything back.
    db_query("INSERT INTO coupons(id,code,kind,value,is_active) VALUES($1,'OFF','fixed',1,false)")
        .bind(Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap();
    let before = count(&pool, "SELECT count(*)::bigint AS n FROM wallet_entries").await;
    let failed = create_order(&pool, request(user, plan, "monthly", "k2", Some("OFF"))).await;
    assert_eq!(failed.unwrap_err().code(), "coupon_inactive");
    let balance: i64 = db_query("SELECT balance_minor FROM users WHERE id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("balance_minor");
    assert_eq!(balance, 300);
    assert_eq!(
        count(&pool, "SELECT count(*)::bigint AS n FROM wallet_entries").await,
        before
    );
    assert_eq!(
        count(&pool, "SELECT count(*)::bigint AS n FROM orders").await,
        1
    );
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_tenants_are_isolated() {
    let (admin, schema, pool_a, pool_b, _) = domain_env().await;
    let user_a = seed_user(&pool_a, 0).await;
    let plan_a = seed_plan(&pool_a, "basic", 1000, &[("monthly", 500)]).await;
    let user_b = seed_user(&pool_b, 0).await;
    let order = create_order(&pool_a, request(user_a, plan_a, "monthly", "k", None))
        .await
        .unwrap();

    let foreign_pay = pay(&pool_b, &trade_no(&order)).await.unwrap_err();
    assert_eq!(foreign_pay.code(), "order_not_found");
    let foreign_plan = create_order(&pool_b, request(user_b, plan_a, "monthly", "k", None))
        .await
        .unwrap_err();
    assert_eq!(foreign_plan.code(), "plan_not_found");
    let foreign_user = create_order(&pool_b, request(user_a, plan_a, "monthly", "k", None))
        .await
        .unwrap_err();
    assert_eq!(foreign_user.code(), "user_not_found");
    assert_eq!(
        count(&pool_b, "SELECT count(*)::bigint AS n FROM orders").await,
        0
    );
    drop_env(admin, schema, vec![pool_a, pool_b]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_settlement_uses_frozen_snapshot_and_onetime_is_lifetime() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = seed_user(&pool, 0).await;
    let plan = seed_plan(&pool, "life", 1000, &[("onetime", 900), ("monthly", 100)]).await;
    let order = create_order(&pool, request(user, plan, "onetime", "k", None))
        .await
        .unwrap();
    // Live plan terms change after the order was created.
    db_query("UPDATE plans SET traffic_limit_bytes = 1, is_active = false WHERE id=$1")
        .bind(plan)
        .execute(&pool)
        .await
        .unwrap();
    pay(&pool, &trade_no(&order)).await.unwrap();
    let row = db_query(
        "SELECT lifetime, ends_at IS NULL AS open_ended, traffic_limit_bytes FROM subscriptions",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(row.get::<bool, _>("lifetime"));
    assert!(row.get::<bool, _>("open_ended"));
    assert_eq!(row.get::<i64, _>("traffic_limit_bytes"), 1000);
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_upgrade_credit_is_frozen_at_creation() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = seed_user(&pool, 0).await;
    let small = seed_plan(&pool, "small", 1000, &[("yearly", 1200)]).await;
    let big = seed_plan(&pool, "big", 2000, &[("monthly", 2000)]).await;
    let first = create_order(&pool, request(user, small, "yearly", "a", None))
        .await
        .unwrap();
    pay(&pool, &trade_no(&first)).await.unwrap();

    let upgrade = create_order(&pool, request(user, big, "monthly", "b", None))
        .await
        .unwrap();
    let frozen: i64 = db_query("SELECT surplus_credit_minor FROM orders WHERE trade_no=$1")
        .bind(trade_no(&upgrade))
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("surplus_credit_minor");
    assert!(
        frozen > 1100 && frozen <= 1200,
        "almost a full year remains"
    );
    assert_eq!(upgrade["amount_minor"].as_i64().unwrap(), 2000 - frozen);

    // Time passes before payment; the credit must not be recomputed.
    db_query("UPDATE subscriptions SET starts_at = starts_at - interval '6 months', ends_at = ends_at - interval '6 months'")
        .execute(&pool)
        .await
        .unwrap();
    pay(&pool, &trade_no(&upgrade)).await.unwrap();
    let still: i64 = db_query("SELECT surplus_credit_minor FROM orders WHERE trade_no=$1")
        .bind(trade_no(&upgrade))
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("surplus_credit_minor");
    assert_eq!(still, frozen);
    let balance: i64 = db_query("SELECT balance_minor FROM users WHERE id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("balance_minor");
    assert_eq!(balance, 0, "credit smaller than the price leaves no excess");
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_refund_returns_balance_and_guards_consumption() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = seed_user(&pool, 300).await;
    // Refund audit rows reference an admin of the same tenant; the tenant
    // parent trigger rejects an actor id that does not exist in this tenant.
    let admin_id = seed_admin(&pool).await;
    let plan = seed_plan(&pool, "basic", 1000, &[("monthly", 1000)]).await;
    let order = create_order(&pool, request(user, plan, "monthly", "k", None))
        .await
        .unwrap();
    let trade = trade_no(&order);
    pay(&pool, &trade).await.unwrap();

    // Traffic burned after purchase blocks the refund.
    db_query("UPDATE users SET traffic_used_bytes=5, traffic_up_bytes=5 WHERE id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    let blocked = act_order(
        &pool,
        &trade,
        None,
        "refund",
        Some(admin_id),
        None,
        Some(700),
        Some("r1"),
    )
    .await
    .unwrap_err();
    assert_eq!(blocked.code(), "refund_entitlement_consumed");
    db_query("UPDATE users SET traffic_used_bytes=0, traffic_up_bytes=0 WHERE id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();

    let too_much = act_order(
        &pool,
        &trade,
        None,
        "refund",
        Some(admin_id),
        None,
        Some(701),
        Some("r1"),
    )
    .await
    .unwrap_err();
    assert_eq!(too_much.code(), "refund_amount_exceeds_cash");
    let refunded = act_order(
        &pool,
        &trade,
        None,
        "refund",
        Some(admin_id),
        None,
        Some(700),
        Some("r1"),
    )
    .await
    .unwrap();
    assert_eq!(refunded["status"], "refunded");
    let replay = act_order(
        &pool,
        &trade,
        None,
        "refund",
        Some(admin_id),
        None,
        Some(700),
        Some("r1"),
    )
    .await
    .unwrap();
    assert_eq!(replay["status"], "refunded");
    let other_key = act_order(
        &pool,
        &trade,
        None,
        "refund",
        Some(admin_id),
        None,
        Some(700),
        Some("r2"),
    )
    .await
    .unwrap_err();
    assert_eq!(other_key.code(), "refund_already_processed");

    let balance: i64 = db_query("SELECT balance_minor FROM users WHERE id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("balance_minor");
    assert_eq!(balance, 300, "wallet-funded part comes back");
    assert_eq!(
        count(
            &pool,
            "SELECT count(*)::bigint AS n FROM wallet_entries WHERE reason='order_refund_balance' AND delta_minor=300"
        )
        .await,
        1
    );
    let current: Option<Uuid> = db_query("SELECT current_plan_id FROM users WHERE id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("current_plan_id");
    assert_eq!(current, None);
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_capacity_counts_users_not_orders() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let plan = seed_plan(&pool, "tiny", 1000, &[("monthly", 100)]).await;
    db_query("UPDATE plans SET capacity_limit = 1 WHERE id=$1")
        .bind(plan)
        .execute(&pool)
        .await
        .unwrap();
    let first = seed_user(&pool, 0).await;
    let second = seed_user(&pool, 0).await;
    let order = create_order(&pool, request(first, plan, "monthly", "k1", None))
        .await
        .unwrap();
    // A pending order for the same user must not need a second seat.
    let replay = create_order(&pool, request(first, plan, "monthly", "k1", None))
        .await
        .unwrap();
    assert_eq!(order["trade_no"], replay["trade_no"]);
    let full = create_order(&pool, request(second, plan, "monthly", "k2", None))
        .await
        .unwrap_err();
    assert_eq!(full.code(), "plan_capacity_exhausted");
    // Once the first user pays, renewing does not need another seat either.
    pay(&pool, &trade_no(&order)).await.unwrap();
    let renew = create_order(&pool, request(first, plan, "monthly", "k3", None))
        .await
        .unwrap();
    assert_eq!(renew["status"], "pending");
    drop_env(admin, schema, vec![pool, other]).await;
}

/// A failed migration must leave the schema exactly at version 11: no new
/// column, no new table, and no baseline adoption receipt.
async fn assert_legacy_rollback(pool: &PgPool) {
    let marker: i64 = db_query(
        "SELECT (value->>'version')::bigint AS version FROM app_settings WHERE key='schema'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
    .get("version");
    assert_eq!(marker, 11, "schema marker must stay at 11 after a failure");

    let column: i64 = db_query(
        "SELECT count(*)::bigint AS n FROM information_schema.columns \
         WHERE table_schema=current_schema() AND table_name='users' AND column_name='traffic_up_bytes'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
    .get("n");
    assert_eq!(column, 0, "new users column must be rolled back");

    let plan_prices_gone: bool = db_query("SELECT to_regclass('plan_prices') IS NULL AS gone")
        .fetch_one(pool)
        .await
        .unwrap()
        .get("gone");
    assert!(plan_prices_gone, "plan_prices must be rolled back");

    let ledger_gone: bool = db_query("SELECT to_regclass('schema_migrations') IS NULL AS gone")
        .fetch_one(pool)
        .await
        .unwrap()
        .get("gone");
    assert!(
        ledger_gone,
        "the baseline adoption receipt must roll back with the failed migration"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_migration_backfills_legacy_twelve_and_enforces_tenant_scope() {
    let url = test_database_url();
    let admin = admin_pool(&url).await;
    let schema = create_schema(&admin).await;
    let default_tenant = Uuid::parse_str(DEFAULT_TENANT_ID).unwrap();
    let pool_a = commerce_pool(&url, &schema, Some(default_tenant)).await;
    seed_legacy_11(&pool_a).await;

    // Two tenants share every business key; only tenant scoping keeps them apart.
    let other_tenant = Uuid::new_v4();
    db_query("INSERT INTO tenants(id,slug,name) VALUES($1,'other','Other tenant')")
        .bind(other_tenant)
        .execute(&pool_a)
        .await
        .unwrap();
    let pool_b = commerce_pool(&url, &schema, Some(other_tenant)).await;
    let a = seed_tenant(&pool_a, "a").await;
    let b = seed_tenant(&pool_b, "b").await;
    let ledger_rows: i64 = db_query("SELECT count(*)::bigint AS n FROM traffic_ledger_entries")
        .fetch_one(&pool_a)
        .await
        .unwrap()
        .get("n");
    assert_eq!(ledger_rows, 0, "the legacy seed carries no traffic");

    // The legacy schema has no ledger, so baseline adoption verifies the frozen
    // sources before 0012 is applied on top.
    run_migrations(&pool_a, true).await.unwrap();
    assert_eq!(
        validate_migration_history(&pool_a).await.unwrap(),
        TARGET_SCHEMA_VERSION
    );

    let recorded: i64 = db_query("SELECT count(*)::bigint AS n FROM schema_migrations")
        .fetch_one(&pool_a)
        .await
        .unwrap()
        .get("n");
    assert_eq!(
        recorded, TARGET_SCHEMA_VERSION,
        "ledger must record every migration"
    );
    let adopted: i64 =
        db_query("SELECT count(*)::bigint AS n FROM schema_migrations WHERE origin='adopted'")
            .fetch_one(&pool_a)
            .await
            .unwrap()
            .get("n");
    assert_eq!(adopted, 11, "the eleven legacy migrations are adopted");
    let applied: i64 =
        db_query("SELECT count(*)::bigint AS n FROM schema_migrations WHERE origin='applied'")
            .fetch_one(&pool_a)
            .await
            .unwrap()
            .get("n");
    assert_eq!(
        applied,
        CURRENT_SCHEMA_VERSION - 11,
        "only 0012 onwards are freshly applied"
    );

    for (pool, seeded) in [(&pool_a, &a), (&pool_b, &b)] {
        // Plan prices are derived from the historical interval, not invented.
        let price_count: i64 = db_query("SELECT count(*)::bigint AS n FROM plan_prices")
            .fetch_one(pool)
            .await
            .unwrap()
            .get("n");
        assert_eq!(price_count, 2);
        let monthly: i64 =
            db_query("SELECT amount_minor FROM plan_prices WHERE plan_id=$1 AND period='monthly'")
                .bind(seeded.plan_monthly)
                .fetch_one(pool)
                .await
                .unwrap()
                .get("amount_minor");
        assert_eq!(monthly, 1000);
        let quarterly: i64 = db_query(
            "SELECT amount_minor FROM plan_prices WHERE plan_id=$1 AND period='quarterly'",
        )
        .bind(seeded.plan_quarterly)
        .fetch_one(pool)
        .await
        .unwrap()
        .get("amount_minor");
        assert_eq!(quarterly, 2710);
        // Compatibility ids exist, but their values are sequence-generated and
        // deliberately not asserted to be contiguous per tenant.
        let plan_compat: i64 =
            db_query("SELECT count(*)::bigint AS n FROM plans WHERE compat_plan_id IS NOT NULL")
                .fetch_one(pool)
                .await
                .unwrap()
                .get("n");
        assert_eq!(plan_compat, 2);
        let order_compat: i64 =
            db_query("SELECT count(*)::bigint AS n FROM orders WHERE compat_order_id IS NOT NULL")
                .fetch_one(pool)
                .await
                .unwrap()
                .get("n");
        assert_eq!(order_compat, 1);
        // The active legacy subscription backfills the current plan.
        let current: Option<Uuid> = db_query("SELECT current_plan_id FROM users WHERE id=$1")
            .bind(seeded.user)
            .fetch_one(pool)
            .await
            .unwrap()
            .get("current_plan_id");
        assert_eq!(current, Some(seeded.plan_monthly));
        // The historical paid order keeps its exact cash amount and is marked
        // unverified rather than silently re-priced from the plan table.
        let row = db_query(
            "SELECT price_snapshot->>'source' AS source, \
             (price_snapshot->>'cash_amount_minor')::bigint AS cash FROM orders WHERE id=$1",
        )
        .bind(seeded.order)
        .fetch_one(pool)
        .await
        .unwrap();
        let source: String = row.get("source");
        let cash: i64 = row.get("cash");
        assert_eq!(source, "legacy_unverified");
        assert_eq!(cash, 999);
        assert_ne!(
            cash, 1000,
            "the surviving amount must not be the current price"
        );
    }

    // Cross-tenant parent references are refused by the composite foreign keys
    // and the tenant_match triggers, never silently accepted.
    let foreign_insert = db_query(
        "INSERT INTO orders(id,user_id,plan_id,trade_no,amount_minor,status) \
         VALUES($1,$2,$3,'T-CROSS-1',1,'pending')",
    )
    .bind(Uuid::new_v4())
    .bind(b.user)
    .bind(a.plan_monthly)
    .execute(&pool_b)
    .await;
    assert_sqlstate(
        &foreign_insert.unwrap_err(),
        &["23503", "42501"],
        "order pointing at another tenant's plan",
    );

    // Rebinding a row onto a foreign parent is refused as well. (A direct update
    // of orders.plan_id is additionally blocked by the order_price_immutable
    // trigger, so the composite key itself is exercised through current_plan_id.)
    let foreign_update = db_query("UPDATE users SET current_plan_id=$1 WHERE id=$2")
        .bind(a.plan_monthly)
        .bind(b.user)
        .execute(&pool_b)
        .await;
    assert_sqlstate(
        &foreign_update.unwrap_err(),
        &["23503", "42501"],
        "user rebound onto another tenant's plan",
    );

    let price_foreign =
        db_query("INSERT INTO plan_prices(plan_id,period,amount_minor) VALUES($1,'monthly',1)")
            .bind(a.plan_monthly)
            .execute(&pool_b)
            .await;
    assert_sqlstate(
        &price_foreign.unwrap_err(),
        &["23503", "42501"],
        "plan_prices pointing at another tenant's plan",
    );

    // Lifetime subscriptions: only "lifetime with no end" is legal.
    db_query(
        "INSERT INTO subscriptions(id,user_id,plan_id,status,starts_at,ends_at,lifetime) \
         VALUES($1,$2,$3,'active',now(),NULL,true)",
    )
    .bind(Uuid::new_v4())
    .bind(a.user)
    .bind(a.plan_monthly)
    .execute(&pool_a)
    .await
    .unwrap();

    let missing_end = db_query(
        "INSERT INTO subscriptions(id,user_id,plan_id,status,starts_at,ends_at,lifetime) \
         VALUES($1,$2,$3,'active',now(),NULL,false)",
    )
    .bind(Uuid::new_v4())
    .bind(a.user)
    .bind(a.plan_monthly)
    .execute(&pool_a)
    .await;
    assert_sqlstate(
        &missing_end.unwrap_err(),
        &["23514"],
        "non-lifetime subscription without an end date",
    );

    let dated_lifetime = db_query(
        "INSERT INTO subscriptions(id,user_id,plan_id,status,starts_at,ends_at,lifetime) \
         VALUES($1,$2,$3,'active',now(),now() + interval '1 day',true)",
    )
    .bind(Uuid::new_v4())
    .bind(a.user)
    .bind(a.plan_monthly)
    .execute(&pool_a)
    .await;
    assert_sqlstate(
        &dated_lifetime.unwrap_err(),
        &["23514"],
        "lifetime subscription carrying an end date",
    );

    // Without a tenant binding every new table reads empty and writes fail closed.
    let pool_none = commerce_pool(&url, &schema, None).await;
    for table in ["plan_prices", "wallet_entries", "traffic_reset_logs"] {
        let visible: i64 = db_query(&format!("SELECT count(*)::bigint AS n FROM {table}"))
            .fetch_one(&pool_none)
            .await
            .unwrap()
            .get("n");
        assert_eq!(
            visible, 0,
            "{table} must be invisible without a tenant binding"
        );
    }
    let no_tenant_price =
        db_query("INSERT INTO plan_prices(plan_id,period,amount_minor) VALUES($1,'monthly',1)")
            .bind(a.plan_monthly)
            .execute(&pool_none)
            .await;
    assert_sqlstate(
        &no_tenant_price.unwrap_err(),
        &["42501"],
        "plan_prices insert without a tenant binding",
    );
    let no_tenant_wallet = db_query(
        "INSERT INTO wallet_entries(user_id,wallet,delta_minor,balance_after_minor,reason,idempotency_key) \
         VALUES($1,'balance',1,1,'no-tenant','no-tenant')",
    )
    .bind(a.user)
    .execute(&pool_none)
    .await;
    assert_sqlstate(
        &no_tenant_wallet.unwrap_err(),
        &["42501"],
        "wallet_entries insert without a tenant binding",
    );

    // A repeated run is a no-op: the ledger already matches the target version.
    let prices_before: i64 = db_query("SELECT count(*)::bigint AS n FROM plan_prices")
        .fetch_one(&pool_a)
        .await
        .unwrap()
        .get("n");
    run_migrations(&pool_a, false).await.unwrap();
    let prices_after: i64 = db_query("SELECT count(*)::bigint AS n FROM plan_prices")
        .fetch_one(&pool_a)
        .await
        .unwrap()
        .get("n");
    assert_eq!(
        prices_before, prices_after,
        "re-running must not add side effects"
    );
    assert_eq!(
        validate_migration_history(&pool_a).await.unwrap(),
        TARGET_SCHEMA_VERSION
    );

    for pool in [pool_b, pool_none, pool_a] {
        pool.close().await;
    }
    db_query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_commerce_migration_rolls_back_failed_legacy_mapping() {
    let url = test_database_url();
    let admin = admin_pool(&url).await;
    let default_tenant = Uuid::parse_str(DEFAULT_TENANT_ID).unwrap();

    // Scenario 1: a legacy plan interval that maps to no billing period aborts
    // 0012. The migration refuses to guess "onetime" or prorate the amount.
    let schema_one = create_schema(&admin).await;
    let pool_a = commerce_pool(&url, &schema_one, Some(default_tenant)).await;
    seed_legacy_11(&pool_a).await;
    let other_tenant = Uuid::new_v4();
    db_query("INSERT INTO tenants(id,slug,name) VALUES($1,'other','Other tenant')")
        .bind(other_tenant)
        .execute(&pool_a)
        .await
        .unwrap();
    let pool_b = commerce_pool(&url, &schema_one, Some(other_tenant)).await;

    let good_user = Uuid::new_v4();
    db_query(
        "INSERT INTO users(id,email,email_normalized,password_hash,compat_user_id) \
         VALUES($1,'good@example.invalid','good@example.invalid','x',7)",
    )
    .bind(good_user)
    .execute(&pool_a)
    .await
    .unwrap();
    let good_order = Uuid::new_v4();
    db_query(
        "INSERT INTO orders(id,user_id,trade_no,amount_minor,status) VALUES($1,$2,'T-A',100,'paid')",
    )
    .bind(good_order)
    .bind(good_user)
    .execute(&pool_a)
    .await
    .unwrap();
    db_query(
        "INSERT INTO plans(id,slug,name,interval_days,price_minor) VALUES($1,'odd','Odd',17,500)",
    )
    .bind(Uuid::new_v4())
    .execute(&pool_b)
    .await
    .unwrap();

    let error = run_migrations(&pool_a, true).await.unwrap_err();
    eprintln!("scenario 1 expected failure: {error}");

    assert_legacy_rollback(&pool_a).await;
    let users_kept: i64 = db_query("SELECT count(*)::bigint AS n FROM users")
        .fetch_one(&pool_a)
        .await
        .unwrap()
        .get("n");
    assert_eq!(
        users_kept, 1,
        "original tenant rows must survive the rollback"
    );
    let orders_kept: i64 = db_query("SELECT count(*)::bigint AS n FROM orders")
        .fetch_one(&pool_a)
        .await
        .unwrap()
        .get("n");
    assert_eq!(orders_kept, 1);
    let bad_plan_kept: i64 = db_query("SELECT count(*)::bigint AS n FROM plans")
        .fetch_one(&pool_b)
        .await
        .unwrap()
        .get("n");
    assert_eq!(bad_plan_kept, 1);

    for pool in [pool_b, pool_a] {
        pool.close().await;
    }

    // Scenario 2: a legacy traffic counter with no matching ledger row cannot be
    // split into directions, so the migration fails closed and rolls back too.
    let schema_two = create_schema(&admin).await;
    let pool = commerce_pool(&url, &schema_two, Some(default_tenant)).await;
    seed_legacy_11(&pool).await;
    let drift_user = Uuid::new_v4();
    db_query(
        "INSERT INTO users(id,email,email_normalized,password_hash,traffic_used_bytes) \
         VALUES($1,'drift@example.invalid','drift@example.invalid','x',77)",
    )
    .bind(drift_user)
    .execute(&pool)
    .await
    .unwrap();

    let error = run_migrations(&pool, true).await.unwrap_err();
    eprintln!("scenario 2 expected failure: {error}");

    assert_legacy_rollback(&pool).await;
    let used: i64 = db_query("SELECT traffic_used_bytes FROM users WHERE id=$1")
        .bind(drift_user)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("traffic_used_bytes");
    assert_eq!(used, 77, "the unmappable counter must remain untouched");

    pool.close().await;

    for schema in [&schema_one, &schema_two] {
        db_query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&admin)
            .await
            .unwrap();
    }
    admin.close().await;
}

#[test]
fn order_http_period_and_status_mapping() {
    assert_eq!(order_canonical_period("month_price"), Some("monthly"));
    assert_eq!(order_canonical_period("yearly"), Some("yearly"));
    assert_eq!(order_canonical_period("reset_price"), Some("reset_traffic"));
    assert_eq!(order_canonical_period("bogus"), None);
    assert_eq!(order_legacy_period("half_yearly"), "half_year_price");
    assert_eq!(order_legacy_status("pending"), 0);
    assert_eq!(order_legacy_status("cancelled"), 2);
    assert_eq!(order_legacy_status("paid"), 3);
}

#[test]
fn order_http_error_status_mapping() {
    assert_eq!(
        order_error_status(&CommerceError::Invalid("period_invalid")),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        order_error_status(&CommerceError::Conflict("pending_order_exists")),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        admin_order_error_status(&CommerceError::NotFound("order_not_found")),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        admin_order_error_status(&CommerceError::Conflict("order_state_not_actionable")),
        StatusCode::CONFLICT
    );
    assert_eq!(
        admin_order_error_status(&CommerceError::Invalid("order_action_invalid")),
        StatusCode::BAD_REQUEST
    );
}
