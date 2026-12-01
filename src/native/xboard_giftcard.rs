//! 用户端礼品卡适配与共享事务领域服务（P1 1.1）。
//! 上游依据：V1/User/GiftCardController.php、Models/GiftCard{Template,Code,Usage}.php、
//! Services/GiftCardService.php，固定 commit 4f48e61。
//! 有意差异：PostgreSQL ID按租户隔离；发码快照冻结奖励、条件与展示字段，
//! 模板实时status仍可停用兑换。日志不记录明文兑换码。缺失或他人详情ID统一404，
//! 不沿用上游exists校验带来的记录存在性探测。倍率与邀请比例用百万分固定点，
//! 整数奖励一律向下取整；未知或畸形奖励配置以400拒绝，不静默跳过。
//! 盲盒check独立抽样（同上游），redeem实际抽样持久化。套餐奖励同时创建原生
//! subscriptions；流量奖励/重置同步原生计数器。零天套餐保留原到期时间，
//! 原到期为空即终身（同上游）。节日倍率不放大plan_id与invite_reward_rate，
//! 避免上游对全部数字放大导致意外选择其他套餐。
//! 管理端依据V2/Admin/GiftCardController.php与AdminRoute.php：新增giftcard.manage权限。
//! 上游没有generate/history/detail，提供generate-codes/usages的别名和租户限定detail。
//! 上游templates/codes构造data后未使用，这里明确返回字段与pagination；导出不日志输出。
//! 发码用密码学随机UUID而非md5(uniqid)，CSV转义并防公式注入，导出文件名固定。
//! 已用码不可删除；max_usage不能降到usage_count以下（原生约束，400而非DB错误）。
//! 配置采用JSON对象而非任意数组；expires_hours额外上限1000000以阻断时间溢出。
//! CSV时间列使用Unix秒而非服务器本地格式时间，统计按UTC日期，导出固定文件名。
//! CSV增加UTF-8 BOM并共用空白前缀公式防护；前缀/备注只导出现有metadata，不推断旧行。
//! 上游any列表支持GET/POST，其他HTTP方法不开放；跨租户exists统一404，不泄露存在性。
//! 时间约定：用户端与管理端所有Unix秒读取统一FLOOR(EXTRACT(EPOCH FROM ...))::bigint，
//! 与Rust as_secs()保持整秒截断一致，避免PostgreSQL直接转bigint四舍五入导致边界误判。
//! 冷却仅在配置cooldown_hours时检查，缺省即无冷却（同上游）。
use super::*;
use axum::body::{Body, Bytes};
use sqlx_core::{row::Row, transaction::Transaction};
use sqlx_postgres::{PgRow, Postgres};

#[derive(Debug)]
pub(crate) enum GiftCardError {
    Business(&'static str),
    Database(SqlxError),
}
impl From<SqlxError> for GiftCardError {
    fn from(value: SqlxError) -> Self {
        Self::Database(value)
    }
}
type GiftResult<T> = Result<T, GiftCardError>;
fn invalid() -> GiftCardError {
    GiftCardError::Business("礼品卡奖励配置无效")
}
fn integer(v: &Value, key: &str) -> GiftResult<i64> {
    v.get(key).map_or(Ok(0), |n| {
        n.as_i64().filter(|n| *n >= 0).ok_or_else(invalid)
    })
}
const SCALE: i64 = 1_000_000;
fn fixed(v: &Value) -> GiftResult<i64> {
    let s = v.to_string();
    let (whole, fraction) = s.split_once('.').unwrap_or((&s, ""));
    if fraction.len() > 6 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let whole: i64 = whole.parse().map_err(|_| invalid())?;
    if whole < 0 {
        return Err(invalid());
    }
    let fraction: i64 = format!("{fraction:0<6}").parse().map_err(|_| invalid())?;
    whole
        .checked_mul(SCALE)
        .and_then(|n| n.checked_add(fraction))
        .ok_or_else(invalid)
}
fn scaled(n: i64, rate: i64) -> GiftResult<i64> {
    i64::try_from(i128::from(n) * i128::from(rate) / i128::from(SCALE)).map_err(|_| invalid())
}
fn type_name(kind: i64) -> &'static str {
    match kind {
        1 => "通用礼品卡",
        2 => "套餐礼品卡",
        3 => "盲盒礼品卡",
        _ => "未知类型",
    }
}
fn template_info(t: &Value) -> Value {
    json!({"name":t["name"],"description":t["description"],"type":t["type"],
        "type_name":type_name(t["type"].as_i64().unwrap_or(0)),"icon":t["icon"],
        "background_image":t["background_image"],"theme_color":t["theme_color"]})
}
fn multiplier(t: &Value, now: i64) -> GiftResult<i64> {
    let c = &t["special_config"];
    if c["start_time"].as_i64().is_some_and(|s| now >= s)
        && c["end_time"].as_i64().is_some_and(|e| now <= e)
    {
        c.get("festival_bonus").map_or(Ok(SCALE), fixed)
    } else {
        Ok(SCALE)
    }
}
fn rewards(t: &Value, now: i64) -> GiftResult<(Value, i64)> {
    let mut r = t["rewards"].as_object().cloned().ok_or_else(invalid)?;
    if t["type"] == 3
        && let Some(options) = r.get("random_rewards")
    {
        let options = options.as_array().ok_or_else(invalid)?;
        let mut total = 0_i64;
        for option in options {
            total = total
                .checked_add(integer(option, "weight")?)
                .ok_or_else(invalid)?;
        }
        if total <= 0 {
            return Err(invalid());
        }
        let mut bytes = [0_u8; 8];
        random_fill(&mut bytes).map_err(|_| invalid())?;
        // 拒绝采样避免加权盲盒抽样的取模偏差。
        let bound = u64::try_from(total).map_err(|_| invalid())?;
        let cutoff = u64::MAX - u64::MAX % bound;
        let mut draw = u64::from_le_bytes(bytes);
        while draw >= cutoff {
            random_fill(&mut bytes).map_err(|_| invalid())?;
            draw = u64::from_le_bytes(bytes);
        }
        let mut draw = i64::try_from(draw % bound).map_err(|_| invalid())?;
        let mut chosen = None;
        for option in options {
            let weight = integer(option, "weight")?;
            if draw < weight {
                chosen = option.as_object().cloned();
                break;
            }
            draw -= weight;
        }
        r.extend(chosen.ok_or_else(invalid)?);
        r.remove("weight");
    }
    let m = multiplier(t, now)?;
    for key in r.keys() {
        if ![
            "balance",
            "transfer_enable",
            "device_limit",
            "reset_package",
            "plan_id",
            "plan_validity_days",
            "expire_days",
            "invite_reward_rate",
            "random_rewards",
        ]
        .contains(&key.as_str())
        {
            return Err(invalid());
        }
    }
    for key in [
        "balance",
        "transfer_enable",
        "device_limit",
        "plan_id",
        "plan_validity_days",
        "expire_days",
    ] {
        if let Some(v) = r.get(key) {
            let n = v.as_i64().filter(|n| *n >= 0).ok_or_else(invalid)?;
            let n = if m > SCALE && key != "plan_id" {
                scaled(n, m)?
            } else {
                n
            };
            r.insert(key.to_owned(), json!(n));
        }
    }
    if let Some(v) = r.get("invite_reward_rate") {
        fixed(v)?;
    }
    if let Some(v) = r.get("reset_package")
        && !(v.is_boolean() || v.as_i64().is_some_and(|n| n == 0 || n == 1))
    {
        return Err(invalid());
    }
    Ok((Value::Object(r), m))
}
fn truth(v: &Value) -> bool {
    v.as_bool()
        .unwrap_or_else(|| v.as_i64().is_some_and(|n| n != 0))
}
async fn load_code(
    tx: &mut Transaction<'_, Postgres>,
    code: &str,
    lock: bool,
) -> GiftResult<PgRow> {
    // 先锁模板再锁码，让不同码的同模板使用限制也串行判定。
    if lock {
        db_query("SELECT t.id FROM gift_card_templates t JOIN gift_card_codes c ON c.template_id=t.id AND c.tenant_id=t.tenant_id WHERE c.code=$1 AND c.tenant_id=sevenboard_tenant_or_null() AND t.tenant_id=sevenboard_tenant_or_null() FOR UPDATE OF t")
            .bind(code).fetch_optional(&mut **tx).await?;
    }
    let sql = format!(
        "SELECT c.*, t.status AS template_active, FLOOR(EXTRACT(EPOCH FROM c.expires_at))::bigint AS expiry FROM gift_card_codes c JOIN gift_card_templates t ON t.id=c.template_id AND t.tenant_id=c.tenant_id WHERE c.code=$1 AND c.tenant_id=sevenboard_tenant_or_null() AND t.tenant_id=sevenboard_tenant_or_null() {}",
        if lock { "FOR UPDATE OF c" } else { "" }
    );
    db_query(&sql)
        .bind(code)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(GiftCardError::Business("兑换码不存在"))
}
fn active(c: &PgRow, now: i64) -> GiftResult<()> {
    if !c.try_get::<bool, _>("template_active")? {
        return Err(GiftCardError::Business("该礼品卡类型已停用"));
    }
    let status = c.try_get::<i16, _>("status")?;
    if status >= 2
        || c.try_get::<Option<i64>, _>("expiry")?
            .is_some_and(|n| n < now)
        || c.try_get::<i32, _>("usage_count")? >= c.try_get::<i32, _>("max_usage")?
    {
        return Err(GiftCardError::Business(match status {
            0 => "兑换码不可用：未使用",
            1 => "兑换码不可用：已使用",
            2 => "兑换码不可用：已过期",
            _ => "兑换码不可用：已禁用",
        }));
    }
    Ok(())
}
async fn load_user(tx: &mut Transaction<'_, Postgres>, user: Uuid) -> GiftResult<PgRow> {
    db_query("SELECT u.*, p.compat_plan_id, p.sort AS plan_sort, FLOOR(EXTRACT(EPOCH FROM u.created_at))::bigint AS registered, FLOOR(EXTRACT(EPOCH FROM u.expires_at))::bigint AS expiry FROM users u LEFT JOIN plans p ON p.id=u.current_plan_id AND p.tenant_id=sevenboard_tenant_or_null() WHERE u.id=$1 AND u.tenant_id=sevenboard_tenant_or_null()")
        .bind(user).fetch_optional(&mut **tx).await?.ok_or(GiftCardError::Business("用户信息未提供"))
}
async fn eligibility(
    tx: &mut Transaction<'_, Postgres>,
    c: &PgRow,
    u: &PgRow,
    t: &Value,
    now: i64,
) -> GiftResult<Option<&'static str>> {
    let has_plan = u.try_get::<Option<Uuid>, _>("current_plan_id")?.is_some();
    let cond = &t["conditions"];
    let r = &t["rewards"];
    let user = u.try_get::<Uuid, _>("id")?;
    let paid = if truth(&cond["paid_user_only"]) {
        db_query("SELECT id FROM orders WHERE user_id=$1 AND status='paid' AND tenant_id=sevenboard_tenant_or_null() LIMIT 1").bind(user).fetch_optional(&mut **tx).await?.is_some()
    } else {
        true
    };
    let allowed = cond
        .get("allowed_plans")
        .and_then(Value::as_array)
        .is_none_or(|ids| {
            !has_plan
                || ids.contains(&json!(
                    u.try_get::<Option<i64>, _>("compat_plan_id").ok().flatten()
                ))
        });
    if (t["type"] == 1
        && ["transfer_enable", "expire_days", "reset_package"]
            .iter()
            .any(|k| r.get(k).is_some())
        && !has_plan)
        || (t["type"] == 2
            && has_plan
            && u.try_get::<i16, _>("status")? == 1
            && u.try_get::<Option<i64>, _>("expiry")?
                .is_none_or(|n| n > now))
        || (truth(&cond["new_user_only"])
            && u.try_get::<i64, _>("registered")?
                < now.saturating_sub(
                    cond["new_user_max_days"]
                        .as_i64()
                        .unwrap_or(7)
                        .saturating_mul(86400),
                ))
        || !paid
        || !allowed
        || (truth(&cond["require_invite"])
            && u.try_get::<Option<Uuid>, _>("invite_user_id")?.is_none())
    {
        return Ok(Some("您不满足此礼品卡的使用条件"));
    }
    let stats = db_query("SELECT count(*)::bigint AS n, FLOOR(EXTRACT(EPOCH FROM max(created_at)))::bigint AS last FROM gift_card_usages WHERE template_id=$1 AND user_id=$2 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(c.try_get::<i64,_>("template_id")?).bind(user).fetch_one(&mut **tx).await?;
    let limits = &t["limits"];
    if limits["max_use_per_user"]
        .as_i64()
        .is_some_and(|n| stats.try_get::<i64, _>("n").unwrap_or(0) >= n)
        || stats
            .try_get::<Option<i64>, _>("last")?
            .is_some_and(|last| {
                limits["cooldown_hours"]
                    .as_i64()
                    .is_some_and(|hours| now < last.saturating_add(hours.saturating_mul(3600)))
            })
    {
        return Ok(Some("您已达到此礼品卡的使用限制"));
    }
    Ok(None)
}

