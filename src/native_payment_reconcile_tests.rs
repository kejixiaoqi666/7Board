//! Reconciliation contracts against disposable PostgreSQL and a loopback-only gateway.
//! Gate supplies a fresh in-memory SEVENBOARD_PAY_RECON_TEST for HTTP handlers.
//! No real payment credentials are read; the random gateway key exists only in process memory.
use super::super::admin_notice_tests::{second_admin, session, state};
use super::super::admin_plugin_tests::http_request;
use super::super::commerce::{CreateOrder, act_order};
use super::super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::super::payment_reconcile;
use super::super::payments::reconcile::reconcile_order;
use super::*;
use axum::{Json, Router, extract::OriginalUri, routing::get};
use futures_util::FutureExt;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::net::TcpListener;

struct TaskGuard(tokio::task::JoinHandle<()>);
impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone)]
struct GatewayReply {
    status: StatusCode,
    body: Value,
    delay: Duration,
}

struct Gateway {
    base: String,
    replies: Arc<Mutex<BTreeMap<String, GatewayReply>>>,
    hits: Arc<AtomicUsize>,
    _server: TaskGuard,
    secret: String,
    references: Arc<Mutex<BTreeMap<String, String>>>,
}

impl Gateway {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let replies = Arc::new(Mutex::new(BTreeMap::<String, GatewayReply>::new()));
        let hits = Arc::new(AtomicUsize::new(0));
        let secret = Uuid::new_v4().simple().to_string();
        let (shared, calls) = (replies.clone(), hits.clone());
        let app = Router::new().fallback(get(
            move |OriginalUri(uri): OriginalUri, headers: HeaderMap| {
                let (shared, calls) = (shared.clone(), calls.clone());
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    // Never include the header or ephemeral key in assertion output.
                    let authorized = headers
                        .get("authorization")
                        .and_then(|h| h.to_str().ok())
                        .is_some_and(|h| {
                            h.strip_prefix("Bearer ")
                                .is_some_and(|value| !value.is_empty())
                        });
                    if !authorized {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error":"unauthorized"})),
                        );
                    }
                    let target = uri.to_string();
                    let parsed = url::Url::parse(&format!("http://127.0.0.1{target}")).unwrap();
                    let params: BTreeMap<String, String> =
                        parsed.query_pairs().into_owned().collect();
                    if uri.path() == "/v1/checkout/sessions" {
                        assert_eq!(params.get("limit").map(String::as_str), Some("100"));
                        assert!(params.contains_key("created[gte]"));
                        assert!(params.contains_key("created[lte]"));
                        assert!(
                            params
                                .get("payment_link")
                                .is_some_and(|id| id.starts_with("plink_"))
                        );
                    }
                    let page_key = format!(
                        "sessions|{}|{}",
                        params
                            .get("payment_link")
                            .map(String::as_str)
                            .unwrap_or_default(),
                        params
                            .get("starting_after")
                            .map(String::as_str)
                            .unwrap_or_default()
                    );
                    let reply = {
                        let replies = shared.lock().unwrap();
                        let paginated = if uri.path() == "/v1/checkout/sessions" {
                            let prefix = format!(
                                "sessions|{}|",
                                params
                                    .get("payment_link")
                                    .map(String::as_str)
                                    .unwrap_or_default()
                            );
                            if replies.keys().any(|key| key.starts_with(&prefix)) {
                                // A wrong/missing cursor must fail, never fall back to the first page.
                                Some(replies.get(&page_key).cloned().unwrap_or(GatewayReply {
                                    status: StatusCode::BAD_REQUEST,
                                    body: json!({"error":"unexpected_cursor"}),
                                    delay: Duration::ZERO,
                                }))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        paginated.or_else(|| {
                            replies
                                .iter()
                                .filter(|(key, _)| {
                                    !key.starts_with("sessions|")
                                        && target.contains(&key.replace('-', "_"))
                                })
                                .max_by_key(|(key, _)| key.len())
                                .map(|(_, reply)| reply.clone())
                        })
                    };
                    match reply {
                        Some(reply) => {
                            tokio::time::sleep(reply.delay).await;
                            (reply.status, Json(reply.body))
                        }
                        None => (
                            StatusCode::OK,
                            Json(json!({"object":"list","data":[],"has_more":false})),
                        ),
                    }
                }
            },
        ));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base,
            replies,
            hits,
            _server: TaskGuard(task),
            secret,
            references: Arc::default(),
        }
    }

    fn respond(&self, trade: &str, paid: bool, amount: i64, currency: &str) {
        let suffix = trade.replace('-', "_");
        let link = format!("plink_{suffix}");
        let reference = self.references.lock().unwrap().get(trade).unwrap().clone();
        let mut replies = self.replies.lock().unwrap();
        replies.insert(
            format!("/v1/payment_links/{link}"),
            GatewayReply {
                status: StatusCode::OK,
                body: json!({"id":link,"url":"https://checkout.example.invalid/test"}),
                delay: Duration::ZERO,
            },
        );
        replies.insert(
            trade.to_owned(),
            GatewayReply {
                status: StatusCode::OK,
                body: json!({"object":"list","data":[{
                "id":format!("cs_{suffix}"), "object":"checkout.session",
                "client_reference_id":reference, "payment_intent":format!("pi_{suffix}"),
                "payment_link":link,"created":unix_now(),"mode":"payment",
                "amount_total":amount, "currency":currency,
                "payment_status":if paid { "paid" } else { "unpaid" },
                "status":if paid { "complete" } else { "open" }
            }],"has_more":false}),
                delay: Duration::ZERO,
            },
        );
    }
}

