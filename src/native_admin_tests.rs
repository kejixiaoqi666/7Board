use super::*;
use axum::{extract::{Json, Query, State}, http::{HeaderMap, HeaderValue, StatusCode, header::AUTHORIZATION}};
use http_body_util::BodyExt;
use serde_json::json;

async fn admin_state_and_headers(pool: &PgPool) -> (AppState, HeaderMap, i64) {
    let email = format!("admin-{}@example.invalid", Uuid::new_v4());
    let admin: i64 = db_query("INSERT INTO admin_users(email,email_normalized,password_hash,roles,tenant_id) VALUES($1,$1,'x',$2,sevenboard_tenant_or_null()) RETURNING id")
        .bind(&email).bind(json!(["owner"])).fetch_one(pool).await.unwrap().get(0);
    let token = format!("admin-token-{}", Uuid::new_v4());
    db_query("INSERT INTO admin_sessions(id,admin_user_id,token_hash,expires_at,tenant_id) VALUES($1,$2,$3,now()+interval '1 hour',sevenboard_tenant_or_null())")
        .bind(Uuid::new_v4()).bind(admin).bind(Sha256::digest(token.as_bytes()).to_vec()).execute(pool).await.unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    (AppState { pool: Some(pool.clone()), build_id: Arc::from("admin-tests"), db_error: None, migration_applied: true }, headers, admin)
}

