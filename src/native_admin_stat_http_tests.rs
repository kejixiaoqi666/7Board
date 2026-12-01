//! Admin stat routes (#188 `stat/getOrder`, #189 `stat/getOverride`, #190 `stat/getRanking`,
//! #191 `stat/getServerLastRank`, #192 `stat/getServerYesterdayRank`, #193 `stat/getStatRecord`,
//! #194 `stat/getStatUser`, #195 `stat/getStats`) real loopback HTTP contracts.
//!
//! Upstream reference (commit 4f48e61a): `V2/Admin/StatController` and
//! `App\Services\StatisticalService`. Every case drives the assembled router on a loopback port
//! against a disposable PostgreSQL schema, so routing, envelope shape, permission gate, tenant
//! isolation and the authoritative rows are exercised together.
//!
//! Recorded deliberate divergences (see also `native/xboard_admin_stat.rs`):
//!   * no upstream `Stat`/`StatServer`/`StatUser` precomputed tables: aggregates come straight from
//!     `orders`/`commission_logs`/`traffic_ledger_entries`; `paid`/`refunded` map upstream 3/4.
//!   * `stat/getRanking` upstream maps to a `StatController::getRanking` method that does not exist
//!     (Laravel answers 500); 7Board serves `StatisticalService::getRanking` semantics instead.
//!   * validation failures keep the passport envelope with 422 and a Chinese message; upstream
//!     returns Laravel's default 422 `{message,errors}` body.
//!   * `getOrder` reports a `null` default date range instead of PHP's `1970-01-01` artifact from
//!     `date('Y-m-d', null)`.
//!   * `stat/getServerLastRank`/`getServerYesterdayRank` reuse upstream `getServerRank`, but their
//!     `withSum` is *not* windowed upstream, so a server's `u`/`d` silently counts all history; 7Board
//!     sums inside the selected window only (deliberate, see `native/xboard_admin_stat.rs`).
//!   * `stat/getStatRecord` upstream depends on `StatisticalService::setStartAt/setEndAt`, which only
//!     the console command calls — the admin route therefore always answers `[]`; 7Board aggregates the
//!     ledgers for `[start_time, end_time)` and divides `paid_total`/`commission_total` by 100 per day
//!     bucket, exactly as the upstream console report does.
//!   * `getStatUser` clamps `pageSize` to 1..=100 (upstream hands it to `paginate()` unchecked).
use super::admin_plugin_tests::{http_get, http_request, route, start_server, with_plugin_env};
use super::*;

const START: i64 = 1_704_067_200; // 2024-01-01T00:00:00Z
const END: i64 = START + 12;
const T_2023_12_01: i64 = 1_701_388_800;
const T_2024_01_01_NOON: i64 = 1_704_110_400;
const T_2024_01_02_NOON: i64 = 1_704_196_800;

/// One tenant-scoped user with explicit timestamps so month/day windows stay deterministic.
pub(super) async fn seed_user(pool: &PgPool, email: &str, created: i64, updated: i64) -> Uuid {
    let id = Uuid::new_v4();
    db_query(
        "INSERT INTO users(id,email,email_normalized,password_hash,created_at,updated_at) \
         VALUES($1,$2,$2,'x',to_timestamp($3),to_timestamp($4))",
    )
    .bind(id)
    .bind(email)
    .bind(created as f64)
    .bind(updated as f64)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// A logical node plus one online member whose lease keeps `online_nodes` at one.
pub(super) async fn seed_node_member(pool: &PgPool, name: &str, kind: &str) -> (Uuid, Uuid) {
    let node = Uuid::new_v4();
    let member = Uuid::new_v4();
    db_query("INSERT INTO logical_nodes(id,name,node_kind) VALUES($1,$2,$3)")
        .bind(node)
        .bind(name)
        .bind(kind)
        .execute(pool)
        .await
        .unwrap();
    db_query(
        "INSERT INTO node_members(id,logical_node_id,member_key,endpoint_host,endpoint_port,\
         report_token_hash,status,lease_expires_at) \
         VALUES($1,$2,$3,'127.0.0.1',443,$4,'online',now()+interval '1 hour')",
    )
    .bind(member)
    .bind(node)
    .bind(format!("{name}-member"))
    .bind(vec![5_u8; 32])
    .execute(pool)
    .await
    .unwrap();
    (node, member)
}

/// One accepted traffic batch plus its single-user ledger entry at a fixed epoch second.
pub(super) async fn seed_ledger(pool: &PgPool, member: Uuid, user: Uuid, up: i64, down: i64, at: i64) {
    let batch = Uuid::new_v4();
    db_query(
        "INSERT INTO traffic_batches(id,node_member_id,node_epoch,first_sequence,last_sequence,\
         payload_sha256,total_up,total_down) VALUES($1,$2,$3,1,1,$4,$5,$6)",
    )
    .bind(batch)
    .bind(member)
    .bind(Uuid::new_v4())
    .bind(vec![2_u8; 32])
    .bind(up)
    .bind(down)
    .execute(pool)
    .await
    .unwrap();
    db_query(
        "INSERT INTO traffic_ledger_entries(batch_id,user_id,bytes_up,bytes_down,recorded_at) \
         VALUES($1,$2,$3,$4,to_timestamp($5))",
    )
    .bind(batch)
    .bind(user)
    .bind(up)
    .bind(down)
    .bind(at as f64)
    .execute(pool)
    .await
    .unwrap();
}

struct OrderSeed<'a> {
    trade: &'a str,
    amount: i64,
    status: &'a str,
    paid_at: Option<i64>,
    created_at: i64,
    invite: Option<Uuid>,
    commission_balance: i64,
    commission_status: i16,
}

