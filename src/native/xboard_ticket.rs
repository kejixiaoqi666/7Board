//! XBoard-shaped user ticket endpoints backed by PostgreSQL.
//!
//! Mirrors the upstream user ticket controller
//! (`app/Http/Controllers/V1/User/TicketController.php`), its form request
//! (`app/Http/Requests/User/TicketSave.php`), the `TicketResource` /
//! `MessageResource` shape and the `TicketService` write path:
//! fetch/save/reply/close and the commission `withdraw` request ticket.
use super::*;
use axum::body::Bytes;

const TICKET_SUBJECT_MAX_CHARS: usize = 160;
const TICKET_MESSAGE_MAX_CHARS: usize = 10_000;
const TICKET_LIST_LIMIT: i64 = 200;

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

fn auth_required() -> Response {
    passport_fail(StatusCode::FORBIDDEN, "未登录或登陆已过期")
}

/// 未登录统一 403、数据库不可用统一 503，绝不把底层会话错误码透给客户端。
async fn ticket_user(headers: &HeaderMap, pool: &PgPool) -> Result<Uuid, Response> {
    require_user(headers, pool).await.map_err(|response| {
        if response.status() == StatusCode::SERVICE_UNAVAILABLE {
            unavailable()
        } else {
            auth_required()
        }
    })
}

fn valid_ticket_text(raw: &str, max_chars: usize) -> Option<String> {
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > max_chars {
        return None;
    }
    Some(trimmed.to_owned())
}

fn validate_ticket_subject(raw: &str) -> Option<String> {
    valid_ticket_text(raw, TICKET_SUBJECT_MAX_CHARS)
}

fn validate_ticket_message(raw: &str) -> Option<String> {
    valid_ticket_text(raw, TICKET_MESSAGE_MAX_CHARS)
}

fn parse_ticket_level(raw: &str) -> Option<i16> {
    match raw.trim() {
        "0" => Some(0),
        "1" => Some(1),
        "2" => Some(2),
        _ => None,
    }
}

/// A ticket message belongs to the requesting user only when it was authored by
/// that user (admins carry `admin_user_id` and a NULL `user_id`).
fn message_is_me(owner: Uuid, message_user_id: Option<Uuid>) -> bool {
    message_user_id == Some(owner)
}

fn setting_value_is_true(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_i64().map_or_else(
            || number.as_f64().is_some_and(|float| float != 0.0),
            |int| int != 0,
        ),
        Value::String(text) => text == "1" || text.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct TicketFetchQuery {
    pub(crate) id: Option<i64>,
}

fn message_json(row: &PgRow, owner: Uuid) -> Value {
    let message_user_id = row.try_get::<Option<Uuid>, _>("user_id").ok().flatten();
    json!({
        "id": row.try_get::<i64, _>("id").unwrap_or_default(),
        "ticket_id": row.try_get::<i64, _>("ticket_id").unwrap_or_default(),
        "is_me": message_is_me(owner, message_user_id),
        "message": row.try_get::<String, _>("message").unwrap_or_default(),
        "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
        "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
    })
}

fn ticket_json(row: &PgRow, message: Value) -> Value {
    json!({
        "id": row.try_get::<i64, _>("id").unwrap_or_default(),
        "level": row.try_get::<i16, _>("level").unwrap_or_default(),
        "reply_status": row.try_get::<i16, _>("reply_status").unwrap_or_default(),
        "status": row.try_get::<i16, _>("status").unwrap_or_default(),
        "subject": row.try_get::<String, _>("subject").unwrap_or_default(),
        "message": message,
        "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
        "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
        "user_id": row
            .try_get::<Option<Uuid>, _>("user_id")
            .ok()
            .flatten()
            .map(|id| id.to_string()),
    })
}

fn parse_ticket_id(map: &serde_json::Map<String, Value>) -> Option<i64> {
    field(map, "id").parse::<i64>().ok().filter(|id| *id > 0)
}

fn is_unique_violation(error: &SqlxError) -> bool {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .is_some_and(|code| code == "23505")
}

pub(crate) async fn xboard_ticket_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TicketFetchQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let user_id = match ticket_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    if let Some(ticket_id) = query.id.filter(|id| *id > 0) {
        let ticket = db_query(
            "SELECT id, user_id, subject, level, status, reply_status, \
                    EXTRACT(EPOCH FROM created_at)::bigint AS created_at, \
                    EXTRACT(EPOCH FROM updated_at)::bigint AS updated_at \
             FROM tickets WHERE id = $1 AND user_id = $2 LIMIT 1",
        )
        .bind(ticket_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await;
        let ticket = match ticket {
            Ok(Some(row)) => row,
            // Missing and not-owned are indistinguishable so nothing leaks.
            Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "工单不存在"),
            Err(_) => return unavailable(),
        };
        let messages = db_query(
            "SELECT id, ticket_id, user_id, message, \
                    EXTRACT(EPOCH FROM created_at)::bigint AS created_at, \
                    EXTRACT(EPOCH FROM updated_at)::bigint AS updated_at \
             FROM ticket_messages WHERE ticket_id = $1 ORDER BY id LIMIT $2",
        )
        .bind(ticket_id)
        .bind(TICKET_LIST_LIMIT)
        .fetch_all(pool)
        .await;
        let Ok(messages) = messages else {
            return unavailable();
        };
        let messages: Vec<Value> = messages
            .iter()
            .map(|row| message_json(row, user_id))
            .collect();
        return passport_ok(ticket_json(&ticket, json!(messages)));
    }
    let tickets = db_query(
        "SELECT id, user_id, subject, level, status, reply_status, \
                EXTRACT(EPOCH FROM created_at)::bigint AS created_at, \
                EXTRACT(EPOCH FROM updated_at)::bigint AS updated_at \
         FROM tickets WHERE user_id = $1 ORDER BY created_at DESC, id DESC LIMIT $2",
    )
    .bind(user_id)
    .bind(TICKET_LIST_LIMIT)
    .fetch_all(pool)
    .await;
    let Ok(tickets) = tickets else {
        return unavailable();
    };
    let tickets: Vec<Value> = tickets
        .iter()
        .map(|row| ticket_json(row, Value::Null))
        .collect();
    passport_ok(json!(tickets))
}

