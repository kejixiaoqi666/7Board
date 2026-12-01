//! `POST /api/v1/user/coupon/check`：只读校验，直接复用commerce::lock_coupon与
//! validate_coupon，订单reserve_coupon同样调用该规则；此处不预留次数。
//! 管理修改与用户校验使用同一行锁；有意差异：错误先后顺序沿订单规则，
//! 畸形周期、租户外/不存在套餐明确拒绝，不以缺省筛选绕开限制。
use super::*;
use axum::body::Bytes;

use super::xboard_orders::order_canonical_period;

fn coupon_error(message: &'static str) -> Response {
    passport_fail(StatusCode::BAD_REQUEST, message)
}

fn legacy_period(canonical: &str) -> String {
    super::xboard_orders::order_legacy_period(canonical)
}

pub(crate) async fn xboard_coupon_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let user_id = match require_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) if response.status() == StatusCode::SERVICE_UNAVAILABLE => {
            return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
        }
        Err(_) => return passport_fail(StatusCode::FORBIDDEN, "未登录或登陆已过期"),
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let code = field(&map, "code");
    if code.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "优惠券不能为空");
    }
    let period = field(&map, "period");
    let canonical_period = if period.is_empty() {
        None
    } else {
        order_canonical_period(&period)
    };
    if !period.is_empty() && canonical_period.is_none() {
        return coupon_error("该优惠券无法用于当前订阅周期");
    }
    let plan_id = match field(&map, "plan_id").parse::<i64>().ok().filter(|id| *id > 0) {
        Some(compat) => match db_query(
            "SELECT id FROM plans WHERE compat_plan_id = $1 AND tenant_id = sevenboard_tenant_or_null()",
        )
        .bind(compat)
        .fetch_optional(pool)
        .await
        {
            Ok(row) => row.and_then(|row| row.try_get::<Uuid, _>("id").ok()),
            Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
        },
        None => None,
    };
    if map.contains_key("plan_id") && plan_id.is_none() {
        return coupon_error("该优惠券无法用于当前订阅");
    }
    let Ok(mut tx) = pool.begin().await else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let row = match super::commerce::lock_coupon(&mut tx, &code).await {
        Ok(row) => row,
        Err(super::commerce::CommerceError::Conflict(_)) => return coupon_error("优惠券无效"),
        Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    };
    if let Err(error) =
        super::commerce::validate_coupon(&mut tx, &row, user_id, plan_id, canonical_period).await
    {
        let message = match error {
            super::commerce::CommerceError::Conflict("coupon_inactive") => "优惠券无效",
            super::commerce::CommerceError::Conflict("coupon_exhausted") => "该优惠券已无可用次数",
            super::commerce::CommerceError::Conflict("coupon_expired") => {
                if row.try_get::<bool, _>("started").unwrap_or(false) {
                    "该优惠券已过期"
                } else {
                    "该优惠券还未到可用时间"
                }
            }
            super::commerce::CommerceError::Conflict("coupon_user_limit") => {
                "该优惠券每人只能使用次数已达上限"
            }
            super::commerce::CommerceError::Conflict("coupon_plan_not_allowed") => {
                "该优惠券无法用于当前订阅"
            }
            super::commerce::CommerceError::Conflict("coupon_period_not_allowed") => {
                "该优惠券无法用于当前订阅周期"
            }
            _ => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
        };
        return coupon_error(message);
    }
    let max = row
        .try_get::<Option<i32>, _>("max_redemptions")
        .ok()
        .flatten();
    let redeemed = row.try_get::<i32, _>("redeemed_count").unwrap_or_default();
    let per_user = row
        .try_get::<Option<i32>, _>("per_user_limit")
        .ok()
        .flatten();
    let allowed_plans = row
        .try_get::<Vec<Uuid>, _>("allowed_plan_ids")
        .unwrap_or_default();
    let allowed_periods = row
        .try_get::<Vec<String>, _>("allowed_periods")
        .unwrap_or_default();
    let kind = match row.try_get::<String, _>("kind").as_deref() {
        Ok("percent") => 2,
        _ => 1,
    };
    let plan_ids = if allowed_plans.is_empty() {
        Value::Null
    } else {
        match db_query(
            "SELECT compat_plan_id FROM plans
             WHERE id = ANY($1) AND tenant_id = sevenboard_tenant_or_null() ORDER BY compat_plan_id",
        )
        .bind(&allowed_plans)
        .fetch_all(&mut *tx)
        .await
        {
            Ok(rows) => json!(
                rows.iter()
                    .filter_map(|r| r.try_get::<i64, _>("compat_plan_id").ok())
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
            ),
            Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
        }
    };
    let periods = if allowed_periods.is_empty() {
        Value::Null
    } else {
        json!(
            allowed_periods
                .iter()
                .map(|period| legacy_period(period))
                .collect::<Vec<_>>()
        )
    };
    passport_ok(json!({
        "name": row.try_get::<String, _>("name").unwrap_or_default(),
        "code": row.try_get::<String, _>("code").unwrap_or_default(),
        "type": kind,
        "value": row.try_get::<i64, _>("value").unwrap_or_default(),
        "show": true,
        "limit_use": max.map(|limit| (i64::from(limit) - i64::from(redeemed)).max(0)),
        "limit_use_with_user": per_user,
        "limit_plan_ids": plan_ids,
        "limit_period": periods,
        "started_at": row.try_get::<Option<i64>, _>("started_at").ok().flatten(),
        "ended_at": row.try_get::<Option<i64>, _>("ended_at").ok().flatten(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_period_round_trips_canonical_names() {
        assert_eq!(legacy_period("monthly"), "month_price");
        assert_eq!(legacy_period("onetime"), "onetime_price");
        assert_eq!(order_canonical_period("year_price"), Some("yearly"));
        assert_eq!(order_canonical_period("nonsense"), None);
    }
}