/// One order row; `invite`/`commission_balance` feed the pending-commission totals.
async fn seed_order(pool: &PgPool, user: Uuid, o: OrderSeed<'_>) -> Uuid {
    let id = Uuid::new_v4();
    db_query(
        "INSERT INTO orders(id,user_id,trade_no,amount_minor,status,payment_method,created_at,\
         paid_at,invite_user_id,commission_balance_minor,commission_status) \
         VALUES($1,$2,$3,$4,$5,'manual',to_timestamp($6),to_timestamp($7),$8,$9,$10)",
    )
    .bind(id)
    .bind(user)
    .bind(o.trade)
    .bind(o.amount)
    .bind(o.status)
    .bind(o.created_at as f64)
    .bind(o.paid_at.map(|v| v as f64))
    .bind(o.invite)
    .bind(o.commission_balance)
    .bind(o.commission_status)
    .execute(pool)
    .await
    .unwrap();
    id
}

#[allow(clippy::too_many_arguments)]
async fn seed_commission(
    pool: &PgPool,
    invite: Uuid,
    user: Uuid,
    order: Uuid,
    trade: &str,
    amount: i64,
    get_amount: i64,
    at: i64,
) {
    db_query(
        "INSERT INTO commission_logs(invite_user_id,user_id,order_id,trade_no,order_amount_minor,\
         get_amount_minor,created_at) VALUES($1,$2,$3,$4,$5,$6,to_timestamp($7))",
    )
    .bind(invite)
    .bind(user)
    .bind(order)
    .bind(trade)
    .bind(amount)
    .bind(get_amount)
    .bind(at as f64)
    .execute(pool)
    .await
    .unwrap();
}

