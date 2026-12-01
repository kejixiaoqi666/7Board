//! User detail parity: disposable PostgreSQL plus the real loopback HTTP router.
use super::admin_orders_tests::{body, seed_admin_named, session, state};
use super::commerce_tests::{domain_env, drop_env, seed_admin, seed_plan, seed_user};
use super::*;
use futures_util::FutureExt;

async fn destroy(pool: &PgPool, headers: &HeaderMap, value: Value) -> (StatusCode, Value) {
    body(
        xboard_admin_user_destroy(
            State(state(pool)),
            headers.clone(),
            axum::body::Bytes::from(value.to_string()),
        )
        .await,
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_destroy_is_atomic_and_protects_orders() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool,schema,pool,other,_)=domain_env().await;
        let outcome=std::panic::AssertUnwindSafe(async {
            let owner=session(&pool,seed_admin(&pool).await,"destroy-owner",json!(["owner"])).await;
            let clean=seed_user(&pool,0).await;
            let clean_id:i64=db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(clean).fetch_one(&pool).await.unwrap().get("compat_user_id");
            assert_eq!(destroy(&pool,&owner,json!({"id":0})).await.0,StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(destroy(&pool,&owner,json!({"id":clean_id})).await.0,StatusCode::OK);
            assert!(db_query("SELECT 1 FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(clean).fetch_optional(&pool).await.unwrap().is_none());
            let plan=seed_plan(&pool,"destroy-order-plan",5000,&[("monthly",1200)]).await;
            let protected=seed_user(&pool,0).await;
            let protected_id:i64=db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(protected).fetch_one(&pool).await.unwrap().get("compat_user_id");
            super::admin_orders_tests::order(&pool,protected,plan,"destroy-protection").await;
            assert_eq!(destroy(&pool,&owner,json!({"id":protected_id})).await.0,StatusCode::UNPROCESSABLE_ENTITY);
            assert!(db_query("SELECT 1 FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(protected).fetch_optional(&pool).await.unwrap().is_some());
            let foreign=seed_user(&other,0).await;
            let foreign_id:i64=db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(foreign).fetch_one(&other).await.unwrap().get("compat_user_id");
            assert_eq!(destroy(&pool,&owner,json!({"id":foreign_id})).await.0,StatusCode::NOT_FOUND);
            let (port,_server)=super::admin_plugin_tests::start_server(&schema).await;
            let (status,http)=super::admin_plugin_tests::http_request(port,"/api/v2/plugintest/user/destroy",&owner,Some(json!({"id":protected_id}))).await;
            assert_eq!(status,StatusCode::UNPROCESSABLE_ENTITY,"{http}");
        }).catch_unwind().await;
        drop_env(admin_pool,schema,vec![pool,other]).await;
        assert!(outcome.is_ok(),"destroy failed after fixture cleanup");
    }).await;
}

async fn send_mail(pool: &PgPool, headers: &HeaderMap, value: Value) -> (StatusCode, Value) {
    body(
        xboard_admin_user_send_mail(
            State(state(pool)),
            headers.clone(),
            axum::body::Bytes::from(value.to_string()),
        )
        .await,
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_send_mail_queues_without_smtp_and_isolates_scope() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool,schema,pool,other,_)=domain_env().await;
        let outcome=std::panic::AssertUnwindSafe(async {
            let owner=session(&pool,seed_admin(&pool).await,"send-mail-owner",json!(["owner"])).await;
            let first=seed_user(&pool,0).await; let second=seed_user(&pool,0).await;
            let id1:i64=db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(first).fetch_one(&pool).await.unwrap().get("compat_user_id");
            let id2:i64=db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(second).fetch_one(&pool).await.unwrap().get("compat_user_id");
            assert_eq!(send_mail(&pool,&owner,json!({"scope":"selected","user_ids":[id1],"subject":"Hello","content":"Body"})).await.0,StatusCode::OK);
            let row=db_query("SELECT recipient,status,template,variables FROM mail_outbox WHERE tenant_id=sevenboard_tenant_or_null() ORDER BY created_at DESC LIMIT 1").fetch_one(&pool).await.unwrap();
            assert_eq!(row.get::<String,_>("status"),"queued"); assert_eq!(row.get::<String,_>("template"),"notify");
            assert!(row.get::<Value,_>("variables")["content"]=="Body");
            assert_eq!(send_mail(&pool,&owner,json!({"scope":"selected","user_ids":[]})).await.0,StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(send_mail(&pool,&owner,json!({"scope":"selected","user_ids":[id2],"subject":"","content":"Body"})).await.0,StatusCode::UNPROCESSABLE_ENTITY);
            let before:i64=db_query("SELECT count(*)::bigint AS n FROM mail_outbox WHERE tenant_id=sevenboard_tenant_or_null()").fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(send_mail(&pool,&owner,json!({"scope":"all","subject":"All","content":"B"})).await.0,StatusCode::OK);
            let after:i64=db_query("SELECT count(*)::bigint AS n FROM mail_outbox WHERE tenant_id=sevenboard_tenant_or_null()").fetch_one(&pool).await.unwrap().get("n");
            assert!(after>=before+2);
            let foreign=seed_user(&other,0).await;
            let foreign_email:String=db_query("SELECT email FROM users WHERE id=$1").bind(foreign).fetch_one(&other).await.unwrap().get("email");
            assert!(!db_query("SELECT 1 FROM mail_outbox WHERE tenant_id=sevenboard_tenant_or_null() AND recipient=$1").bind(foreign_email).fetch_optional(&pool).await.unwrap().is_some());
            let (port,_server)=super::admin_plugin_tests::start_server(&schema).await;
            let (status,http)=super::admin_plugin_tests::http_request(port,"/api/v2/plugintest/user/sendMail",&owner,Some(json!({"scope":"selected","user_ids":[id2],"subject":"HTTP","content":"queued only"}))).await;
            assert_eq!(status,StatusCode::OK,"{http}"); assert_eq!(http["data"],true);
        }).catch_unwind().await;
        drop_env(admin_pool,schema,vec![pool,other]).await;
        assert!(outcome.is_ok(),"sendMail failed after fixture cleanup");
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_send_mail_filtered_scope_honours_filter() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool,schema,pool,other,_)=domain_env().await;
        let outcome=std::panic::AssertUnwindSafe(async {
            let owner=session(&pool,seed_admin(&pool).await,"send-mail-filtered",json!(["owner"])).await;
            let target=seed_user(&pool,0).await;
            let bystander=seed_user(&pool,0).await;
            db_query("UPDATE users SET email='filtered-target@example.invalid',email_normalized='filtered-target@example.invalid' WHERE id=$1")
                .bind(target).execute(&pool).await.unwrap();
            db_query("UPDATE users SET email='filtered-bystander@example.invalid',email_normalized='filtered-bystander@example.invalid' WHERE id=$1")
                .bind(bystander).execute(&pool).await.unwrap();
            let request=json!({"scope":"filtered","filter":[{"id":"email","value":"filtered-target@"}],
                "sort":"id","sort_type":"DESC","subject":"Filtered","content":"Only the filtered user"});
            assert_eq!(send_mail(&pool,&owner,request).await.0,StatusCode::OK);
            let rows=db_query("SELECT recipient FROM mail_outbox WHERE tenant_id=sevenboard_tenant_or_null() ORDER BY recipient")
                .fetch_all(&pool).await.unwrap();
            let recipients:Vec<String>=rows.iter().map(|r|r.get::<String,_>("recipient")).collect();
            assert_eq!(recipients,vec!["filtered-target@example.invalid".to_string()],
                "scope=filtered must honour the filter, not mail the whole tenant");
        }).catch_unwind().await;
        drop_env(admin_pool,schema,vec![pool,other]).await;
        assert!(outcome.is_ok(),"filtered sendMail failed after fixture cleanup");
    }).await;
}

async fn generate(pool: &PgPool, headers: &HeaderMap, value: Value) -> (StatusCode, Value) {
    body(
        xboard_admin_user_generate(
            State(state(pool)),
            headers.clone(),
            axum::body::Bytes::from(value.to_string()),
        )
        .await,
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_generate_atomic_credentials_and_http() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool,schema,pool,other,_)=domain_env().await;
        let outcome=std::panic::AssertUnwindSafe(async {
            let owner=session(&pool,seed_admin(&pool).await,"generate-owner",json!(["owner"])).await;
            let p=seed_plan(&pool,"batch-plan",5000,&[("monthly",1200)]).await;
            let plan_id:i64=db_query("SELECT compat_plan_id FROM plans WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(p).fetch_one(&pool).await.unwrap().get("compat_plan_id");
            let request=json!({"email_prefix":"batch","email_suffix":"example.invalid","generate_count":2,"plan_id":plan_id});
            let (status,result)=generate(&pool,&owner,request.clone()).await;
            assert_eq!(status,StatusCode::OK,"batch generation status (credentials deliberately not logged)");
            let rows=result["data"].as_array().unwrap();
            assert_eq!(rows.len(),2);
            assert_eq!(rows[0]["email"],"batch_1@example.invalid");
            for row in rows {
                let email=row["email"].as_str().unwrap();
                let stored=db_query("SELECT u.id,u.password_hash,u.current_plan_id,c.credential_uuid FROM users u JOIN node_user_credentials c ON c.user_id=u.id AND c.tenant_id=sevenboard_tenant_or_null() WHERE u.tenant_id=sevenboard_tenant_or_null() AND u.email=$1")
                    .bind(email).fetch_one(&pool).await.unwrap();
                assert!(bcrypt::verify(email,&stored.get::<String,_>("password_hash")).unwrap());
                assert_eq!(stored.get::<Option<Uuid>,_>("current_plan_id"),Some(p));
                assert_eq!(row["uuid"].as_str().unwrap(),stored.get::<Uuid,_>("credential_uuid").to_string());
                let stable=super::subscription::subscription_token(&pool,stored.get("id"),false).await.unwrap();
                assert!(row["subscribe_url"].as_str().unwrap().ends_with(&stable));
            }
            assert_eq!(generate(&pool,&owner,request).await.0,StatusCode::BAD_REQUEST);
            let before:i64=db_query("SELECT count(*)::bigint AS n FROM users WHERE tenant_id=sevenboard_tenant_or_null()")
                .fetch_one(&pool).await.unwrap().get("n");
            // Seed the second name, then force a collision after the first row was inserted.
            assert_eq!(generate(&pool,&owner,json!({"email_prefix":"rollback_2","email_suffix":"example.invalid"})).await.0,StatusCode::OK);
            assert_eq!(generate(&pool,&owner,json!({"email_prefix":"rollback","email_suffix":"example.invalid","generate_count":2})).await.0,StatusCode::BAD_REQUEST);
            let after:i64=db_query("SELECT count(*)::bigint AS n FROM users WHERE tenant_id=sevenboard_tenant_or_null()")
                .fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(after,before+1,"mid-batch collision must roll back the first user, credential, token and audit");
            let partial:i64=db_query("SELECT count(*)::bigint AS n FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND email='rollback_1@example.invalid'")
                .fetch_one(&pool).await.unwrap().get("n");
            assert_eq!(partial,0);
            for count in [json!(0),json!(-1),json!(501),json!("bad")] {
                assert_eq!(generate(&pool,&owner,json!({"email_suffix":"example.invalid","generate_count":count})).await.0,StatusCode::UNPROCESSABLE_ENTITY);
            }
            let viewer=session(&pool,seed_admin_named(&pool).await,"generate-viewer",json!(["plans.manage"])).await;
            assert_eq!(generate(&pool,&viewer,json!({"email_prefix":"denied","email_suffix":"example.invalid"})).await.0,StatusCode::FORBIDDEN);
            let (port,_server)=super::admin_plugin_tests::start_server(&schema).await;
            let (status,http)=super::admin_plugin_tests::http_request(port,"/api/v2/plugintest/user/generate",&owner,
                Some(json!({"email_prefix":"httpbatch","email_suffix":"example.invalid","generate_count":2}))).await;
            assert_eq!(status,StatusCode::OK,"real HTTP generation");
            assert_eq!(http["data"].as_array().unwrap().len(),2);
        }).catch_unwind().await;
        drop_env(admin_pool,schema,vec![pool,other]).await;
        assert!(outcome.is_ok(),"generation failed after fixture cleanup");
    }).await;
}

