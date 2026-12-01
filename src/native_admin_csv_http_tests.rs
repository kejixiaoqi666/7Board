//! C-3 CSV contracts; ignored tests require a disposable PostgreSQL and serial execution.
//! Never print CSV bodies, generated codes, credentials or session headers.
//! User-generation credential downloads remain covered by C-2, not consumed here.
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;
use axum::body::{Bytes, to_bytes};
use futures_util::FutureExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const USER_HEADER: &str = "email,balance_minor,commission_balance_minor,traffic_limit_bytes,traffic_used_bytes,u,d,expired_at,plan";
const GIFT_HEADER: &str = "兑换码,前缀,有效期,最大使用次数,批次号,创建时间,模板名称,模板类型,模板奖励,状态,使用者,使用时间,备注";
const COUPON_HEADER: &str =
    "名称,类型,金额或比例,开始时间,结束时间,可用次数,可用于订阅,券码,生成时间";
const FORMULAS: [&str; 4] = ["=1", "+1", "-1", "@note"];

fn b(value: Value) -> Bytes {
    Bytes::from(value.to_string())
}

// Fixture-only RFC4180 reader: preserves commas, doubled quotes, embedded CR/LF,
// empty columns and UTF-8. No dependency or production parser is introduced.
fn records(csv: &str) -> Vec<Vec<String>> {
    let csv = csv.strip_prefix('\u{feff}').unwrap_or(csv);
    let mut chars = csv.chars().peekable();
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut closed = false;
    while let Some(ch) = chars.next() {
        if quoted {
            match ch {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => {
                    quoted = false;
                    closed = true;
                }
                _ => cell.push(ch),
            }
        } else {
            match ch {
                '"' if cell.is_empty() && !closed => quoted = true,
                ',' => {
                    row.push(std::mem::take(&mut cell));
                    closed = false;
                }
                '\r' => {
                    assert!(chars.next() == Some('\n'), "CSV requires CRLF records");
                    row.push(std::mem::take(&mut cell));
                    rows.push(std::mem::take(&mut row));
                    closed = false;
                }
                _ => {
                    assert!(!closed && ch != '"' && ch != '\n', "invalid CSV framing");
                    cell.push(ch);
                }
            }
        }
    }
    assert!(!quoted, "unterminated CSV quote");
    assert!(
        row.is_empty() && cell.is_empty() && !closed,
        "missing trailing CRLF"
    );
    rows
}

fn csv_contract(headers: &HeaderMap, csv: &str, header: &str, width: usize) -> Vec<Vec<String>> {
    assert!(
        headers
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| h.starts_with("text/csv")),
        "CSV content type"
    );
    assert!(csv.starts_with('\u{feff}'), "UTF-8 BOM required");
    assert!(
        !csv.starts_with("\u{feff}\u{feff}"),
        "BOM must not be duplicated"
    );
    let rows = records(csv);
    assert!(
        rows.first().is_some_and(|r| r.join(",") == header),
        "CSV header contract"
    );
    assert!(
        rows.iter().all(|r| r.len() == width),
        "lossless CSV column count"
    );
    rows
}