/// `(now, day_start, month_start)` as epoch seconds from the authoritative database clock.
async fn clock(pool: &PgPool) -> (i64, i64, i64) {
    let row = db_query(
        "SELECT FLOOR(EXTRACT(EPOCH FROM now()))::bigint AS now, \
         FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())))::bigint AS day, \
         FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint AS month",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    (row.get("now"), row.get("day"), row.get("month"))
}

fn api(path: &str) -> String {
    route(path)
}

// #188 GET stat/getOrder
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_stat_order_real_loopback_http_contract() {
    with_plugin_env(
        "stat-order",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            // Empty tenant: no rows → empty list, zero totals, null default dates.
            let (port, server) = start_server(&schema).await;
            let path = api("stat/getOrder");
            let (status, empty) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "empty: {empty}");
            assert_eq!(empty["code"], json!(0));
            assert_eq!(empty["message"], json!("success"));
            assert_eq!(empty["data"]["list"], json!([]));
            assert_eq!(empty["data"]["summary"]["paid_total"], json!(0));
            assert_eq!(empty["data"]["summary"]["start_date"], Value::Null);
            assert_eq!(empty["data"]["summary"]["end_date"], Value::Null);

            // Fixed-window fixtures in both tenants; tenant B carries 10x so a leak is visible.
            for (p, scale) in [(&pool, 1_i64), (&other, 10_i64)] {
                let user = seed_user(p, "order@example.invalid", T_2023_12_01, T_2024_01_02_NOON).await;
                let inviter = seed_user(p, "inviter@example.invalid", T_2023_12_01, T_2023_12_01).await;
                let first = seed_order(p, user, OrderSeed { trade: "ORD-1", amount: 12345 * scale, status: "paid", paid_at: Some(T_2024_01_01_NOON), created_at: T_2023_12_01, invite: Some(inviter), commission_balance: 300 * scale, commission_status: 0 }).await;
                let second = seed_order(p, user, OrderSeed { trade: "ORD-2", amount: 6789 * scale, status: "refunded", paid_at: Some(T_2024_01_02_NOON), created_at: T_2023_12_01, invite: Some(inviter), commission_balance: 300 * scale, commission_status: 0 }).await;
                seed_commission(p, inviter, user, first, "ORD-1", 12345 * scale, 2345 * scale, T_2024_01_01_NOON).await;
                seed_commission(p, inviter, user, second, "ORD-2", 6789 * scale, 789 * scale, T_2024_01_02_NOON).await;
                // A pending order with a paid_at in range must be ignored.
                seed_order(p, user, OrderSeed { trade: "ORD-PENDING", amount: 999999, status: "pending", paid_at: Some(T_2024_01_01_NOON), created_at: T_2024_01_01_NOON, invite: None, commission_balance: 0, commission_status: 0 }).await;
            }

            let query = format!("{path}?start_date=2024-01-01&end_date=2024-01-02");
            let (status, out) = http_get(port, &query, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out.as_object().unwrap().len(), 3);
            assert_eq!(out["code"], json!(0));
            assert_eq!(out["message"], json!("success"));
            let rows = out["data"]["list"].as_array().unwrap();
            assert_eq!(rows.len(), 2, "{out}");
            assert_eq!(
                rows[0],
                json!({"date":"2024-01-01","paid_total":12345,"paid_count":1,"commission_total":2345,
                       "commission_count":1,"avg_order_amount":12345.0,"avg_commission_amount":2345.0})
            );
            assert_eq!(
                rows[1],
                json!({"date":"2024-01-02","paid_total":6789,"paid_count":1,"commission_total":789,
                       "commission_count":1,"avg_order_amount":6789.0,"avg_commission_amount":789.0})
            );
            let summary = &out["data"]["summary"];
            for (key, expected) in [
                ("paid_total", 19134_i64),
                ("paid_count", 2),
                ("commission_total", 3134),
                ("commission_count", 2),
            ] {
                assert_eq!(summary[key], json!(expected), "summary {key}");
            }
            assert_eq!(summary["avg_paid_amount"], json!(9567.0));
            assert_eq!(summary["avg_commission_amount"], json!(1567.0));
            assert_eq!(summary["start_date"], json!("2024-01-01"));
            assert_eq!(summary["end_date"], json!("2024-01-02"));
            assert_eq!(summary["commission_rate"], json!(16.38), "round(3134/19134*100,2)");

            // Type filter switches the row shape and label (upstream getTypeLabel).
            let (status, typed) = http_get(port, &format!("{query}&type=paid_count"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{typed}");
            assert_eq!(
                typed["data"]["list"],
                json!([
                    {"date":"2024-01-01","value":1,"type":"收款笔数"},
                    {"date":"2024-01-02","value":1,"type":"收款笔数"}
                ])
            );
            assert_eq!(typed["data"]["summary"]["commission_rate"], json!(16.38));

            // Without filters the summary dates derive from the oldest/newest row.
            let (status, all) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{all}");
            assert_eq!(all["data"]["summary"]["start_date"], json!("2024-01-01"));
            assert_eq!(all["data"]["summary"]["end_date"], json!("2024-01-02"));

            // Validation: bad date / bad type keep the passport envelope at 422 with data=null.
            for bad in [
                "start_date=2024-1-1",
                "start_date=2024-02-30",
                "end_date=2024-13-01",
                "type=bogus",
            ] {
                let (status, out) = http_get(port, &format!("{path}?{bad}"), &owner).await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {out}");
                assert_eq!(out["data"], Value::Null);
            }

            // Permission: viewer holds only `plans`; anonymous has no session.
            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            drop(server);
        },
    )
    .await;
}

// #189 GET stat/getOverride
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_stat_override_real_loopback_http_contract() {
    with_plugin_env(
        "stat-override",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            for (p, scale) in [(&pool, 1_i64), (&other, 10_i64)] {
                let (now, day, month) = clock(p).await;
                // Only the first user is online (updated now) and registered this month.
                let online = seed_user(p, "override-online@example.invalid", month, now).await;
                let old = seed_user(p, "override-old@example.invalid", T_2023_12_01, T_2023_12_01).await;
                let (_node, member) = seed_node_member(p, "override-node", "vless").await;
                // Two unexpired sessions for the online user → online_devices = 2.
                for connection in ["conn-1", "conn-2"] {
                    db_query(
                        "INSERT INTO online_sessions(node_member_id,connection_id,user_id,expires_at) \
                         VALUES($1,$2,$3,now()+interval '1 hour')",
                    )
                    .bind(member)
                    .bind(connection)
                    .bind(online)
                    .execute(p)
                    .await
                    .unwrap();
                }
                // One open ticket per user (tickets_one_open_idx) → ticket_pending_total = 2;
                // a closed ticket must not count.
                for (user, subject) in [(online, "open-a"), (old, "open-b")] {
                    db_query(
                        "INSERT INTO tickets(user_id,subject,level,status) VALUES($1,$2,1,0)",
                    )
                    .bind(user)
                    .bind(subject)
                    .execute(p)
                    .await
                    .unwrap();
                }
                db_query("INSERT INTO tickets(user_id,subject,level,status) VALUES($1,'closed',1,1)")
                    .bind(online)
                    .execute(p)
                    .await
                    .unwrap();
                // Today's paid order with one pending commission; a pending order must not count.
                let today = seed_order(p, online, OrderSeed { trade: "OV-TODAY", amount: 1200 * scale, status: "paid", paid_at: Some(day), created_at: day, invite: Some(online), commission_balance: 300 * scale, commission_status: 0 }).await;
                seed_order(p, online, OrderSeed { trade: "OV-PENDING", amount: 999 * scale, status: "pending", paid_at: Some(day), created_at: day, invite: None, commission_balance: 0, commission_status: 0 }).await;
                seed_commission(p, online, online, today, "OV-TODAY", 1200 * scale, 300 * scale, day).await;
                // Traffic: today 100/200, plus an outside-month entry that only counts toward total.
                seed_ledger(p, member, online, 100 * scale, 200 * scale, day).await;
                seed_ledger(p, member, online, 50 * scale, 70 * scale, T_2024_01_01_NOON).await;
            }

            let (port, server) = start_server(&schema).await;
            let path = api("stat/getOverride");
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            // Upstream returns `{data:{...}}` with no status envelope.
            assert_eq!(out.as_object().unwrap().len(), 1, "{out}");
            assert!(out.get("status").is_none(), "{out}");
            assert_eq!(out["data"].as_object().unwrap().len(), 14, "{out}");
            for (key, expected) in [
                ("month_income", 1200_i64),
                ("day_income", 1200),
                ("last_month_income", 0),
                ("month_register_total", 1),
                ("ticket_pending_total", 2),
                ("commission_pending_total", 1),
                ("commission_month_payout", 300),
                ("commission_last_month_payout", 0),
                ("online_nodes", 1),
                ("online_devices", 2),
                ("online_users", 1),
            ] {
                assert_eq!(out["data"][key], json!(expected), "override {key}: {out}");
            }
            assert_eq!(out["data"]["today_traffic"], json!({"upload":100,"download":200,"total":300}));
            assert_eq!(out["data"]["month_traffic"], json!({"upload":100,"download":200,"total":300}));
            assert_eq!(out["data"]["total_traffic"], json!({"upload":150,"download":270,"total":420}));

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            drop(server);
        },
    )
    .await;
}

