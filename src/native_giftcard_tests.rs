//! 一次性受限角色数据库测试；使用 --test-threads=1 串行执行。
//! 复用有安全守卫的commerce夹具：管理员池1 + 租户A池4 + 租户B池1 = 6 <= 7。
//! 导出测试只在内存比较内容，不输出兑换码、响应或CSV到终端/日志。
use super::commerce_tests::{domain_env, drop_env};
use super::*;
use sqlx_core::row::Row;

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_giftcard_admin_management_snapshot_export_and_tenant_negatives() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let actor:i64=db_query("INSERT INTO admin_users(tenant_id,email,email_normalized,password_hash) SELECT sevenboard_tenant_or_null(),'giftadmin@example.invalid','giftadmin@example.invalid','x' WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id").fetch_one(&pool).await.unwrap().get("id");
    let map = json!({"name":"Original","type":1,"rewards":{"balance":30}});
    let saved = gift_admin_save_template(&pool, actor, map.as_object().unwrap(), true)
        .await
        .unwrap();
    let t = saved["id"].as_i64().unwrap();
    let foreign = json!({"id":t,"name":"Foreign"});
    assert!(
        gift_admin_save_template(&other, actor, foreign.as_object().unwrap(), false)
            .await
            .is_err()
    );
    let batch = gift_admin_generate(
        &pool,
        &GiftGenerate {
            template: t,
            count: 2,
            prefix: "GC".into(),
            hours: Some(24),
            max: 2,
            csv: false,
        },
    )
    .await
    .unwrap();
    assert!(gift_admin_delete_template(&pool, t).await.is_err());
    assert!(gift_admin_export(&other, &batch, false).await.is_err());
    let exported = gift_admin_export(&pool, &batch, false).await.unwrap();
    assert!(exported.lines().count() == 2);
    let csv = gift_admin_export(&pool, &batch, true).await.unwrap();
    assert!(csv.lines().count() == 3);
    let update = json!({"id":t,"name":"Changed","rewards":{"balance":999}});
    gift_admin_save_template(&pool, actor, update.as_object().unwrap(), false)
        .await
        .unwrap();
    let row=db_query("SELECT id,code,template_snapshot FROM gift_card_codes WHERE batch_id=$1 AND tenant_id=sevenboard_tenant_or_null() ORDER BY id LIMIT 1").bind(&batch).fetch_one(&pool).await.unwrap();
    let id: i64 = row.get("id");
    let s: Value = row.get("template_snapshot");
    assert_eq!(s["name"], "Original");
    assert_eq!(s["rewards"]["balance"], 30);
    let idmap = json!({"id":id});
    assert!(
        gift_admin_update_code(&other, idmap.as_object().unwrap(), "disable")
            .await
            .is_err()
    );
    gift_admin_update_code(&pool, idmap.as_object().unwrap(), "disable")
        .await
        .unwrap();
    let u = user(&pool).await;
    let code: String = row.get("code");
    assert!(redeem_gift_card(&pool, u, &code, None).await.is_err());
    gift_admin_update_code(&pool, idmap.as_object().unwrap(), "enable")
        .await
        .unwrap();
    redeem_gift_card(&pool, u, &code, None).await.unwrap();
    let max = json!({"id":id,"max_usage":0});
    assert!(
        gift_admin_update_code(&pool, max.as_object().unwrap(), "update")
            .await
            .is_err()
    );
    assert!(
        gift_admin_update_code(&pool, idmap.as_object().unwrap(), "delete")
            .await
            .is_err()
    );
    let unused:i64=db_query("SELECT id FROM gift_card_codes WHERE batch_id=$1 AND id<>$2 AND tenant_id=sevenboard_tenant_or_null()").bind(&batch).bind(id).fetch_one(&pool).await.unwrap().get("id");
    gift_admin_update_code(&pool, json!({"id":unused}).as_object().unwrap(), "delete")
        .await
        .unwrap();
    let empty = gift_admin_save_template(
        &pool,
        actor,
        json!({"name":"Empty","type":1,"rewards":{}})
            .as_object()
            .unwrap(),
        true,
    )
    .await
    .unwrap();
    gift_admin_delete_template(&pool, empty["id"].as_i64().unwrap())
        .await
        .unwrap();
    drop_env(admin, schema, vec![pool, other]).await;
}