pub(crate) async fn check_gift_card(pool: &PgPool, user: Uuid, code: &str) -> GiftResult<Value> {
    let mut tx = pool.begin().await?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let c = load_code(&mut tx, code, false).await?;
    active(&c, now)?;
    let t: Value = c.try_get("template_snapshot")?;
    let u = load_user(&mut tx, user).await?;
    let reason = eligibility(&mut tx, &c, &u, &t, now).await?;
    let (preview, _) = rewards(&t, now)?;
    let status = c.try_get::<i16, _>("status")?;
    let mut info = json!({"code":code,"template":template_info(&t),"status":status,
        "status_name":if status==0 {"未使用"} else {"已使用"},"expires_at":c.try_get::<Option<i64>,_>("expiry")?,
        "usage_count":c.try_get::<i32,_>("usage_count")?,"max_usage":c.try_get::<i32,_>("max_usage")?});
    if t["type"] == 2 {
        let plan = db_query("SELECT p.*, FLOOR(EXTRACT(EPOCH FROM p.created_at))::bigint AS created_at, FLOOR(EXTRACT(EPOCH FROM p.updated_at))::bigint AS updated_at, COALESCE((SELECT jsonb_object_agg(pp.period,pp.amount_minor) FROM plan_prices pp WHERE pp.plan_id=p.id AND pp.tenant_id=sevenboard_tenant_or_null()),'{}'::jsonb) AS prices FROM plans p WHERE p.compat_plan_id=$1 AND p.tenant_id=sevenboard_tenant_or_null()")
            .bind(integer(&t["rewards"],"plan_id")?).fetch_optional(&mut *tx).await?;
        if let Some(plan) = plan {
            info["plan_info"] = xboard_plan_resource(&plan, plan.try_get::<Value, _>("prices")?);
        }
    }
    Ok(
        json!({"code_info":info,"reward_preview":preview,"can_redeem":reason.is_none(),"reason":reason}),
    )
}