pub(crate) async fn xboard_ticket_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let user_id = match ticket_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let Some(subject) = validate_ticket_subject(&field(&map, "subject")) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "工单主题不能为空");
    };
    let Some(level) = parse_ticket_level(&field(&map, "level")) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "工单等级格式有误");
    };
    let Some(message) = validate_ticket_message(&field(&map, "message")) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "消息不能为空");
    };
    match create_user_ticket(pool, user_id, &subject, level, &message).await {
        Ok(_) => passport_ok(json!(true)),
        Err(response) => response,
    }
}

#[allow(clippy::result_large_err)] // crate-wide `Result<_, Response>` handler convention
/// Upstream `TicketService::createTicket`: one open ticket per user, ticket and first message in
/// one transaction.
async fn create_user_ticket(
    pool: &PgPool,
    user_id: Uuid,
    subject: &str,
    level: i16,
    message: &str,
) -> Result<i64, Response> {
    let mut tx = pool.begin().await.map_err(|_| unavailable())?;
    // Lock the account row so two concurrent creates cannot both pass the
    // "one open ticket" check, matching the upstream TicketService guarantee.
    db_query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    let open = db_query("SELECT 1 FROM tickets WHERE user_id = $1 AND status = 0 LIMIT 1")
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    if open.is_some() {
        return Err(passport_fail(StatusCode::BAD_REQUEST, "存在未关闭的工单"));
    }
    let ticket = db_query(
        "INSERT INTO tickets (user_id, subject, level, status, reply_status) \
         VALUES ($1, $2, $3, 0, 0) RETURNING id",
    )
    .bind(user_id)
    .bind(subject)
    .bind(level)
    .fetch_one(&mut *tx)
    .await;
    let ticket_id = match ticket {
        Ok(row) => row.try_get::<i64, _>("id").map_err(|_| unavailable())?,
        // The partial unique index `tickets_one_open_idx` is a backstop for the
        // check above; surface it as the same business error, not a DB outage.
        Err(error) if is_unique_violation(&error) => {
            return Err(passport_fail(StatusCode::BAD_REQUEST, "存在未关闭的工单"));
        }
        Err(_) => return Err(unavailable()),
    };
    db_query("INSERT INTO ticket_messages (user_id, ticket_id, message) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(ticket_id)
        .bind(message)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(ticket_id)
}

/// `POST /api/v1/user/ticket/withdraw`: upstream `TicketController::withdraw`. A commission
/// payout request is a system-opened high-priority ticket for an operator to settle by hand; the
/// commission balance itself is not moved here (same as upstream, the admin pays out manually).
pub(crate) async fn xboard_ticket_withdraw(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let user_id = match ticket_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let method = field(&map, "withdraw_method");
    let account = field(&map, "withdraw_account");
    if method.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "提现方式不能为空");
    }
    if account.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "提现账号不能为空");
    }
    if account.chars().count() > 200 || account.chars().any(char::is_control) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "提现账号格式有误");
    }
    match withdraw_closed(pool).await {
        Ok(false) => {}
        Ok(true) => return passport_fail(StatusCode::BAD_REQUEST, "Unsupported withdraw"),
        Err(response) => return response,
    }
    match withdraw_methods(pool).await {
        Ok(methods) if methods.contains(&method) => {}
        Ok(_) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "不支持的提现方式"),
        Err(response) => return response,
    }
    let limit = match withdraw_limit_major(pool).await {
        Ok(limit) => limit,
        Err(response) => return response,
    };
    let balance = db_query("SELECT commission_balance_minor FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await;
    let balance = match balance {
        Ok(Some(row)) => row
            .try_get::<i64, _>("commission_balance_minor")
            .unwrap_or_default(),
        Ok(None) | Err(_) => return unavailable(),
    };
    if limit.saturating_mul(100) > balance {
        return passport_fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("当前系统要求的提现门槛佣金需为 {limit}"),
        );
    }
    let message = format!("提现方式：{method}\r\n提现账号：{account}");
    match create_user_ticket(pool, user_id, "[提现申请] 本工单由系统发出", 2, &message).await
    {
        Ok(_) => passport_ok(json!(true)),
        Err(response) => response,
    }
}