async fn start_admin(pool: &PgPool) -> (u16, TaskGuard) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // The same router is nested by production beneath its configured secure prefix.
    let app = Router::new()
        .nest("/api/v2/reconciletest", payment_reconcile::router())
        .with_state(state(pool));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, TaskGuard(task))
}

async fn api(
    port: u16,
    action: &str,
    headers: &HeaderMap,
    body: Option<Value>,
) -> (StatusCode, Value) {
    tokio::time::timeout(
        Duration::from_secs(15),
        http_request(
            port,
            &format!("/api/v2/reconciletest/order/{action}"),
            headers,
            body,
        ),
    )
    .await
    .expect("administrator HTTP request must be bounded")
}

async fn one(port: u16, headers: &HeaderMap, trade: &str) -> Value {
    let (status, body) = api(port, "reconcile", headers, Some(json!({"trade_no":trade}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["trade_no"], trade, "{body}");
    assert!(
        body["data"]["result"].is_string(),
        "per-order result is required: {body}"
    );
    body["data"].clone()
}

async fn order_snapshot(pool: &PgPool, trade: &str) -> Value {
    let row = db_query("SELECT id,user_id,status,paid_at IS NOT NULL AS paid,settled_at IS NOT NULL AS settled FROM orders WHERE trade_no=$1")
        .bind(trade).fetch_one(pool).await.unwrap();
    let id: Uuid = row.get("id");
    let user: Uuid = row.get("user_id");
    let sub = db_query("SELECT count(*)::bigint AS n FROM subscriptions WHERE order_id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        .get::<i64, _>("n");
    let paid_audit = db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE action='order.paid' AND resource_id=$1")
        .bind(id.to_string()).fetch_one(pool).await.unwrap().get::<i64,_>("n");
    let attempts = db_query("SELECT count(*)::bigint AS n FROM payment_attempts WHERE order_id=$1 AND status='succeeded'")
        .bind(id).fetch_one(pool).await.unwrap().get::<i64,_>("n");
    let owner =
        db_query("SELECT current_plan_id,traffic_limit_bytes,balance_minor FROM users WHERE id=$1")
            .bind(user)
            .fetch_one(pool)
            .await
            .unwrap();
    json!({"status":row.get::<String,_>("status"),"paid":row.get::<bool,_>("paid"),
        "settled":row.get::<bool,_>("settled"),"subscriptions":sub,"paid_audits":paid_audit,
        "succeeded_attempts":attempts,"plan":owner.get::<Option<Uuid>,_>("current_plan_id"),
        "traffic":owner.get::<i64,_>("traffic_limit_bytes"),"balance":owner.get::<i64,_>("balance_minor")})
}

async fn make_order(pool: &PgPool, gateway: &Gateway, plan: Uuid, key: &str) -> (String, Uuid) {
    let user = seed_user(pool, 0).await;
    let order = create_order(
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
    .unwrap();
    let trade = order["trade_no"].as_str().unwrap().to_owned();
    let payment = Uuid::new_v4();
    db_query("INSERT INTO payments(id,name,driver,config,enable,handling_fee_fixed) VALUES($1,$2,'Stripe',$3,true,50)")
        .bind(payment).bind(key).bind(json!({"checkout_url":"https://checkout.example.invalid/test",
            "currency":"CNY","secret_ref":"env:SEVENBOARD_PAY_RECON_TEST",
            "api_secret_ref":"env:SEVENBOARD_PAY_RECON_TEST","api_base":gateway.base,
            "payment_link_id":format!("plink_{}",trade.replace('-',"_"))}))
        .execute(pool).await.unwrap();
    let compat = db_query("SELECT compat_payment_id FROM payments WHERE id=$1")
        .bind(payment)
        .fetch_one(pool)
        .await
        .unwrap()
        .get::<i64, _>("compat_payment_id");
    let resolver = |reference: &str| {
        (reference == "env:SEVENBOARD_PAY_RECON_TEST").then(|| gateway.secret.clone())
    };
    let (_, checkout) = create_checkout(pool, user, &trade, Some(compat), &resolver)
        .await
        .unwrap();
    let checkout = url::Url::parse(checkout.as_str().unwrap()).unwrap();
    let reference = checkout
        .query_pairs()
        .find(|(key, _)| key == "client_reference_id")
        .unwrap()
        .1
        .into_owned();
    gateway
        .references
        .lock()
        .unwrap()
        .insert(trade.clone(), reference);
    db_query("UPDATE orders SET created_at=now()-interval '20 minutes',expires_at=now()+interval '1 hour' WHERE trade_no=$1")
        .bind(&trade).execute(pool).await.unwrap();
    (trade, user)
}

struct Fixture {
    pool: PgPool,
    gateway: Gateway,
    port: u16,
    owner: HeaderMap,
    viewer: HeaderMap,
    user_session: HeaderMap,
    admin: i64,
    plan: Uuid,
    _server: TaskGuard,
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let gateway = Gateway::start().await;
        let admin = seed_admin(&pool).await;
        let owner = session(
            &pool,
            admin,
            &Uuid::new_v4().to_string(),
            json!(["orders.manage"]),
        )
        .await;
        let viewer = session(
            &pool,
            second_admin(&pool, "reconcile-viewer@example.invalid").await,
            &Uuid::new_v4().to_string(),
            json!(["plans.manage"]),
        )
        .await;
        let user = seed_user(&pool, 0).await;
        let token = Uuid::new_v4().to_string();
        db_query("INSERT INTO user_sessions(id,user_id,token_hash,expires_at) VALUES($1,$2,$3,now()+interval '1 hour')")
            .bind(Uuid::new_v4()).bind(user).bind(Sha256::digest(token.as_bytes()).to_vec())
            .execute(&pool).await.unwrap();
        let mut user_session = HeaderMap::new();
        user_session.insert("authorization", format!("Bearer {token}").parse().unwrap());
        let plan = seed_plan(&pool, "reconcile-plan", 5000, &[("monthly", 1000)]).await;
        let (port, server) = start_admin(&pool).await;
        Self {
            pool,
            gateway,
            port,
            owner,
            viewer,
            user_session,
            admin,
            plan,
            _server: server,
        }
    }

    async fn order(&self, name: &str, paid: bool) -> String {
        let (trade, _) = make_order(&self.pool, &self.gateway, self.plan, name).await;
        self.gateway.respond(&trade, paid, 1050, "cny");
        trade
    }

    async fn assert_settled_once(&self, trade: &str) {
        let snapshot = order_snapshot(&self.pool, trade).await;
        assert_eq!(snapshot["status"], "paid", "{snapshot}");
        assert_eq!(snapshot["paid"], true, "{snapshot}");
        assert_eq!(snapshot["settled"], true, "{snapshot}");
        assert_eq!(snapshot["subscriptions"], 1, "{snapshot}");
        assert_eq!(snapshot["paid_audits"], 1, "{snapshot}");
        assert_eq!(snapshot["succeeded_attempts"], 1, "{snapshot}");
        assert_eq!(snapshot["plan"], json!(self.plan), "{snapshot}");
        assert_eq!(snapshot["traffic"], 5000, "{snapshot}");
    }
}

// Cleanup runs even when an assertion panics. No detached gateway/admin tasks survive a case.
async fn with_fixture<F, Fut>(case: F)
where
    F: FnOnce(Fixture) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (admin, schema, pool, other, _) = domain_env().await;
    let outcome =
        std::panic::AssertUnwindSafe(async { case(Fixture::new(pool.clone()).await).await })
            .catch_unwind()
            .await;
    drop_env(admin, schema, vec![pool, other]).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_paid_real_http_settles_once_and_audits_source() {
    with_fixture(|f| async move {
        let trade = f.order("paid", true).await;
        let result = one(f.port, &f.owner, &trade).await;
        assert_eq!(result["result"], "settled", "{result}");
        f.assert_settled_once(&trade).await;
        let first = order_snapshot(&f.pool, &trade).await;
        one(f.port, &f.owner, &trade).await;
        assert_eq!(order_snapshot(&f.pool, &trade).await, first);
        let audit = db_query(
            "SELECT count(*)::bigint AS n FROM audit_events WHERE details->>'source'='reconcile'",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap()
        .get::<i64, _>("n");
        assert!(
            audit >= 1,
            "reconcile source must be distinguishable from webhook"
        );
        assert!(
            f.gateway.hits.load(Ordering::SeqCst) >= 2,
            "real gateway HTTP must occur"
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_unpaid_leaves_order_entitlement_and_balance_unchanged() {
    with_fixture(|f| async move {
        let trade = f.order("unpaid", false).await;
        let before = order_snapshot(&f.pool, &trade).await;
        let result = one(f.port, &f.owner, &trade).await;
        assert_ne!(result["result"], "settled", "{result}");
        assert_eq!(order_snapshot(&f.pool, &trade).await, before);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_six_concurrent_http_requests_settle_once() {
    with_fixture(|f| async move {
        let trade = f.order("concurrent", true).await;
        let requests = (0..6).map(|_| one(f.port, &f.owner, &trade));
        futures_util::future::join_all(requests).await;
        f.assert_settled_once(&trade).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_amount_currency_and_order_reference_mismatch_rejected() {
    with_fixture(|f| async move {
        for (name, amount, currency) in [("amount", 1000, "cny"), ("currency", 1050, "usd")] {
            let trade = f.order(name, true).await;
            let before = order_snapshot(&f.pool, &trade).await;
            f.gateway.respond(&trade, true, amount, currency);
            let result = one(f.port, &f.owner, &trade).await;
            assert_ne!(result["result"], "settled", "{result}");
            assert_eq!(order_snapshot(&f.pool, &trade).await, before);
        }
        let trade = f.order("wrong-reference", true).await;
        let before = order_snapshot(&f.pool, &trade).await;
        f.gateway
            .replies
            .lock()
            .unwrap()
            .get_mut(&trade)
            .unwrap()
            .body["data"][0]["client_reference_id"] = json!("different-order");
        one(f.port, &f.owner, &trade).await;
        assert_eq!(order_snapshot(&f.pool, &trade).await, before);
    })
    .await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_timeout_and_gateway_error_do_not_block_batch_good_order() {
    with_fixture(|f| async move {
        let slow = f.order("slow", true).await;
        let error = f.order("error", true).await;
        let good = f.order("good", true).await;
        let slow_before = order_snapshot(&f.pool, &slow).await;
        let error_before = order_snapshot(&f.pool, &error).await;
        f.gateway
            .replies
            .lock()
            .unwrap()
            .get_mut(&slow)
            .unwrap()
            .delay = Duration::from_secs(8);
        f.gateway
            .replies
            .lock()
            .unwrap()
            .get_mut(&error)
            .unwrap()
            .status = StatusCode::BAD_GATEWAY;
        let started = tokio::time::Instant::now();
        let (status, body) = api(f.port, "reconcileBatch", &f.owner, Some(json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rows = body["data"].as_array().expect("per-order batch results");
        for trade in [&slow, &error, &good] {
            assert!(
                rows.iter().any(|r| r["trade_no"] == trade.as_str()),
                "missing batch result: {body}"
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "timeout must cancel the slow gateway request"
        );
        assert_eq!(order_snapshot(&f.pool, &slow).await, slow_before);
        assert_eq!(order_snapshot(&f.pool, &error).await, error_before);
        f.assert_settled_once(&good).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_cancelled_paid_is_manual_without_reopening_or_duplicate_audit()
{
    with_fixture(|f| async move {
        let trade = f.order("cancelled", true).await;
        act_order(&f.pool, &trade, None, "cancel", Some(f.admin), None, None, None).await.unwrap();
        let mut expected = order_snapshot(&f.pool, &trade).await;
        // A verified payment is recorded, but cancellation and user entitlement remain untouched.
        expected["succeeded_attempts"] = json!(1);
        let result = one(f.port, &f.owner, &trade).await;
        assert_eq!(result["result"], "manual_review");
        one(f.port, &f.owner, &trade).await;
        assert_eq!(order_snapshot(&f.pool, &trade).await, expected);
        let (status, body) = api(f.port, "reconcileManual", &f.owner, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let reviews = body["data"].as_array().expect("manual review list");
        assert_eq!(reviews.iter().filter(|r| r["trade_no"] == trade).count(), 1, "{body}");
        let audits = db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE action LIKE '%manual%' AND details->>'source'='reconcile'")
            .fetch_one(&f.pool).await.unwrap().get::<i64,_>("n");
        assert_eq!(audits, 1, "manual review audit must be idempotent");
    }).await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_all_admin_routes_reject_anonymous_user_and_wrong_role_over_http()
 {
    with_fixture(|f| async move {
        let trade = f.order("authorization", true).await;
        let before = order_snapshot(&f.pool, &trade).await;
        let hits = f.gateway.hits.load(Ordering::SeqCst);
        let anonymous = HeaderMap::new();
        for headers in [&anonymous, &f.viewer, &f.user_session] {
            for (route, body) in [
                ("reconcile", Some(json!({"trade_no":trade}))),
                ("reconcileBatch", Some(json!({}))),
                ("reconcileManual", None),
            ] {
                let (status, body) = api(f.port, route, headers, body).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
            }
        }
        assert_eq!(
            f.gateway.hits.load(Ordering::SeqCst),
            hits,
            "unauthorized requests must not reach gateway"
        );
        assert_eq!(order_snapshot(&f.pool, &trade).await, before);
        let audits = db_query(
            "SELECT count(*)::bigint AS n FROM audit_events WHERE details->>'source'='reconcile'",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap()
        .get::<i64, _>("n");
        assert_eq!(
            audits, 0,
            "unauthorized triggers must not write reconcile audit"
        );
    })
    .await;
}

#[test]
fn payment_reconcile_config_defaults_and_disable_are_pure() {
    let defaults = payment_reconcile::Config::parse(|_| None);
    assert!(defaults.enabled);
    assert_eq!(defaults.interval, Duration::from_secs(300));
    assert_eq!(defaults.timeout, Duration::from_secs(5));
    for disabled in ["false", "off", "0", "no"] {
        let cfg =
            payment_reconcile::Config::parse(|key| (key == "ENABLED").then(|| disabled.to_owned()));
        assert!(!cfg.enabled);
    }
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_scheduler_switch_disabled_no_work_enabled_ticks_settle() {
    with_fixture(|f| async move {
        let trade = f.order("scheduler", true).await;
        let before = order_snapshot(&f.pool, &trade).await;
        let mut cfg = payment_reconcile::Config::parse(|_| None);
        cfg.enabled = false;
        cfg.interval = Duration::from_millis(25);
        assert!(payment_reconcile::start(Some(f.pool.clone()), cfg).is_none());
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(f.gateway.hits.load(Ordering::SeqCst), 0);
        assert_eq!(order_snapshot(&f.pool, &trade).await, before);
        cfg.enabled = true;
        assert!(payment_reconcile::start(None, cfg).is_none());
        let worker = TaskGuard(
            payment_reconcile::start(Some(f.pool.clone()), cfg).expect("enabled scheduler"),
        );
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if order_snapshot(&f.pool, &trade).await["status"] == "paid" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("enabled scheduler must reconcile on a tick");
        drop(worker);
        f.assert_settled_once(&trade).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_cancel_during_gateway_query_routes_to_manual_review() {
    with_fixture(|f| async move {
        let trade = f.order("cancel-during-query", true).await;
        f.gateway
            .replies
            .lock()
            .unwrap()
            .get_mut(&trade)
            .unwrap()
            .delay = Duration::from_millis(250);
        let resolver = |reference: &str| {
            (reference == "env:SEVENBOARD_PAY_RECON_TEST").then(|| f.gateway.secret.clone())
        };
        let reconcile = reconcile_order(&f.pool, &trade, None, &resolver, Duration::from_secs(2));
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            act_order(
                &f.pool,
                &trade,
                None,
                "cancel",
                Some(f.admin),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        };
        let (result, ()) = tokio::join!(reconcile, cancel);
        assert_eq!(result.unwrap().outcome, "manual_review");
        let snapshot = order_snapshot(&f.pool, &trade).await;
        assert_eq!(snapshot["status"], "cancelled", "{snapshot}");
        assert_eq!(snapshot["subscriptions"], 0, "{snapshot}");
        assert_eq!(snapshot["paid_audits"], 0, "{snapshot}");
        let (_, body) = api(f.port, "reconcileManual", &f.owner, None).await;
        assert_eq!(
            body["data"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["trade_no"] == trade)
                .count(),
            1
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_future_cancel_before_query_completion_leaves_no_partial_commit()
{
    with_fixture(|f| async move {
        let trade = f.order("future-cancel", true).await;
        let before = order_snapshot(&f.pool, &trade).await;
        f.gateway
            .replies
            .lock()
            .unwrap()
            .get_mut(&trade)
            .unwrap()
            .delay = Duration::from_millis(250);
        let resolver = |reference: &str| {
            (reference == "env:SEVENBOARD_PAY_RECON_TEST").then(|| f.gateway.secret.clone())
        };
        let result = tokio::time::timeout(
            Duration::from_millis(50),
            reconcile_order(&f.pool, &trade, None, &resolver, Duration::from_secs(2)),
        )
        .await;
        assert!(
            result.is_err(),
            "outer cancellation must stop the in-flight query"
        );
        assert_eq!(order_snapshot(&f.pool, &trade).await, before);
        f.gateway
            .replies
            .lock()
            .unwrap()
            .get_mut(&trade)
            .unwrap()
            .delay = Duration::ZERO;
        assert_eq!(
            reconcile_order(&f.pool, &trade, None, &resolver, Duration::from_secs(2))
                .await
                .unwrap()
                .outcome,
            "settled"
        );
        f.assert_settled_once(&trade).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_races_signed_webhook_same_receipt_settles_and_credits_once() {
    with_fixture(|f| async move {
        let trade = f.order("webhook-race", true).await;
        let row = db_query("SELECT pa.payment_id,pa.request_payload FROM payment_attempts pa JOIN orders o ON o.id=pa.order_id WHERE o.trade_no=$1")
            .bind(&trade).fetch_one(&f.pool).await.unwrap();
        let payment: Uuid = row.get("payment_id");
        let reference = f.gateway.references.lock().unwrap().get(&trade).unwrap().clone();
        let callback = format!("pi_{}", trade.replace('-', "_"));
        let now = unix_now();
        let event = json!({"id":format!("evt_{}",Uuid::new_v4().simple()),"type":"checkout.session.completed",
            "data":{"object":{"id":format!("cs_{}",Uuid::new_v4().simple()),"client_reference_id":reference,
                "payment_intent":callback,"amount_total":1050,"currency":"cny","payment_status":"paid"}}});
        let notification = stripe_notification(event.to_string().into_bytes(), now, &f.gateway.secret);
        let resolver = |reference: &str| (reference == "env:SEVENBOARD_PAY_RECON_TEST").then(|| f.gateway.secret.clone());
        let (reconcile, webhook) = tokio::join!(
            reconcile_order(&f.pool, &trade, None, &resolver, Duration::from_secs(2)),
            process_notification(&f.pool, payment, "Stripe", &notification, now, &resolver));
        assert!(reconcile.is_ok(), "{reconcile:?}");
        assert!(webhook.is_ok(), "{webhook:?}");
        f.assert_settled_once(&trade).await;
        let receipts = db_query("SELECT count(*)::bigint AS n FROM payment_attempts WHERE response_payload->>'callback_no'=$1")
            .bind(callback).fetch_one(&f.pool).await.unwrap().get::<i64,_>("n");
        assert_eq!(receipts, 1);
    }).await;
}

// A paid observation that cannot be resolved uniquely must never silently disappear as an error.
async fn assert_conflict_manual_once(f: &Fixture, trade: &str, pages: usize) {
    let before = order_snapshot(&f.pool, trade).await;
    let hits = f.gateway.hits.load(Ordering::SeqCst);
    let result = one(f.port, &f.owner, trade).await;
    assert_eq!(
        result["result"], "manual_review",
        "paid conflict needs operator visibility: {result}"
    );
    assert_eq!(
        f.gateway.hits.load(Ordering::SeqCst) - hits,
        pages + 1,
        "one link lookup and all expected session pages"
    );
    // Conflict must not claim a single receipt or grant entitlement while evidence is ambiguous.
    assert_eq!(order_snapshot(&f.pool, trade).await, before);
    let audits = db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE action='payment.manual_review' AND details->>'source'='reconcile'")
        .fetch_one(&f.pool).await.unwrap().get::<i64,_>("n");
    assert_eq!(audits, 1, "one conflict manual-review audit");
    for _ in 0..2 {
        assert_eq!(
            one(f.port, &f.owner, trade).await["result"],
            "manual_review"
        );
    }
    let (status, body) = api(f.port, "reconcileManual", &f.owner, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["data"].as_array().expect("manual review queue");
    assert_eq!(
        rows.iter().filter(|row| row["trade_no"] == trade).count(),
        1,
        "conflict must remain visible exactly once: {body}"
    );
    assert_eq!(order_snapshot(&f.pool, trade).await, before);
    let repeated = db_query("SELECT count(*)::bigint AS n FROM audit_events WHERE action='payment.manual_review' AND details->>'source'='reconcile'")
        .fetch_one(&f.pool).await.unwrap().get::<i64,_>("n");
    assert_eq!(
        repeated, audits,
        "rechecking unresolved conflict must not duplicate manual audit; request audits are separate"
    );
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_multiple_paid_sessions_enter_manual_once_without_settlement() {
    with_fixture(|f| async move {
        let trade = f.order("two-paid-sessions", true).await;
        {
            let mut replies = f.gateway.replies.lock().unwrap();
            let reply = replies.get_mut(&trade).unwrap();
            let mut second = reply.body["data"][0].clone();
            second["id"] = json!("cs_second_paid");
            second["payment_intent"] = json!("pi_second_paid");
            reply.body["data"].as_array_mut().unwrap().push(second);
        }
        assert_conflict_manual_once(&f, &trade, 1).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required; run --test-threads=1"]
async fn postgres_payment_reconcile_eighth_page_has_more_after_paid_enters_manual_once() {
    with_fixture(|f| async move {
        let trade = f.order("eight-pages-paid-incomplete", true).await;
        let link = format!("plink_{}", trade.replace('-', "_"));
        {
            let mut replies = f.gateway.replies.lock().unwrap();
            let template = replies.get(&trade).unwrap().body["data"][0].clone();
            for page in 1..=8 {
                let mut session = template.clone();
                session["id"] = json!(format!("cs_page_{page}"));
                if page != 1 {
                    // A distinct unrelated session advances the cursor without inventing another receipt.
                    session["client_reference_id"] = json!(format!("unrelated_page_{page}"));
                    session["payment_status"] = json!("unpaid");
                }
                let cursor = if page == 1 {
                    String::new()
                } else {
                    format!("cs_page_{}", page - 1)
                };
                replies.insert(
                    format!("sessions|{link}|{cursor}"),
                    GatewayReply {
                        status: StatusCode::OK,
                        body: json!({"data":[session],"has_more":true}),
                        delay: Duration::ZERO,
                    },
                );
            }
        }
        assert_conflict_manual_once(&f, &trade, 8).await;
    })
    .await;
}
