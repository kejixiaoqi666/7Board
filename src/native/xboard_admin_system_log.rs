//! Read-only, tenant-scoped system-log compatibility projection over audit_events.
//! Only fixed action titles and normalized severity leave the database. Arbitrary action,
//! outcome, details, actor and target strings are neither returned nor searched.
//! There is no independently clearable system log; audit records are never mutated here.

use super::*;
use axum::{
    body::Bytes,
    extract::{RawQuery, rejection::QueryRejection},
};

const INVALID_PARAMETERS: &str = "参数无效：请检查字段、类型和允许范围";
const CLEAR_UNSUPPORTED: &str = "审计日志不可清理，且当前没有独立可清理的系统日志";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SystemLogQuery {
    #[serde(rename = "t")]
    _cache_buster: Option<u64>,
    #[serde(default = "first_page")]
    current: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    level: Option<String>,
    keyword: Option<String>,
}

fn first_page() -> i64 {
    1
}

fn default_page_size() -> i64 {
    10
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LogClearStatsQuery {
    #[serde(rename = "t")]
    _cache_buster: Option<u64>,
    days: i32,
    level: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClearSystemLogRequest {
    days: i32,
    limit: i64,
    level: Option<String>,
}

fn valid_level(level: Option<&str>) -> bool {
    level.is_none_or(|level| matches!(level, "info" | "warning" | "error"))
}

fn invalid_parameters() -> Response {
    passport_fail(StatusCode::UNPROCESSABLE_ENTITY, INVALID_PARAMETERS)
}

async fn log_admin(state: &AppState, headers: &HeaderMap) -> Result<PgPool, Box<Response>> {
    let Some(pool) = state.pool.clone() else {
        return Err(Box::new(log_unavailable()));
    };
    xboard_admin_access(headers, &pool, "settings.manage")
        .await
        .map_err(Box::new)?;
    Ok(pool)
}

fn log_unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

// Exact allowlist, not action prefixes: a secret appended to a known action must not
// become observable. Keep this projection shared by count, filtering and list queries.
const LOG_PROJECTION: &str = r#"
    SELECT ae.id, ae.created_at,
        CASE ae.action
            WHEN 'config.save' THEN '保存系统设置'
            WHEN 'config.test_send_mail' THEN '测试发送邮件'
            WHEN 'node.create' THEN '创建节点'
            WHEN 'node.update' THEN '更新节点'
            WHEN 'node.copy' THEN '复制节点'
            WHEN 'server.generate_ech_key' THEN '生成节点 ECH 密钥'
            WHEN 'server.group.create' THEN '创建节点组'
            WHEN 'server.group.update' THEN '更新节点组'
            WHEN 'server.group.drop' THEN '删除节点组'
            WHEN 'user.status.update' THEN '更新用户状态'
            WHEN 'user.generate' THEN '生成用户'
            WHEN 'user.resetSecret' THEN '重置用户密钥'
            WHEN 'user.sendMail' THEN '发送用户邮件'
            WHEN 'user.destroy.before' THEN '开始删除用户'
            WHEN 'user.destroy.after' THEN '完成删除用户'
            WHEN 'traffic_reset.user' THEN '重置用户流量'
            WHEN 'order.create' THEN '创建订单'
            WHEN 'order.assign' THEN '分配订单'
            WHEN 'order.paid' THEN '支付订单'
            WHEN 'order.cancel' THEN '取消订单'
            WHEN 'order.refund' THEN '退还订单'
            WHEN 'order.commission.update' THEN '更新订单佣金'
            WHEN 'payment.settled' THEN '结算支付'
            WHEN 'payment.reconcile.request' THEN '请求支付对账'
            WHEN 'coupon.generate' THEN '生成优惠券'
            WHEN 'coupon.update' THEN '更新优惠券'
            WHEN 'gift_card.generate' THEN '生成礼品卡'
            WHEN 'gift_card.template.create' THEN '创建礼品卡模板'
            WHEN 'gift_card.template.update' THEN '更新礼品卡模板'
            WHEN 'gift_card.template.delete' THEN '删除礼品卡模板'
            WHEN 'ticket.reply' THEN '回复工单'
            WHEN 'ticket.close' THEN '关闭工单'
            WHEN 'notice.create' THEN '创建公告'
            WHEN 'notice.update' THEN '更新公告'
            WHEN 'notice.drop' THEN '删除公告'
            WHEN 'notice.show' THEN '更新公告显示'
            WHEN 'notice.sort' THEN '调整公告排序'
            WHEN 'knowledge.create' THEN '创建知识'
            WHEN 'knowledge.update' THEN '更新知识'
            WHEN 'knowledge.drop' THEN '删除知识'
            WHEN 'knowledge.show' THEN '更新知识显示'
            WHEN 'knowledge.sort' THEN '调整知识排序'
            WHEN 'mail_template.save' THEN '保存邮件模板'
            WHEN 'mail_template.reset' THEN '重置邮件模板'
            WHEN 'theme.switch' THEN '切换主题'
            WHEN 'theme.config.save' THEN '保存主题设置'
            WHEN 'theme.upload' THEN '上传主题'
            WHEN 'theme.upgrade' THEN '升级主题'
            WHEN 'theme.delete' THEN '删除主题'
            WHEN 'plugin.install' THEN '安装插件'
            WHEN 'plugin.config' THEN '保存插件设置'
            ELSE '系统操作'
        END AS title,
        CASE ae.outcome
            WHEN 'success' THEN 'info'
            WHEN 'failure' THEN 'error'
            WHEN 'failed' THEN 'error'
            WHEN 'error' THEN 'error'
            WHEN 'denied' THEN 'warning'
            WHEN 'rejected' THEN 'warning'
            WHEN 'warning' THEN 'warning'
            ELSE 'warning'
        END AS level
    FROM audit_events AS ae
    WHERE ae.tenant_id = sevenboard_tenant_or_null()
"#;

const LOG_FILTER: &str = r#"
    ($1::text IS NULL OR level = $1)
    AND ($2::text IS NULL OR title ILIKE $2 ESCAPE E'\\')
"#;

fn keyword_pattern(keyword: Option<&str>) -> Option<String> {
    let keyword = keyword?.trim();
    if keyword.is_empty() {
        return None;
    }
    let mut pattern = String::with_capacity(keyword.len() + 2);
    pattern.push('%');
    for ch in keyword.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    Some(pattern)
}

pub(crate) async fn xboard_admin_system_log_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<SystemLogQuery>, QueryRejection>,
) -> Response {
    let pool = match log_admin(&state, &headers).await {
        Ok(pool) => pool,
        Err(response) => return *response,
    };
    let Ok(Query(query)) = query else {
        return invalid_parameters();
    };
    let Some(offset) = query.current.checked_sub(1).and_then(|current| {
        (current >= 0 && (1..=100).contains(&query.page_size))
            .then(|| current.checked_mul(query.page_size))
            .flatten()
    }) else {
        return invalid_parameters();
    };
    if !valid_level(query.level.as_deref()) {
        return invalid_parameters();
    }
    let keyword = keyword_pattern(query.keyword.as_deref());
    let total_sql = format!(
        "WITH logs AS ({LOG_PROJECTION}) SELECT COUNT(*)::bigint AS total FROM logs WHERE {LOG_FILTER}"
    );
    let total = match db_query(&total_sql)
        .bind(query.level.as_deref())
        .bind(keyword.as_deref())
        .fetch_one(&pool)
        .await
    {
        Ok(row) => row.get::<i64, _>("total"),
        Err(_) => return log_unavailable(),
    };
    let list_sql = format!(
        "WITH logs AS ({LOG_PROJECTION}) \
         SELECT id, level, title, FLOOR(EXTRACT(EPOCH FROM created_at))::bigint AS created_at \
         FROM logs WHERE {LOG_FILTER} ORDER BY logs.created_at DESC, logs.id DESC LIMIT $3 OFFSET $4"
    );
    let rows = match db_query(&list_sql)
        .bind(query.level.as_deref())
        .bind(keyword.as_deref())
        .bind(query.page_size)
        .bind(offset)
        .fetch_all(&pool)
        .await
    {
        Ok(rows) => rows,
        Err(_) => return log_unavailable(),
    };
    let data: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<i64, _>("id"),
                "level": row.get::<String, _>("level"),
                "title": row.get::<String, _>("title"),
                "message": null,
                "context": null,
                "uri": null,
                "method": null,
                "ip": null,
                "created_at": row.get::<i64, _>("created_at"),
            })
        })
        .collect();
    Json(json!({"data": data, "total": total})).into_response()
}