async fn credit(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    amount: i64,
    key: &str,
) -> GiftResult<()> {
    if amount == 0 {
        return Ok(());
    }
    let after: i64 = db_query("UPDATE users SET balance_minor=balance_minor+$2 WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null() RETURNING balance_minor")
        .bind(user).bind(amount).fetch_one(&mut **tx).await?.try_get("balance_minor")?;
    db_query("INSERT INTO wallet_entries(tenant_id,user_id,wallet,delta_minor,balance_after_minor,reason,idempotency_key) SELECT sevenboard_tenant_or_null(),$1,'balance',$2,$3,'gift_card',$4 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(user).bind(amount).bind(after).bind(key).execute(&mut **tx).await?;
    Ok(())
}
async fn grant(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    r: &Value,
    key: &str,
) -> GiftResult<()> {
    credit(tx, user, integer(r, "balance")?, key).await?;
    // 所有适配层共用本服务；礼品卡权益只在此处写入。
    db_query("UPDATE users SET traffic_limit_bytes=traffic_limit_bytes+$2, device_limit=CASE WHEN $3::bigint>0 THEN COALESCE(device_limit,0)+$3::int ELSE device_limit END, updated_at=now() WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(user).bind(integer(r,"transfer_enable")?).bind(integer(r,"device_limit")?).execute(&mut **tx).await?;
    if truth(&r["reset_package"]) {
        db_query("INSERT INTO traffic_reset_logs(tenant_id,user_id,previous_used_bytes,source) SELECT tenant_id,id,traffic_used_bytes,'gift_card' FROM users WHERE id=$1 AND current_plan_id IS NOT NULL AND tenant_id=sevenboard_tenant_or_null()")
            .bind(user).execute(&mut **tx).await?;
        db_query("UPDATE users SET traffic_used_bytes=0,traffic_up_bytes=0,traffic_down_bytes=0 WHERE id=$1 AND current_plan_id IS NOT NULL AND tenant_id=sevenboard_tenant_or_null()")
            .bind(user).execute(&mut **tx).await?;
        db_query("UPDATE subscriptions SET traffic_used_bytes=0 WHERE user_id=$1 AND status='active' AND tenant_id=sevenboard_tenant_or_null()")
            .bind(user).execute(&mut **tx).await?;
    }
    if r.get("plan_id").is_some() {
        let plan = db_query("SELECT * FROM plans WHERE compat_plan_id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR SHARE")
            .bind(integer(r,"plan_id")?).fetch_optional(&mut **tx).await?.ok_or(GiftCardError::Business("礼品卡套餐不存在"))?;
        let plan_id = plan.try_get::<Uuid, _>("id")?;
        let days = integer(r, "plan_validity_days")?;
        db_query("UPDATE users SET current_plan_id=$2,traffic_limit_bytes=$3,device_limit=$4,speed_limit_bps=$5,expires_at=CASE WHEN $6::bigint>0 THEN GREATEST(now(),COALESCE(expires_at,now()))+($6::bigint * interval '1 day') ELSE expires_at END WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(user).bind(plan_id).bind(plan.try_get::<i64,_>("traffic_limit_bytes")?).bind(plan.try_get::<Option<i32>,_>("device_limit")?).bind(plan.try_get::<i64,_>("speed_limit_bps")?).bind(days).execute(&mut **tx).await?;
        db_query("UPDATE subscriptions SET status='cancelled' WHERE user_id=$1 AND status='active' AND tenant_id=sevenboard_tenant_or_null()")
            .bind(user).execute(&mut **tx).await?;
        db_query("INSERT INTO subscriptions(id,tenant_id,user_id,plan_id,status,starts_at,ends_at,lifetime,traffic_limit_bytes,metadata) SELECT $2,tenant_id,id,current_plan_id,'active',CASE WHEN expires_at<=now() THEN expires_at-interval '1 second' ELSE now() END,expires_at,expires_at IS NULL,traffic_limit_bytes,jsonb_build_object('source','gift_card','redemption',$3::text) FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(user).bind(Uuid::new_v4()).bind(key).execute(&mut **tx).await?;
    } else {
        let days = integer(r, "expire_days")?;
        if days > 0 {
            db_query("UPDATE users SET expires_at=GREATEST(now(),COALESCE(expires_at,now()))+($2::bigint * interval '1 day') WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(user).bind(days).execute(&mut **tx).await?;
            db_query("UPDATE subscriptions s SET ends_at=u.expires_at,lifetime=false FROM users u WHERE s.user_id=u.id AND u.id=$1 AND s.status='active' AND s.tenant_id=sevenboard_tenant_or_null() AND u.tenant_id=sevenboard_tenant_or_null()")
                .bind(user).execute(&mut **tx).await?;
        }
    }
    db_query("UPDATE subscriptions s SET traffic_limit_bytes=u.traffic_limit_bytes FROM users u WHERE s.user_id=u.id AND u.id=$1 AND s.status='active' AND s.tenant_id=sevenboard_tenant_or_null() AND u.tenant_id=sevenboard_tenant_or_null()")
        .bind(user).execute(&mut **tx).await?;
    Ok(())
}
pub(crate) async fn redeem_gift_card(
    pool: &PgPool,
    user: Uuid,
    code: &str,
    agent: Option<&str>,
) -> GiftResult<Value> {
    let mut tx = pool.begin().await?;
    let c = load_code(&mut tx, code, true).await?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    active(&c, now)?;
    // 所有受益用户按UUID顺序锁定，互相邀请的环也保持统一顺序。
    db_query("SELECT id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND (id=$1 OR id=(SELECT invite_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null())) ORDER BY id FOR UPDATE")
        .bind(user).fetch_all(&mut *tx).await?;
    let u = load_user(&mut tx, user).await?;
    let t: Value = c.try_get("template_snapshot")?;
    if let Some(reason) = eligibility(&mut tx, &c, &u, &t, now).await? {
        return Err(GiftCardError::Business(reason));
    }
    let (r, m) = rewards(&t, now)?;
    let id = c.try_get::<i64, _>("id")?;
    let number = c.try_get::<i32, _>("usage_count")? + 1;
    let key = format!("gift-card:{id}:{number}");
    grant(&mut tx, user, &r, &key).await?;
    let inviter = u.try_get::<Option<Uuid>, _>("invite_user_id")?;
    let mut invite_rewards = Value::Null;
    if let (Some(inviter), Some(rate)) = (inviter, r.get("invite_reward_rate")) {
        let rate = fixed(rate)?;
        let balance = scaled(integer(&r, "balance")?, rate)?;
        let traffic = scaled(integer(&r, "transfer_enable")?, rate)?;
        let mut ir = serde_json::Map::new();
        if balance > 0 {
            ir.insert("balance".into(), json!(balance));
        }
        if traffic > 0 {
            ir.insert("transfer_enable".into(), json!(traffic));
        }
        invite_rewards = Value::Object(ir);
        grant(&mut tx, inviter, &invite_rewards, &format!("{key}:invite")).await?;
    }
    db_query("UPDATE gift_card_codes SET status=1,user_id=$2,used_at=now(),usage_count=$3,actual_rewards=CASE WHEN $4 THEN $5 ELSE actual_rewards END WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(id).bind(user).bind(number).bind(t["type"]==3).bind(&r).execute(&mut *tx).await?;
    db_query("INSERT INTO gift_card_usages(tenant_id,code_id,template_id,user_id,invite_user_id,redemption_number,rewards_given,invite_rewards,user_level_at_use,plan_id_at_use,multiplier_applied,user_agent) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10::bigint::numeric/1000000,$11 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(id).bind(c.try_get::<i64,_>("template_id")?).bind(user).bind(inviter).bind(number).bind(&r).bind(if invite_rewards.is_null() {None} else {Some(&invite_rewards)}).bind(u.try_get::<Option<i32>,_>("plan_sort")?).bind(u.try_get::<Option<Uuid>,_>("current_plan_id")?).bind(m).bind(agent.map(|a| a.chars().take(1024).collect::<String>())).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(
        json!({"message":"兑换成功！","rewards":r,"invite_rewards":invite_rewards,"template_name":t["name"]}),
    )
}
fn failure(error: GiftCardError, checking: bool) -> Response {
    match error {
        GiftCardError::Business(message) => passport_fail(StatusCode::BAD_REQUEST, message),
        GiftCardError::Database(error) => {
            // 不输出数据库驱动详情、兑换码或凭据。
            drop(error);
            passport_fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                if checking {
                    "查询失败，请稍后重试"
                } else {
                    "兑换失败，请稍后重试"
                },
            )
        }
    }
}
async fn auth(state: &AppState, headers: &HeaderMap) -> Result<(PgPool, Uuid), Response> {
    let pool = state
        .pool
        .as_ref()
        .ok_or_else(|| passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"))?;
    let user = require_user(headers, pool).await?;
    Ok((pool.clone(), user))
}
pub(crate) async fn xboard_giftcard_types(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(e) = auth(&state, &headers).await {
        return e;
    }
    passport_ok(json!({"types":{"1":"通用礼品卡","2":"套餐礼品卡","3":"盲盒礼品卡"}}))
}
pub(crate) async fn xboard_giftcard_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, user) = match auth(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    match check_gift_card(&pool, user, &field(&map, "code")).await {
        Ok(v) => passport_ok(v),
        Err(e) => failure(e, true),
    }
}
fn validate_redeem_code(code: Option<&str>) -> Result<(), &'static str> {
    let length = code.unwrap_or_default().chars().count();
    match length {
        0 => Err("请输入兑换码"),
        1..=7 => Err("兑换码长度不能少于8位"),
        8..=32 => Ok(()),
        _ => Err("兑换码长度不能超过32位"),
    }
}
pub(crate) async fn xboard_giftcard_redeem(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, user) = match auth(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    if map.get("code").is_some_and(|v| !v.is_string()) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "兑换码必须是字符串");
    }
    let code = field(&map, "code");
    if let Err(message) = validate_redeem_code(Some(&code)) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, message);
    }
    match redeem_gift_card(
        &pool,
        user,
        &code,
        headers.get("user-agent").and_then(|v| v.to_str().ok()),
    )
    .await
    {
        Ok(v) => passport_ok(v),
        Err(e) => failure(e, false),
    }
}
#[derive(Deserialize, Default)]
pub(crate) struct GiftHistoryQuery {
    page: Option<i64>,
    per_page: Option<i64>,
}
const USAGE_SELECT: &str = "SELECT g.*, c.code, c.template_snapshot, p.compat_plan_id, i.compat_user_id AS inviter_id, i.email AS inviter_email, FLOOR(EXTRACT(EPOCH FROM g.created_at))::bigint AS created, g.multiplier_applied::double precision AS multiplier FROM gift_card_usages g JOIN gift_card_codes c ON c.id=g.code_id AND c.tenant_id=sevenboard_tenant_or_null() LEFT JOIN plans p ON p.id=g.plan_id_at_use AND p.tenant_id=sevenboard_tenant_or_null() LEFT JOIN users i ON i.id=g.invite_user_id AND i.tenant_id=sevenboard_tenant_or_null() WHERE g.user_id=$1 AND g.tenant_id=sevenboard_tenant_or_null()";
fn usage_json(row: &PgRow, detail: bool) -> GiftResult<Value> {
    let t: Value = row.try_get("template_snapshot")?;
    let code: String = row.try_get("code")?;
    let mut v = json!({"id":row.try_get::<i64,_>("id")?,"code":if detail {code} else {format!("{}****",code.chars().take(8).collect::<String>())},"rewards_given":row.try_get::<Value,_>("rewards_given")?,"invite_rewards":row.try_get::<Option<Value>,_>("invite_rewards")?,"multiplier_applied":row.try_get::<f64,_>("multiplier")?,"created_at":row.try_get::<i64,_>("created")?});
    if detail {
        v["template"] = template_info(&t);
        v["plan_id_at_use"] = json!(row.try_get::<Option<i64>, _>("compat_plan_id")?);
        v["user_level_at_use"] = json!(row.try_get::<Option<i32>, _>("user_level_at_use")?);
        v["notes"] = json!(row.try_get::<Option<String>, _>("notes")?);
        v["invite_user"] = match row.try_get::<Option<String>, _>("inviter_email")? {
            Some(email) => {
                json!({"id":row.try_get::<Option<i64>,_>("inviter_id")?,"email":format!("{}***@***",email.chars().take(3).collect::<String>())})
            }
            None => Value::Null,
        };
    } else {
        v["template_name"] = t["name"].clone();
        v["template_type"] = t["type"].clone();
        v["template_type_name"] = json!(type_name(t["type"].as_i64().unwrap_or(0)));
    }
    Ok(v)
}
pub(crate) async fn gift_card_history(
    pool: &PgPool,
    user: Uuid,
    page: i64,
    size: i64,
) -> GiftResult<Value> {
    let total: i64=db_query("SELECT count(*)::bigint AS n FROM gift_card_usages WHERE user_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(user).fetch_one(pool).await?.try_get("n")?;
    let rows = db_query(&format!(
        "{USAGE_SELECT} ORDER BY g.created_at DESC,g.id DESC LIMIT $2 OFFSET $3"
    ))
    .bind(user)
    .bind(size)
    .bind((page - 1).saturating_mul(size))
    .fetch_all(pool)
    .await?;
    let data = rows
        .iter()
        .map(|r| usage_json(r, false))
        .collect::<GiftResult<Vec<_>>>()?;
    Ok(
        json!({"data":data,"pagination":{"current_page":page,"per_page":size,"total":total,"last_page":((total+size-1)/size).max(1)}}),
    )
}
pub(crate) async fn gift_card_detail(
    pool: &PgPool,
    user: Uuid,
    id: i64,
) -> GiftResult<Option<Value>> {
    db_query(&format!("{USAGE_SELECT} AND g.id=$2"))
        .bind(user)
        .bind(id)
        .fetch_optional(pool)
        .await?
        .as_ref()
        .map(|r| usage_json(r, true))
        .transpose()
}
pub(crate) async fn xboard_giftcard_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<GiftHistoryQuery>,
) -> Response {
    let (pool, user) = match auth(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let page = q.page.unwrap_or(1);
    let size = q.per_page.unwrap_or(15);
    if page < 1 || !(1..=100).contains(&size) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "分页参数无效");
    }
    match gift_card_history(&pool, user, page, size).await {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => failure(e, true),
    }
}
#[derive(Deserialize)]
pub(crate) struct GiftDetailQuery {
    id: i64,
}
pub(crate) async fn xboard_giftcard_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<GiftDetailQuery>,
) -> Response {
    let (pool, user) = match auth(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    match gift_card_detail(&pool, user, q.id).await {
        Ok(Some(v)) => passport_ok(v),
        Ok(None) => passport_fail(StatusCode::NOT_FOUND, "记录不存在"),
        Err(e) => failure(e, true),
    }
}
// 管理端适配只调用下列共享领域函数，不另写兑换状态机。
async fn gift_admin(state: &AppState, headers: &HeaderMap) -> Result<(PgPool, i64), Response> {
    let pool = state
        .pool
        .as_ref()
        .ok_or_else(|| passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"))?;
    let admin = xboard_admin_access(headers, pool, "giftcard.manage").await?;
    Ok((pool.clone(), admin))
}
/// Best-effort audit row for a committed gift-card admin mutation (never codes).
async fn gift_audit(pool: &PgPool, admin: i64, action: &str, resource: &str, details: Value) {
    let _ = db_query(
        "INSERT INTO audit_events (actor_admin_id, action, resource_type, resource_id, outcome, details) \
         VALUES ($1, $2, 'gift_card', $3, 'success', $4)",
    )
    .bind(admin)
    .bind(action)
    .bind(resource)
    .bind(details)
    .execute(pool)
    .await;
}
fn admin_error(e: GiftCardError) -> Response {
    match e {
        GiftCardError::Business(m @ ("模板不存在" | "兑换码不存在" | "礼品卡不存在")) => {
            passport_fail(StatusCode::NOT_FOUND, m)
        }
        GiftCardError::Business(m) => passport_fail(StatusCode::BAD_REQUEST, m),
        GiftCardError::Database(_) => passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "操作失败"),
    }
}
fn input_integer(map: &serde_json::Map<String, Value>, key: &str) -> Option<i64> {
    map.get(key).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}
fn template_validate(
    map: &serde_json::Map<String, Value>,
    creating: bool,
) -> Result<(), &'static str> {
    if creating || map.contains_key("name") {
        let name = map.get("name").and_then(Value::as_str).unwrap_or_default();
        if name.is_empty() || name.chars().count() > 255 {
            return Err("礼品卡名称不能为空");
        }
    }
    if (creating || map.contains_key("type"))
        && !input_integer(map, "type").is_some_and(|n| (1..=3).contains(&n))
    {
        return Err("无效的礼品卡类型");
    }
    if (creating || map.contains_key("rewards"))
        && !map.get("rewards").is_some_and(Value::is_object)
    {
        return Err("奖励配置不能为空");
    }
    for key in ["conditions", "limits", "special_config"] {
        if let Some(v) = map.get(key)
            && !v.is_null()
            && !v.is_object()
        {
            return Err("配置格式无效");
        }
    }
    if let Some(v) = map.get("status")
        && !(v.is_boolean() || v.as_i64().is_some_and(|n| n == 0 || n == 1))
    {
        return Err("状态无效");
    }
    if map.contains_key("sort")
        && !input_integer(map, "sort").is_some_and(|n| n >= 0 && n <= i64::from(i32::MAX))
    {
        return Err("排序无效");
    }
    for key in ["description", "icon", "background_image", "theme_color"] {
        if let Some(v) = map.get(key)
            && !v.is_null()
            && !v.is_string()
        {
            return Err("文本格式无效");
        }
    }
    for key in ["icon", "background_image"] {
        if map
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| s.chars().count() > 255)
        {
            return Err("文本过长");
        }
    }
    if let Some(color) = map.get("theme_color").and_then(Value::as_str)
        && !(color.len() == 7
            && color.starts_with('#')
            && color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit))
    {
        return Err("主题色格式不正确");
    }
    if let Some(image) = map.get("background_image").and_then(Value::as_str)
        && url::Url::parse(image).is_err()
    {
        return Err("背景图片必须是有效的URL");
    }
    Ok(())
}
const TEMPLATE_ROW: &str = "SELECT t.*,FLOOR(EXTRACT(EPOCH FROM t.created_at))::bigint AS created,FLOOR(EXTRACT(EPOCH FROM t.updated_at))::bigint AS updated,(SELECT count(*)::bigint FROM gift_card_codes c WHERE c.template_id=t.id AND c.tenant_id=sevenboard_tenant_or_null()) AS codes_count,(SELECT count(*)::bigint FROM gift_card_usages g WHERE g.template_id=t.id AND g.tenant_id=sevenboard_tenant_or_null()) AS used_count FROM gift_card_templates t WHERE t.tenant_id=sevenboard_tenant_or_null()";
fn admin_template_json(row: &PgRow) -> GiftResult<Value> {
    let mut v = json!({"id":row.try_get::<i64,_>("id")?,"type":row.try_get::<i16,_>("type")?,"name":row.try_get::<String,_>("name")?,"status":row.try_get::<bool,_>("status")?,"sort":row.try_get::<i32,_>("sort")?,"admin_id":row.try_get::<Option<i64>,_>("admin_id")?,"created_at":row.try_get::<i64,_>("created")?,"updated_at":row.try_get::<i64,_>("updated")?,"codes_count":row.try_get::<i64,_>("codes_count")?,"used_count":row.try_get::<i64,_>("used_count")?});
    v["type_name"] = json!(type_name(v["type"].as_i64().unwrap_or(0)));
    for key in ["description", "icon", "background_image"] {
        v[key] = json!(row.try_get::<Option<String>, _>(key)?);
    }
    v["theme_color"] = json!(row.try_get::<String, _>("theme_color")?);
    for key in ["conditions", "rewards", "limits", "special_config"] {
        v[key] = row.try_get::<Value, _>(key)?;
    }
    Ok(v)
}
pub(crate) async fn gift_admin_save_template(
    pool: &PgPool,
    admin: i64,
    map: &serde_json::Map<String, Value>,
    creating: bool,
) -> GiftResult<Value> {
    template_validate(map, creating).map_err(GiftCardError::Business)?;
    let mut tx = pool.begin().await?;
    let mut data = if creating {
        json!({"name":"","description":null,"type":1,"status":true,"conditions":{},"rewards":{},"limits":{},"special_config":{},"icon":null,"background_image":null,"theme_color":"#1890ff","sort":0})
    } else {
        let id = input_integer(map, "id").ok_or(GiftCardError::Business("模板不存在"))?;
        let row=db_query("SELECT to_jsonb(t) AS data FROM gift_card_templates t WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE").bind(id).fetch_optional(&mut *tx).await?.ok_or(GiftCardError::Business("模板不存在"))?;
        row.try_get::<Value, _>("data")?
    };
    for key in [
        "name",
        "description",
        "type",
        "status",
        "conditions",
        "rewards",
        "limits",
        "special_config",
        "icon",
        "background_image",
        "theme_color",
        "sort",
    ] {
        if let Some(v) = map.get(key) {
            data[key] = v.clone();
        }
    }
    for key in ["conditions", "limits", "special_config"] {
        if data[key].is_null() {
            data[key] = json!({});
        }
    }
    if data["theme_color"].is_null() {
        data["theme_color"] = json!("#1890ff");
    }
    let kind = data["type"]
        .as_i64()
        .or_else(|| data["type"].as_str().and_then(|s| s.parse().ok()))
        .ok_or(invalid())?;
    let sort = data["sort"]
        .as_i64()
        .or_else(|| data["sort"].as_str().and_then(|s| s.parse().ok()))
        .ok_or(invalid())?;
    let id = if creating {
        db_query("INSERT INTO gift_card_templates(tenant_id,admin_id,name,description,type,status,conditions,rewards,limits,special_config,icon,background_image,theme_color,sort) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13 WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id")
            .bind(admin).bind(data["name"].as_str()).bind(data["description"].as_str()).bind(kind as i16).bind(truth(&data["status"])).bind(&data["conditions"]).bind(&data["rewards"]).bind(&data["limits"]).bind(&data["special_config"]).bind(data["icon"].as_str()).bind(data["background_image"].as_str()).bind(data["theme_color"].as_str()).bind(sort as i32).fetch_one(&mut *tx).await?.try_get::<i64,_>("id")?
    } else {
        let id = input_integer(map, "id").ok_or(invalid())?;
        db_query("UPDATE gift_card_templates SET name=$2,description=$3,type=$4,status=$5,conditions=$6,rewards=$7,limits=$8,special_config=$9,icon=$10,background_image=$11,theme_color=$12,sort=$13 WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(id).bind(data["name"].as_str()).bind(data["description"].as_str()).bind(kind as i16).bind(truth(&data["status"])).bind(&data["conditions"]).bind(&data["rewards"]).bind(&data["limits"]).bind(&data["special_config"]).bind(data["icon"].as_str()).bind(data["background_image"].as_str()).bind(data["theme_color"].as_str()).bind(sort as i32).execute(&mut *tx).await?;
        id
    };
    let row = db_query(&format!("{TEMPLATE_ROW} AND t.id=$1"))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let result = admin_template_json(&row)?;
    tx.commit().await?;
    Ok(result)
}
#[derive(Clone)]
pub(crate) struct GiftGenerate {
    pub(crate) template: i64,
    pub(crate) count: i64,
    pub(crate) prefix: String,
    pub(crate) hours: Option<i64>,
    pub(crate) max: i32,
    pub(crate) csv: bool,
}
fn generation_input(map: &serde_json::Map<String, Value>) -> Result<GiftGenerate, &'static str> {
    let template = input_integer(map, "template_id")
        .filter(|n| *n > 0)
        .ok_or("请选择礼品卡模板")?;
    let count = input_integer(map, "count").ok_or("请指定生成数量")?;
    if !(1..=10000).contains(&count) {
        return Err("单次最多生成10000个兑换码");
    }
    if map
        .get("prefix")
        .is_some_and(|v| !v.is_null() && !v.is_string())
    {
        return Err("前缀只能包含大写字母和数字");
    }
    let prefix = map
        .get("prefix")
        .and_then(Value::as_str)
        .unwrap_or("GC")
        .to_owned();
    if prefix.len() > 10
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err("前缀只能包含大写字母和数字");
    }
    let hours = if map.contains_key("expires_hours") && !map["expires_hours"].is_null() {
        Some(
            input_integer(map, "expires_hours")
                .filter(|n| *n > 0 && *n <= 1_000_000)
                .ok_or("有效期无效")?,
        )
    } else {
        None
    };
    if map.contains_key("max_usage") && input_integer(map, "max_usage").is_none() {
        return Err("最大使用次数无效");
    }
    let max = input_integer(map, "max_usage").unwrap_or(1);
    if !(1..=1000).contains(&max) {
        return Err("最大使用次数无效");
    }
    Ok(GiftGenerate {
        template,
        count,
        prefix,
        hours,
        max: max as i32,
        csv: map.get("download_csv").is_some_and(truth),
    })
}
pub(crate) async fn gift_admin_generate(pool: &PgPool, g: &GiftGenerate) -> GiftResult<String> {
    let mut tx = pool.begin().await?;
    let t=db_query("SELECT status FROM gift_card_templates WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE").bind(g.template).fetch_optional(&mut *tx).await?.ok_or(GiftCardError::Business("模板不存在"))?;
    if !t.try_get::<bool, _>("status")? {
        return Err(GiftCardError::Business("模板已被禁用"));
    }
    let batch = format!("batch_{}", Uuid::new_v4().simple());
    for _ in 0..g.count {
        let code = format!(
            "{}{}",
            g.prefix,
            Uuid::new_v4().simple().to_string()[..12].to_uppercase()
        );
        db_query("INSERT INTO gift_card_codes(tenant_id,template_id,code,batch_id,max_usage,expires_at) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,CASE WHEN $5::bigint IS NULL THEN NULL ELSE now()+($5::bigint * interval '1 hour') END WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(g.template).bind(code).bind(&batch).bind(g.max).bind(g.hours).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(batch)
}
pub(crate) async fn gift_admin_delete_template(pool: &PgPool, id: i64) -> GiftResult<()> {
    let mut tx = pool.begin().await?;
    if db_query("SELECT id FROM gift_card_templates WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE").bind(id).fetch_optional(&mut *tx).await?.is_none() {return Err(GiftCardError::Business("模板不存在"));}
    if db_query("SELECT id FROM gift_card_codes WHERE template_id=$1 AND tenant_id=sevenboard_tenant_or_null() LIMIT 1").bind(id).fetch_optional(&mut *tx).await?.is_some() {return Err(GiftCardError::Business("该模板下存在兑换码，无法删除"));}
    db_query(
        "DELETE FROM gift_card_templates WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
pub(crate) async fn gift_admin_update_code(
    pool: &PgPool,
    map: &serde_json::Map<String, Value>,
    action: &str,
) -> GiftResult<Value> {
    let id = input_integer(map, "id").ok_or(GiftCardError::Business("礼品卡不存在"))?;
    let mut tx = pool.begin().await?;
    let row=db_query("SELECT usage_count,max_usage,status FROM gift_card_codes WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE").bind(id).fetch_optional(&mut *tx).await?.ok_or(GiftCardError::Business("礼品卡不存在"))?;
    for field in ["status", "max_usage"] {
        if map.contains_key(field) && input_integer(map, field).is_none() {
            return Err(GiftCardError::Business("参数无效"));
        }
    }
    let old_status = row.try_get::<i16, _>("status")?;
    let used = row.try_get::<i32, _>("usage_count")?;
    if action == "delete" {
        if old_status == 1 {
            return Err(GiftCardError::Business("该礼品卡已被使用，无法删除"));
        }
        if db_query("SELECT id FROM gift_card_usages WHERE code_id=$1 AND tenant_id=sevenboard_tenant_or_null() LIMIT 1").bind(id).fetch_optional(&mut *tx).await?.is_some() {return Err(GiftCardError::Business("该礼品卡存在使用记录，无法删除"));}
        db_query(
            "DELETE FROM gift_card_codes WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(json!({"message":"删除成功"}));
    }
    let status = match action {
        "disable" => 3,
        "enable" => {
            if old_status == 3 {
                0
            } else {
                i64::from(old_status)
            }
        }
        "update" => input_integer(map, "status").unwrap_or(i64::from(old_status)),
        _ => return Err(GiftCardError::Business("操作无效")),
    };
    if !(0..=3).contains(&status) {
        return Err(GiftCardError::Business("状态无效"));
    }
    let max =
        input_integer(map, "max_usage").unwrap_or(i64::from(row.try_get::<i32, _>("max_usage")?));
    if !(1..=1000).contains(&max) || max < i64::from(used) {
        return Err(GiftCardError::Business("最大使用次数无效"));
    }
    let change_expiry = map.contains_key("expires_at");
    let expiry = if change_expiry && !map["expires_at"].is_null() {
        Some(input_integer(map, "expires_at").ok_or(GiftCardError::Business("有效期无效"))?)
    } else {
        None
    };
    db_query("UPDATE gift_card_codes SET status=$2,max_usage=$3,expires_at=CASE WHEN $4 THEN to_timestamp($5::double precision) ELSE expires_at END WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(id).bind(status as i16).bind(max as i32).bind(change_expiry).bind(expiry.map(|n|n as f64)).execute(&mut *tx).await?;
    let row = db_query(&format!("{CODE_ROW} AND c.id=$1"))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let result = admin_code_json(&row)?;
    tx.commit().await?;
    Ok(if action == "disable" {
        json!({"message":"已禁用"})
    } else if action == "enable" {
        json!({"message":"已启用"})
    } else {
        result
    })
}
const CODE_ROW: &str = "SELECT c.*, u.compat_user_id,u.email,FLOOR(EXTRACT(EPOCH FROM c.used_at))::bigint AS used,FLOOR(EXTRACT(EPOCH FROM c.expires_at))::bigint AS expiry,FLOOR(EXTRACT(EPOCH FROM c.created_at))::bigint AS created FROM gift_card_codes c LEFT JOIN users u ON u.id=c.user_id AND u.tenant_id=sevenboard_tenant_or_null() WHERE c.tenant_id=sevenboard_tenant_or_null()";
fn admin_code_json(row: &PgRow) -> GiftResult<Value> {
    let t: Value = row.try_get("template_snapshot")?;
    let status = row.try_get::<i16, _>("status")?;
    Ok(
        json!({"id":row.try_get::<i64,_>("id")?,"template_id":row.try_get::<i64,_>("template_id")?,"template_name":t["name"],"code":row.try_get::<String,_>("code")?,"batch_id":row.try_get::<Option<String>,_>("batch_id")?,"status":status,"status_name":(["未使用","已使用","已过期","已禁用"][status as usize]),"user_id":row.try_get::<Option<i64>,_>("compat_user_id")?,"user_email":row.try_get::<Option<String>,_>("email")?.map(|e|format!("{}***@***",e.chars().take(3).collect::<String>())),"used_at":row.try_get::<Option<i64>,_>("used")?,"expires_at":row.try_get::<Option<i64>,_>("expiry")?,"usage_count":row.try_get::<i32,_>("usage_count")?,"max_usage":row.try_get::<i32,_>("max_usage")?,"created_at":row.try_get::<i64,_>("created")?}),
    )
}
fn csv_cell(v: &str) -> String {
    csv_safe(v)
}
pub(crate) async fn gift_admin_export(pool: &PgPool, batch: &str, csv: bool) -> GiftResult<String> {
    let rows = db_query(&format!(
        "{CODE_ROW} AND c.batch_id=$1 ORDER BY c.created_at,c.id"
    ))
    .bind(batch)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Err(GiftCardError::Business("兑换码不存在"));
    }
    let mut output = if csv {
        "\u{feff}兑换码,前缀,有效期,最大使用次数,批次号,创建时间,模板名称,模板类型,模板奖励,状态,使用者,使用时间,备注\r\n".to_owned()
    } else {
        String::new()
    };
    for (index, row) in rows.iter().enumerate() {
        let code: String = row.try_get("code")?;
        if !csv {
            if index > 0 {
                output.push('\n');
            }
            output.push_str(&code);
            continue;
        }
        let t: Value = row.try_get("template_snapshot")?;
        let status: i16 = row.try_get("status")?;
        // Imported metadata is already persisted; CSV must not silently discard it.
        // Older generated rows without metadata retain their empty prefix/remark columns.
        let metadata: Value = row.try_get("metadata")?;
        let cells = vec![
            code,
            metadata["prefix"].as_str().unwrap_or_default().to_owned(),
            row.try_get::<Option<i64>, _>("expiry")?
                .map_or("长期有效".into(), |n| n.to_string()),
            row.try_get::<i32, _>("max_usage")?.to_string(),
            batch.to_owned(),
            row.try_get::<i64, _>("created")?.to_string(),
            t["name"].as_str().unwrap_or_default().to_owned(),
            t["type"].to_string(),
            t["rewards"].to_string(),
            ["未使用", "已使用", "已过期", "已禁用"][status as usize].to_owned(),
            row.try_get::<Option<i64>, _>("compat_user_id")?
                .map_or(String::new(), |n| n.to_string()),
            row.try_get::<Option<i64>, _>("used")?
                .map_or(String::new(), |n| n.to_string()),
            metadata["remark"].as_str().unwrap_or_default().to_owned(),
        ];
        output.push_str(
            &cells
                .iter()
                .map(|v| csv_cell(v))
                .collect::<Vec<_>>()
                .join(","),
        );
        output.push_str("\r\n");
    }
    Ok(output)
}
fn export_response(content: String, csv: bool) -> Response {
    let mut response = Response::new(Body::from(content));
    response.headers_mut().insert(
        "content-type",
        HeaderValue::from_static(if csv {
            "text/csv; charset=utf-8"
        } else {
            "text/plain; charset=utf-8"
        }),
    );
    response.headers_mut().insert(
        "content-disposition",
        HeaderValue::from_static(if csv {
            "attachment; filename=\"gift_codes.csv\""
        } else {
            "attachment; filename=\"gift_cards.txt\""
        }),
    );
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}
#[derive(Deserialize, Default)]
pub(crate) struct GiftAdminQuery {
    id: Option<i64>,
    template_id: Option<i64>,
    user_id: Option<i64>,
    batch_id: Option<String>,
    status: Option<i16>,
    #[serde(rename = "type")]
    kind: Option<i16>,
    page: Option<i64>,
    per_page: Option<i64>,
}
fn pagination(page: i64, size: i64, total: i64, data: Vec<Value>) -> Value {
    json!({"data":data,"pagination":{"current_page":page,"last_page":((total+size-1)/size).max(1),"per_page":size,"total":total}})
}
async fn admin_list(pool: &PgPool, q: &GiftAdminQuery, which: &str) -> GiftResult<Value> {
    let page = q.page.unwrap_or(1);
    let size = q.per_page.unwrap_or(15);
    let cap = if which == "templates" { 1000 } else { 500 };
    if page < 1
        || !(1..=cap).contains(&size)
        || q.status
            .is_some_and(|s| !(0..=if which == "templates" { 1 } else { 3 }).contains(&s))
        || q.kind.is_some_and(|s| !(1..=10).contains(&s))
    {
        return Err(GiftCardError::Business("分页或筛选参数无效"));
    }
    let offset = (page - 1).saturating_mul(size);
    let rows=match which {
        "templates"=>db_query(&format!("{TEMPLATE_ROW} AND ($1::smallint IS NULL OR t.type=$1) AND ($2::smallint IS NULL OR t.status=($2=1)) ORDER BY t.sort,t.created_at DESC,t.id DESC LIMIT $3 OFFSET $4")).bind(q.kind).bind(q.status).bind(size).bind(offset).fetch_all(pool).await?,
        "codes"=>db_query(&format!("{CODE_ROW} AND ($1::bigint IS NULL OR c.template_id=$1) AND ($2::text IS NULL OR c.batch_id=$2) AND ($3::smallint IS NULL OR c.status=$3) ORDER BY c.created_at DESC,c.id DESC LIMIT $4 OFFSET $5")).bind(q.template_id).bind(&q.batch_id).bind(q.status).bind(size).bind(offset).fetch_all(pool).await?,
        _=>db_query("SELECT g.*,c.code,c.template_snapshot,u.email,i.email AS inviter_email,FLOOR(EXTRACT(EPOCH FROM g.created_at))::bigint AS created,g.multiplier_applied::double precision AS multiplier FROM gift_card_usages g JOIN gift_card_codes c ON c.id=g.code_id AND c.tenant_id=sevenboard_tenant_or_null() JOIN users u ON u.id=g.user_id AND u.tenant_id=sevenboard_tenant_or_null() LEFT JOIN users i ON i.id=g.invite_user_id AND i.tenant_id=sevenboard_tenant_or_null() WHERE g.tenant_id=sevenboard_tenant_or_null() AND ($1::bigint IS NULL OR g.template_id=$1) AND ($2::bigint IS NULL OR u.compat_user_id=$2) ORDER BY g.created_at DESC,g.id DESC LIMIT $3 OFFSET $4").bind(q.template_id).bind(q.user_id).bind(size).bind(offset).fetch_all(pool).await?
    };
    let total_row=match which {
        "templates"=>db_query("SELECT count(*)::bigint AS n FROM gift_card_templates WHERE tenant_id=sevenboard_tenant_or_null() AND ($1::smallint IS NULL OR type=$1) AND ($2::smallint IS NULL OR status=($2=1))").bind(q.kind).bind(q.status).fetch_one(pool).await?,
        "codes"=>db_query("SELECT count(*)::bigint AS n FROM gift_card_codes WHERE tenant_id=sevenboard_tenant_or_null() AND ($1::bigint IS NULL OR template_id=$1) AND ($2::text IS NULL OR batch_id=$2) AND ($3::smallint IS NULL OR status=$3)").bind(q.template_id).bind(&q.batch_id).bind(q.status).fetch_one(pool).await?,
        _=>db_query("SELECT count(*)::bigint AS n FROM gift_card_usages g JOIN users u ON u.id=g.user_id AND u.tenant_id=sevenboard_tenant_or_null() WHERE g.tenant_id=sevenboard_tenant_or_null() AND ($1::bigint IS NULL OR g.template_id=$1) AND ($2::bigint IS NULL OR u.compat_user_id=$2)").bind(q.template_id).bind(q.user_id).fetch_one(pool).await?
    };
    let total = total_row.try_get::<i64, _>("n")?;
    let data=rows.iter().map(|r|match which {"templates"=>admin_template_json(r),"codes"=>admin_code_json(r),_=>{let t:Value=r.try_get("template_snapshot")?;Ok(json!({"id":r.try_get::<i64,_>("id")?,"code":r.try_get::<String,_>("code")?,"template_name":t["name"],"user_email":r.try_get::<String,_>("email")?,"invite_user_email":r.try_get::<Option<String>,_>("inviter_email")?.map(|e|format!("{}***@***",e.chars().take(3).collect::<String>())),"rewards_given":r.try_get::<Value,_>("rewards_given")?,"invite_rewards":r.try_get::<Option<Value>,_>("invite_rewards")?,"multiplier_applied":r.try_get::<f64,_>("multiplier")?,"created_at":r.try_get::<i64,_>("created")?}))}}).collect::<GiftResult<Vec<_>>>()?;
    Ok(pagination(page, size, total, data))
}
pub(crate) async fn xboard_admin_gift_templates(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<GiftAdminQuery>,
) -> Response {
    let (p, _) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    match admin_list(&p, &q, "templates").await {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => admin_error(e),
    }
}
pub(crate) async fn xboard_admin_gift_codes(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<GiftAdminQuery>,
) -> Response {
    let (p, _) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    match admin_list(&p, &q, "codes").await {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => admin_error(e),
    }
}
pub(crate) async fn xboard_admin_gift_history(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<GiftAdminQuery>,
) -> Response {
    let (p, _) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    match admin_list(&p, &q, "usages").await {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => admin_error(e),
    }
}
pub(crate) async fn xboard_admin_gift_templates_post(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    admin_list_post(s, h, b, "templates").await
}
pub(crate) async fn xboard_admin_gift_codes_post(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    admin_list_post(s, h, b, "codes").await
}
pub(crate) async fn xboard_admin_gift_history_post(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    admin_list_post(s, h, b, "usages").await
}
async fn admin_list_post(s: AppState, h: HeaderMap, b: Bytes, which: &str) -> Response {
    let (p, _) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let map = parse_body(&h, &b).unwrap_or_default();
    for key in [
        "id",
        "template_id",
        "user_id",
        "status",
        "type",
        "page",
        "per_page",
    ] {
        if map.contains_key(key)
            && (input_integer(&map, key).is_none()
                || (["status", "type"].contains(&key)
                    && input_integer(&map, key).is_some_and(|n| i16::try_from(n).is_err())))
        {
            return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "筛选参数无效");
        }
    }
    let q = GiftAdminQuery {
        id: input_integer(&map, "id"),
        template_id: input_integer(&map, "template_id"),
        user_id: input_integer(&map, "user_id"),
        batch_id: map
            .get("batch_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        status: input_integer(&map, "status").and_then(|n| i16::try_from(n).ok()),
        kind: input_integer(&map, "type").and_then(|n| i16::try_from(n).ok()),
        page: input_integer(&map, "page"),
        per_page: input_integer(&map, "per_page"),
    };
    match admin_list(&p, &q, which).await {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => admin_error(e),
    }
}
#[derive(Deserialize, Default)]
pub(crate) struct GiftStatisticsQuery {
    start_date: Option<String>,
    end_date: Option<String>,
}
fn valid_date(s: &str) -> bool {
    let bytes = s.as_bytes();
    if !s.is_ascii() || bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let y = s[..4].parse::<u32>();
    let m = s[5..7].parse::<u32>();
    let d = s[8..].parse::<u32>();
    match (y, m, d) {
        (Ok(y), Ok(m), Ok(d)) => {
            let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
            let days = match m {
                1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                4 | 6 | 9 | 11 => 30,
                2 => {
                    if leap {
                        29
                    } else {
                        28
                    }
                }
                _ => 0,
            };
            y > 0 && d > 0 && d <= days
        }
        _ => false,
    }
}
async fn admin_statistics(pool: &PgPool, q: GiftStatisticsQuery) -> GiftResult<Value> {
    if q.start_date.as_ref().is_some_and(|s| !valid_date(s))
        || q.end_date.as_ref().is_some_and(|s| !valid_date(s))
    {
        return Err(GiftCardError::Business("日期格式无效"));
    }
    let total=db_query("SELECT (SELECT count(*) FROM gift_card_templates WHERE tenant_id=sevenboard_tenant_or_null()) AS templates_count,(SELECT count(*) FROM gift_card_templates WHERE status AND tenant_id=sevenboard_tenant_or_null()) AS active_templates_count,(SELECT count(*) FROM gift_card_codes WHERE tenant_id=sevenboard_tenant_or_null()) AS codes_count,(SELECT count(*) FROM gift_card_codes WHERE status=1 AND tenant_id=sevenboard_tenant_or_null()) AS used_codes_count,(SELECT count(*) FROM gift_card_usages WHERE tenant_id=sevenboard_tenant_or_null()) AS usages_count").fetch_one(pool).await?;
    let daily=db_query("SELECT to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD') AS date,count(*)::bigint AS count FROM gift_card_usages WHERE tenant_id=sevenboard_tenant_or_null() AND (created_at AT TIME ZONE 'UTC')::date BETWEEN COALESCE($1::date,current_date-30) AND COALESCE($2::date,current_date) GROUP BY 1 ORDER BY 1").bind(q.start_date).bind(q.end_date).fetch_all(pool).await?;
    let kinds=db_query("SELECT c.template_snapshot->>'name' AS name,(c.template_snapshot->>'type')::bigint AS type,count(*)::bigint AS count FROM gift_card_usages g JOIN gift_card_codes c ON c.id=g.code_id AND c.tenant_id=sevenboard_tenant_or_null() WHERE g.tenant_id=sevenboard_tenant_or_null() GROUP BY g.template_id,c.template_snapshot->>'name',c.template_snapshot->>'type' ORDER BY g.template_id").fetch_all(pool).await?;
    let mut totals = json!({});
    for key in [
        "templates_count",
        "active_templates_count",
        "codes_count",
        "used_codes_count",
        "usages_count",
    ] {
        totals[key] = json!(total.try_get::<i64, _>(key)?);
    }
    let daily = daily
        .iter()
        .map(|r| {
            Ok(json!({"date":r.try_get::<String,_>("date")?,"count":r.try_get::<i64,_>("count")?}))
        })
        .collect::<GiftResult<Vec<_>>>()?;
    let kinds=kinds.iter().map(|r|Ok(json!({"template_name":r.try_get::<String,_>("name")?,"type_name":type_name(r.try_get::<i64,_>("type")?),"count":r.try_get::<i64,_>("count")?}))).collect::<GiftResult<Vec<_>>>()?;
    Ok(json!({"total_stats":totals,"daily_usages":daily,"type_stats":kinds}))
}
pub(crate) async fn xboard_admin_gift_statistics(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<GiftStatisticsQuery>,
) -> Response {
    let (p, _) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    match admin_statistics(&p, q).await {
        Ok(v) => passport_ok(v),
        Err(e) => admin_error(e),
    }
}
pub(crate) async fn xboard_admin_gift_statistics_post(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    let (p, _) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let map = parse_body(&h, &b).unwrap_or_default();
    let q = GiftStatisticsQuery {
        start_date: map
            .get("start_date")
            .and_then(Value::as_str)
            .map(str::to_owned),
        end_date: map
            .get("end_date")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    match admin_statistics(&p, q).await {
        Ok(v) => passport_ok(v),
        Err(e) => admin_error(e),
    }
}
pub(crate) async fn xboard_admin_gift_detail(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<GiftAdminQuery>,
) -> Response {
    let (p, _) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Some(id) = q.id else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "ID无效");
    };
    match db_query(&format!("{TEMPLATE_ROW} AND t.id=$1"))
        .bind(id)
        .fetch_optional(&p)
        .await
    {
        Ok(Some(r)) => match admin_template_json(&r) {
            Ok(v) => passport_ok(v),
            Err(e) => admin_error(e),
        },
        Ok(None) => passport_fail(StatusCode::NOT_FOUND, "模板不存在"),
        Err(e) => admin_error(e.into()),
    }
}
pub(crate) async fn xboard_admin_gift_types(State(s): State<AppState>, h: HeaderMap) -> Response {
    if let Err(e) = gift_admin(&s, &h).await {
        return e;
    }
    passport_ok(
        json!({"1":"balance","2":"traffic","3":"plan","4":"device","5":"mixed","99":"mystery"}),
    )
}
pub(crate) async fn xboard_admin_gift_create(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    save_template_handler(s, h, b, true).await
}
pub(crate) async fn xboard_admin_gift_update(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    save_template_handler(s, h, b, false).await
}
async fn save_template_handler(s: AppState, h: HeaderMap, b: Bytes, creating: bool) -> Response {
    let (p, a) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let map = parse_body(&h, &b).unwrap_or_default();
    if let Err(e) = template_validate(&map, creating) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, e);
    }
    match gift_admin_save_template(&p, a, &map, creating).await {
        Ok(v) => {
            let action = if creating {
                "gift_card.template.create"
            } else {
                "gift_card.template.update"
            };
            gift_audit(&p, a, action, &v["id"].to_string(), json!({})).await;
            passport_ok(v)
        }
        Err(e) => admin_error(e),
    }
}
pub(crate) async fn xboard_admin_gift_delete_template(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    let (p, a) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let map = parse_body(&h, &b).unwrap_or_default();
    let Some(id) = input_integer(&map, "id") else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "ID无效");
    };
    match gift_admin_delete_template(&p, id).await {
        Ok(()) => {
            gift_audit(
                &p,
                a,
                "gift_card.template.delete",
                &id.to_string(),
                json!({}),
            )
            .await;
            passport_ok(json!(true))
        }
        Err(e) => admin_error(e),
    }
}
pub(crate) async fn xboard_admin_gift_generate(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    let (p, a) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let map = parse_body(&h, &b).unwrap_or_default();
    let g = match generation_input(&map) {
        Ok(v) => v,
        Err(e) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, e),
    };
    match gift_admin_generate(&p, &g).await {
        Ok(batch) => {
            gift_audit(
                &p,
                a,
                "gift_card.generate",
                &g.template.to_string(),
                json!({"batch_id": batch, "count": g.count}),
            )
            .await;
            if g.csv {
                match gift_admin_export(&p, &batch, true).await {
                    Ok(v) => export_response(v, true),
                    Err(e) => admin_error(e),
                }
            } else {
                passport_ok(json!({"batch_id":batch,"count":g.count,"message":"生成成功"}))
            }
        }
        Err(e) => admin_error(e),
    }
}
pub(crate) async fn xboard_admin_gift_export(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<GiftAdminQuery>,
) -> Response {
    let (p, _) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Some(batch) = q.batch_id else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "批次号不能为空");
    };
    match gift_admin_export(&p, &batch, false).await {
        Ok(v) => export_response(v, false),
        Err(e) => admin_error(e),
    }
}
pub(crate) async fn xboard_admin_gift_toggle(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    code_handler(s, h, b, "toggle").await
}
pub(crate) async fn xboard_admin_gift_update_code(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    code_handler(s, h, b, "update").await
}
pub(crate) async fn xboard_admin_gift_delete_code(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    code_handler(s, h, b, "delete").await
}
async fn code_handler(s: AppState, h: HeaderMap, b: Bytes, action: &str) -> Response {
    let (p, a) = match gift_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let map = parse_body(&h, &b).unwrap_or_default();
    let action = if action == "toggle" {
        match map.get("action").and_then(Value::as_str) {
            Some("enable") => "enable",
            Some("disable") => "disable",
            // The fixed XBoard V2 contract uses 400 for an unsupported toggle action.
            _ => return passport_fail(StatusCode::BAD_REQUEST, "操作无效"),
        }
    } else {
        action
    };
    match gift_admin_update_code(&p, &map, action).await {
        Ok(v) => {
            let id = input_integer(&map, "id").unwrap_or_default().to_string();
            gift_audit(&p, a, &format!("gift_card.code.{action}"), &id, json!({})).await;
            passport_ok(v)
        }
        Err(e) => admin_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn giftcard_admin_template_and_generation_validation() {
        let good = json!({"name":"Card","type":1,"rewards":{"balance":50},"theme_color":"#1890ff"});
        assert!(template_validate(good.as_object().unwrap(), true).is_ok());
        assert!(template_validate(json!({}).as_object().unwrap(), true).is_err());
        assert!(
            template_validate(
                json!({"name":"Card","type":4,"rewards":{}})
                    .as_object()
                    .unwrap(),
                true
            )
            .is_err()
        );
        assert!(
            template_validate(json!({"theme_color":"red"}).as_object().unwrap(), false).is_err()
        );
        for count in [1, 10000] {
            assert!(
                generation_input(json!({"template_id":1,"count":count}).as_object().unwrap())
                    .is_ok()
            );
        }
        for count in [0, 10001] {
            assert!(
                generation_input(json!({"template_id":1,"count":count}).as_object().unwrap())
                    .is_err()
            );
        }
        assert!(
            generation_input(
                json!({"template_id":1,"count":1,"prefix":"lower"})
                    .as_object()
                    .unwrap()
            )
            .is_err()
        );
        assert!(
            generation_input(
                json!({"template_id":1,"count":1,"max_usage":1001})
                    .as_object()
                    .unwrap()
            )
            .is_err()
        );
    }
    #[test]
    fn giftcard_statistics_dates_validate_calendar_boundaries() {
        assert!(valid_date("2024-02-29"));
        assert!(!valid_date("2025-02-29"));
        assert!(!valid_date("2026-13-01"));
        assert!(!valid_date("2026-04-31"));
        assert!(!valid_date("中文字日期"));
    }
    #[test]
    fn giftcard_csv_escapes_and_blocks_formula_injection() {
        assert_eq!(csv_cell("a,b\"c"), "\"a,b\"\"c\"");
        assert_eq!(csv_cell("=1+1"), "\"'=1+1\"");
        let response = export_response(String::new(), false);
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    #[test]
    fn giftcard_redeem_code_validation_boundaries() {
        assert_eq!(validate_redeem_code(None), Err("请输入兑换码"));
        assert_eq!(validate_redeem_code(Some("")), Err("请输入兑换码"));
        assert_eq!(
            validate_redeem_code(Some(&"A".repeat(7))),
            Err("兑换码长度不能少于8位")
        );
        assert!(validate_redeem_code(Some(&"A".repeat(8))).is_ok());
        assert!(validate_redeem_code(Some(&"A".repeat(32))).is_ok());
        assert_eq!(
            validate_redeem_code(Some(&"A".repeat(33))),
            Err("兑换码长度不能超过32位")
        );
    }
    #[test]
    fn giftcard_fixed_point_floors_and_rejects_invalid_configuration() {
        assert_eq!(scaled(109, fixed(&json!(0.2)).unwrap()).unwrap(), 21);
        assert!(fixed(&json!(-1)).is_err());
        assert!(fixed(&json!(1.0000001)).is_err());
        assert!(
            rewards(
                &json!({"type":1,"rewards":{"unknown":1},"special_config":{}}),
                0
            )
            .is_err()
        );
    }
    #[test]
    fn giftcard_festival_does_not_scale_plan_or_rate() {
        let t = json!({"type":2,"rewards":{"balance":101,"plan_id":3,"invite_reward_rate":0.2},"special_config":{"start_time":0,"end_time":10,"festival_bonus":1.5}});
        let (r, m) = rewards(&t, 5).unwrap();
        assert_eq!(m, 1500000);
        assert_eq!(r["balance"], 151);
        assert_eq!(r["plan_id"], 3);
        assert_eq!(r["invite_reward_rate"], 0.2);
    }
    #[test]
    fn giftcard_mystery_merges_weighted_reward() {
        let t = json!({"type":3,"rewards":{"balance":1,"random_rewards":[{"weight":1,"balance":20},{"weight":0,"balance":30}]},"special_config":{}});
        let (r, _) = rewards(&t, 0).unwrap();
        assert_eq!(r["balance"], 20);
        assert!(r.get("weight").is_none());
    }
}