async fn user(pool: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    db_query("INSERT INTO users(tenant_id,id,email,email_normalized,password_hash) SELECT sevenboard_tenant_or_null(),$1,$2,$2,'x' WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(id).bind(format!("{id}@example.invalid")).execute(pool).await.unwrap();
    id
}
async fn template(pool: &PgPool, kind: i16, reward: Value, limits: Value) -> i64 {
    db_query("INSERT INTO gift_card_templates(tenant_id,name,type,rewards,limits) SELECT sevenboard_tenant_or_null(),'Test card',$1,$2,$3 WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id")
        .bind(kind).bind(reward).bind(limits).fetch_one(pool).await.unwrap().get("id")
}
async fn code(pool: &PgPool, t: i64, s: &str, max: i32) -> i64 {
    db_query("INSERT INTO gift_card_codes(tenant_id,template_id,code,max_usage) SELECT sevenboard_tenant_or_null(),$1,$2,$3 WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id")
        .bind(t).bind(s).bind(max).fetch_one(pool).await.unwrap().get("id")
}
async fn count(pool: &PgPool, table: &str) -> i64 {
    db_query(&format!(
        "SELECT count(*)::bigint AS n FROM {table} WHERE tenant_id=sevenboard_tenant_or_null()"
    ))
    .fetch_one(pool)
    .await
    .unwrap()
    .get("n")
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_giftcard_concurrent_redeem_wallet_once_and_tenant_isolation() {
    let (admin, schema, pool, other, tenant_b) = domain_env().await;
    let u = user(&pool).await;
    let t = template(&pool, 1, json!({"balance":105}), json!({})).await;
    let c = code(&pool, t, "GCLOCALTEST0001", 1).await;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let p = pool.clone();
        tasks.push(tokio::spawn(async move {
            redeem_gift_card(&p, u, "GCLOCALTEST0001", None)
                .await
                .is_ok()
        }));
    }
    let mut success = 0;
    for task in tasks {
        success += i32::from(task.await.unwrap());
    }
    assert_eq!(success, 1);
    assert_eq!(count(&pool, "gift_card_usages").await, 1);
    assert_eq!(count(&pool, "wallet_entries").await, 1);
    let balance: i64 = db_query(
        "SELECT balance_minor FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(u)
    .fetch_one(&pool)
    .await
    .unwrap()
    .get("balance_minor");
    assert_eq!(balance, 105);
    assert!(
        redeem_gift_card(&pool, u, "GCLOCALTEST0001", None)
            .await
            .is_err()
    );
    let h = gift_card_history(&pool, u, 1, 15).await.unwrap();
    let id = h["data"][0]["id"].as_i64().unwrap();
    assert_eq!(h["pagination"]["total"], 1);
    assert_eq!(h["data"][0]["code"], "GCLOCALT****");
    assert!(gift_card_detail(&pool, u, id).await.unwrap().is_some());
    let stranger = user(&pool).await;
    assert!(
        gift_card_detail(&pool, stranger, id)
            .await
            .unwrap()
            .is_none()
    );
    let foreign = user(&other).await;
    assert!(
        check_gift_card(&other, foreign, "GCLOCALTEST0001")
            .await
            .is_err()
    );
    assert!(
        gift_card_detail(&other, foreign, id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(count(&other, "gift_card_codes").await, 0);
    assert_eq!(count(&other, "gift_card_usages").await, 0);
    assert_eq!(count(&other, "wallet_entries").await, 0);
    let cross=db_query("INSERT INTO gift_card_codes(tenant_id,template_id,code) SELECT sevenboard_tenant_or_null(),$1,'FOREIGNKEYTEST' WHERE sevenboard_tenant_or_null() IS NOT NULL").bind(t).execute(&other).await;
    assert!(cross.is_err());
    assert!(db_query("UPDATE gift_card_codes SET tenant_id=$2 WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(c).bind(tenant_b).execute(&pool).await.is_err());
    for table in ["gift_card_templates", "gift_card_codes", "gift_card_usages"] {
        let row = db_query(
            "SELECT relrowsecurity,relforcerowsecurity FROM pg_class WHERE oid=$1::regclass",
        )
        .bind(table)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(row.get::<bool, _>("relrowsecurity"));
        assert!(row.get::<bool, _>("relforcerowsecurity"));
    }
    drop_env(admin, schema, vec![pool, other]).await;
}
#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_giftcard_expired_disabled_limits_and_snapshot() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let u = user(&pool).await;
    let t = template(
        &pool,
        1,
        json!({"balance":50}),
        json!({"max_use_per_user":1}),
    )
    .await;
    let first = code(&pool, t, "GCLOCALTEST0002", 2).await;
    code(&pool, t, "GCLOCALTEST0003", 1).await;
    db_query(r#"UPDATE gift_card_templates SET rewards='{"balance":999}'::jsonb WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()"#).bind(t).execute(&pool).await.unwrap();
    let result = redeem_gift_card(&pool, u, "GCLOCALTEST0002", None)
        .await
        .unwrap();
    assert_eq!(result["rewards"]["balance"], 50);
    assert_eq!(
        check_gift_card(&pool, u, "GCLOCALTEST0003").await.unwrap()["reason"],
        "您已达到此礼品卡的使用限制"
    );
    assert!(
        redeem_gift_card(&pool, u, "GCLOCALTEST0003", None)
            .await
            .is_err()
    );
    db_query("UPDATE gift_card_codes SET expires_at=now()-interval '1 second' WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(first).execute(&pool).await.unwrap();
    assert!(check_gift_card(&pool, u, "GCLOCALTEST0002").await.is_err());
    db_query("UPDATE gift_card_codes SET status=3 WHERE code='GCLOCALTEST0003' AND tenant_id=sevenboard_tenant_or_null()").execute(&pool).await.unwrap();
    assert!(
        redeem_gift_card(&pool, u, "GCLOCALTEST0003", None)
            .await
            .is_err()
    );
    db_query("UPDATE gift_card_templates SET status=false WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(t).execute(&pool).await.unwrap();
    assert!(check_gift_card(&pool, u, "GCLOCALTEST0003").await.is_err());
    assert_eq!(count(&pool, "wallet_entries").await, 1);
    let multi = template(&pool, 1, json!({"balance":5}), json!({})).await;
    let multi_id = code(&pool, multi, "GCLOCALMULTI001", 2).await;
    redeem_gift_card(&pool, u, "GCLOCALMULTI001", None)
        .await
        .unwrap();
    redeem_gift_card(&pool, u, "GCLOCALMULTI001", None)
        .await
        .unwrap();
    assert!(
        redeem_gift_card(&pool, u, "GCLOCALMULTI001", None)
            .await
            .is_err()
    );
    let used:i32=db_query("SELECT usage_count FROM gift_card_codes WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(multi_id).fetch_one(&pool).await.unwrap().get("usage_count");
    assert_eq!(used, 2);
    assert_eq!(count(&pool, "wallet_entries").await, 3);
    assert_eq!(count(&pool, "gift_card_usages").await, 3);
    drop_env(admin, schema, vec![pool, other]).await;
}
#[tokio::test]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_giftcard_plan_traffic_reset_expiry_inviter_and_mystery() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let u = user(&pool).await;
    let inviter = user(&pool).await;
    db_query(
        "UPDATE users SET invite_user_id=$2 WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(u)
    .bind(inviter)
    .execute(&pool)
    .await
    .unwrap();
    let plan = Uuid::new_v4();
    let plan_id:i64=db_query("INSERT INTO plans(tenant_id,id,slug,name,interval_days,traffic_limit_bytes) SELECT sevenboard_tenant_or_null(),$1,'gift-plan','Gift plan',30,1000 WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING compat_plan_id").bind(plan).fetch_one(&pool).await.unwrap().get("compat_plan_id");
    let t = template(
        &pool,
        2,
        json!({"plan_id":plan_id,"plan_validity_days":30}),
        json!({}),
    )
    .await;
    code(&pool, t, "GCLOCALPLAN001", 1).await;
    assert_eq!(
        check_gift_card(&pool, u, "GCLOCALPLAN001").await.unwrap()["can_redeem"],
        true
    );
    redeem_gift_card(&pool, u, "GCLOCALPLAN001", None)
        .await
        .unwrap();
    assert_eq!(count(&pool, "subscriptions").await, 1);
    db_query("UPDATE users SET traffic_used_bytes=20,traffic_up_bytes=10,traffic_down_bytes=10 WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(u).execute(&pool).await.unwrap();
    let t=template(&pool,1,json!({"balance":109,"transfer_enable":100,"expire_days":2,"device_limit":2,"reset_package":true,"invite_reward_rate":0.2}),json!({})).await;
    code(&pool, t, "GCLOCALGENERAL1", 1).await;
    redeem_gift_card(&pool, u, "GCLOCALGENERAL1", None)
        .await
        .unwrap();
    let row=db_query("SELECT traffic_limit_bytes,traffic_used_bytes,device_limit, balance_minor FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(u).fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<i64, _>("traffic_limit_bytes"), 1100);
    assert_eq!(row.get::<i64, _>("traffic_used_bytes"), 0);
    assert_eq!(row.get::<i32, _>("device_limit"), 2);
    assert_eq!(row.get::<i64, _>("balance_minor"), 109);
    let row=db_query("SELECT balance_minor,traffic_limit_bytes FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(inviter).fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<i64, _>("balance_minor"), 21);
    assert_eq!(row.get::<i64, _>("traffic_limit_bytes"), 20);
    assert_eq!(count(&pool, "traffic_reset_logs").await, 1);
    let t = template(
        &pool,
        3,
        json!({"random_rewards":[{"weight":1,"balance":7}]}),
        json!({}),
    )
    .await;
    let c = code(&pool, t, "GCLOCALMYSTERY1", 1).await;
    redeem_gift_card(&pool, u, "GCLOCALMYSTERY1", None)
        .await
        .unwrap();
    let r:Value=db_query("SELECT actual_rewards FROM gift_card_codes WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(c).fetch_one(&pool).await.unwrap().get("actual_rewards");
    assert_eq!(r["balance"], 7);
    drop_env(admin, schema, vec![pool, other]).await;
}