// #190 GET stat/getRanking
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_stat_ranking_real_loopback_http_contract() {
    with_plugin_env(
        "stat-ranking",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            for (p, scale) in [(&pool, 1_i64), (&other, 10_i64)] {
                let u1 = seed_user(p, "rank-1@example.invalid", START, START).await;
                let u2 = seed_user(p, "rank-2@example.invalid", START, START).await;
                let (_n1, m1) = seed_node_member(p, "rank-node-1", "vless").await;
                let (_n2, m2) = seed_node_member(p, "rank-node-2", "vmess").await;
                // Half-open window [START, END): END and START-1 must be excluded from the value.
                seed_ledger(p, m1, u1, 10 * scale, 20 * scale, START + 1).await;
                seed_ledger(p, m1, u1, 5 * scale, 5 * scale, START + 2).await;
                seed_ledger(p, m2, u2, 5 * scale, 5 * scale, START + 1).await;
                seed_ledger(p, m1, u1, 1000, 1000, END).await;
                seed_ledger(p, m1, u1, 3 * scale, 3 * scale, START - 1).await;
                // Invitees created inside the window; the one at END is excluded.
                for (i, at) in [(1_i64, START + 1), (2, START + 2), (3, END)] {
                    db_query(
                        "INSERT INTO users(id,email,email_normalized,password_hash,created_at,\
                         updated_at,invite_user_id) VALUES($1,$2,$2,'x',to_timestamp($3),\
                         to_timestamp($3),$4)",
                    )
                    .bind(Uuid::new_v4())
                    .bind(format!("invitee-{i}@example.invalid"))
                    .bind(at as f64)
                    .bind(u1)
                    .execute(p)
                    .await
                    .unwrap();
                }
            }

            let (port, server) = start_server(&schema).await;
            let path = api("stat/getRanking");
            let window = format!("start_time={START}&end_time={END}");

            let (status, out) = http_get(port, &format!("{path}?type=server_traffic_rank&{window}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["status"], json!("success"));
            assert_eq!(
                out["data"],
                json!([
                    {"server_id":1,"server_type":"vless","u":15,"d":25,"total":40},
                    {"server_id":2,"server_type":"vmess","u":5,"d":5,"total":10}
                ]),
                "{out}"
            );
            // limit clamps down to one row.
            let (status, one) =
                http_get(port, &format!("{path}?type=server_traffic_rank&limit=1&{window}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{one}");
            assert_eq!(one["data"].as_array().unwrap().len(), 1);
            assert_eq!(one["data"][0]["server_id"], json!(1));

            let (status, users) =
                http_get(port, &format!("{path}?type=user_consumption_rank&{window}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{users}");
            assert_eq!(
                users["data"],
                json!([
                    {"user_id":1,"email":"rank-1@example.invalid","u":15,"d":25,"total":40},
                    {"user_id":2,"email":"rank-2@example.invalid","u":5,"d":5,"total":10}
                ]),
                "{users}"
            );

            let (status, invites) =
                http_get(port, &format!("{path}?type=invite_rank&{window}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{invites}");
            assert_eq!(
                invites["data"],
                json!([{"invite_user_id":1,"email":"rank-1@example.invalid","count":2}]),
                "{invites}"
            );

            // Unknown type → service returns null (upstream route itself has no controller method).
            let (status, unknown) = http_get(port, &format!("{path}?type=bogus&{window}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{unknown}");
            assert_eq!(unknown["data"], Value::Null);

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &format!("{path}?type=server_traffic_rank&{window}"), headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_eq!(out["data"], Value::Null);
            }
            drop(server);
        },
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// #191-#195 stat read contracts (server ranks, stat record, stat user, dashboard).
// ---------------------------------------------------------------------------------------------

fn assert_passport(value: &Value) {
    assert_eq!(value["status"], json!("success"), "{value}");
    assert_eq!(value["message"], json!("操作成功"), "{value}");
    assert_eq!(value["error"], Value::Null, "{value}");
    assert_eq!(value.as_object().unwrap().len(), 4, "{value}");
}

fn assert_refused(value: &Value, message: &str) {
    assert_eq!(value["status"], json!("fail"), "{value}");
    assert_eq!(value["message"], json!(message), "{value}");
    assert_eq!(value["data"], Value::Null, "{value}");
    assert_eq!(value.as_object().unwrap().len(), 4, "{value}");
}

/// One fixture that exercises both `getServerRank` windows at once, `day` being the database day
/// start. Every row sits on a boundary the two windows treat differently.
async fn seed_rank_windows(pool: &PgPool, user: Uuid, day: i64, scale: i64) {
    let (_a, m1) = seed_node_member(pool, "rank-a", "vless").await;
    let (_b, m2) = seed_node_member(pool, "rank-b", "vmess").await;
    for (member, up, down, at) in [
        (m1, 100, 200, day - 86_400 + 1), // yesterday window only
        (m2, 300, 400, day - 86_400 + 2), // yesterday window only
        (m1, 7, 8, day - 86_400 - 1),     // last rank only: before yesterday
        (m1, 9, 10, day - 1),             // last rank only: yesterday 23:59:59 is excluded
        (m2, 11, 12, day),                // last rank only: today
        (m1, 13, 14, START),              // last rank only: history
        (m2, 3, 4, day + 172_798),        // last rank: tomorrow 23:59:58 counts
        (m1, 999, 999, day + 172_799),    // last rank: tomorrow 23:59:59 excluded
    ] {
        seed_ledger(pool, member, user, up * scale, down * scale, at).await;
    }
}

/// Epoch second of the day start that contains `at`, as the module's SQL truncates it.
async fn day_start(pool: &PgPool, at: i64) -> i64 {
    db_query("SELECT FLOOR(EXTRACT(EPOCH FROM date_trunc('day',to_timestamp($1))))::bigint AS day")
        .bind(at as f64)
        .fetch_one(pool)
        .await
        .unwrap()
        .get("day")
}

// #191 GET stat/getServerLastRank
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_stat_server_last_rank_real_loopback_http_contract() {
    with_plugin_env(
        "stat-last-rank",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = api("stat/getServerLastRank");
            let (status, empty) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{empty}");
            assert_passport(&empty);
            assert_eq!(empty["data"], json!([]), "{empty}");

            for (p, scale) in [(&pool, 1_i64), (&other, 10_i64)] {
                let (_now, day, _month) = clock(p).await;
                let user = seed_user(p, "last-rank@example.invalid", T_2023_12_01, T_2023_12_01).await;
                seed_rank_windows(p, user, day, scale).await;
            }

            // Whole history up to (but excluding) tomorrow 23:59:59, sorted by total desc.
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_passport(&out);
            assert_eq!(
                out["data"],
                json!([
                    {"server_id":2,"server_name":"rank-b","server_type":"vmess","u":314,"d":416,"total":730},
                    {"server_id":1,"server_name":"rank-a","server_type":"vless","u":129,"d":232,"total":361}
                ]),
                "{out}"
            );

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_refused(&out, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}

// #192 GET stat/getServerYesterdayRank
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_stat_server_yesterday_rank_real_loopback_http_contract() {
    with_plugin_env(
        "stat-yesterday-rank",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let (port, server) = start_server(&schema).await;
            let path = api("stat/getServerYesterdayRank");
            let (status, empty) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{empty}");
            assert_passport(&empty);
            assert_eq!(empty["data"], json!([]), "{empty}");

            for (p, scale) in [(&pool, 1_i64), (&other, 10_i64)] {
                let (_now, day, _month) = clock(p).await;
                let user = seed_user(p, "yesterday-rank@example.invalid", T_2023_12_01, T_2023_12_01).await;
                seed_rank_windows(p, user, day, scale).await;
            }

            // Only yesterday 00:00:00 .. 23:59:58 counts: last rank's extra rows are excluded.
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_passport(&out);
            assert_eq!(
                out["data"],
                json!([
                    {"server_id":2,"server_name":"rank-b","server_type":"vmess","u":300,"d":400,"total":700},
                    {"server_id":1,"server_name":"rank-a","server_type":"vless","u":100,"d":200,"total":300}
                ]),
                "{out}"
            );

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_refused(&out, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}

// #193 GET stat/getStatRecord
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_stat_record_real_loopback_http_contract() {
    with_plugin_env(
        "stat-record",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            let mut windows = Vec::new();
            for (p, scale) in [(&pool, 1_i64), (&other, 10_i64)] {
                let user = seed_user(p, "record@example.invalid", T_2023_12_01, T_2023_12_01).await;
                // Two orders on 2024-01-01 and two on 2024-01-02: the day bucket is summed before
                // the integer division by 100, so (12345+4000)/100 = 163 rather than 123+40.
                let mut orders = Vec::new();
                for (trade, amount, status, at) in [
                    ("REC-1", 12345_i64, "paid", T_2024_01_01_NOON),
                    ("REC-2", 4000, "paid", T_2024_01_01_NOON + 21_600),
                    ("REC-3", 6789, "refunded", T_2024_01_02_NOON),
                    ("REC-4", 100, "paid", T_2024_01_02_NOON + 3_600),
                ] {
                    orders.push(seed_order(p, user, OrderSeed { trade, amount: amount * scale, status, paid_at: Some(at), created_at: T_2023_12_01, invite: None, commission_balance: 0, commission_status: 1 }).await);
                }
                // A pending order with a paid_at in range must never reach the report.
                seed_order(p, user, OrderSeed { trade: "REC-PENDING", amount: 999_999, status: "pending", paid_at: Some(T_2024_01_01_NOON), created_at: T_2024_01_01_NOON, invite: None, commission_balance: 0, commission_status: 0 }).await;
                // One commission per order (`commission_logs_tenant_id_order_id_invite_user_id_key`).
                for (index, (trade, amount, at)) in [
                    ("REC-1", 2345_i64, T_2024_01_01_NOON),
                    ("REC-2", 400, T_2024_01_01_NOON + 21_600),
                    ("REC-3", 789, T_2024_01_02_NOON),
                ]
                .into_iter()
                .enumerate()
                {
                    seed_commission(p, user, user, orders[index], trade, amount * scale, amount * scale, at).await;
                }
                // register_count per day: two on 2024-01-01, one on 2024-01-02.
                for (email, at) in [
                    ("rec-a@example.invalid", T_2024_01_01_NOON),
                    ("rec-b@example.invalid", T_2024_01_01_NOON + 60),
                    ("rec-c@example.invalid", T_2024_01_02_NOON),
                ] {
                    seed_user(p, email, at, at).await;
                }
                windows.push((
                    day_start(p, T_2023_12_01).await,
                    day_start(p, T_2024_01_01_NOON).await,
                    day_start(p, T_2024_01_02_NOON).await,
                ));
            }

            let (port, server) = start_server(&schema).await;
            let path = api("stat/getStatRecord");
            let (dec1, jan1, jan2) = windows[0];

            for (kind, first_value, second_value) in [
                ("paid_total", 163_i64, 68),
                ("commission_total", 27, 7),
            ] {
                let (status, out) = http_get(port, &format!("{path}?type={kind}"), &owner).await;
                assert_eq!(status, StatusCode::OK, "{kind}: {out}");
                assert_eq!(out.as_object().unwrap().len(), 1, "{kind}: {out}");
                assert_eq!(
                    out["data"],
                    json!([{"record_at":jan1,kind:first_value},{"record_at":jan2,kind:second_value}]),
                    "{kind}: {out}"
                );
            }
            // register_count counts every user of the tenant, including the one created 2023-12-01
            // that owns the orders.
            let (status, out) = http_get(port, &format!("{path}?type=register_count"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(
                out["data"],
                json!([
                    {"record_at":dec1,"register_count":1},
                    {"record_at":jan1,"register_count":2},
                    {"record_at":jan2,"register_count":1}
                ]),
                "{out}"
            );

            // Half-open window: end_time at the 2024-01-02 day start drops that day.
            let (status, out) = http_get(port, &format!("{path}?type=paid_total&start_time={jan1}&end_time={jan2}"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!([{"record_at":jan1,"paid_total":163}]), "{out}");

            // Unknown/absent type keeps the upstream `{"data":null}` body for every other kind.
            for kind in ["unknown", "user", "order"] {
                let (status, out) = http_get(port, &format!("{path}?type={kind}"), &owner).await;
                assert_eq!(status, StatusCode::OK, "{kind}: {out}");
                assert_eq!(out, json!({"data": null}), "{kind}");
            }
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out, json!({"data": null}), "{out}");

            // Malformed numeric parameter keeps the passport envelope instead of axum's 400 text.
            let (status, out) = http_get(port, &format!("{path}?type=paid_total&start_time=abc"), &owner).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_refused(&out, "查询参数格式不正确");

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &format!("{path}?type=paid_total"), headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_refused(&out, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}

// #194 GET|POST stat/getStatUser
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_stat_user_real_loopback_http_contract() {
    with_plugin_env(
        "stat-user",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            for (p, scale) in [(&pool, 1_i64), (&other, 10_i64)] {
                let (_now, day, _month) = clock(p).await;
                let user = Uuid::new_v4();
                db_query("INSERT INTO users(id,compat_user_id,email,email_normalized,password_hash,created_at,updated_at) VALUES($1,1,'stat-user@example.invalid','stat-user@example.invalid','x',to_timestamp($2),to_timestamp($2))")
                    .bind(user).bind(T_2023_12_01 as f64).execute(p).await.unwrap();
                let (_node, member) = seed_node_member(p, "stat-user-node", "vless").await;
                // 12 distinct one-second buckets, each 10/20, plus boundary rows that must stay out of
                // their neighbours' buckets.
                for second in [START - 1, START, START + 1, START + 2, START + 3, START + 4, START + 5] {
                    seed_ledger(p, member, user, 10 * scale, 20 * scale, second).await;
                }
                seed_ledger(p, member, user, 7 * scale, 8 * scale, START - 1).await;
                seed_ledger(p, member, user, 50 * scale, 60 * scale, START + 6).await;
                seed_ledger(p, member, user, 13 * scale, 17 * scale, day - 86_400).await;
                seed_ledger(p, member, user, 19 * scale, 23 * scale, day - 1).await;
                seed_ledger(p, member, user, 29 * scale, 31 * scale, day).await;
                seed_ledger(p, member, user, 37 * scale, 41 * scale, day + 172_799).await;
            }

            let (port, server) = start_server(&schema).await;
            let (_now, day, _month) = clock(&pool).await;
            let path = api("stat/getStatUser");

            let (status, out) = http_get(port, &format!("{path}?user_id=1"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out.as_object().unwrap().len(), 2, "{out}");
            let rows = out["data"].as_array().unwrap();
            assert_eq!(out["total"], json!(12), "{out}");
            assert_eq!(rows.len(), 10, "{out}");
            // DESC by record_at; the same-second rows collapsed into one bucket of 10/20.
            assert_eq!(
                rows[..5].to_vec(),
                vec![
                    json!({"user_id":1,"record_at":day + 172_799,"u":37,"d":41}),
                    json!({"user_id":1,"record_at":day,"u":29,"d":31}),
                    json!({"user_id":1,"record_at":day - 1,"u":19,"d":23}),
                    json!({"user_id":1,"record_at":day - 86_400,"u":13,"d":17}),
                    json!({"user_id":1,"record_at":START + 6,"u":50,"d":60}),
                ],
                "{out}"
            );
            for (index, second) in (1..=5).rev().enumerate() {
                assert_eq!(rows[5 + index], json!({"user_id":1,"record_at":START + second,"u":10,"d":20}), "{out}");
            }

            // Second page plus pageSize clamping (0 -> 1, 101 -> 100).
            let (status, page2) = http_get(port, &format!("{path}?user_id=1&page=2"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{page2}");
            assert_eq!(page2["total"], json!(12), "{page2}");
            assert_eq!(
                page2["data"],
                json!([
                    {"user_id":1,"record_at":START,"u":10,"d":20},
                    {"user_id":1,"record_at":START-1,"u":17,"d":28}
                ]),
                "{page2}"
            );
            let (status, one) = http_get(port, &format!("{path}?user_id=1&pageSize=0"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{one}");
            assert_eq!(one["data"].as_array().unwrap().len(), 1, "{one}");
            let (status, capped) = http_get(port, &format!("{path}?user_id=1&pageSize=101"), &owner).await;
            assert_eq!(status, StatusCode::OK, "{capped}");
            assert_eq!(capped["data"].as_array().unwrap().len(), 12, "{capped}");

            // The upstream route is `any`, so a JSON POST body must answer the same rows.
            let (status, posted) = http_request(port, &path, &owner, Some(json!({"user_id": 1}))).await;
            assert_eq!(status, StatusCode::OK, "{posted}");
            assert_eq!(posted["total"], json!(12), "{posted}");
            assert_eq!(posted["data"], out["data"], "{posted}");

            // Validation: missing user_id, non-numeric user_id (GET and POST), non-object body.
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_refused(&out, "user_id 为必填");
            let (status, out) = http_get(port, &format!("{path}?user_id=abc"), &owner).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_refused(&out, "查询参数格式不正确");
            let (status, out) = http_request(port, &path, &owner, Some(json!({"user_id": "1"}))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_refused(&out, "user_id 必须为整数");
            let (status, out) = http_request(port, &path, &owner, Some(json!([1]))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_refused(&out, "user_id 必须为整数");

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &format!("{path}?user_id=1"), headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_refused(&out, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}

// #195 GET stat/getStats
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_stat_stats_real_loopback_http_contract() {
    with_plugin_env(
        "stat-stats",
        |schema, pool, other, _tenant_b, owner, viewer| async move {
            for (p, scale) in [(&pool, 1_i64), (&other, 10_i64)] {
                let (now, day, month) = clock(p).await;
                let bounds = db_query(
                    "SELECT FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())-interval '1 month'))::bigint AS last, \
                     FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())-interval '2 months'))::bigint AS older",
                )
                .fetch_one(p)
                .await
                .unwrap();
                let last_month: i64 = bounds.get("last");
                let older: i64 = bounds.get("older");
                assert!(older < last_month && last_month < month);

                // Online user (updated now), two more registered this month, two last month, one older.
                let online = seed_user(p, "stats-online@example.invalid", month, now).await;
                seed_user(p, "stats-month-2@example.invalid", month, T_2023_12_01).await;
                seed_user(p, "stats-month-3@example.invalid", month + 1, T_2023_12_01).await;
                for (email, at) in [
                    ("stats-last-1@example.invalid", last_month),
                    ("stats-last-2@example.invalid", last_month + 3600),
                ] {
                    seed_user(p, email, at, T_2023_12_01).await;
                }
                seed_user(p, "stats-older@example.invalid", older, T_2023_12_01).await;

                let (_node, member) = seed_node_member(p, "stats-node", "vless").await;
                for connection in ["stats-conn-1", "stats-conn-2"] {
                    db_query(
                        "INSERT INTO online_sessions(node_member_id,connection_id,user_id,expires_at) \
                         VALUES($1,$2,$3,now()+interval '1 hour')",
                    )
                    .bind(member)
                    .bind(connection)
                    .bind(online)
                    .execute(p)
                    .await
                    .unwrap();
                }
                db_query("INSERT INTO tickets(user_id,subject,level,status) VALUES($1,'stats open',1,0)")
                    .bind(online)
                    .execute(p)
                    .await
                    .unwrap();
                db_query("INSERT INTO tickets(user_id,subject,level,status) VALUES($1,'stats closed',1,1)")
                    .bind(online)
                    .execute(p)
                    .await
                    .unwrap();

                // Income windows key on `created_at`, not `paid_at`: every paid_at is deliberately
                // outside its own window, so a regression onto paid_at would read zero.
                let today_paid = seed_order(p, online, OrderSeed { trade: "ST-TODAY", amount: 1200 * scale, status: "paid", paid_at: Some(T_2023_12_01), created_at: day, invite: Some(online), commission_balance: 300 * scale, commission_status: 0 }).await;
                seed_order(p, online, OrderSeed { trade: "ST-TODAY-REFUND", amount: 300 * scale, status: "refunded", paid_at: Some(T_2023_12_01), created_at: day, invite: Some(online), commission_balance: 500 * scale, commission_status: 0 }).await;
                seed_order(p, online, OrderSeed { trade: "ST-YESTERDAY", amount: 750 * scale, status: "paid", paid_at: Some(T_2023_12_01), created_at: day - 86_400, invite: None, commission_balance: 0, commission_status: 0 }).await;
                seed_order(p, online, OrderSeed { trade: "ST-LAST-MONTH", amount: 1000 * scale, status: "paid", paid_at: Some(T_2023_12_01), created_at: last_month, invite: None, commission_balance: 0, commission_status: 0 }).await;
                seed_order(p, online, OrderSeed { trade: "ST-OLDER", amount: 800 * scale, status: "paid", paid_at: Some(T_2023_12_01), created_at: older, invite: None, commission_balance: 0, commission_status: 0 }).await;
                seed_order(p, online, OrderSeed { trade: "ST-PENDING", amount: 5000 * scale, status: "pending", paid_at: Some(day), created_at: day, invite: Some(online), commission_balance: 900 * scale, commission_status: 0 }).await;
                // One commission per order (`commission_logs_tenant_id_order_id_invite_user_id_key`);
                // the two carriers sit in 2023 so they never enter an income window.
                for (amount, at, carrier) in [(300_i64, day, Some(today_paid)), (250, last_month, None), (200, older, None)] {
                    let order = match carrier {
                        Some(order) => order,
                        None => {
                            let trade = format!("ST-CARRIER-{amount}");
                            seed_order(p, online, OrderSeed { trade: &trade, amount: 1, status: "paid", paid_at: Some(T_2023_12_01), created_at: T_2023_12_01, invite: None, commission_balance: 0, commission_status: 1 }).await
                        }
                    };
                    seed_commission(p, online, online, order, "ST-COMMISSION", amount * scale, amount * scale, at).await;
                }
                seed_ledger(p, member, online, 100 * scale, 200 * scale, day).await;
                seed_ledger(p, member, online, 50 * scale, 70 * scale, T_2024_01_01_NOON).await;
            }

            let (port, server) = start_server(&schema).await;
            let (_, day, month) = clock(&pool).await;
            let path = api("stat/getStats");
            let (status, out) = http_get(port, &path, &owner).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            // Upstream returns the bare `{data:{...}}` envelope for this route.
            assert_eq!(out.as_object().unwrap().len(), 1, "{out}");
            assert_eq!(out["data"].as_object().unwrap().len(), 21, "{out}");

            // 月初那天「昨天」的 750 落在上月：本月 1500、上月 1000+750，增长率随之变化。
            let month_start = day == month;
            let current_month_income = if month_start { 1500_i64 } else { 2250 };
            let last_month_income = if month_start { 1750_i64 } else { 1000 };
            let month_income_growth = if month_start { -14.3_f64 } else { 125.0 };
            let last_month_income_growth = if month_start { 118.8_f64 } else { 25.0 };
            for (key, expected) in [
                ("todayIncome", json!(1500)),
                ("dayIncomeGrowth", json!(100.0)),
                ("currentMonthIncome", json!(current_month_income)),
                ("lastMonthIncome", json!(last_month_income)),
                ("monthIncomeGrowth", json!(month_income_growth)),
                ("lastMonthIncomeGrowth", json!(last_month_income_growth)),
                ("currentMonthCommissionPayout", json!(300)),
                ("lastMonthCommissionPayout", json!(250)),
                ("commissionGrowth", json!(25.0)),
                ("commissionPendingTotal", json!(1)),
                ("currentMonthNewUsers", json!(3)),
                ("totalUsers", json!(6)),
                ("activeUsers", json!(6)),
                ("userGrowth", json!(50.0)),
                ("onlineUsers", json!(1)),
                ("onlineDevices", json!(2)),
                ("ticketPendingTotal", json!(1)),
                ("onlineNodes", json!(1)),
            ] {
                assert_eq!(out["data"][key], expected, "{key}: {out}");
            }
            assert_eq!(out["data"]["todayTraffic"], json!({"upload":100,"download":200,"total":300}), "{out}");
            assert_eq!(out["data"]["monthTraffic"], json!({"upload":100,"download":200,"total":300}), "{out}");
            assert_eq!(out["data"]["totalTraffic"], json!({"upload":150,"download":270,"total":420}), "{out}");

            for headers in [&viewer, &HeaderMap::new()] {
                let (status, out) = http_get(port, &path, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
                assert_refused(&out, "无权访问");
            }
            drop(server);
        },
    )
    .await;
}
