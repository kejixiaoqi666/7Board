use super::*;

#[test]
fn postgres_admin_stat_query_boundaries() {
    assert_eq!(clamp(Some(0), 10, 100), 1);
    assert_eq!(clamp(Some(101), 10, 100), 100);
    assert_eq!(clamp(None, 20, 100), 20);
    assert_eq!(clamp(Some(-1), 20, 100), 1);
    assert_eq!(clamp(Some(i64::MAX), 20, 100), 100);
    assert!(epoch_day("２０２４-01-01").is_none());
    assert!(epoch_day("2024-0é-01").is_none());
    assert_eq!(epoch_day("2024-02-29"), Some(1_709_164_800));
    assert!(epoch_day("2023-02-29").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_stat_values_tenant_isolation_window_and_pagination() {
    use axum::{extract::{Query, State}, http::{HeaderMap, HeaderValue, StatusCode, header::AUTHORIZATION}};
    use http_body_util::BodyExt;

    const START: i64 = 1_704_067_200;
    const END: i64 = START + 12;

    async fn data(response: Response) -> Value {
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        if value.get("status").is_some() {
            assert_eq!(value["status"], json!("success"));
            assert_eq!(value["message"], json!("操作成功"));
            assert_eq!(value["error"], Value::Null);
            assert_eq!(value.as_object().unwrap().len(), 4);
        } else if value.get("code").is_some() {
            assert_eq!(value["code"], json!(0));
            assert_eq!(value["message"], json!("success"));
            assert_eq!(value.as_object().unwrap().len(), 3);
        } else {
            let object = value.as_object().unwrap();
            assert!(object.contains_key("data"));
            assert!(object.keys().all(|key| ["data", "total", "timestamp"].contains(&key.as_str())));
            assert!(object.len() <= 2);
        }
        value
    }
    async fn admin_headers(pool: &PgPool) -> (AppState, HeaderMap) {
        let email = format!("stat-admin-{}@example.invalid", Uuid::new_v4());
        let id: i64 = db_query("INSERT INTO admin_users(email,email_normalized,password_hash,roles,tenant_id) VALUES($1,$1,'x',$2,sevenboard_tenant_or_null()) RETURNING id")
            .bind(email).bind(json!(["owner"])).fetch_one(pool).await.unwrap().get(0);
        let token = format!("stat-token-{}", Uuid::new_v4());
        db_query("INSERT INTO admin_sessions(id,admin_user_id,token_hash,expires_at,tenant_id) VALUES($1,$2,$3,now()+interval '1 hour',sevenboard_tenant_or_null())")
            .bind(Uuid::new_v4()).bind(id).bind(Sha256::digest(token.as_bytes()).to_vec()).execute(pool).await.unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
        headers.insert(axum::http::header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        (AppState { pool: Some(pool.clone()), build_id: Arc::from("admin-stat-tests"), db_error: None, migration_applied: true }, headers)
    }
    async fn ledger(pool: &PgPool, member: Uuid, user: Uuid, up: i64, down: i64, stamp: f64) {
        let batch = Uuid::new_v4();
        db_query("INSERT INTO traffic_batches(id,node_member_id,node_epoch,first_sequence,last_sequence,payload_sha256,tenant_id) VALUES($1,$2,$3,1,1,$4,sevenboard_tenant_or_null())")
            .bind(batch).bind(member).bind(Uuid::new_v4()).bind(vec![2_u8; 32]).execute(pool).await.unwrap();
        db_query("INSERT INTO traffic_ledger_entries(batch_id,user_id,bytes_up,bytes_down,recorded_at,tenant_id) VALUES($1,$2,$3,$4,to_timestamp($5),sevenboard_tenant_or_null())")
            .bind(batch).bind(user).bind(up).bind(down).bind(stamp).execute(pool).await.unwrap();
    }

    // 两租户故意使用相同数字 ID、邮箱、交易号及成员键。
    // 先完整写入两租户再逐一验证，防止空租户负例掩盖未过滤的查询。
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    // 固定全部现有受限连接的日桶时区，不新增连接池（A 4 + B 1 + admin 1）。
    for (tenant_pool, connections) in [(&pool, 4), (&other, 1)] {
        let mut held = Vec::new();
        for _ in 0..connections {
            let mut connection = tenant_pool.acquire().await.unwrap();
            db_query("SELECT set_config('TimeZone','UTC',false)").execute(&mut *connection).await.unwrap();
            held.push(connection);
        }
        drop(held);
    }
    let mut fixtures = Vec::new();
    for (tenant_pool, scale) in [(&pool, 1_i64), (&other, 10_i64)] {
        let user = Uuid::new_v4();
        db_query("INSERT INTO users(id,compat_user_id,email,email_normalized,password_hash,created_at,updated_at,tenant_id) VALUES($1,1,'stat-main@example.invalid','stat-main@example.invalid','x','2024-01-02 12:00:00+00','2024-01-02 12:00:00+00',sevenboard_tenant_or_null())")
            .bind(user).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO users(id,compat_user_id,email,email_normalized,password_hash,invite_user_id,created_at,updated_at,tenant_id) SELECT gen_random_uuid(),i,'rank-'||i||'@example.invalid','rank-'||i||'@example.invalid','x',$1,'2024-01-01 00:00:01+00','2024-01-01 00:00:01+00',sevenboard_tenant_or_null() FROM generate_series(2,102) i")
            .bind(user).execute(tenant_pool).await.unwrap();
        // 该被邀请用户在 END 秒内，必须被半开邀请排行排除。
        db_query("INSERT INTO users(id,compat_user_id,email,email_normalized,password_hash,invite_user_id,created_at,updated_at,tenant_id) VALUES($1,103,'end@example.invalid','end@example.invalid','x',$2,'2024-01-01 00:00:12.999+00','2024-01-01 00:00:12.999+00',sevenboard_tenant_or_null())")
            .bind(Uuid::new_v4()).bind(user).execute(tenant_pool).await.unwrap();
        // 当月注册数据显式指定时间，与历史排行用户隔离。
        db_query("INSERT INTO users(id,compat_user_id,email,email_normalized,password_hash,created_at,updated_at,tenant_id) SELECT gen_random_uuid(),1000+i,'month-'||i||'@example.invalid','month-'||i||'@example.invalid','x',date_trunc('month',now()),'2024-01-01 00:00:00+00',sevenboard_tenant_or_null() FROM generate_series(1,$1::bigint) i")
            .bind(scale).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO tickets(user_id,subject,level,status,tenant_id) SELECT id,'stat ticket',1,0,sevenboard_tenant_or_null() FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND compat_user_id BETWEEN 1001 AND 1000+$1")
            .bind(scale).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO tickets(user_id,subject,level,status,tenant_id) VALUES($1,'closed ticket',1,1,sevenboard_tenant_or_null())")
            .bind(user).execute(tenant_pool).await.unwrap();

        // 创建时间故意与支付时间不同：订单和记录必须按 paid_at 统计。
        for (trade, amount, commission, paid_at, status) in [
            ("STAT-1", 12345_i64, 2345_i64, "2024-01-01 12:00:00+00", "paid"),
            ("STAT-2", 6789, 789, "2024-01-02 12:00:00+00", "refunded"),
        ] {
            let order = Uuid::new_v4();
            db_query("INSERT INTO orders(id,user_id,trade_no,amount_minor,status,payment_method,created_at,paid_at,invite_user_id,commission_balance_minor,tenant_id) VALUES($1,$2,$3,$4,$5,'manual','2023-12-01 00:00:00+00',$6::timestamptz,$2,$7,sevenboard_tenant_or_null())")
                .bind(order).bind(user).bind(trade).bind(amount * scale).bind(status).bind(paid_at).bind(commission * scale).execute(tenant_pool).await.unwrap();
            db_query("INSERT INTO commission_logs(invite_user_id,user_id,order_id,trade_no,order_amount_minor,get_amount_minor,created_at,tenant_id) VALUES($1,$1,$2,$3,$4,$5,$6::timestamptz,sevenboard_tenant_or_null())")
                .bind(user).bind(order).bind(trade).bind(amount * scale).bind(commission * scale).bind(paid_at).execute(tenant_pool).await.unwrap();
        }
        // 未支付订单即使带 paid_at，也不得计入历史日统计。
        db_query("INSERT INTO orders(id,user_id,trade_no,amount_minor,status,paid_at,created_at,tenant_id) VALUES($1,$2,'STAT-IGNORED',999999,'pending','2024-01-01 12:00:00+00','2024-01-01 12:00:00+00',sevenboard_tenant_or_null())")
            .bind(Uuid::new_v4()).bind(user).execute(tenant_pool).await.unwrap();
        // 月首与当日订单即使在每月第一天也始终属于当月。
        // 使用日首而非 now()，避免仪表盘排除当前秒导致刚插入的数据不可见。
        for (trade, amount, commission, stamp) in [
            ("STAT-MONTH", 1000_i64, 100_i64, "date_trunc('month',now())"),
            ("STAT-TODAY", 2000, 200, "date_trunc('day',now())"),
        ] {
            let order = Uuid::new_v4();
            db_query(&format!("INSERT INTO orders(id,user_id,trade_no,amount_minor,status,payment_method,created_at,paid_at,commission_status,tenant_id) VALUES($1,$2,$3,$4,'paid','manual',{stamp},{stamp},1,sevenboard_tenant_or_null())"))
                .bind(order).bind(user).bind(trade).bind(amount * scale).execute(tenant_pool).await.unwrap();
            db_query(&format!("INSERT INTO commission_logs(invite_user_id,user_id,order_id,trade_no,order_amount_minor,get_amount_minor,created_at,tenant_id) VALUES($1,$1,$2,$3,$4,$5,{stamp},sevenboard_tenant_or_null())"))
                .bind(user).bind(order).bind(trade).bind(amount * scale).bind(commission * scale).execute(tenant_pool).await.unwrap();
        }
        let node = Uuid::new_v4();
        let member = Uuid::new_v4();
        db_query("INSERT INTO logical_nodes(id,compat_node_id,name,node_kind,tenant_id) VALUES($1,1,'stat node','v2ray',sevenboard_tenant_or_null())")
            .bind(node).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO node_members(id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status,lease_expires_at,tenant_id) VALUES($1,$2,'stat-member','127.0.0.1',443,$3,'online',now()+interval '1 hour',sevenboard_tenant_or_null())")
            .bind(member).bind(node).bind(vec![1_u8; 32]).execute(tenant_pool).await.unwrap();
        for second in 1..12 {
            ledger(tenant_pool, member, user, 10 * scale, 20 * scale, (START + second) as f64).await;
        }
        // 同一向下取整秒的两条账本必须只计一个时间桶，合计为 10/20。
        ledger(tenant_pool, member, user, 4 * scale, 6 * scale, START as f64 + 0.1).await;
        ledger(tenant_pool, member, user, 6 * scale, 14 * scale, START as f64 + 0.999).await;
        // 验证 FLOOR：当前流量排行包含 END.999，ranking 的半开窗口排除它。
        ledger(tenant_pool, member, user, 50 * scale, 60 * scale, END as f64 + 0.999).await;
        ledger(tenant_pool, member, user, 7 * scale, 8 * scale, START as f64 - 0.001).await;
        let rank_users = db_query("SELECT id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND compat_user_id BETWEEN 2 AND 102 ORDER BY compat_user_id")
            .fetch_all(tenant_pool).await.unwrap();
        assert_eq!(rank_users.len(), 101);
        for row in rank_users {
            ledger(tenant_pool, member, row.get("id"), scale, 2 * scale, (START + 1) as f64).await;
        }
        let clock = db_query("SELECT FLOOR(EXTRACT(EPOCH FROM date_trunc('day',now())))::bigint AS day, FLOOR(EXTRACT(EPOCH FROM date_trunc('month',now())))::bigint AS month, FLOOR(EXTRACT(EPOCH FROM date_trunc('day','2024-01-01 12:00:00+00'::timestamptz)))::bigint AS jan1, FLOOR(EXTRACT(EPOCH FROM date_trunc('day','2024-01-02 12:00:00+00'::timestamptz)))::bigint AS jan2")
            .fetch_one(tenant_pool).await.unwrap();
        let day: i64 = clock.get("day");
        let month: i64 = clock.get("month");
        // 昨日与明日末尾被排除的最后一秒均放置非零数据，防止边界假通过。
        for (up, down, at) in [(13,17,(day-86400+1) as f64), (19,23,day as f64-0.001), (29,31,(day+1) as f64), (37,41,(day+172800) as f64-0.001)] {
            ledger(tenant_pool, member, user, up * scale, down * scale, at).await;
        }
        let (state, headers) = admin_headers(tenant_pool).await;
        fixtures.push((state, headers, scale, day, month, clock.get::<i64,_>("jan1"), clock.get::<i64,_>("jan2")));
    }

    for (state, headers, scale, day, month, jan1, jan2) in fixtures {
        let traffic = |up, down| json!({"upload":up * scale,"download":down * scale,"total":(up + down) * scale});
        // 每月首日，月首订单与当日订单都属于当日收入。
        let today_income = if day == month { 3000 } else { 2000 };
        let month_up = if day == month { 29 } else { 61 };
        let month_down = if day == month { 31 } else { 71 };
        let value = data(xboard_admin_stat_override(State(state.clone()), headers.clone()).await).await;
        assert_eq!(value.as_object().unwrap().len(),1);
        assert!(value.get("status").is_none());
        assert_eq!(value.as_object().unwrap().len(),1);
        for (key, expected) in [("month_income",3000*scale),("day_income",today_income*scale),("month_register_total",scale),("ticket_pending_total",scale),("commission_pending_total",2),("commission_month_payout",300*scale),("last_month_income",0),("commission_last_month_payout",0),("online_nodes",1),("online_users",0),("online_devices",0)] {
            assert_eq!(value["data"][key], json!(expected), "override {key}, scale={scale}");
        }
        assert_eq!(value["data"]["today_traffic"], traffic(29,31));
        assert_eq!(value["data"]["month_traffic"], traffic(month_up,month_down));
        assert_eq!(value["data"]["total_traffic"], traffic(376,622));
        let value = data(xboard_admin_stat_stats(State(state.clone()), headers.clone()).await).await;
        assert_eq!(value.as_object().unwrap().len(),1);
        assert!(value.get("status").is_none());
        assert_eq!(value.as_object().unwrap().len(),1);
        for (key, expected) in [("todayIncome",today_income*scale),("currentMonthIncome",3000*scale),("currentMonthCommissionPayout",300*scale),("currentMonthNewUsers",scale),("totalUsers",103+scale),("activeUsers",103+scale),("commissionPendingTotal",1),("ticketPendingTotal",scale),("onlineNodes",1),("onlineUsers",0),("onlineDevices",0),("lastMonthIncome",0),("lastMonthCommissionPayout",0)] {
            assert_eq!(value["data"][key], json!(expected), "stats {key}, scale={scale}");
        }
        let day_income_growth = if day == month + 86400 { 100.0 } else { 0.0 };
        assert_eq!(value["data"]["dayIncomeGrowth"], json!(day_income_growth));
        for key in ["monthIncomeGrowth","lastMonthIncomeGrowth","commissionGrowth","userGrowth"] {
            assert_eq!(value["data"][key], json!(0.0), "{key}");
        }
        assert_eq!(value["data"]["todayTraffic"], traffic(29,31));
        assert_eq!(value["data"]["monthTraffic"], traffic(month_up,month_down));
        assert_eq!(value["data"]["totalTraffic"], traffic(376,622));

        let value = data(xboard_admin_stat_order(State(state.clone()), headers.clone(), Ok(Query(AdminStatQuery { start_date: Some("2024-01-01".into()), end_date: Some("2024-01-02".into()), ..Default::default() }))).await).await;
        assert_eq!(value.as_object().unwrap().len(),3);
        assert_eq!(value["code"],json!(0));
        assert_eq!(value["message"],json!("success"));
        let rows = value["data"]["list"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for (row, date, paid, commission) in [(&rows[0],"2024-01-01",12345,2345),(&rows[1],"2024-01-02",6789,789)] {
            assert_eq!(row, &json!({"date":date,"paid_total":paid*scale,"paid_count":1,"commission_total":commission*scale,"commission_count":1,"avg_order_amount":(paid*scale) as f64,"avg_commission_amount":(commission*scale) as f64}));
        }
        for (key, expected) in [("paid_total",19134*scale),("paid_count",2),("commission_total",3134*scale),("commission_count",2)] {
            assert_eq!(value["data"]["summary"][key], json!(expected));
        }
        let value = data(xboard_admin_stat_order(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some("paid_count".into()),start_date:Some("2024-01-01".into()),end_date:Some("2024-01-02".into()), ..Default::default() }))).await).await;
        assert_eq!(value["data"]["list"],json!([{"date":"2024-01-01","value":1,"type":"收款笔数"},{"date":"2024-01-02","value":1,"type":"收款笔数"}]));
        assert_eq!(xboard_admin_stat_order(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some("unknown".into()), ..Default::default() }))).await.status(),StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(xboard_admin_stat_user(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery::default()))).await.status(),StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(xboard_admin_stat_user_post(State(state.clone()),headers.clone(),axum::body::Bytes::from_static(br#"{"user_id":"1"}"#)).await.status(),StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(xboard_admin_stat_traffic_rank(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some("unknown".into()), ..Default::default() }))).await.status(),StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(xboard_admin_stat_traffic_rank(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some("user".into()),start_time:Some(999_999_999),end_time:Some(START), ..Default::default() }))).await.status(),StatusCode::UNPROCESSABLE_ENTITY);
        // getServerLastRank 累计全历史至明日末秒之前，末秒本身排除。
        for (response, up, down) in [
            (xboard_admin_stat_last_rank(State(state.clone()),headers.clone()).await,339,581),
            (xboard_admin_stat_yesterday_rank(State(state.clone()),headers.clone()).await,13,17),
        ] {
            let value = data(response).await;
            assert_eq!(value["status"],json!("success"));
            assert_eq!(value["data"], json!([{"server_id":1,"server_name":"stat node","server_type":"v2ray","u":up*scale,"d":down*scale,"total":(up+down)*scale}]));
        }
        let value = data(xboard_admin_stat_user(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { user_id:Some(1), ..Default::default() }))).await).await;
        assert_eq!(value.as_object().unwrap().len(),2);
        assert!(value.get("status").is_none());
        assert_eq!(value["total"],json!(18));
        assert_eq!(value["data"].as_array().unwrap().len(),10);
        assert_eq!(value["data"][0],json!({"user_id":1,"record_at":day+172799,"u":37*scale,"d":41*scale}));
        assert_eq!(value["data"][4],json!({"user_id":1,"record_at":END,"u":50*scale,"d":60*scale}));
        let value = data(xboard_admin_stat_user(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { user_id:Some(1), page:Some(2), ..Default::default() }))).await).await;
        assert_eq!(value.as_object().unwrap().len(),2);
        assert!(value.get("status").is_none());
        assert_eq!(value["total"],json!(18));
        let mut expected = Vec::new();
        for second in (0..7).rev() {
            expected.push(json!({"user_id":1,"record_at":START+second,"u":10*scale,"d":20*scale}));
        }
        expected.push(json!({"user_id":1,"record_at":START-1,"u":7*scale,"d":8*scale}));
        assert_eq!(value["data"],json!(expected));
        // 记录逐行只含选中字段与 record_at；SQL 整除 100 在每个日桶内执行。
        for (kind, first, second) in [("paid_total",12345*scale/100,6789*scale/100),("commission_total",2345*scale/100,789*scale/100),("register_count",102,1)] {
            let value = data(xboard_admin_stat_record(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some(kind.into()), start_time:Some(jan1), end_time:Some(jan2+86400), ..Default::default() }))).await).await;
            assert_eq!(value.as_object().unwrap().len(),1);
            assert_eq!(value.as_object().unwrap().len(),1);
            assert!(value.get("status").is_none());
            assert_eq!(value["data"],json!([{"record_at":jan1,kind:first},{"record_at":jan2,kind:second}]));
        }
        let value = data(xboard_admin_stat_record(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some("paid_total".into()), start_time:Some(jan1), end_time:Some(jan2), ..Default::default() }))).await).await;
        assert_eq!(value["data"],json!([{"record_at":jan1,"paid_total":12345*scale/100}]));
        for kind in ["unknown","user","order"] {
            let value = data(xboard_admin_stat_record(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some(kind.into()), ..Default::default() }))).await).await;
            assert_eq!(value,json!({"data":null}));
        }
        for (kind, expected) in [
            ("server_traffic_rank",json!({"server_id":1,"server_type":"v2ray","u":221*scale,"d":442*scale,"total":663*scale})),
            ("invite_rank",json!({"invite_user_id":1,"email":"stat-main@example.invalid","count":101})),
        ] {
            let value = data(xboard_admin_stat_ranking(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some(kind.into()), start_time:Some(START), end_time:Some(END), ..Default::default() }))).await).await;
            assert_eq!(value["status"],json!("success"));
            assert_eq!(value["data"],json!([expected]));
        }
        // 真实存在 102 个排行用户：默认 20，0 截为 1，101 截为 100，确实发生截断。
        for (limit, length) in [(None,20_usize),(Some(0),1),(Some(101),100)] {
            let value = data(xboard_admin_stat_ranking(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some("user_consumption_rank".into()),start_time:Some(START),end_time:Some(END),limit, ..Default::default() }))).await).await;
            let rows = value["data"].as_array().unwrap();
            assert_eq!(rows.len(),length);
            assert_eq!(rows[0],json!({"user_id":1,"email":"stat-main@example.invalid","u":120*scale,"d":240*scale,"total":360*scale}));
            for (index,row) in rows.iter().enumerate().skip(1) {
                assert_eq!(row,&json!({"user_id":index+1,"email":format!("rank-{}@example.invalid",index+1),"u":scale,"d":2*scale,"total":3*scale}));
            }
        }
        let value = data(xboard_admin_stat_ranking(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some("unknown".into()), ..Default::default() }))).await).await;
        assert!(value["data"].is_null());
        for (kind, first, current, previous) in [
            ("user","stat-main@example.invalid",470,15),
            ("node","stat node",773,15),
        ] {
            let value = data(xboard_admin_stat_traffic_rank(State(state.clone()),headers.clone(),Ok(Query(AdminStatQuery { r#type:Some(kind.into()),start_time:Some(START),end_time:Some(END), ..Default::default() }))).await).await;
            assert_eq!(value.as_object().unwrap().len(),2);
            assert!(value.get("status").is_none());
            assert!(value["timestamp"].is_string());
            let rows = value["data"].as_array().unwrap();
            assert_eq!(rows.len(),if kind=="user" {10} else {1});
            let row = &rows[0];
            assert_eq!(row["id"],json!("1"));
            assert_eq!(row["name"],json!(first));
            assert_eq!(row["value"],json!(current*scale));
            assert_eq!(row["previousValue"],json!(previous*scale));
            assert_eq!(row["change"],json!(((current-previous) as f64 / previous as f64 * 1000.0).round()/10.0));
            assert!(row["timestamp"].as_str().unwrap().starts_with("2024-01-01T"));
            for (index,row) in rows.iter().enumerate().skip(1) {
                assert_eq!(row["id"],json!((index+1).to_string()));
                assert_eq!(row["name"],json!(format!("rank-{}@example.invalid",index+1)));
                assert_eq!(row["value"],json!(3*scale));
                assert_eq!(row["previousValue"],json!(0));
                assert_eq!(row["change"],json!(0.0));
            }
        }
    }
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}
