//! 对照上游 `V2/Admin/SystemController::getAuditLog`。
//!
//! 上游的 `uri`、`request_data`、`ip` 在本项目 `audit_events` 中不存在：审计表只记录
//! `request_id`、资源定位、结果和 JSON `details`，因此不编造这些字段或用空值占位。
//! `keyword` 的有意差异是匹配本项目可用的 `resource_id::text` 与 `details::text`，
//! 而不是上游的 `uri` 与 `request_data`。上游的 `created_at` 是 Unix 秒整数，本项目
//! 同样以整数返回。`page_size` 按上游默认/最小 10，并钳制到 100，避免管理端请求造成
//! 无界读取；这是本项目相对上游未明确上限的安全约束。详情沿用既有审计读取的敏感字段脱敏。
//! 所有审计和管理员关联查询都显式带租户条件，即使数据库启用了 RLS。
//!
//! 有意差异（权限）：上游 `getAuditLog` 只要求已登录管理员（路由组内无额外权限中间件）；
//! 7Board 与其它 `/system/*` 路由一致要求 `settings.manage`，并把拒绝统一成 passport 信封
//! （403 + 中文文案 + data=null）。此前这里用 `require_admin`（只允许 owner），会让持
//! `settings.manage` 的合法管理员会话得到“会话无效”的 401，属于本项目实现缺陷，已改为
//! 权限门。成功响应形状仍与上游一致，为裸 `{data,total}`（无 current/page_size）。
//! POST 请求体不是合法 JSON 时返回 `400 {"error":"invalid_request"}`（上游 Laravel 会抛
//! 400 `{message,...}`）。

use super::*;
use axum::body::Bytes;

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct AdminAuditQuery {
    pub current: Option<i64>,
    pub page_size: Option<i64>,
    pub action: Option<String>,
    pub admin_id: Option<i64>,
    pub keyword: Option<String>,
}

pub(crate) fn audit_page(value: Option<i64>) -> i64 {
    value.unwrap_or(1).max(1)
}

pub(crate) fn audit_page_size(value: Option<i64>) -> i64 {
    value.unwrap_or(10).clamp(10, 100)
}

async fn get_audit_log_inner(
    state: State<AppState>,
    headers: HeaderMap,
    query: AdminAuditQuery,
) -> Response {
    let Some(pool) = state.pool.as_ref() else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = xboard_admin_access(&headers, pool, "settings.manage").await {
        return response;
    }
    let current = audit_page(query.current);
    let page_size = audit_page_size(query.page_size);
    let offset = (current - 1).saturating_mul(page_size);
    let action = query.action.filter(|value| !value.is_empty());
    let keyword = query.keyword.filter(|value| !value.is_empty());

    let filter = "ae.tenant_id = sevenboard_tenant_or_null()\n        AND ($1::text IS NULL OR ae.action = $1)\n        AND ($2::bigint IS NULL OR ae.actor_admin_id = $2)\n        AND ($3::text IS NULL OR ae.resource_id::text ILIKE '%' || $3 || '%' OR ae.details::text ILIKE '%' || $3 || '%')";
    let total = match db_query(&format!("SELECT COUNT(*)::bigint AS total FROM audit_events ae WHERE {filter}"))
        .bind(action.clone())
        .bind(query.admin_id)
        .bind(keyword.clone())
        .fetch_one(pool)
        .await
    {
        Ok(row) => row.try_get::<i64, _>("total").unwrap_or_default(),
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let rows = match db_query(&format!(
        "SELECT ae.id, ae.action, ae.actor_admin_id AS admin_id,\n                au.id AS joined_admin_id, au.email AS admin_email,\n                ae.resource_type, ae.resource_id, ae.outcome, ae.details,\n                FLOOR(EXTRACT(EPOCH FROM ae.created_at))::bigint AS created_at\n         FROM audit_events ae\n         LEFT JOIN admin_users au ON au.id = ae.actor_admin_id\n            AND au.tenant_id = sevenboard_tenant_or_null()\n         WHERE {filter}\n         ORDER BY ae.id DESC LIMIT $4 OFFSET $5"
    ))
    .bind(action)
    .bind(query.admin_id)
    .bind(keyword)
    .bind(page_size)
    .bind(offset)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let data = rows
        .into_iter()
        .map(|row| {
            let admin_id = row.try_get::<Option<i64>, _>("admin_id").unwrap_or(None);
            let joined_admin_id = row
                .try_get::<Option<i64>, _>("joined_admin_id")
                .unwrap_or(None);
            let admin = joined_admin_id.map(|id| {
                json!({"id": id, "email": row.try_get::<String, _>("admin_email").unwrap_or_default()})
            });
            json!({
                "id": row.try_get::<i64, _>("id").unwrap_or_default(),
                "action": row.try_get::<String, _>("action").unwrap_or_default(),
                "admin_id": admin_id,
                "admin": admin,
                "resource_type": row.try_get::<String, _>("resource_type").unwrap_or_default(),
                "resource_id": row.try_get::<Option<String>, _>("resource_id").unwrap_or(None),
                "outcome": row.try_get::<String, _>("outcome").unwrap_or_default(),
                "details": redact_config_value(&row.try_get::<Value, _>("details").unwrap_or_else(|_| json!({}))),
                "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    Json(json!({"data": data, "total": total})).into_response()
}

pub(crate) async fn xboard_admin_audit_get(
    state: State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminAuditQuery>,
) -> Response {
    get_audit_log_inner(state, headers, query).await
}

pub(crate) async fn xboard_admin_audit_post(
    state: State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let query = if body.is_empty() {
        AdminAuditQuery::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(query) => query,
            Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid_request"),
        }
    };
    get_audit_log_inner(state, headers, query).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_pagination_is_bounded() {
        assert_eq!(audit_page(None), 1);
        assert_eq!(audit_page(Some(0)), 1);
        assert_eq!(audit_page_size(None), 10);
        assert_eq!(audit_page_size(Some(1)), 10);
        assert_eq!(audit_page_size(Some(1000)), 100);
    }
}