pub(crate) async fn xboard_admin_log_clear_stats(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<LogClearStatsQuery>, QueryRejection>,
) -> Response {
    let pool = match log_admin(&state, &headers).await {
        Ok(pool) => pool,
        Err(response) => return *response,
    };
    let Ok(Query(query)) = query else {
        return invalid_parameters();
    };
    if !(0..=365).contains(&query.days) || !valid_level(query.level.as_deref()) {
        return invalid_parameters();
    }
    // All visible audit records count, irrespective of the proposed clear filters.
    // There is no clearable store; the candidate count is consequently always zero.
    let row = match db_query(
        r#"SELECT COUNT(*)::bigint AS total_logs,
            to_char((now() AT TIME ZONE 'UTC') - make_interval(days => $1),
                'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS cutoff_date
           FROM audit_events WHERE tenant_id = sevenboard_tenant_or_null()"#,
    )
    .bind(query.days)
    .fetch_one(&pool)
    .await
    {
        Ok(row) => row,
        Err(_) => return log_unavailable(),
    };
    passport_ok(json!({
        "cutoff_date": row.get::<String, _>("cutoff_date"),
        "total_logs": row.get::<i64, _>("total_logs"),
        "logs_to_clear": 0,
    }))
}

pub(crate) async fn xboard_admin_system_log_clear(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Response {
    if let Err(response) = log_admin(&state, &headers).await {
        return *response;
    }
    // Clear arguments belong exclusively to the JSON body; query/path variants
    // are deliberately not a second API and must not be silently accepted.
    if query.is_some_and(|query| !query.is_empty()) {
        return invalid_parameters();
    }
    let Ok(body) = body else {
        return invalid_parameters();
    };
    let Ok(request) = serde_json::from_slice::<ClearSystemLogRequest>(&body) else {
        return invalid_parameters();
    };
    if !(0..=365).contains(&request.days)
        || !(100..=10000).contains(&request.limit)
        || !valid_level(request.level.as_deref())
    {
        return invalid_parameters();
    }
    passport_fail(StatusCode::CONFLICT, CLEAR_UNSUPPORTED)
}