async fn text(response: Response) -> (StatusCode, HeaderMap, String) {
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn dump(pool: &PgPool, headers: &HeaderMap, value: Value) -> (StatusCode, HeaderMap, String) {
    text(xboard_admin_user_dump_csv(State(state(pool)), headers.clone(), b(value)).await).await
}

async fn user_snapshot(pool: &PgPool) -> Value {
    // No password hashes, tokens, UUID credentials or subscription URLs are read.
    db_query("SELECT COALESCE(jsonb_agg(jsonb_build_array(compat_user_id,email,balance_minor,commission_balance_minor,traffic_limit_bytes,traffic_used_bytes,traffic_up_bytes,traffic_down_bytes,expires_at,updated_at) ORDER BY compat_user_id),'[]'::jsonb) AS snapshot FROM users WHERE tenant_id=sevenboard_tenant_or_null()")
        .fetch_one(pool).await.unwrap().get("snapshot")
}

async fn compat(pool: &PgPool, id: Uuid) -> i64 {
    db_query(
        "SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
    .get("compat_user_id")
}

#[test]
fn admin_csv_parser_and_formula_roundtrip_benign_fixtures() {
    let fields = [
        "中文,\"引号\"\r\n下一行",
        "",
        "=1",
        "+1",
        "-1",
        "@note",
        "  =1",
    ];
    let encoded = fields
        .iter()
        .map(|v| csv_safe(v))
        .collect::<Vec<_>>()
        .join(",")
        + "\r\n";
    let parsed = records(&encoded);
    assert!(parsed.len() == 1 && parsed[0].len() == fields.len());
    for (index, original) in fields.iter().enumerate() {
        assert!(
            parsed[0][index] == sanitize_csv_field(original),
            "cell roundtrip mismatch"
        );
    }
    for formula in FORMULAS {
        assert!(
            sanitize_csv_field(formula) == format!("'{formula}"),
            "formula must be text"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "explicit disposable PostgreSQL required; run with --test-threads=1"]
async fn postgres_admin_csv_user_sort_compatibility_scope_permissions_and_no_changes() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let outcome = std::panic::AssertUnwindSafe(async {
        let owner = session(&pool, seed_admin(&pool).await, "csv-user-owner", json!(["users.manage"])).await;
        let viewer = session(&pool, seed_admin_named(&pool).await, "csv-user-viewer", json!(["plans.manage"])).await;
        let plan = seed_plan(&pool, "csv-safe-plan", 10000, &[("monthly", 100)]).await;
        let plan_name = "中文,\"计划\"\r\n第二行";
        db_query("UPDATE plans SET name=$2 WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(plan).bind(plan_name).execute(&pool).await.unwrap();
        let mut ids = Vec::new();
        for (index, formula) in FORMULAS.iter().enumerate() {
            let user = seed_user(&pool, 100 + index as i64).await;
            let email = format!("{formula}@example.invalid");
            db_query("UPDATE users SET email=$2,email_normalized=$2,current_plan_id=$3,commission_balance_minor=7,traffic_limit_bytes=10000,traffic_used_bytes=30,traffic_up_bytes=10,traffic_down_bytes=20,expires_at=to_timestamp(4102444800) WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(user).bind(email).bind(plan).execute(&pool).await.unwrap();
            ids.push(compat(&pool, user).await);
        }
        let foreign = seed_user(&other, 999).await;
        let foreign_id = compat(&other, foreign).await;
        let before = user_snapshot(&pool).await;
        let other_before = user_snapshot(&other).await;
        let (status, headers, csv) = dump(&pool, &owner,
            json!({"scope":"filtered","filter":[],"sort":"balance","sort_type":"ASC"})).await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers.get("content-disposition").and_then(|h|h.to_str().ok()).is_some_and(|h|h.contains("users.csv")));
        let rows = csv_contract(&headers, &csv, USER_HEADER, 9);
        assert_eq!(rows.len(), 5);
        for (index, row) in rows.iter().skip(1).enumerate() {
            assert!(row[0] == format!("'{}@example.invalid", FORMULAS[index]), "email must be neutralized");
            assert!(row[1] == (100 + index).to_string());
            assert!(row[2..8] == ["7", "10000", "30", "10", "20", "4102444800"]);
            assert!(row[8] == plan_name, "multiline plan must be lossless");
        }
        let (status, _, legacy) = dump(&pool, &owner,
            json!({"scope":"filtered","filter":[],"sort":[{"id":"balance","desc":false}]})).await;
        assert_eq!(status, StatusCode::OK);
        assert!(legacy == csv, "legacy array and string sort must agree");
        let (status, _, descending) = dump(&pool, &owner,
            json!({"scope":"filtered","sort":"balance","sort_type":"DESC"})).await;
        assert_eq!(status, StatusCode::OK);
        assert!(records(&descending)[1][1] == "103");
        for id in ids {
            let (status, _, selected) = dump(&pool, &owner,
                json!({"scope":"selected","user_ids":[id],"sort":"id","sort_type":"ASC"})).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(records(&selected).len(), 2, "one selected user only");
        }
        for value in [
            json!({"scope":"filtered","sort":false}),
            json!({"scope":"filtered","sort":null}),
            json!({"scope":"filtered","sort":"not_a_column"}),
            json!({"scope":"filtered","sort":"id","sort_type":"sideways"}),
            json!({"scope":"filtered","sort":"id","sort_type":12}),
            json!({"scope":"filtered","sort":[{"id":"email","desc":"false"}]}),
            json!({"scope":"filtered","sort":[{"id":"unknown","desc":true}]}),
            json!({"scope":"selected","user_ids":[],"sort":"id"}),
            json!({"scope":"all","sort":{}}),
        ] {
            assert_eq!(dump(&pool, &owner, value).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        }
        assert_eq!(dump(&pool, &owner, json!({"scope":"selected","user_ids":[foreign_id]})).await.0, StatusCode::NOT_FOUND);
        assert_eq!(dump(&pool, &viewer, json!({})).await.0, StatusCode::FORBIDDEN);
        assert_eq!(dump(&pool, &HeaderMap::new(), json!({})).await.0, StatusCode::FORBIDDEN);
        assert!(user_snapshot(&pool).await == before, "exports/invalid requests must not mutate users");
        assert!(user_snapshot(&other).await == other_before, "foreign tenant must be untouched");
    }).catch_unwind().await;
    drop_env(admin_pool, schema, vec![pool, other]).await;
    assert!(
        outcome.is_ok(),
        "CSV user contract failed after fixture cleanup"
    );
}

// Fixed-body raw HTTP helper: supports CSV POST instead of JSON-decoding the body.
async fn raw_http(
    port: u16,
    path: &str,
    headers: &HeaderMap,
    value: Option<Value>,
) -> (StatusCode, HeaderMap, String) {
    let data = value.as_ref().map(Value::to_string).unwrap_or_default();
    let method = if value.is_some() { "POST" } else { "GET" };
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        data.len()
    );
    if let Some(auth) = headers.get("authorization") {
        request.push_str("Authorization: ");
        request.push_str(auth.to_str().unwrap());
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(&data);
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    let response = String::from_utf8(bytes).unwrap();
    let (head, payload) = response.split_once("\r\n\r\n").expect("HTTP framing");
    let status =
        StatusCode::from_u16(head.split_whitespace().nth(1).unwrap().parse().unwrap()).unwrap();
    let mut result_headers = HeaderMap::new();
    for line in head.split("\r\n").skip(1) {
        let (key, val) = line.split_once(':').expect("HTTP header framing");
        result_headers.insert(
            axum::http::header::HeaderName::from_bytes(key.as_bytes()).unwrap(),
            HeaderValue::from_str(val.trim()).unwrap(),
        );
    }
    assert!(
        !result_headers.contains_key("transfer-encoding"),
        "fixed fixture body expected"
    );
    (status, result_headers, payload.to_owned())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_csv_user_real_loopback_get_and_post_sort_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, _) = domain_env().await;
        let outcome = std::panic::AssertUnwindSafe(async {
            let owner = session(&pool, seed_admin(&pool).await, "csv-http-owner", json!(["users.manage"])).await;
            for balance in [90, 10] { seed_user(&pool, balance).await; }
            let before = user_snapshot(&pool).await;
            let (port, server) = super::admin_plugin_tests::start_server(&schema).await;
            let path = "/api/v2/plugintest/user/dumpCSV";
            let (status, headers, csv) = raw_http(port, &format!("{path}?scope=filtered&sort=balance&sort_type=ASC"), &owner, None).await;
            assert_eq!(status, StatusCode::OK);
            let rows = csv_contract(&headers, &csv, USER_HEADER, 9);
            assert!(rows.len() == 3 && rows[1][1] == "10" && rows[2][1] == "90");
            let (status, _, legacy) = raw_http(port, &format!("{path}?scope=filtered&sort=%5B%7B%22id%22%3A%22balance%22%2C%22desc%22%3Afalse%7D%5D"), &owner, None).await;
            assert_eq!(status, StatusCode::OK);
            assert!(legacy == csv);
            let (status, _, posted) = raw_http(port, path, &owner, Some(json!({"scope":"filtered","sort":"balance","sort_type":"ASC"}))).await;
            assert_eq!(status, StatusCode::OK);
            assert!(posted == csv);
            for query in ["sort=unknown", "sort=balance&sort_type=sideways", "sort=%7B%7D", "sort=false", "sort=%5B"] {
                assert_eq!(raw_http(port, &format!("{path}?scope=filtered&{query}"), &owner, None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
            }
            assert!(user_snapshot(&pool).await == before);
            drop(server);
        }).catch_unwind().await;
        drop_env(admin_pool, schema, vec![pool, other]).await;
        assert!(outcome.is_ok(), "CSV HTTP contract failed after fixture cleanup");
    }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "explicit disposable PostgreSQL required; run with --test-threads=1"]
async fn postgres_admin_csv_gift_generate_metadata_lossless_and_plain_export_compatibility() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let outcome = std::panic::AssertUnwindSafe(async {
        let owner = session(&pool, seed_admin(&pool).await, "csv-gift-owner", json!(["giftcard.manage"])).await;
        let viewer = session(&pool, seed_admin_named(&pool).await, "csv-gift-viewer", json!(["users.manage"])).await;
        for formula in FORMULAS {
            let name = format!("{formula},\"中文\"\r\n下一行");
            let (status, template) = body(xboard_admin_gift_create(State(state(&pool)), owner.clone(), b(json!({"name":name,"type":1,"rewards":{"balance":500}}))).await).await;
            assert_eq!(status, StatusCode::OK);
            let tid = template["data"]["id"].as_i64().unwrap();
            let (status, headers, csv) = text(xboard_admin_gift_generate(State(state(&pool)), owner.clone(), b(json!({"template_id":tid,"count":2,"prefix":"CSV","max_usage":2,"download_csv":true}))).await).await;
            assert_eq!(status, StatusCode::OK);
            assert!(headers.get("cache-control").is_some_and(|v|v == "no-store"));
            assert!(headers.get("content-disposition").and_then(|h|h.to_str().ok()).is_some_and(|h|h.contains("gift_codes.csv")));
            let rows = csv_contract(&headers, &csv, GIFT_HEADER, 13);
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().skip(1).all(|r|r[6] == format!("'{name}")), "template formulas must be text");
            let batch = rows[1][4].clone();
            assert!(rows.iter().skip(1).all(|r|r[0].starts_with("CSV") && r[3] == "2"));
            let metadata = json!({"prefix":formula,"remark":"中文,\"备注\"\r\n第二行"});
            db_query("UPDATE gift_card_codes SET metadata=$2 WHERE batch_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(&batch).bind(&metadata).execute(&pool).await.unwrap();
            let exported = gift_admin_export(&pool, &batch, true).await.unwrap();
            let restored = records(&exported);
            assert!(restored.len() == 3 && restored.iter().all(|r|r.len() == 13));
            for row in restored.iter().skip(1) {
                assert!(row[1] == format!("'{formula}"));
                assert!(row[12] == metadata["remark"].as_str().unwrap(), "metadata remark must be lossless");
                assert!(serde_json::from_str::<Value>(&row[8]).unwrap() == json!({"balance":500}));
            }
            let plain = gift_admin_export(&pool, &batch, false).await.unwrap();
            assert!(!plain.starts_with('\u{feff}'), "legacy plain export has no BOM");
            let codes: Vec<_> = plain.lines().collect();
            assert!(codes.len() == 2 && codes.iter().zip(restored.iter().skip(1)).all(|(code,row)|*code == row[0]));
            assert!(gift_admin_export(&other, &batch, true).await.is_err(), "foreign tenant cannot export batch");
            let unauthenticated = HeaderMap::new();
            for headers in [&viewer, &unauthenticated] {
                assert_eq!(xboard_admin_gift_generate(State(state(&pool)), headers.clone(), b(json!({"template_id":tid,"count":1,"download_csv":true}))).await.status(), StatusCode::FORBIDDEN);
            }
            for count in [0, -1, 10001] {
                assert_eq!(xboard_admin_gift_generate(State(state(&pool)), owner.clone(), b(json!({"template_id":tid,"count":count,"download_csv":true}))).await.status(), StatusCode::UNPROCESSABLE_ENTITY);
            }
            let count: i64 = db_query("SELECT count(*)::bigint AS n FROM gift_card_codes WHERE template_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(tid).fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(count, 2, "denied/invalid generate requests must not write codes");
        }
    }).catch_unwind().await;
    drop_env(admin_pool, schema, vec![pool, other]).await;
    assert!(
        outcome.is_ok(),
        "CSV gift contract failed after fixture cleanup"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "explicit disposable PostgreSQL required; run with --test-threads=1"]
async fn postgres_admin_csv_coupon_generate_bom_formula_columns_and_invalid_no_write() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let outcome = std::panic::AssertUnwindSafe(async {
        let owner = session(&pool, seed_admin(&pool).await, "csv-coupon-owner", json!(["coupons.manage"])).await;
        let viewer = session(&pool, seed_admin_named(&pool).await, "csv-coupon-viewer", json!(["users.manage"])).await;
        let plan = seed_plan(&pool, "csv-coupon-plan", 1000, &[("monthly", 100)]).await;
        let plan_id: i64 = db_query("SELECT compat_plan_id FROM plans WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(plan).fetch_one(&pool).await.unwrap().get("compat_plan_id");
        for formula in FORMULAS {
            let name = format!("{formula},\"名称\"\r\n下一行");
            let input = json!({"name":name,"type":1,"value":123,"started_at":1,"ended_at":4102444800_i64,"limit_use":2,"limit_plan_ids":[plan_id],"generate_count":2});
            let (status, headers, csv) = text(xboard_admin_coupon_generate(State(state(&pool)), owner.clone(), b(input.clone())).await).await;
            assert_eq!(status, StatusCode::OK);
            assert!(headers.get("cache-control").is_some_and(|v|v == "no-store"));
            let rows = csv_contract(&headers, &csv, COUPON_HEADER, 9);
            assert_eq!(rows.len(), 3);
            for row in rows.iter().skip(1) {
                assert!(row[0] == format!("'{name}"));
                assert!(row[1..6] == ["1", "123", "1", "4102444800", "2"]);
                // Coupon resources serialize compatibility IDs as strings. Assert that
                // exact contract, then verify the persisted native restriction as well.
                assert!(serde_json::from_str::<Value>(&row[6]).unwrap() == json!([plan_id.to_string()]));
                // Compare only restriction fields: never print generated coupon codes.
                let stored = db_query("SELECT allowed_plan_ids FROM coupons WHERE code=$1 AND tenant_id=sevenboard_tenant_or_null()")
                    .bind(&row[7]).fetch_one(&pool).await.unwrap();
                assert!(stored.get::<Vec<Uuid>, _>("allowed_plan_ids") == vec![plan], "CSV restriction must match the stored plan");
                assert!(db_query("SELECT 1 AS present FROM coupons WHERE code=$1 AND tenant_id=sevenboard_tenant_or_null()")
                    .bind(&row[7]).fetch_optional(&other).await.unwrap().is_none());
            }
            assert!(rows[1][7] != rows[2][7], "generated codes must be unique");
            let unauthenticated = HeaderMap::new();
            for headers in [&viewer, &unauthenticated] {
                assert_eq!(xboard_admin_coupon_generate(State(state(&pool)), headers.clone(), b(input.clone())).await.status(), StatusCode::FORBIDDEN);
            }
            for count in [0, -1, 10001] {
                let mut invalid = input.clone();
                invalid["generate_count"] = json!(count);
                assert_eq!(xboard_admin_coupon_generate(State(state(&pool)), owner.clone(), b(invalid)).await.status(), StatusCode::UNPROCESSABLE_ENTITY);
            }
            let count: i64 = db_query("SELECT count(*)::bigint AS n FROM coupons WHERE name=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(&name).fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(count, 2, "denied/invalid coupon requests must not write");
        }
    }).catch_unwind().await;
    drop_env(admin_pool, schema, vec![pool, other]).await;
    assert!(
        outcome.is_ok(),
        "CSV coupon contract failed after fixture cleanup"
    );
}