async fn detail(pool: &PgPool, headers: &HeaderMap, id: Option<String>) -> (StatusCode, Value) {
    body(
        xboard_admin_user_detail(
            State(state(pool)),
            headers.clone(),
            Query(AdminUserDetailQuery { id }),
        )
        .await,
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_fetch_loopback_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, _) = domain_env().await;
        let outcome = std::panic::AssertUnwindSafe(async {
            let owner = session(&pool, seed_admin(&pool).await, "fetch-loopback", json!(["owner"])).await;
            let user = seed_user(&pool, 0).await;
            let compat: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
                .bind(user).fetch_one(&pool).await.unwrap().get(0);
            let foreign = seed_user(&other, 0).await;
            let foreign_compat: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
                .bind(foreign).fetch_one(&other).await.unwrap().get(0);
            let (port, _server) = super::admin_plugin_tests::start_server(&schema).await;
            let (status, http) = super::admin_plugin_tests::http_request(
                port, "/api/v2/plugintest/user/fetch?current=1&pageSize=10", &owner, None,
            ).await;
            assert_eq!(status, StatusCode::OK, "{http}");
            assert_eq!(http["data"]["total"], 1);
            assert_eq!(http["data"]["data"][0]["id"], compat);
            assert_ne!(http["data"]["data"][0]["id"], foreign_compat);
            let (status, denied) = super::admin_plugin_tests::http_request(
                port, "/api/v2/plugintest/user/fetch?current=0", &owner, None,
            ).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{denied}");
        }).catch_unwind().await;
        drop_env(admin_pool, schema, vec![pool, other]).await;
        assert!(outcome.is_ok(), "fetch loopback contract failed after fixture cleanup");
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_dump_csv_loopback_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, _) = domain_env().await;
        let outcome = std::panic::AssertUnwindSafe(async {
            let owner = session(&pool, seed_admin(&pool).await, "dump-loopback", json!(["owner"])).await;
            let user = seed_user(&pool, 0).await;
            db_query("UPDATE users SET email='=loopback@example.invalid' WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
                .bind(user).execute(&pool).await.unwrap();
            let compat: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
                .bind(user).fetch_one(&pool).await.unwrap().get(0);
            let foreign = seed_user(&other, 0).await;
            let foreign_compat: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
                .bind(foreign).fetch_one(&other).await.unwrap().get(0);
            let (port, _server) = super::admin_plugin_tests::start_server(&schema).await;
            let ids = format!("%5B{compat}%5D");
            let (status, head, csv) = super::admin_plugin_tests::http_raw_get(
                port, &format!("/api/v2/plugintest/user/dumpCSV?scope=selected&user_ids={ids}"), &owner,
            ).await;
            assert_eq!(status, StatusCode::OK, "{head}");
            assert!(head.to_ascii_lowercase().contains("text/csv"));
            assert!(csv.contains("email,balance_minor"));
            assert!(csv.contains("'=loopback@example.invalid"));
            assert!(!csv.contains(&foreign_compat.to_string()));
        }).catch_unwind().await;
        drop_env(admin_pool, schema, vec![pool, other]).await;
        assert!(outcome.is_ok(), "dumpCSV loopback contract failed after fixture cleanup");
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_detail_projection_permissions_and_http() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool,schema,pool,other,_) = domain_env().await;
        let outcome=std::panic::AssertUnwindSafe(async {
            let admin=seed_admin(&pool).await;
            let owner=session(&pool,admin,"user-detail-owner",json!(["owner"])).await;
            let user=seed_user(&pool,1234).await;
            let inviter=seed_user(&pool,0).await;
            let plan=seed_plan(&pool,"user-detail-plan",5000,&[("monthly",1200)]).await;
            db_query("UPDATE users SET invite_user_id=$2,current_plan_id=$3 WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
                .bind(user).bind(inviter).bind(plan).execute(&pool).await.unwrap();
            let id:i64=db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(user).fetch_one(&pool).await.unwrap().get("compat_user_id");
            let (status,result)=detail(&pool,&owner,Some(id.to_string())).await;
            assert_eq!(status,StatusCode::OK,"{result}");
            assert_eq!(result["data"]["id"],id);
            assert_eq!(result["data"]["balance"],1234);
            assert_eq!(result["data"]["plan"]["name"],"user-detail-plan");
            assert!(result["data"]["invite_user"]["id"].is_number());
            assert_eq!(result["data"]["invite_user"].as_object().unwrap().len(),2);
            assert!(!result.to_string().contains("password"));
            for bad in [None,Some("abc".into()),Some("-1".into()),Some("0".into())] {
                assert_eq!(detail(&pool,&owner,bad).await.0,StatusCode::UNPROCESSABLE_ENTITY);
            }
            let foreign=seed_user(&other,0).await;
            let foreign_id:i64=db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(foreign).fetch_one(&other).await.unwrap().get("compat_user_id");
            assert_eq!(detail(&pool,&owner,Some(foreign_id.to_string())).await.0,StatusCode::NOT_FOUND);
            let viewer=session(&pool,seed_admin_named(&pool).await,"user-detail-viewer",json!(["plans.manage"])).await;
            assert_eq!(detail(&pool,&viewer,Some(id.to_string())).await.0,StatusCode::FORBIDDEN);
            let inviter_id:i64=db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(inviter).fetch_one(&pool).await.unwrap().get("compat_user_id");
            assert!(detail(&pool,&owner,Some(inviter_id.to_string())).await.1["data"]["invite_user"].is_null());
            let (port,_server)=super::admin_plugin_tests::start_server(&schema).await;
            let endpoint=format!("/api/v2/plugintest/user/getUserInfoById?id={id}");
            let (status,http)=super::admin_plugin_tests::http_request(port,&endpoint,&owner,None).await;
            assert_eq!(status,StatusCode::OK,"{http}");
            assert_eq!(http["data"]["id"],id);
        }).catch_unwind().await;
        drop_env(admin_pool,schema,vec![pool,other]).await;
        assert!(outcome.is_ok(),"user detail failed after fixture cleanup");
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_reset_secret_loopback_route_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, _) = domain_env().await;
        let outcome = std::panic::AssertUnwindSafe(async {
            let owner = session(&pool, seed_admin(&pool).await, "reset-secret-route", json!(["owner"])).await;
            let user = seed_user(&pool, 0).await;
            let id: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(user).fetch_one(&pool).await.unwrap().get(0);
            let (port, _server) = super::admin_plugin_tests::start_server(&schema).await;
            let (status, out) = super::admin_plugin_tests::http_request(port, "/api/v2/plugintest/user/resetSecret", &owner, Some(json!({"id": id}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"]["id"], json!(user));
            let (status, denied) = super::admin_plugin_tests::http_request(port, "/api/v2/plugintest/user/resetSecret", &HeaderMap::new(), Some(json!({"id": id}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        }).catch_unwind().await;
        drop_env(admin_pool, schema, vec![pool, other]).await;
        assert!(outcome.is_ok(), "resetSecret route contract failed after fixture cleanup");
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_send_mail_loopback_route_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, _) = domain_env().await;
        let outcome = std::panic::AssertUnwindSafe(async {
            let owner = session(&pool, seed_admin(&pool).await, "send-mail-route", json!(["owner"])).await;
            let user = seed_user(&pool, 0).await;
            let id: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(user).fetch_one(&pool).await.unwrap().get(0);
            let (port, _server) = super::admin_plugin_tests::start_server(&schema).await;
            let (status, out) = super::admin_plugin_tests::http_request(port, "/api/v2/plugintest/user/sendMail", &owner, Some(json!({"scope":"selected","user_ids":[id],"subject":"contract","content":"loopback"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert_eq!(db_query("SELECT count(*) FROM mail_outbox WHERE tenant_id=sevenboard_tenant_or_null() AND subject='contract'").fetch_one(&pool).await.unwrap().get::<i64,_>(0), 1);
        }).catch_unwind().await;
        drop_env(admin_pool, schema, vec![pool, other]).await;
        assert!(outcome.is_ok(), "sendMail route contract failed after fixture cleanup");
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_set_invite_loopback_route_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, _) = domain_env().await;
        let outcome = std::panic::AssertUnwindSafe(async {
            let owner = session(&pool, seed_admin(&pool).await, "invite-route", json!(["owner"])).await;
            let user = seed_user(&pool, 0).await;
            let id: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(user).fetch_one(&pool).await.unwrap().get(0);
            let (port, _server) = super::admin_plugin_tests::start_server(&schema).await;
            let (status, out) = super::admin_plugin_tests::http_request(port, "/api/v2/plugintest/user/setInviteUser", &owner, Some(json!({"id": id, "invite_user_id": null}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert!(db_query("SELECT invite_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(user).fetch_one(&pool).await.unwrap().get::<Option<Uuid>,_>(0).is_none());
        }).catch_unwind().await;
        drop_env(admin_pool, schema, vec![pool, other]).await;
        assert!(outcome.is_ok(), "setInviteUser route contract failed after fixture cleanup");
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_user_update_loopback_route_contract() {
    tokio::task::LocalSet::new().run_until(async {
        let (admin_pool, schema, pool, other, _) = domain_env().await;
        let outcome = std::panic::AssertUnwindSafe(async {
            let owner = session(&pool, seed_admin(&pool).await, "update-route", json!(["owner"])).await;
            let user = seed_user(&pool, 0).await;
            let id: i64 = db_query("SELECT compat_user_id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(user).fetch_one(&pool).await.unwrap().get(0);
            let (port, _server) = super::admin_plugin_tests::start_server(&schema).await;
            let (status, out) = super::admin_plugin_tests::http_request(port, "/api/v2/plugintest/user/update", &owner, Some(json!({"id": id, "remarks":"loopback-update"}))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            assert_eq!(out["data"], json!(true));
            assert_eq!(db_query("SELECT remarks FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1").bind(user).fetch_one(&pool).await.unwrap().get::<String,_>(0), "loopback-update");
        }).catch_unwind().await;
        drop_env(admin_pool, schema, vec![pool, other]).await;
        assert!(outcome.is_ok(), "update route contract failed after fixture cleanup");
    }).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required; run alone with --test-threads=1"]
async fn postgres_admin_root_entry_loopback_route_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = domain_env().await;
            let outcome = std::panic::AssertUnwindSafe(async {
                let (port, _server) = super::admin_plugin_tests::start_server(&schema).await;
                let (status, _) = super::admin_plugin_tests::http_request(
                    port,
                    "/plugintest",
                    &HeaderMap::new(),
                    None,
                )
                .await;
                assert_eq!(status, StatusCode::OK);
            })
            .catch_unwind()
            .await;
            drop_env(admin_pool, schema, vec![pool, other]).await;
            assert!(
                outcome.is_ok(),
                "root admin route contract failed after fixture cleanup"
            );
        })
        .await;
}