pub(crate) async fn xboard_ticket_reply(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let user_id = match ticket_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let Some(ticket_id) = parse_ticket_id(&map) else {
        return passport_fail(StatusCode::BAD_REQUEST, "参数有误");
    };
    let Some(message) = validate_ticket_message(&field(&map, "message")) else {
        return passport_fail(StatusCode::BAD_REQUEST, "消息不能为空");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return unavailable(),
    };
    // Owner condition stays in the locked select so a foreign id reads as missing.
    let ticket =
        db_query("SELECT id, status FROM tickets WHERE id = $1 AND user_id = $2 FOR UPDATE")
            .bind(ticket_id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await;
    let status = match ticket {
        Ok(Some(row)) => row.try_get::<i16, _>("status").unwrap_or_default(),
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "工单不存在"),
        Err(_) => return unavailable(),
    };
    if status != 0 {
        return passport_fail(StatusCode::BAD_REQUEST, "工单已关闭，无法回复");
    }
    // Read the tenant-scoped site flag with a direct query so this never
    // depends on the passport-scoped `passport.*` setting helper. RLS on
    // tenant_settings binds the lookup to the connection's tenant.
    let must_wait = match db_query(
        "SELECT value FROM tenant_settings WHERE key = 'site.ticket_must_wait_reply'",
    )
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => match row.try_get::<Value, _>("value") {
            Ok(value) => setting_value_is_true(&value),
            Err(_) => return unavailable(),
        },
        Ok(None) => false,
        Err(_) => return unavailable(),
    };
    if must_wait {
        let last = db_query(
            "SELECT user_id FROM ticket_messages WHERE ticket_id = $1 ORDER BY id DESC LIMIT 1",
        )
        .bind(ticket_id)
        .fetch_optional(&mut *tx)
        .await;
        let last_user = match last {
            Ok(Some(row)) => row.try_get::<Option<Uuid>, _>("user_id").ok().flatten(),
            Ok(None) => None,
            Err(_) => return unavailable(),
        };
        if last_user == Some(user_id) {
            return passport_fail(StatusCode::BAD_REQUEST, "请等待技术人员回复");
        }
    }
    if db_query("INSERT INTO ticket_messages (user_id, ticket_id, message) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(ticket_id)
        .bind(&message)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return unavailable();
    }
    // A user reply puts the ball back in staff's court: reply_status resets to 0.
    if db_query("UPDATE tickets SET reply_status = 0, updated_at = now() WHERE id = $1")
        .bind(ticket_id)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return unavailable();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => unavailable(),
    }
}

pub(crate) async fn xboard_ticket_close(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let user_id = match ticket_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let Some(ticket_id) = parse_ticket_id(&map) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数有误");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return unavailable(),
    };
    let ticket = db_query("SELECT id FROM tickets WHERE id = $1 AND user_id = $2 FOR UPDATE")
        .bind(ticket_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await;
    match ticket {
        Ok(Some(_)) => {}
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "工单不存在"),
        Err(_) => return unavailable(),
    }
    if db_query("UPDATE tickets SET status = 1, updated_at = now() WHERE id = $1")
        .bind(ticket_id)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return unavailable();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => unavailable(),
    }
}