async fn response_bytes(response: Response) -> (StatusCode, Vec<u8>) {
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_node_crud_and_ech_tenant() {
    let (admin, schema, pool, other, _) = super::commerce_tests::domain_env().await;
    let (state, headers, actor) = admin_state_and_headers(&pool).await;
    let created = xboard_admin_node_save(State(state.clone()), headers.clone(), admin_json(json!({"type":"vless","name":"CRUD 节点","host":"edge.example.invalid","port":"443","server_port":443,"rate":1,"show":1,"enabled":true,"protocol_settings":{"tls":1,"network":"tcp"}}))).await;
    assert_eq!(created.status(), StatusCode::OK);
    let listed = xboard_admin_node_get_nodes(State(state.clone()), headers.clone()).await;
    assert_eq!(listed.status(), StatusCode::OK);
    let (_, body) = response_bytes(listed).await;
    let id = serde_json::from_slice::<Value>(&body).unwrap()["data"][0]["id"].as_i64().unwrap();
    assert_eq!(xboard_admin_node_update(State(state.clone()), headers.clone(), admin_json(json!({"id":id,"enabled":false,"show":0}))).await.status(), StatusCode::OK);
    let ech = xboard_admin_node_generate_ech_key(State(state.clone()), headers.clone(), axum::extract::RawQuery(Some("public_name=ech.example.invalid".into()))).await;
    assert_eq!(ech.status(), StatusCode::OK);
    let (_, ech_body) = response_bytes(ech).await;
    let ech_json: Value = serde_json::from_slice(&ech_body).unwrap();
    assert!(ech_json["data"]["config"].as_str().unwrap().contains("BEGIN ECH CONFIGS"));
    assert!(ech_json["data"]["key"].as_str().unwrap().contains("BEGIN ECH KEYS"));
    let audit_details: String = db_query("SELECT details::text FROM audit_events WHERE action='server.generate_ech_key' ORDER BY id DESC LIMIT 1").fetch_one(&pool).await.unwrap().get(0);
    assert!(!audit_details.contains("ECH KEYS"));
    let machine = Uuid::new_v4();
    db_query("INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'机器','env:SEVENBOARD_MACHINE_TEST')").bind(machine).execute(&pool).await.unwrap();
    let machine_id: i64 = db_query("SELECT compat_machine_id FROM machines WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(machine).fetch_one(&pool).await.unwrap().get(0);
    let nodes = xboard_admin_machine_nodes(State(state.clone()), headers.clone(), Ok(Query(MachineHistoryQuery { machine_id, limit: None, range_hours: None }))).await;
    assert_eq!(nodes.status(), StatusCode::OK);
    assert!(serde_json::from_slice::<Value>(&response_bytes(nodes).await.1).unwrap()["data"].is_array());
    assert_eq!(xboard_admin_node_drop(State(state.clone()), headers.clone(), admin_json(json!({"id":id}))).await.status(), StatusCode::OK);
    let audit: i64 = db_query("SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND actor_admin_id=$1 AND action IN ('node.create','node.update','server.generate_ech_key')").bind(actor).fetch_one(&pool).await.unwrap().get(0);
    assert!(audit >= 3);
    let (foreign_state, foreign_headers, _) = admin_state_and_headers(&other).await;
    assert_eq!(xboard_admin_node_update(State(foreign_state), foreign_headers, admin_json(json!({"id":id,"enabled":true}))).await.status(), StatusCode::BAD_REQUEST);
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_copy_prices_capacity_tenant_and_atomicity() {
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, actor) = admin_state_and_headers(&pool).await;
    let plan = db_query("INSERT INTO plans(tenant_id,id,slug,name,description,interval_days,price_minor,traffic_limit_bytes,speed_limit_bps,is_active,metadata,is_visible,sell,renew,sort,capacity_limit,device_limit,reset_traffic_method,tags,created_at,updated_at) VALUES(sevenboard_tenant_or_null(),$1,'admin-copy','Admin copy','description',30,100,12345,9876,true,'{\"tier\":\"gold\"}',true,true,true,4,7,3,1,'[\"tag\"]',now()-interval '2 days',now()-interval '1 day') RETURNING id").bind(Uuid::new_v4()).fetch_one(&pool).await.unwrap().get::<Uuid,_>("id");
    for (period, amount) in [("monthly",100_i64),("quarterly",270),("half_yearly",500),("yearly",900),("two_yearly",1700),("three_yearly",2400),("onetime",0),("reset_traffic",50)] {
        db_query("INSERT INTO plan_prices(tenant_id,plan_id,period,amount_minor) VALUES(sevenboard_tenant_or_null(),$1,$2,$3)").bind(plan).bind(period).bind(amount).execute(&pool).await.unwrap();
    }
    let user = admin_seed_user(&pool).await;
    db_query("UPDATE users SET current_plan_id=$1 WHERE tenant_id=sevenboard_tenant_or_null() AND id=$2").bind(plan).bind(user).execute(&pool).await.unwrap();
    db_query("INSERT INTO subscriptions(tenant_id,id,user_id,plan_id,status,starts_at,ends_at) VALUES(sevenboard_tenant_or_null(),$1,$2,$3,'active',now(),now()+interval '30 days')").bind(Uuid::new_v4()).bind(user).bind(plan).execute(&pool).await.unwrap();
    db_query("INSERT INTO orders(tenant_id,id,user_id,plan_id,trade_no,amount_minor,status) VALUES(sevenboard_tenant_or_null(),$1,$2,$3,$4,100,'paid')").bind(Uuid::new_v4()).bind(user).bind(plan).bind(format!("copy-{user}")).execute(&pool).await.unwrap();
    let compat: i64 = db_query("SELECT compat_plan_id FROM plans WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(plan).fetch_one(&pool).await.unwrap().get(0);
    let source_created = source_plan_time(&pool, plan).await;
    assert_eq!(copy_plan(State(state.clone()), headers.clone(), Json(admin_console::PlanCopyRequest { id: plan })).await.status(), StatusCode::CREATED);
    let row = db_query("SELECT id,compat_plan_id,slug,name,description,interval_days,price_minor,traffic_limit_bytes,speed_limit_bps,is_active,metadata,is_visible,sell,renew,sort,capacity_limit,device_limit,reset_traffic_method,tags,FLOOR(EXTRACT(EPOCH FROM created_at))::bigint AS created_epoch,FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint AS updated_epoch FROM plans WHERE tenant_id=sevenboard_tenant_or_null() AND id<>$1 ORDER BY created_at DESC LIMIT 1").bind(plan).fetch_one(&pool).await.unwrap();
    let copied = row.get::<Uuid,_>("id");
    assert_ne!(copied,plan); assert_ne!(row.get::<i64,_>("compat_plan_id"),compat); assert_ne!(row.get::<String,_>("slug"),"admin-copy"); assert!(row.get::<String,_>("name").contains("副本"));
    assert_eq!(row.get::<i64,_>("price_minor"),100);
    assert!(row.get::<i64,_>("created_epoch") > source_created);
    let source_updated: i64 = db_query("SELECT FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint FROM plans WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(plan).fetch_one(&pool).await.unwrap().get(0);
    assert!(row.get::<i64,_>("updated_epoch") > source_updated);
    let config_sql = "SELECT to_jsonb(p)-'id'-'compat_plan_id'-'slug'-'name'-'created_at'-'updated_at' FROM plans p WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1";
    let source_config: Value = db_query(config_sql).bind(plan).fetch_one(&pool).await.unwrap().get(0);
    let copied_config: Value = db_query(config_sql).bind(copied).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(copied_config, source_config);
    let price_sql = "SELECT period,amount_minor FROM plan_prices WHERE tenant_id=sevenboard_tenant_or_null() AND plan_id=$1 ORDER BY period";
    let source_prices: Vec<(String,i64)> = db_query(price_sql).bind(plan).fetch_all(&pool).await.unwrap().iter().map(|r| (r.get(0),r.get(1))).collect();
    let copied_prices: Vec<(String,i64)> = db_query(price_sql).bind(copied).fetch_all(&pool).await.unwrap().iter().map(|r| (r.get(0),r.get(1))).collect();
    assert_eq!(copied_prices, source_prices);
    assert_eq!(db_query("SELECT count(*) FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND current_plan_id=$1").bind(plan).fetch_one(&pool).await.unwrap().get::<i64,_>(0),1);
    assert_eq!(db_query("SELECT count(*) FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND current_plan_id=$1").bind(copied).fetch_one(&pool).await.unwrap().get::<i64,_>(0),0);
    let prices: i64 = db_query("SELECT count(*) FROM plan_prices WHERE tenant_id=sevenboard_tenant_or_null() AND plan_id=$1").bind(copied).fetch_one(&pool).await.unwrap().get(0); assert_eq!(prices,8);
    assert_eq!(db_query("SELECT count(*) FROM subscriptions WHERE tenant_id=sevenboard_tenant_or_null() AND plan_id=$1").bind(copied).fetch_one(&pool).await.unwrap().get::<i64,_>(0),0);
    assert_eq!(db_query("SELECT count(*) FROM orders WHERE tenant_id=sevenboard_tenant_or_null() AND plan_id=$1").bind(copied).fetch_one(&pool).await.unwrap().get::<i64,_>(0),0);
    let audit = db_query("SELECT actor_admin_id,resource_type,resource_id,outcome,details FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND action='plan.copy' ORDER BY id DESC LIMIT 1").fetch_one(&pool).await.unwrap(); assert_eq!(audit.get::<i64,_>("actor_admin_id"),actor); assert_eq!(audit.get::<String,_>("resource_type"),"plan"); assert_eq!(audit.get::<String,_>("resource_id"),row.get::<i64,_>("compat_plan_id").to_string()); assert_eq!(audit.get::<String,_>("outcome"),"success"); assert_eq!(audit.get::<Value,_>("details"),json!({"source_id":plan,"source_compat_plan_id":compat,"id":copied,"compat_plan_id":row.get::<i64,_>("compat_plan_id"),"prices_copied":8}));
    let (foreign_state, foreign_headers, _) = admin_state_and_headers(&other).await;
    let tenant_counts = "SELECT jsonb_build_object('plans',(SELECT count(*) FROM plans WHERE tenant_id=sevenboard_tenant_or_null()),'prices',(SELECT count(*) FROM plan_prices WHERE tenant_id=sevenboard_tenant_or_null()),'audits',(SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null()))";
    let foreign_before: Value = db_query(tenant_counts).fetch_one(&other).await.unwrap().get(0);
    assert_eq!(copy_plan(State(foreign_state.clone()), foreign_headers.clone(), Json(admin_console::PlanCopyRequest { id: plan })).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(xboard_admin_plan_copy(State(foreign_state), foreign_headers, admin_json(json!({"id":compat}))).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(db_query(tenant_counts).fetch_one(&other).await.unwrap().get::<Value,_>(0), foreign_before);
    db_query("CREATE FUNCTION admin_plan_test_reject_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='plan.copy' THEN RAISE EXCEPTION 'fixture audit rejection'; END IF; RETURN NEW; END $$").execute(&pool).await.unwrap(); db_query("CREATE TRIGGER admin_plan_test_reject_audit BEFORE INSERT ON audit_events FOR EACH ROW EXECUTE FUNCTION admin_plan_test_reject_audit()").execute(&pool).await.unwrap();
    let before: Value = db_query("SELECT jsonb_build_object('plans',(SELECT count(*) FROM plans WHERE tenant_id=sevenboard_tenant_or_null()),'prices',(SELECT count(*) FROM plan_prices WHERE tenant_id=sevenboard_tenant_or_null()),'audits',(SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null()))").fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(copy_plan(State(state.clone()),headers.clone(),Json(admin_console::PlanCopyRequest{id:plan})).await.status(),StatusCode::SERVICE_UNAVAILABLE); assert_eq!(xboard_admin_plan_copy(State(state),headers,admin_json(json!({"id":compat}))).await.status(),StatusCode::SERVICE_UNAVAILABLE);
    let after: Value = db_query("SELECT jsonb_build_object('plans',(SELECT count(*) FROM plans WHERE tenant_id=sevenboard_tenant_or_null()),'prices',(SELECT count(*) FROM plan_prices WHERE tenant_id=sevenboard_tenant_or_null()),'audits',(SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null()))").fetch_one(&pool).await.unwrap().get(0); assert_eq!(before,after);
    db_query("DROP TRIGGER admin_plan_test_reject_audit ON audit_events").execute(&pool).await.unwrap(); db_query("DROP FUNCTION admin_plan_test_reject_audit()").execute(&pool).await.unwrap(); commerce_tests::drop_env(admin,schema,vec![pool,other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_plan_force_update_propagates_entitlements_to_current_users() {
    let (admin, schema, pool, other, _) = super::commerce_tests::domain_env().await;
    let (state, headers, _) = admin_state_and_headers(&pool).await;
    let plan: Uuid = db_query("INSERT INTO plans(tenant_id,id,slug,name,description,interval_days,price_minor,traffic_limit_bytes,speed_limit_bps,is_active,is_visible,sell,renew,sort,capacity_limit,device_limit,reset_traffic_method,tags) VALUES(sevenboard_tenant_or_null(),$1,'force-update','Force update','',30,100,1073741824,0,true,true,true,true,1,NULL,1,0,'[]') RETURNING id")
        .bind(Uuid::new_v4()).fetch_one(&pool).await.unwrap().get("id");
    let user = admin_seed_user(&pool).await;
    db_query("UPDATE users SET current_plan_id=$1,traffic_limit_bytes=1073741824,speed_limit_bps=0,device_limit=1 WHERE tenant_id=sevenboard_tenant_or_null() AND id=$2")
        .bind(plan).bind(user).execute(&pool).await.unwrap();
    let compat: i64 = db_query("SELECT compat_plan_id FROM plans WHERE id=$1").bind(plan).fetch_one(&pool).await.unwrap().get(0);
    let response = xboard_admin_plan_save(State(state), headers, admin_json(json!({"id":compat,"name":"Force update","transfer_enable":"200","speed_limit":"50","device_limit":"3","force_update":true}))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let row = db_query("SELECT traffic_limit_bytes,speed_limit_bps,device_limit FROM users WHERE id=$1").bind(user).fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<i64,_>("traffic_limit_bytes"),200*1073741824);
    assert_eq!(row.get::<i64,_>("speed_limit_bps"),50*125000);
    assert_eq!(row.get::<i32,_>("device_limit"),3);
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_node_machine_schema_tenants() {
    let (admin, schema, pool, other, tenant_b) = commerce_tests::domain_env().await;
    migrations::run_migrations(&pool, false).await.unwrap();
    let tables = ["node_groups","node_group_memberships","node_route_rules","node_route_bindings","machines","machine_load_samples","node_traffic_reset_baselines"];
    let mut parents = Vec::new();
    for tenant_pool in [&pool, &other] {
        let node = Uuid::new_v4();
        let machine = Uuid::new_v4();
        let group = Uuid::new_v4();
        let route = Uuid::new_v4();
        db_query("INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'schema-machine','env:SEVENBOARD_MACHINE_TEST')").bind(machine).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind,machine_id) VALUES(sevenboard_tenant_or_null(),$1,'schema-node','static',$2)").bind(node).bind(machine).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO node_groups(tenant_id,id,name) VALUES(sevenboard_tenant_or_null(),$1,'schema-group')").bind(group).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO node_route_rules(tenant_id,id,remarks,match_rules,action) VALUES(sevenboard_tenant_or_null(),$1,'schema-route','[]','direct')").bind(route).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO node_group_memberships(tenant_id,group_id,logical_node_id) VALUES(sevenboard_tenant_or_null(),$1,$2)").bind(group).bind(node).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO node_route_bindings(tenant_id,logical_node_id,route_id) VALUES(sevenboard_tenant_or_null(),$1,$2)").bind(node).bind(route).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO machine_load_samples(tenant_id,machine_id,cpu_usage_percent,memory_total_bytes,memory_used_bytes,disk_total_bytes,disk_used_bytes,upload_bytes_per_second,download_bytes_per_second) VALUES(sevenboard_tenant_or_null(),$1,1,100,1,100,1,0,0)").bind(machine).execute(tenant_pool).await.unwrap();
        db_query("INSERT INTO node_traffic_reset_baselines(tenant_id,logical_node_id) VALUES(sevenboard_tenant_or_null(),$1)").bind(node).execute(tenant_pool).await.unwrap();
        parents.push((node,machine,group,route));
    }
    for table in tables {
        let security = db_query("SELECT relrowsecurity,relforcerowsecurity FROM pg_class WHERE oid=$1::regclass").bind(table).fetch_one(&pool).await.unwrap();
        assert!(security.get::<bool,_>(0) && security.get::<bool,_>(1));
        for tenant_pool in [&pool,&other] {
            let sql = format!("SELECT count(*) FROM {table} WHERE tenant_id=sevenboard_tenant_or_null()");
            assert_eq!(db_query(&sql).fetch_one(tenant_pool).await.unwrap().get::<i64,_>(0),1);
        }
        let ids_sql = format!("SELECT id::text FROM {table} WHERE tenant_id=sevenboard_tenant_or_null()");
        let own_ids: Vec<String> = db_query(&ids_sql).fetch_all(&pool).await.unwrap().iter().map(|r| r.get(0)).collect();
        let foreign_ids: Vec<String> = db_query(&ids_sql).fetch_all(&other).await.unwrap().iter().map(|r| r.get(0)).collect();
        for (tenant_pool, inaccessible_ids) in [(&pool,&foreign_ids),(&other,&own_ids)] {
            let foreign_ids_sql = format!("SELECT count(*) FROM {table} WHERE tenant_id=sevenboard_tenant_or_null() AND id::text=ANY($1)");
            assert_eq!(db_query(&foreign_ids_sql).bind(inaccessible_ids).fetch_one(tenant_pool).await.unwrap().get::<i64,_>(0),0);
        }
        let update_sql = format!("UPDATE {table} SET tenant_id=$1 WHERE tenant_id=sevenboard_tenant_or_null()");
        assert!(db_query(&update_sql).bind(tenant_b).execute(&pool).await.is_err());
    }
    let (node_a,machine_a,group_a,route_a) = parents[0];
    let (node_b,_,_,_) = parents[1];
    let group_insert = "INSERT INTO node_group_memberships(tenant_id,group_id,logical_node_id) VALUES(sevenboard_tenant_or_null(),$1,$2)";
    assert!(db_query(group_insert).bind(group_a).bind(node_b).execute(&other).await.is_err());
    assert!(db_query("INSERT INTO machine_load_samples(tenant_id,machine_id,cpu_usage_percent,memory_total_bytes,memory_used_bytes,disk_total_bytes,disk_used_bytes,upload_bytes_per_second,download_bytes_per_second) VALUES(sevenboard_tenant_or_null(),$1,1,100,1,100,1,0,0)").bind(machine_a).execute(&other).await.is_err());
    assert!(db_query("INSERT INTO node_route_bindings(tenant_id,logical_node_id,route_id) VALUES(sevenboard_tenant_or_null(),$1,$2)").bind(node_b).bind(route_a).execute(&other).await.is_err());
    assert!(db_query("INSERT INTO node_traffic_reset_baselines(tenant_id,logical_node_id) VALUES(sevenboard_tenant_or_null(),$1)").bind(node_a).execute(&other).await.is_err());
    // 仅关闭父租户匹配触发器，以真实 B 节点验证复合外键独立拒绝 A 节点组。
    let mut tx = other.begin().await.unwrap();
    db_query(&format!("ALTER TABLE {schema}.node_group_memberships DISABLE TRIGGER tenant_match_group_id")).execute(&mut *tx).await.unwrap();
    db_query("SAVEPOINT foreign_parent").execute(&mut *tx).await.unwrap();
    let error = db_query(group_insert).bind(group_a).bind(node_b).execute(&mut *tx).await.unwrap_err();
    assert_eq!(error.as_database_error().and_then(|e| e.code()).as_deref(),Some("23503"));
    db_query("ROLLBACK TO SAVEPOINT foreign_parent").execute(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    let enabled: bool = db_query("SELECT tgenabled='O' FROM pg_trigger WHERE tgrelid=$1::regclass AND tgname='tenant_match_group_id'").bind(format!("{schema}.node_group_memberships")).fetch_one(&pool).await.unwrap().get(0);
    assert!(enabled);
    assert!(db_query("INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'bad','plaintext')").bind(Uuid::new_v4()).execute(&pool).await.is_err());
    commerce_tests::drop_env(admin,schema,vec![pool,other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_node_copy_static_only_tenant() {
    async fn snapshot(pool: &PgPool) -> Vec<(i64, Value)> {
        let mut result = Vec::new();
        for table in ["logical_nodes", "node_protocols", "node_groups", "node_group_memberships", "node_route_rules", "node_route_bindings", "node_user_bindings", "node_members", "node_certificates", "node_traffic_reset_baselines", "audit_events"] {
            let order = if table == "node_user_bindings" { "logical_node_id,user_id" } else { "id" };
            let sql = format!("SELECT count(*)::bigint,COALESCE(jsonb_agg(to_jsonb(t) ORDER BY {order}),'[]'::jsonb) FROM {table} t WHERE tenant_id=sevenboard_tenant_or_null()");
            let row = db_query(&sql).fetch_one(pool).await.unwrap();
            result.push((row.get(0), row.get(1)));
        }
        result
    }
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, actor) = admin_state_and_headers(&pool).await;
    let (foreign_state, foreign_headers, _) = admin_state_and_headers(&other).await;
    let source = Uuid::new_v4();
    let parent = Uuid::new_v4();
    let machine = Uuid::new_v4();
    let group = Uuid::new_v4();
    let route = Uuid::new_v4();
    db_query("INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'copy-machine','env:SEVENBOARD_MACHINE_TEST')").bind(machine).execute(&pool).await.unwrap();
    db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind) VALUES(sevenboard_tenant_or_null(),$1,'copy-parent','static')").bind(parent).execute(&pool).await.unwrap();
    let policy = json!({"server":"copy.example.invalid","port":8443,"tls":{"private_key":"fixture-only","secret_ref":"env:TEST","server_name":"tls.example.invalid"},"items":[{"password":"fixture-only","port":443}],"decryption":"none"});
    let routes = json!({"rules":[{"domain":["example.invalid"],"outbound":"direct","token":"fixture-only"}],"strategy":"IPIfNonMatch"});
    db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind,enabled,show,protocol_policy,route_policy,machine_id,parent_id,sort,desired_revision) VALUES(sevenboard_tenant_or_null(),$1,'copy-source','static',true,true,$2,$3,$4,$5,17,42)").bind(source).bind(&policy).bind(&routes).bind(machine).bind(parent).execute(&pool).await.unwrap();
    for (protocol, enabled, port) in [("vless",true,443),("trojan",false,8443)] {
        db_query("INSERT INTO node_protocols(tenant_id,id,logical_node_id,protocol,enabled,config,revision) VALUES(sevenboard_tenant_or_null(),$1,$2,$3,$4,$5,29)").bind(Uuid::new_v4()).bind(source).bind(protocol).bind(enabled).bind(json!({"port":port,"tls":{"private_key":"fixture-only","server_name":"tls.example.invalid","secret_ref":"env:TEST"}})).execute(&pool).await.unwrap();
    }
    db_query("INSERT INTO node_groups(tenant_id,id,name) VALUES(sevenboard_tenant_or_null(),$1,'copy-group')").bind(group).execute(&pool).await.unwrap();
    db_query("INSERT INTO node_group_memberships(tenant_id,group_id,logical_node_id) VALUES(sevenboard_tenant_or_null(),$1,$2)").bind(group).bind(source).execute(&pool).await.unwrap();
    db_query("INSERT INTO node_route_rules(tenant_id,id,remarks,match_rules,action,action_value) VALUES(sevenboard_tenant_or_null(),$1,'copy-route','[\"domain:example.invalid\"]','proxy','fixture-outbound')").bind(route).execute(&pool).await.unwrap();
    db_query("INSERT INTO node_route_bindings(tenant_id,logical_node_id,route_id,sort) VALUES(sevenboard_tenant_or_null(),$1,$2,13)").bind(source).bind(route).execute(&pool).await.unwrap();
    for enabled in [true,false] {
        let user = Uuid::new_v4();
        db_query("INSERT INTO users(tenant_id,id,email,email_normalized,password_hash) VALUES(sevenboard_tenant_or_null(),$1,$2,$2,'x')").bind(user).bind(format!("{user}@example.invalid")).execute(&pool).await.unwrap();
        db_query("INSERT INTO node_user_bindings(tenant_id,logical_node_id,user_id,enabled) VALUES(sevenboard_tenant_or_null(),$1,$2,$3)").bind(source).bind(user).bind(enabled).execute(&pool).await.unwrap();
    }
    db_query("INSERT INTO node_members(tenant_id,id,logical_node_id,machine_id,member_key,endpoint_host,endpoint_port,report_token_hash,status,config_revision,load_status) VALUES(sevenboard_tenant_or_null(),$1,$2,$3,'copy-member','localhost',443,$4,'online',51,'{\"connections\":9}')").bind(Uuid::new_v4()).bind(source).bind(machine).bind(vec![7_u8;32]).execute(&pool).await.unwrap();
    db_query("INSERT INTO node_certificates(tenant_id,id,logical_node_id,subject,secret_ref,state,revision) VALUES(sevenboard_tenant_or_null(),$1,$2,'copy.example.invalid','env:TEST_CERT','valid',32)").bind(Uuid::new_v4()).bind(source).execute(&pool).await.unwrap();
    db_query("INSERT INTO node_traffic_reset_baselines(tenant_id,logical_node_id,baseline_up_bytes,baseline_down_bytes) VALUES(sevenboard_tenant_or_null(),$1,123,456)").bind(source).execute(&pool).await.unwrap();
    let compat: i64 = db_query("SELECT compat_node_id FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(source).fetch_one(&pool).await.unwrap().get(0);
    let before = snapshot(&pool).await;
    // copy 现与同族 server/manage/* 一致：匿名 → 403（上游 admin 中间件），不再是 401 {"error":...}。
    assert_eq!(xboard_admin_node_copy(State(state.clone()), HeaderMap::new(), admin_json(json!({"id":compat}))).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(xboard_admin_node_copy(State(foreign_state), foreign_headers, admin_json(json!({"id":compat}))).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(snapshot(&pool).await,before);
    assert_eq!(xboard_admin_node_copy(State(state.clone()), headers.clone(), admin_json(json!({"id":compat}))).await.status(), StatusCode::OK);
    let row = db_query("SELECT * FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id<>$1 AND id<>$2").bind(source).bind(parent).fetch_one(&pool).await.unwrap();
    let copied = row.get::<Uuid,_>("id");
    assert_ne!(copied,source);
    assert_ne!(row.get::<i64,_>("compat_node_id"),compat);
    assert!(!row.get::<bool,_>("enabled"));
    assert!(!row.get::<bool,_>("show"));
    assert_eq!(row.get::<String,_>("node_kind"),"static");
    assert_eq!(row.get::<i64,_>("desired_revision"),1);
    assert_eq!(row.get::<i32,_>("sort"),17);
    assert_eq!(row.get::<Option<Uuid>,_>("machine_id"),Some(machine));
    assert_eq!(row.get::<Option<Uuid>,_>("parent_id"),Some(parent));
    assert_eq!(row.get::<Value,_>("protocol_policy"),json!({"server":"copy.example.invalid","port":8443,"tls":{"secret_ref":"env:TEST","server_name":"tls.example.invalid"},"items":[{"port":443}],"decryption":"none"}));
    assert_eq!(row.get::<Value,_>("route_policy"),json!({"rules":[{"domain":["example.invalid"],"outbound":"direct"}],"strategy":"IPIfNonMatch"}));
    let protocols = db_query("SELECT id,protocol,enabled,config,revision FROM node_protocols WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1 ORDER BY protocol").bind(copied).fetch_all(&pool).await.unwrap();
    assert_eq!(protocols.len(),2);
    for protocol in protocols {
        let original = db_query("SELECT id,enabled FROM node_protocols WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1 AND protocol=$2").bind(source).bind(protocol.get::<String,_>("protocol")).fetch_one(&pool).await.unwrap();
        assert_ne!(protocol.get::<Uuid,_>("id"),original.get::<Uuid,_>("id"));
        assert_eq!(protocol.get::<bool,_>("enabled"),original.get::<bool,_>("enabled"));
        assert_eq!(protocol.get::<i64,_>("revision"),1);
        let port = if protocol.get::<String,_>("protocol")=="vless" {443} else {8443};
        assert_eq!(protocol.get::<Value,_>("config"),json!({"port":port,"tls":{"server_name":"tls.example.invalid","secret_ref":"env:TEST"}}));
    }
    for (table, columns, expected_count) in [("node_group_memberships","group_id",1),("node_route_bindings","route_id,sort",1),("node_user_bindings","user_id,enabled",2)] {
        let identity = if table == "node_user_bindings" { "logical_node_id" } else { "id" };
        let sql = format!("SELECT {identity} AS id,to_jsonb(t)-'id'-'tenant_id'-'logical_node_id'-'created_at'-'updated_at' AS config FROM {table} t WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1 ORDER BY {columns}");
        let old = db_query(&sql).bind(source).fetch_all(&pool).await.unwrap();
        let new = db_query(&sql).bind(copied).fetch_all(&pool).await.unwrap();
        assert_eq!(new.len(),expected_count);
        for (old,new) in old.iter().zip(&new) {
            assert_ne!(old.get::<Uuid,_>("id"),new.get::<Uuid,_>("id"));
            assert_eq!(old.get::<Value,_>("config"),new.get::<Value,_>("config"));
        }
    }
    for table in ["node_members","node_certificates","node_traffic_reset_baselines"] {
        let sql = format!("SELECT count(*) FROM {table} WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1");
        assert_eq!(db_query(&sql).bind(copied).fetch_one(&pool).await.unwrap().get::<i64,_>(0),0);
        assert_eq!(db_query(&sql).bind(source).fetch_one(&pool).await.unwrap().get::<i64,_>(0),1);
    }
    let audit = db_query("SELECT resource_type,resource_id,outcome,details FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND actor_admin_id=$1 AND action='node.copy'").bind(actor).fetch_all(&pool).await.unwrap();
    assert_eq!(audit.len(),1);
    assert_eq!(audit[0].get::<String,_>("resource_type"),"logical_node");
    assert_eq!(audit[0].get::<String,_>("resource_id"),copied.to_string());
    assert_eq!(audit[0].get::<String,_>("outcome"),"success");
    assert_eq!(audit[0].get::<Value,_>("details"),json!({"source_id":source,"protocols_copied":2}));
    let before_failure = snapshot(&pool).await;
    db_query(&format!("CREATE FUNCTION {schema}.admin_copy_test_reject_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='node.copy' THEN RAISE EXCEPTION 'fixture audit rejection'; END IF; RETURN NEW; END $$")).execute(&pool).await.unwrap();
    db_query(&format!("CREATE TRIGGER admin_copy_test_reject_audit BEFORE INSERT ON {schema}.audit_events FOR EACH ROW EXECUTE FUNCTION {schema}.admin_copy_test_reject_audit()")).execute(&pool).await.unwrap();
    assert_eq!(xboard_admin_node_copy(State(state), headers, admin_json(json!({"id":compat}))).await.status(),StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(snapshot(&pool).await,before_failure,"审计失败必须回滚全部关联行和计数，而不只是节点");
    db_query(&format!("DROP TRIGGER admin_copy_test_reject_audit ON {schema}.audit_events")).execute(&pool).await.unwrap();
    db_query(&format!("DROP FUNCTION {schema}.admin_copy_test_reject_audit()")).execute(&pool).await.unwrap();
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_node_batch_and_machine_history_tenant() {
    async fn snapshot(pool: &PgPool) -> Vec<Value> {
        let mut result = Vec::new();
        for table in ["logical_nodes","node_members","machines","machine_load_samples","traffic_batches","node_traffic_reset_baselines","audit_events"] {
            let sql = format!("SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY id),'[]'::jsonb) FROM {table} t WHERE tenant_id=sevenboard_tenant_or_null()");
            result.push(db_query(&sql).fetch_one(pool).await.unwrap().get(0));
        }
        result
    }
    async fn audit_targets(pool: &PgPool, actor: i64, action: &str, targets: &[Uuid], repetitions: usize) {
        let rows = db_query("SELECT resource_type,resource_id,outcome FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND actor_admin_id=$1 AND action=$2").bind(actor).bind(action).fetch_all(pool).await.unwrap();
        assert_eq!(rows.len(),targets.len()*repetitions);
        for target in targets {
            assert_eq!(rows.iter().filter(|r| r.get::<String,_>("resource_id")==target.to_string()).count(),repetitions);
        }
        for row in rows {
            assert_eq!(row.get::<String,_>("resource_type"),"logical_node");
            assert_eq!(row.get::<String,_>("outcome"),"success");
        }
    }
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, actor) = admin_state_and_headers(&pool).await;
    let (foreign_state, foreign_headers, _) = admin_state_and_headers(&other).await;
    let machine = Uuid::new_v4();
    let nodes = [Uuid::new_v4(),Uuid::new_v4()];
    let mut ids = Vec::<i64>::new();
    let mut batches = Vec::<(Uuid,Value)>::new();
    db_query("INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'machine','env:SEVENBOARD_MACHINE_TEST')").bind(machine).execute(&pool).await.unwrap();
    for (index,node) in nodes.iter().enumerate() {
        let member = Uuid::new_v4();
        let batch = Uuid::new_v4();
        ids.push(db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind,machine_id) VALUES(sevenboard_tenant_or_null(),$1,$2,'static',$3) RETURNING compat_node_id").bind(node).bind(format!("batch-node-{index}")).bind(machine).fetch_one(&pool).await.unwrap().get(0));
        db_query("INSERT INTO node_members(tenant_id,id,logical_node_id,machine_id,member_key,endpoint_host,endpoint_port,report_token_hash,status) VALUES(sevenboard_tenant_or_null(),$1,$2,$3,$4,'localhost',443,$5,'online')").bind(member).bind(node).bind(machine).bind(member.to_string()).bind(vec![0_u8;32]).execute(&pool).await.unwrap();
        db_query("INSERT INTO traffic_batches(tenant_id,id,node_member_id,node_epoch,first_sequence,last_sequence,payload_sha256,total_up,total_down) VALUES(sevenboard_tenant_or_null(),$1,$2,$3,7,9,$4,100,200)").bind(batch).bind(member).bind(Uuid::new_v4()).bind(vec![index as u8;32]).execute(&pool).await.unwrap();
        batches.push((batch,db_query("SELECT to_jsonb(b) FROM traffic_batches b WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(batch).fetch_one(&pool).await.unwrap().get(0)));
    }
    let foreign_machine: i64 = db_query("INSERT INTO machines(tenant_id,id,name,secret_ref) VALUES(sevenboard_tenant_or_null(),$1,'foreign-machine','env:SEVENBOARD_MACHINE_TEST') RETURNING compat_machine_id").bind(Uuid::new_v4()).fetch_one(&other).await.unwrap().get(0);
    let foreign_node: i64 = db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind) VALUES(sevenboard_tenant_or_null(),$1,'foreign-node','static') RETURNING compat_node_id").bind(Uuid::new_v4()).fetch_one(&other).await.unwrap().get(0);
    let machine_compat: i64 = db_query("SELECT compat_machine_id FROM machines WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(machine).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(xboard_admin_node_sort(State(state.clone()),headers.clone(),admin_json(json!([{"id":ids[0],"order":9},{"id":ids[1],"order":4}]))).await.status(),StatusCode::OK);
    audit_targets(&pool,actor,"node.sort",&nodes,1).await;
    let before = snapshot(&pool).await;
    let foreign_before = snapshot(&other).await;
    for absent in [i64::MAX,foreign_node] {
        assert_eq!(xboard_admin_node_batch_update(State(state.clone()),headers.clone(),admin_json(json!({"ids":[ids[0],absent],"show":0}))).await.status(),StatusCode::BAD_REQUEST);
        assert_eq!(xboard_admin_node_sort(State(state.clone()),headers.clone(),admin_json(json!([{"id":ids[0],"order":99},{"id":absent,"order":98}]))).await.status(),StatusCode::BAD_REQUEST);
        assert_eq!(xboard_admin_node_batch_reset_traffic(State(state.clone()),headers.clone(),admin_json(json!({"ids":[ids[0],absent]}))).await.status(),StatusCode::BAD_REQUEST);
        assert_eq!(xboard_admin_node_batch_delete(State(state.clone()),headers.clone(),admin_json(json!({"ids":[ids[0],absent]}))).await.status(),StatusCode::BAD_REQUEST);
        assert_eq!(snapshot(&pool).await,before);
        assert_eq!(snapshot(&other).await,foreign_before);
    }
    assert_eq!(xboard_admin_node_batch_update(State(state.clone()),headers.clone(),admin_json(json!({"ids":ids,"machine_id":foreign_machine}))).await.status(),StatusCode::BAD_REQUEST);
    assert_eq!(snapshot(&pool).await,before);
    for body in [json!({"ids":ids,"show":0,"enabled":0,"machine_id":null}),json!({"ids":ids,"machine_id":machine_compat}),json!({"ids":ids,"machine_id":null})] {
        let expected_machine = if body["machine_id"].is_null() {None} else {Some(machine)};
        assert_eq!(xboard_admin_node_batch_update(State(state.clone()),headers.clone(),admin_json(body)).await.status(),StatusCode::OK);
        let rows = db_query("SELECT id,machine_id,show,enabled,sort FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id=ANY($1)").bind(nodes.to_vec()).fetch_all(&pool).await.unwrap();
        assert_eq!(rows.len(),2);
        for row in rows {
            assert_eq!(row.get::<Option<Uuid>,_>("machine_id"),expected_machine);
            assert!(!row.get::<bool,_>("show"));
            assert!(!row.get::<bool,_>("enabled"));
            assert_eq!(row.get::<i32,_>("sort"),if row.get::<Uuid,_>("id")==nodes[0] {9} else {4});
        }
    }
    audit_targets(&pool,actor,"node.batch_update",&nodes,3).await;
    // 第二个目标的审计写入失败时，第一个目标、版本和审计也必须整批回滚。
    let before_audit_failure = snapshot(&pool).await;
    let trigger_sql = format!("CREATE FUNCTION {schema}.admin_batch_test_reject_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='node.batch_update' AND NEW.resource_id='{}' THEN RAISE EXCEPTION 'fixture audit rejection'; END IF; RETURN NEW; END $$",nodes[1]);
    db_query(&trigger_sql).execute(&pool).await.unwrap();
    db_query(&format!("CREATE TRIGGER admin_batch_test_reject_audit BEFORE INSERT ON {schema}.audit_events FOR EACH ROW EXECUTE FUNCTION {schema}.admin_batch_test_reject_audit()")).execute(&pool).await.unwrap();
    assert_eq!(xboard_admin_node_batch_update(State(state.clone()),headers.clone(),admin_json(json!({"ids":ids,"show":1,"enabled":1,"machine_id":machine_compat}))).await.status(),StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(snapshot(&pool).await,before_audit_failure);
    db_query(&format!("DROP TRIGGER admin_batch_test_reject_audit ON {schema}.audit_events")).execute(&pool).await.unwrap();
    db_query(&format!("DROP FUNCTION {schema}.admin_batch_test_reject_audit()")).execute(&pool).await.unwrap();
    assert_eq!(xboard_admin_node_reset_traffic(State(state.clone()),headers.clone(),admin_json(json!({"id":ids[0]}))).await.status(),StatusCode::OK);
    assert_eq!(xboard_admin_node_batch_reset_traffic(State(state.clone()),headers.clone(),admin_json(json!({"ids":ids}))).await.status(),StatusCode::OK);
    audit_targets(&pool,actor,"node.reset_traffic",&nodes[..1],1).await;
    audit_targets(&pool,actor,"node.batch_reset_traffic",&nodes,1).await;
    for node in nodes {
        let row = db_query("SELECT baseline_up_bytes,baseline_down_bytes FROM node_traffic_reset_baselines WHERE tenant_id=sevenboard_tenant_or_null() AND logical_node_id=$1").bind(node).fetch_one(&pool).await.unwrap();
        assert_eq!(row.get::<i64,_>("baseline_up_bytes"),100);
        assert_eq!(row.get::<i64,_>("baseline_down_bytes"),200);
        let response = fabric_node_detail(State(state.clone()),headers.clone(),axum::extract::Path(node)).await;
        assert_eq!(response.status(),StatusCode::OK);
        let detail: Value = serde_json::from_slice(&response_bytes(response).await.1).unwrap();
        assert_eq!(detail["traffic_up_bytes"],0);
        assert_eq!(detail["traffic_down_bytes"],0);
    }
    let response = list_fabric_nodes(State(state.clone()),headers.clone(),Query(NodeListQuery{limit:Some(200),cursor:None})).await;
    assert_eq!(response.status(),StatusCode::OK);
    let listed: Value = serde_json::from_slice(&response_bytes(response).await.1).unwrap();
    for node in nodes {
        let item = listed["items"].as_array().unwrap().iter().find(|r| r["logical_id"]==node.to_string()).unwrap();
        assert_eq!(item["traffic_up_bytes"],0);
        assert_eq!(item["traffic_down_bytes"],0);
    }
    for (batch, original) in &batches {
        assert_eq!(db_query("SELECT to_jsonb(b) FROM traffic_batches b WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(batch).fetch_one(&pool).await.unwrap().get::<Value,_>(0),*original);
    }
    let free = Uuid::new_v4();
    let free_id: i64 = db_query("INSERT INTO logical_nodes(tenant_id,id,name,node_kind) VALUES(sevenboard_tenant_or_null(),$1,'free-node','static') RETURNING compat_node_id").bind(free).fetch_one(&pool).await.unwrap().get(0);
    let before_delete = snapshot(&pool).await;
    assert_eq!(xboard_admin_node_batch_delete(State(state.clone()),headers.clone(),admin_json(json!({"ids":[free_id,ids[0]]}))).await.status(),StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(snapshot(&pool).await,before_delete,"外键失败必须回滚节点删除、基线删除及所有审计写入");
    assert_eq!(xboard_admin_node_batch_delete(State(state.clone()),headers.clone(),admin_json(json!({"ids":[free_id]}))).await.status(),StatusCode::OK);
    assert_eq!(db_query("SELECT count(*) FROM logical_nodes WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(free).fetch_one(&pool).await.unwrap().get::<i64,_>(0),0);
    audit_targets(&pool,actor,"node.batch_delete",&[free],1).await;
    // 半小时采样避开移动的一小时边界；小数秒用于检出时间戳四舍五入错误。
    for index in 0..14_i32 {
        db_query("INSERT INTO machine_load_samples(tenant_id,machine_id,sampled_at,cpu_usage_percent,memory_total_bytes,memory_used_bytes,disk_total_bytes,disk_used_bytes,upload_bytes_per_second,download_bytes_per_second) VALUES(sevenboard_tenant_or_null(),$1,now()-make_interval(secs=>$2::double precision)+interval '0.123 seconds',$3,100,10,200,20,5,6)").bind(machine).bind(900+index*1800).bind(f64::from(index)).execute(&pool).await.unwrap();
    }
    for range in [None,Some(1_i64)] {
        let response = xboard_admin_machine_history(State(state.clone()),headers.clone(),Ok(Query(MachineHistoryQuery{machine_id:machine_compat,limit:Some(10),range_hours:range}))).await;
        assert_eq!(response.status(),StatusCode::OK);
        let body: Value = serde_json::from_slice(&response_bytes(response).await.1).unwrap();
        let actual = body["data"].as_array().unwrap();
        let expected = db_query("SELECT FLOOR(EXTRACT(EPOCH FROM sampled_at))::bigint AS recorded_at,cpu_usage_percent FROM machine_load_samples WHERE tenant_id=sevenboard_tenant_or_null() AND machine_id=$1 AND ($2::bigint IS NULL OR FLOOR(EXTRACT(EPOCH FROM sampled_at))::bigint>=FLOOR(EXTRACT(EPOCH FROM now()))::bigint-$2*3600) ORDER BY sampled_at DESC,id DESC LIMIT 10").bind(machine).bind(range).fetch_all(&pool).await.unwrap();
        assert_eq!(actual.len(),if range.is_none() {10} else {2});
        assert_eq!(actual.len(),expected.len());
        assert!(actual.windows(2).all(|r| r[0]["recorded_at"].as_i64().unwrap()<r[1]["recorded_at"].as_i64().unwrap()));
        for (actual,expected) in actual.iter().zip(expected.iter().rev()) {
            assert_eq!(actual["recorded_at"],expected.get::<i64,_>("recorded_at"));
            assert_eq!(actual["cpu"],expected.get::<f64,_>("cpu_usage_percent"));
            assert_eq!(actual["mem_total"],100);
            assert_eq!(actual["mem_used"],10);
            assert_eq!(actual["disk_total"],200);
            assert_eq!(actual["disk_used"],20);
            assert_eq!(actual["net_in_speed"],6);
            assert_eq!(actual["net_out_speed"],5);
        }
    }
    for limit in [0,2,9,1441] {
        assert_eq!(xboard_admin_machine_history(State(state.clone()),headers.clone(),Ok(Query(MachineHistoryQuery{machine_id:machine_compat,limit:Some(limit),range_hours:None}))).await.status(),StatusCode::UNPROCESSABLE_ENTITY);
    }
    let before_denied = snapshot(&pool).await;
    assert_eq!(xboard_admin_machine_history(State(foreign_state.clone()),foreign_headers.clone(),Ok(Query(MachineHistoryQuery{machine_id:machine_compat,limit:Some(10),range_hours:None}))).await.status(),StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(xboard_admin_node_reset_traffic(State(foreign_state),foreign_headers,admin_json(json!({"id":ids[0]}))).await.status(),StatusCode::BAD_REQUEST);
    // history 已与同族管理路由统一为 owner 门禁（上游 admin 中间件 403），不再回 401。
    assert_eq!(xboard_admin_machine_history(State(state.clone()),HeaderMap::new(),Ok(Query(MachineHistoryQuery{machine_id:machine_compat,limit:Some(10),range_hours:None}))).await.status(),StatusCode::FORBIDDEN);
    assert_eq!(snapshot(&pool).await,before_denied);
    // 直接创建真实低权限管理员及有效会话，不以匿名请求代替权限负例。
    let low_email = format!("viewer-{}@example.invalid",Uuid::new_v4());
    let low_actor: i64 = db_query("INSERT INTO admin_users(tenant_id,email,email_normalized,password_hash,roles) VALUES(sevenboard_tenant_or_null(),$1,$1,'x','[\"viewer\"]') RETURNING id").bind(low_email).fetch_one(&pool).await.unwrap().get(0);
    let low_token = format!("viewer-token-{}",Uuid::new_v4());
    db_query("INSERT INTO admin_sessions(tenant_id,id,admin_user_id,token_hash,expires_at) VALUES(sevenboard_tenant_or_null(),$1,$2,$3,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(low_actor).bind(Sha256::digest(low_token.as_bytes()).to_vec()).execute(&pool).await.unwrap();
    let mut low_headers = HeaderMap::new();
    low_headers.insert(AUTHORIZATION,HeaderValue::from_str(&format!("Bearer {low_token}")).unwrap());
    low_headers.insert(CONTENT_TYPE,HeaderValue::from_static("application/json"));
    assert_eq!(xboard_admin_machine_history(State(state.clone()),low_headers.clone(),Ok(Query(MachineHistoryQuery{machine_id:machine_compat,limit:Some(10),range_hours:None}))).await.status(),StatusCode::FORBIDDEN);
    assert_eq!(xboard_admin_node_batch_update(State(state),low_headers,admin_json(json!({"ids":ids,"show":1}))).await.status(),StatusCode::FORBIDDEN);
    assert_eq!(snapshot(&pool).await,before_denied);
    assert_eq!(snapshot(&other).await,foreign_before);
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

fn admin_json(value: Value) -> axum::body::Bytes {
    axum::body::Bytes::from(serde_json::to_vec(&value).unwrap())
}

async fn source_plan_time(pool: &PgPool, id: Uuid) -> i64 {
    db_query("SELECT FLOOR(EXTRACT(EPOCH FROM created_at))::bigint AS created_epoch FROM plans WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(id).fetch_one(pool).await.unwrap().get("created_epoch")
}

async fn admin_seed_user(pool: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    db_query("INSERT INTO users(tenant_id,id,email,email_normalized,password_hash,balance_minor) SELECT sevenboard_tenant_or_null(),$1,$2,$2,'x',0 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(id).bind(format!("{id}@example.invalid")).execute(pool).await.unwrap();
    id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_cross_tenant_read_write_delete_are_isolated() {
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, _) = admin_state_and_headers(&pool).await;
    let (other_state, other_headers, _) = admin_state_and_headers(&other).await;
    let user = admin_seed_user(&pool).await;
    let compat: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
        .bind(user).fetch_one(&pool).await.unwrap().get(0);
    let before: Value = db_query("SELECT to_jsonb(u) FROM users u WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
        .bind(user).fetch_one(&pool).await.unwrap().get(0);
    let read = json!({"filter":[{"id":"id","value":format!("eq:{compat}")}]});
    let response = xboard_admin_user_fetch(State(other_state.clone()), other_headers.clone(), admin_json(read.clone())).await;
    let (status, body) = response_bytes(response).await;
    assert_eq!(status, StatusCode::OK);
    let foreign_read: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(foreign_read["data"]["total"], 0);
    assert_eq!(foreign_read["data"]["data"], json!([]));
    for reference in [json!(user), json!(compat)] {
        assert_eq!(xboard_admin_user_update(State(other_state.clone()), other_headers.clone(), admin_json(json!({"id":reference,"remarks":"cross-tenant overwrite"}))).await.status(), StatusCode::NOT_FOUND);
        assert_eq!(xboard_admin_user_batch_delete(State(other_state.clone()), other_headers.clone(), admin_json(json!({"scope":"selected","user_ids":[reference]}))).await.status(), StatusCode::NOT_FOUND);
    }
    let after: Value = db_query("SELECT to_jsonb(u) FROM users u WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
        .bind(user).fetch_one(&pool).await.unwrap().get(0);
    assert_eq!(after, before, "a real live foreign target must survive unchanged");
    let response = xboard_admin_user_fetch(State(state), headers, admin_json(read)).await;
    let (status, body) = response_bytes(response).await;
    assert_eq!(status, StatusCode::OK);
    let own_read: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(own_read["data"]["total"], 1);
    assert_eq!(own_read["data"]["data"][0]["native_id"], json!(user));
    assert_eq!(own_read["data"]["data"][0]["email"], before["email"]);
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_batch_mutations_have_real_audit_path() {
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, actor) = admin_state_and_headers(&pool).await;
    let ids = [admin_seed_user(&pool).await, admin_seed_user(&pool).await];
    let untouched = admin_seed_user(&pool).await;
    let foreign = admin_seed_user(&other).await;
    let compat: Vec<i64> = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=ANY($1) ORDER BY id")
        .bind(ids.to_vec()).fetch_all(&pool).await.unwrap().iter().map(|r| r.get(0)).collect();
    // 选择中包含真实的外租户目标时必须整体失败，不得部分修改本租户用户。
    assert_eq!(xboard_admin_user_batch_update(State(state.clone()), headers.clone(), admin_json(json!({"scope":"selected","user_ids":[ids[0],foreign],"remarks":"must roll back"}))).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(db_query("SELECT remarks FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
        .bind(ids[0]).fetch_one(&pool).await.unwrap().get::<Option<String>,_>(0), None);
    assert_eq!(db_query("SELECT count(*) FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND actor_admin_id=$1 AND action='user.batchUpdate'")
        .bind(actor).fetch_one(&pool).await.unwrap().get::<i64,_>(0), 0);
    for (action, body) in [
        ("user.batchUpdate", json!({"scope":"selected","user_ids":compat,"remarks":"batch changed","discount":17})),
        ("user.ban", json!({"scope":"selected","user_ids":compat})),
        ("user.batchDelete", json!({"scope":"selected","user_ids":compat})),
    ] {
        let response = match action {
            "user.batchUpdate" => xboard_admin_user_batch_update(State(state.clone()), headers.clone(), admin_json(body)).await,
            "user.ban" => xboard_admin_user_ban(State(state.clone()), headers.clone(), admin_json(body)).await,
            "user.batchDelete" => xboard_admin_user_batch_delete(State(state.clone()), headers.clone(), admin_json(body)).await,
            _ => panic!("未知的测试批量操作：{action}"),
        };
        let (status, bytes) = response_bytes(response).await;
        assert_eq!(status, StatusCode::OK);
        let result: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["data"]["updated"], 2);
        assert_eq!(result["data"]["scope"], "selected");
        let rows = db_query("SELECT id,status,remarks,discount_percent FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=ANY($1)")
            .bind(ids.to_vec()).fetch_all(&pool).await.unwrap();
        if action == "user.batchDelete" {
            assert!(rows.is_empty());
        } else {
            assert_eq!(rows.len(), 2);
            for row in rows {
                assert!(ids.contains(&row.get::<Uuid,_>("id")));
                assert_eq!(row.get::<Option<String>,_>("remarks").as_deref(), Some("batch changed"));
                assert_eq!(row.get::<Option<i16>,_>("discount_percent"), Some(17));
                assert_eq!(row.get::<i16,_>("status"), if action == "user.ban" { 0 } else { 1 });
            }
        }
        let audits = db_query("SELECT resource_type,resource_id,outcome,details FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND actor_admin_id=$1 AND action=$2")
            .bind(actor).bind(action).fetch_all(&pool).await.unwrap();
        assert_eq!(audits.len(), 2);
        let mut resources = Vec::new();
        for audit in audits {
            assert_eq!(audit.get::<String,_>("resource_type"), "user");
            assert_eq!(audit.get::<String,_>("outcome"), "success");
            assert_eq!(audit.get::<Value,_>("details"), json!({"count":1,"scope":"selected"}));
            resources.push(Uuid::parse_str(&audit.get::<String,_>("resource_id")).unwrap());
        }
        resources.sort_unstable();
        let mut expected = ids.to_vec();
        expected.sort_unstable();
        assert_eq!(resources, expected);
    }
    for (check_pool, id) in [(&pool, untouched), (&other, foreign)] {
        let row = db_query("SELECT status,remarks,discount_percent FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
            .bind(id).fetch_one(check_pool).await.unwrap();
        assert_eq!(row.get::<i16,_>("status"), 1);
        assert_eq!(row.get::<Option<String>,_>("remarks"), None);
        assert_eq!(row.get::<Option<i16>,_>("discount_percent"), None);
    }
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_reset_secret_revokes_old_sessions_and_rotates_credentials() {
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, actor) = admin_state_and_headers(&pool).await;
    let user = admin_seed_user(&pool).await;
    let old_credential = Uuid::new_v4();
    db_query("INSERT INTO node_user_credentials(tenant_id,user_id,credential_uuid) SELECT sevenboard_tenant_or_null(),$1,$2 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(user).bind(old_credential).execute(&pool).await.unwrap();
    let compat: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
        .bind(user).fetch_one(&pool).await.unwrap().get(0);
    let mut old_headers = Vec::new();
    let mut session_ids = Vec::new();
    let mut subscription_ids = Vec::new();
    for (generation, _) in [(); 2].iter().enumerate() {
        let token = format!("old-session-{}", Uuid::new_v4());
        let session = Uuid::new_v4();
        db_query("INSERT INTO user_sessions(tenant_id,id,user_id,token_hash,expires_at) SELECT sevenboard_tenant_or_null(),$1,$2,$3,now()+interval '1 hour' WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(session).bind(user).bind(Sha256::digest(token.as_bytes()).to_vec()).execute(&pool).await.unwrap();
        let subscription = Uuid::new_v4();
        db_query("INSERT INTO subscription_tokens(tenant_id,id,user_id,token_hash,generation) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4 WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(subscription).bind(user).bind(Sha256::digest(Uuid::new_v4().as_bytes()).to_vec()).bind(generation as i32).execute(&pool).await.unwrap();
        let mut user_headers = HeaderMap::new();
        user_headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
        let (status, bytes) = response_bytes(user_me(State(state.clone()), user_headers.clone()).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["id"], json!(user));
        old_headers.push(user_headers);
        session_ids.push(session);
        subscription_ids.push(subscription);
    }
    let response = xboard_admin_user_reset_secret(State(state.clone()), headers, admin_json(json!({"id":compat}))).await;
    let (status, bytes) = response_bytes(response).await;
    assert_eq!(status, StatusCode::OK);
    let result: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(result["data"]["id"], json!(user));
    let credential = Uuid::parse_str(result["data"]["uuid"].as_str().unwrap()).unwrap();
    assert_ne!(credential, old_credential);
    assert_eq!(db_query("SELECT credential_uuid FROM node_user_credentials WHERE tenant_id=sevenboard_tenant_or_null() AND user_id=$1")
        .bind(user).fetch_one(&pool).await.unwrap().get::<Uuid,_>(0), credential);
    for user_headers in old_headers {
        assert_eq!(user_me(State(state.clone()), user_headers).await.status(), StatusCode::UNAUTHORIZED);
    }
    for (sql, expected_ids) in [
        ("SELECT id,revoked_at IS NOT NULL AS revoked FROM user_sessions WHERE tenant_id=sevenboard_tenant_or_null() AND user_id=$1", session_ids),
        ("SELECT id,revoked_at IS NOT NULL AS revoked FROM subscription_tokens WHERE tenant_id=sevenboard_tenant_or_null() AND user_id=$1", subscription_ids),
    ] {
        let rows = db_query(sql).bind(user).fetch_all(&pool).await.unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert!(expected_ids.contains(&row.get::<Uuid,_>("id")));
            assert!(row.get::<bool,_>("revoked"));
        }
    }
    let audits = db_query("SELECT resource_type,resource_id,outcome,details FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND actor_admin_id=$1 AND action='user.resetSecret'")
        .bind(actor).fetch_all(&pool).await.unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].get::<String,_>("resource_type"), "user");
    assert_eq!(audits[0].get::<String,_>("resource_id"), user.to_string());
    assert_eq!(audits[0].get::<String,_>("outcome"), "success");
    assert_eq!(audits[0].get::<Value,_>("details"), json!({"sessions_revoked":2,"subscription_tokens_revoked":2}));
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_dump_csv_scope_formula_and_tenant_isolation() {
    let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
    let (state, headers, _) = admin_state_and_headers(&pool).await;
    let user = admin_seed_user(&pool).await;
    let unselected = admin_seed_user(&pool).await;
    let foreign = admin_seed_user(&other).await;
    let email = "=formula,\"quoted\"@example.invalid";
    let other_email = "unselected@example.invalid";
    let foreign_email = "+foreign@example.invalid";
    for (check_pool, id, address, balance) in [
        (&pool, user, email, 123_i64),
        (&pool, unselected, other_email, 456_i64),
        (&other, foreign, foreign_email, 123_i64),
    ] {
        db_query("UPDATE users SET email=$2,email_normalized=$2,balance_minor=$3 WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
            .bind(id).bind(address).bind(balance).execute(check_pool).await.unwrap();
    }
    let compat: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
        .bind(user).fetch_one(&pool).await.unwrap().get(0);
    let expected_header = "\u{feff}email,balance_minor,commission_balance_minor,traffic_limit_bytes,traffic_used_bytes,u,d,expired_at,plan";
    // 公式防护与 RFC4180 双引号转义必须作用于真实导出的列。
    let selected_prefix = "\"'=formula,\"\"quoted\"\"@example.invalid\",\"123\",";
    for request in [
        json!({"scope":"selected","user_ids":[compat]}),
        json!({"scope":"filtered","filter":[{"id":"balance","value":"eq:123"}]}),
        json!({"filter":[{"id":"balance","value":"eq:123"}]}),
        json!({"scope":"all","filter":[{"id":"balance","value":"eq:123"}]}),
    ] {
        let all = request["scope"] == "all";
        let response = xboard_admin_user_dump_csv(State(state.clone()), headers.clone(), admin_json(request)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get(CONTENT_TYPE).unwrap(), "text/csv; charset=utf-8");
        assert_eq!(response.headers().get(axum::http::header::CONTENT_DISPOSITION).unwrap(), "attachment; filename=users.csv");
        let csv = String::from_utf8(response_bytes(response).await.1).unwrap();
        let lines: Vec<_> = csv.split("\r\n").collect();
        assert_eq!(lines[0], expected_header);
        assert_eq!(lines.last(), Some(&""));
        assert_eq!(lines.len(), if all { 4 } else { 3 });
        assert_eq!(lines.iter().filter(|line| line.starts_with(selected_prefix)).count(), 1);
        assert_eq!(lines.iter().filter(|line| line.starts_with("\"unselected@example.invalid\",\"456\",")).count(), usize::from(all));
        assert!(!csv.contains(foreign_email));
        assert!(!csv.contains("\"=formula"), "unprotected formula must never be exported");
    }
    assert_eq!(xboard_admin_user_dump_csv(State(state.clone()), headers.clone(), admin_json(json!({"scope":"selected","user_ids":[user,foreign]}))).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(xboard_admin_user_dump_csv(State(state), headers, admin_json(json!({"scope":"selected","user_ids":[]}))).await.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let row = db_query("SELECT email,balance_minor FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
        .bind(foreign).fetch_one(&other).await.unwrap();
    assert_eq!(row.get::<String,_>("email"), foreign_email);
    assert_eq!(row.get::<i64,_>("balance_minor"), 123);
    commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
}