#[cfg(test)]
mod ticket_validation_tests {
    use super::{
        message_is_me, parse_ticket_id, parse_ticket_level, setting_value_is_true,
        valid_ticket_text, validate_ticket_message, validate_ticket_subject,
    };
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn subject_accepts_one_to_160_chars() {
        assert_eq!(validate_ticket_subject("a").as_deref(), Some("a"));
        assert_eq!(
            validate_ticket_subject("  hello  ").as_deref(),
            Some("hello")
        );
        let ok = "a".repeat(160);
        assert_eq!(validate_ticket_subject(&ok).as_deref(), Some(ok.as_str()));
        let too_long = "a".repeat(161);
        assert_eq!(validate_ticket_subject(&too_long), None);
    }

    #[test]
    fn subject_rejects_blank() {
        assert_eq!(validate_ticket_subject(""), None);
        assert_eq!(validate_ticket_subject("   "), None);
        assert_eq!(validate_ticket_subject("\t\n"), None);
    }

    #[test]
    fn text_length_is_counted_in_characters_not_bytes() {
        let ok = "题".repeat(160);
        assert!(validate_ticket_subject(&ok).is_some());
        let too_long = "题".repeat(161);
        assert_eq!(validate_ticket_subject(&too_long), None);
    }

    #[test]
    fn message_accepts_up_to_10000_chars() {
        assert_eq!(validate_ticket_message("hi").as_deref(), Some("hi"));
        let ok = "m".repeat(10_000);
        assert_eq!(validate_ticket_message(&ok).as_deref(), Some(ok.as_str()));
        let too_long = "m".repeat(10_001);
        assert_eq!(validate_ticket_message(&too_long), None);
        assert_eq!(validate_ticket_message(""), None);
        assert_eq!(validate_ticket_message("   "), None);
    }

    #[test]
    fn level_only_accepts_zero_one_two() {
        assert_eq!(parse_ticket_level("0"), Some(0));
        assert_eq!(parse_ticket_level("1"), Some(1));
        assert_eq!(parse_ticket_level("2"), Some(2));
        assert_eq!(parse_ticket_level(" 2 "), Some(2));
        assert_eq!(parse_ticket_level("3"), None);
        assert_eq!(parse_ticket_level("-1"), None);
        assert_eq!(parse_ticket_level("01"), None);
        assert_eq!(parse_ticket_level(""), None);
        assert_eq!(parse_ticket_level("abc"), None);
    }

    #[test]
    fn id_must_be_positive_integer() {
        let mut map = serde_json::Map::new();
        map.insert("id".to_owned(), json!("7"));
        assert_eq!(parse_ticket_id(&map), Some(7));
        map.insert("id".to_owned(), json!(0));
        assert_eq!(parse_ticket_id(&map), None);
        map.insert("id".to_owned(), json!("-3"));
        assert_eq!(parse_ticket_id(&map), None);
        map.insert("id".to_owned(), json!("not-a-number"));
        assert_eq!(parse_ticket_id(&map), None);
        map.remove("id");
        assert_eq!(parse_ticket_id(&map), None);
    }

    #[test]
    fn setting_flag_parses_jsonb_forms() {
        assert!(setting_value_is_true(&json!(true)));
        assert!(!setting_value_is_true(&json!(false)));
        assert!(setting_value_is_true(&json!(1)));
        assert!(!setting_value_is_true(&json!(0)));
        assert!(setting_value_is_true(&json!("1")));
        assert!(setting_value_is_true(&json!("true")));
        assert!(setting_value_is_true(&json!("TRUE")));
        assert!(!setting_value_is_true(&json!("false")));
        assert!(!setting_value_is_true(&json!(null)));
        assert!(!setting_value_is_true(&json!({})));
    }

    #[test]
    fn only_the_ticket_owner_is_me() {
        let owner = Uuid::from_u128(1);
        let other = Uuid::from_u128(2);
        assert!(message_is_me(owner, Some(owner)));
        assert!(!message_is_me(owner, Some(other)));
        assert!(!message_is_me(owner, None));
    }

    #[test]
    fn valid_text_helper_matches_limits() {
        assert_eq!(valid_ticket_text("x", 1).as_deref(), Some("x"));
        assert_eq!(valid_ticket_text("xy", 1), None);
        assert_eq!(valid_ticket_text(" ", 5), None);
    }
}
