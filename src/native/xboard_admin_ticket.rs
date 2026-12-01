//! XBoard-shaped admin ticket endpoints backed by PostgreSQL.
//!
//! Mirrors `app/Http/Controllers/V2/Admin/TicketController.php` (`fetch`, the
//! `reply` path through `TicketService::replyByAdmin`, and `close`).
//!
//! Every handler first calls [`xboard_admin_access`] with the `tickets.manage`
//! permission. The list body matches upstream's raw `{data,total}` response;
//! detail and the write endpoints use the passport envelope. `filter`/`sort`
//! identifiers are resolved through an allowlist and rejected explicitly when
//! unsupported, so no client value is ever spliced into SQL as an identifier.
//! User objects expose only the non-secret compatibility id and email; password
//! hashes, tokens and the raw `metadata` blob are never echoed.
//!
//! Deliberate compatibility differences: PostgreSQL uses tenant-scoped UUID users
//! and explicit tenant predicates; timestamps use `FLOOR(EXTRACT(EPOCH ...))::bigint`.
//! Admin replies and closes are locked and reject closed tickets, while the upstream
//! service's notification hook is not run because this native tree has no mail worker.
//! For parity, missing `reply.id`/`reply.message` uses HTTP 422 (Laravel validation),
//! rather than the native write endpoints' usual 400 parameter response.
use super::*;
use axum::{body::Bytes, extract::RawQuery};

const TICKET_PERMISSION: &str = "tickets.manage";
const TICKET_DEFAULT_PAGE_SIZE: i64 = 10;
const TICKET_MAX_PAGE_SIZE: i64 = 200;
const TICKET_MESSAGE_MAX_CHARS: usize = 10_000;
const TICKET_DEFAULT_ORDER: &str = "t.updated_at DESC, t.id DESC";

// NULL means no constraint; an empty array deliberately means no matching rows,
// matching Laravel whereIn([]). Scalar filter ids use LIKE, as upstream does.
const TICKET_LIST_WHERE: &str = "WHERE t.tenant_id = sevenboard_tenant_or_null() \
     AND u.tenant_id = sevenboard_tenant_or_null() \
     AND ($1::bigint[] IS NULL OR (cardinality($1::bigint[]) > 0 AND t.id = ANY($1))) \
     AND ($2::text IS NULL OR t.id::text ILIKE '%' || $2 || '%' ESCAPE '\\') \
     AND ($3::smallint[] IS NULL OR (cardinality($3::smallint[]) > 0 AND t.status = ANY($3))) \
     AND ($4::smallint[] IS NULL OR (cardinality($4::smallint[]) > 0 AND t.reply_status = ANY($4))) \
     AND ($5::smallint[] IS NULL OR (cardinality($5::smallint[]) > 0 AND t.level = ANY($5))) \
     AND ($6::text IS NULL OR u.email = $6) \
     AND ($7::text IS NULL OR u.email ILIKE '%' || $7 || '%' ESCAPE '\\') \
     AND ($8::text IS NULL OR t.subject ILIKE '%' || $8 || '%' ESCAPE '\\')";

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

fn bad_params() -> Response {
    passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数有误")
}

fn unsupported_field() -> Response {
    passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "不支持的过滤/排序字段")
}

/// Small error for the request parsers so they do not return a 128-byte
/// `Response` as their `Err`; handlers convert it at the boundary.
enum FetchRequestError {
    BadParams,
    UnsupportedField,
}

impl FetchRequestError {
    fn into_response(self) -> Response {
        match self {
            FetchRequestError::BadParams => bad_params(),
            FetchRequestError::UnsupportedField => unsupported_field(),
        }
    }
}

#[derive(Default)]
struct TicketListFilters {
    ids: Option<Vec<i64>>,
    id_like: Option<String>,
    statuses: Option<Vec<i16>>,
    reply_statuses: Option<Vec<i16>>,
    levels: Option<Vec<i16>>,
    email_exact: Option<String>,
    email_like: Option<String>,
    subject_like: Option<String>,
}

struct TicketFetchRequest {
    id: Option<i64>,
    current: i64,
    page_size: i64,
    filters: TicketListFilters,
    order_by: Option<String>,
}

fn clamp_page_number(current: Option<i64>) -> i64 {
    current.filter(|value| *value > 0).unwrap_or(1)
}

fn clamp_page_size(page_size: Option<i64>) -> i64 {
    page_size
        .map(|value| value.clamp(1, TICKET_MAX_PAGE_SIZE))
        .unwrap_or(TICKET_DEFAULT_PAGE_SIZE)
}

fn validate_admin_message(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > TICKET_MESSAGE_MAX_CHARS {
        return None;
    }
    Some(trimmed.to_owned())
}

#[allow(dead_code)]
fn parse_reply_status_filter(raw: &str) -> Option<Vec<i16>> {
    let mut values = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part {
            "0" => values.push(0),
            "1" => values.push(1),
            _ => return None,
        }
    }
    Some(values)
}

fn single_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn single_i16(value: &Value) -> Option<i16> {
    match value {
        Value::Number(number) => number.as_i64().and_then(|raw| i16::try_from(raw).ok()),
        Value::String(text) => text.trim().parse::<i16>().ok(),
        _ => None,
    }
}

fn value_to_i64_list(value: &Value) -> Option<Vec<i64>> {
    match value {
        Value::Array(items) => items.iter().map(single_i64).collect(),
        _ => single_i64(value).map(|one| vec![one]),
    }
}

/// Accepts the upstream array form and the comma separated query-string form.
fn value_to_i16_list(value: &Value) -> Option<Vec<i16>> {
    match value {
        Value::Array(items) => items.iter().map(single_i16).collect(),
        Value::String(text) => {
            let mut values = Vec::new();
            for part in text.split(',') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                values.push(part.parse::<i16>().ok()?);
            }
            Some(values)
        }
        _ => single_i16(value).map(|one| vec![one]),
    }
}

fn intersect_filter<T: PartialEq + Clone>(current: &mut Option<Vec<T>>, incoming: Vec<T>) {
    match current {
        Some(values) => values.retain(|value| incoming.contains(value)),
        None => *current = Some(incoming),
    }
}

fn value_to_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        _ => None,
    }
}

fn sort_desc_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => number.as_i64().map(|raw| raw != 0),
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn sort_column(id: &str) -> Option<&'static str> {
    match id {
        "id" => Some("t.id"),
        "level" => Some("t.level"),
        "status" => Some("t.status"),
        "reply_status" => Some("t.reply_status"),
        "created_at" => Some("t.created_at"),
        "updated_at" => Some("t.updated_at"),
        _ => None,
    }
}

fn escape_like(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[allow(dead_code)]
fn query_i64(raw: Option<&String>) -> Result<Option<i64>, FetchRequestError> {
    match raw
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        None => Ok(None),
        Some(text) => text
            .parse::<i64>()
            .ok()
            .map(Some)
            .ok_or(FetchRequestError::BadParams),
    }
}

#[allow(dead_code)]
fn query_i16(raw: Option<&String>) -> Result<Option<i16>, FetchRequestError> {
    match raw
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        None => Ok(None),
        Some(text) => text
            .parse::<i16>()
            .ok()
            .map(Some)
            .ok_or(FetchRequestError::BadParams),
    }
}

#[allow(dead_code)]
fn parse_nested_query(raw: &str) -> serde_json::Map<String, Value> {
    let mut root = serde_json::Map::new();
    let mut filters: Vec<serde_json::Map<String, Value>> = Vec::new();
    let mut sorts: Vec<serde_json::Map<String, Value>> = Vec::new();
    for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        let key = key.into_owned();
        let value = Value::String(value.into_owned());
        if let Some(rest) = key.strip_prefix("filter[") {
            if let Some((index, field)) = rest.split_once("][")
                && let Ok(index) = index.parse::<usize>()
            {
                let field = field.strip_suffix(']').unwrap_or(field);
                while filters.len() <= index {
                    filters.push(serde_json::Map::new());
                }
                filters[index].insert(field.to_owned(), value);
            }
        } else if let Some(rest) = key.strip_prefix("sort[") {
            if let Some((index, field)) = rest.split_once("][")
                && let Ok(index) = index.parse::<usize>()
            {
                let field = field.strip_suffix(']').unwrap_or(field);
                while sorts.len() <= index {
                    sorts.push(serde_json::Map::new());
                }
                sorts[index].insert(field.to_owned(), value);
            }
        } else if key == "reply_status[]" {
            let values = root
                .entry("reply_status".to_owned())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(items) = values {
                items.push(value);
            }
        } else {
            root.insert(key, value);
        }
    }
    if !filters.is_empty() {
        root.insert(
            "filter".to_owned(),
            Value::Array(filters.into_iter().map(Value::Object).collect()),
        );
    }
    if !sorts.is_empty() {
        root.insert(
            "sort".to_owned(),
            Value::Array(sorts.into_iter().map(Value::Object).collect()),
        );
    }
    root
}

fn fetch_request_from_map(
    map: &serde_json::Map<String, Value>,
) -> Result<TicketFetchRequest, FetchRequestError> {
    let id = match map.get("id") {
        None | Some(Value::Null) => None,
        Some(value) => Some(single_i64(value).unwrap_or(-1)),
    };
    let current = match map.get("current") {
        None | Some(Value::Null) => None,
        Some(value) => Some(single_i64(value).ok_or(FetchRequestError::BadParams)?),
    };
    let page_size = match map.get("pageSize") {
        None | Some(Value::Null) => None,
        Some(value) => Some(single_i64(value).ok_or(FetchRequestError::BadParams)?),
    };
    let mut filters = TicketListFilters::default();
    if let Some(value) = map.get("status").filter(|value| !value.is_null()) {
        let values = value_to_i16_list(value).ok_or(FetchRequestError::BadParams)?;
        if values.iter().any(|value| !(0..=1).contains(value)) {
            return Err(FetchRequestError::BadParams);
        }
        filters.statuses = Some(values);
    }
    if let Some(value) = map.get("reply_status").filter(|value| !value.is_null()) {
        let values = value_to_i16_list(value).ok_or(FetchRequestError::BadParams)?;
        if values.iter().any(|value| !(0..=1).contains(value)) {
            return Err(FetchRequestError::BadParams);
        }
        filters.reply_statuses = Some(values);
    }
    if let Some(value) = map.get("email").filter(|value| !value.is_null()) {
        filters.email_exact = value_to_text(value);
    }
    if let Some(value) = map.get("filter").filter(|value| !value.is_null()) {
        let items = value.as_array().ok_or(FetchRequestError::BadParams)?;
        let null_value = Value::Null;
        for item in items {
            let object = item.as_object().ok_or(FetchRequestError::BadParams)?;
            let key = object
                .get("id")
                .and_then(Value::as_str)
                .ok_or(FetchRequestError::BadParams)?;
            let filter_value = object.get("value").unwrap_or(&null_value);
            match key {
                "id" => match filter_value {
                    Value::Array(_) => {
                        intersect_filter(
                            &mut filters.ids,
                            value_to_i64_list(filter_value).ok_or(FetchRequestError::BadParams)?,
                        );
                    }
                    _ => {
                        let text =
                            value_to_text(filter_value).ok_or(FetchRequestError::BadParams)?;
                        filters.id_like = Some(escape_like(&text));
                    }
                },
                "status" => {
                    let values =
                        value_to_i16_list(filter_value).ok_or(FetchRequestError::BadParams)?;
                    if values.iter().any(|value| !(0..=1).contains(value)) {
                        return Err(FetchRequestError::BadParams);
                    }
                    intersect_filter(&mut filters.statuses, values);
                }
                "reply_status" => {
                    let values =
                        value_to_i16_list(filter_value).ok_or(FetchRequestError::BadParams)?;
                    if values.iter().any(|value| !(0..=1).contains(value)) {
                        return Err(FetchRequestError::BadParams);
                    }
                    intersect_filter(&mut filters.reply_statuses, values);
                }
                "level" => {
                    let values =
                        value_to_i16_list(filter_value).ok_or(FetchRequestError::BadParams)?;
                    if values.iter().any(|value| !(0..=2).contains(value)) {
                        return Err(FetchRequestError::BadParams);
                    }
                    intersect_filter(&mut filters.levels, values);
                }
                "subject" => {
                    filters.subject_like = Some(escape_like(
                        &value_to_text(filter_value).ok_or(FetchRequestError::BadParams)?,
                    ));
                }
                "email" => {
                    filters.email_like = Some(escape_like(
                        &value_to_text(filter_value).ok_or(FetchRequestError::BadParams)?,
                    ));
                }
                _ => return Err(FetchRequestError::UnsupportedField),
            }
        }
    }
    let mut order_parts: Vec<String> = Vec::new();
    if let Some(value) = map.get("sort").filter(|value| !value.is_null()) {
        let items = value.as_array().ok_or(FetchRequestError::BadParams)?;
        for item in items {
            let object = item.as_object().ok_or(FetchRequestError::BadParams)?;
            let key = object
                .get("id")
                .and_then(Value::as_str)
                .ok_or(FetchRequestError::BadParams)?;
            let column = sort_column(key).ok_or(FetchRequestError::UnsupportedField)?;
            let desc = match object.get("desc") {
                None | Some(Value::Null) => false,
                Some(value) => sort_desc_bool(value).ok_or(FetchRequestError::BadParams)?,
            };
            order_parts.push(format!("{column} {}", if desc { "DESC" } else { "ASC" }));
        }
    }
    let order_by = if order_parts.is_empty() {
        None
    } else {
        order_parts.push("t.id DESC".to_owned());
        Some(order_parts.join(", "))
    };
    Ok(TicketFetchRequest {
        id,
        current: clamp_page_number(current),
        page_size: clamp_page_size(page_size),
        filters,
        order_by,
    })
}

fn compat_user_json(compat_id: Option<i64>, email: Option<String>) -> Value {
    json!({"id": compat_id, "compat_user_id": compat_id, "email": email})
}

fn list_ticket_json(row: &PgRow) -> Value {
    let compat_id = row
        .try_get::<Option<i64>, _>("user_compat_id")
        .ok()
        .flatten();
    let email = row
        .try_get::<Option<String>, _>("user_email")
        .ok()
        .flatten();
    json!({
        "id": row.try_get::<i64, _>("id").unwrap_or_default(),
        "user_id": compat_id,
        "subject": row.try_get::<String, _>("subject").unwrap_or_default(),
        "level": row.try_get::<i16, _>("level").unwrap_or_default(),
        "status": row.try_get::<i16, _>("status").unwrap_or_default(),
        "reply_status": row.try_get::<i16, _>("reply_status").unwrap_or_default(),
        "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
        "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
        "user": compat_user_json(compat_id, email),
    })
}

fn admin_message_json(row: &PgRow) -> Value {
    json!({
        "id": row.try_get::<i64, _>("id").unwrap_or_default(),
        "ticket_id": row.try_get::<i64, _>("ticket_id").unwrap_or_default(),
        "user_id": row.try_get::<Option<i64>, _>("message_user_compat_id").ok().flatten(),
        "admin_user_id": row.try_get::<Option<i64>, _>("admin_user_id").ok().flatten(),
        "is_from_user": row.try_get::<bool, _>("is_from_user").unwrap_or(false),
        "is_from_admin": row.try_get::<bool, _>("is_from_admin").unwrap_or(false),
        "is_me": row.try_get::<bool, _>("is_me").unwrap_or(false),
        "message": row.try_get::<String, _>("message").unwrap_or_default(),
        "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
        "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
    })
}

async fn respond_ticket_fetch(
    pool: &PgPool,
    admin_id: i64,
    request: TicketFetchRequest,
) -> Response {
    match request.id {
        Some(ticket_id) => ticket_detail(pool, admin_id, ticket_id).await,
        None => ticket_list(pool, request).await,
    }
}

async fn ticket_list(pool: &PgPool, request: TicketFetchRequest) -> Response {
    let offset = (request.current - 1).saturating_mul(request.page_size);
    let count_sql = format!(
        "SELECT count(*) AS total FROM tickets t JOIN users u ON u.id = t.user_id {}",
        TICKET_LIST_WHERE
    );
    let total = db_query(&count_sql)
        .bind(&request.filters.ids)
        .bind(request.filters.id_like.as_deref())
        .bind(&request.filters.statuses)
        .bind(&request.filters.reply_statuses)
        .bind(&request.filters.levels)
        .bind(request.filters.email_exact.as_deref())
        .bind(request.filters.email_like.as_deref())
        .bind(request.filters.subject_like.as_deref())
        .fetch_optional(pool)
        .await;
    let total = match total {
        Ok(Some(row)) => row.try_get::<i64, _>("total").unwrap_or_default(),
        Ok(None) => 0,
        Err(_) => return unavailable(),
    };
    let order_sql = request.order_by.as_deref().unwrap_or(TICKET_DEFAULT_ORDER);
    let list_sql = format!(
        "SELECT t.id, u.compat_user_id AS user_compat_id, u.email AS user_email, \
                t.subject, t.level, t.status, t.reply_status, \
                FLOOR(EXTRACT(EPOCH FROM t.created_at))::bigint AS created_at, \
                FLOOR(EXTRACT(EPOCH FROM t.updated_at))::bigint AS updated_at \
         FROM tickets t JOIN users u ON u.id = t.user_id {} \
         ORDER BY {} LIMIT $9 OFFSET $10",
        TICKET_LIST_WHERE, order_sql
    );
    let rows = db_query(&list_sql)
        .bind(&request.filters.ids)
        .bind(request.filters.id_like.as_deref())
        .bind(&request.filters.statuses)
        .bind(&request.filters.reply_statuses)
        .bind(&request.filters.levels)
        .bind(request.filters.email_exact.as_deref())
        .bind(request.filters.email_like.as_deref())
        .bind(request.filters.subject_like.as_deref())
        .bind(request.page_size)
        .bind(offset)
        .fetch_all(pool)
        .await;
    let Ok(rows) = rows else {
        return unavailable();
    };
    let data: Vec<Value> = rows.iter().map(list_ticket_json).collect();
    json_response(StatusCode::OK, json!({"data": data, "total": total}))
}

async fn ticket_detail(pool: &PgPool, admin_id: i64, ticket_id: i64) -> Response {
    let ticket = db_query(
        "SELECT t.id, u.compat_user_id AS user_compat_id, u.email AS user_email, \
                t.subject, t.level, t.status, t.reply_status, \
                FLOOR(EXTRACT(EPOCH FROM t.created_at))::bigint AS created_at, \
                FLOOR(EXTRACT(EPOCH FROM t.updated_at))::bigint AS updated_at \
         FROM tickets t JOIN users u ON u.id = t.user_id \
         WHERE t.tenant_id = sevenboard_tenant_or_null() \
           AND u.tenant_id = sevenboard_tenant_or_null() \
           AND t.id = $1 LIMIT 1",
    )
    .bind(ticket_id)
    .fetch_optional(pool)
    .await;
    // RLS hides other tenants, and not-owned ids read as missing: same 400.
    let ticket = match ticket {
        Ok(Some(row)) => row,
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "工单不存在"),
        Err(_) => return unavailable(),
    };
    let messages = db_query(
        "SELECT m.id, m.ticket_id, m.message, m.admin_user_id, \
                mu.compat_user_id AS message_user_compat_id, \
                (m.user_id IS NOT NULL) AS is_from_user, \
                (m.admin_user_id IS NOT NULL) AS is_from_admin, \
                (m.admin_user_id = $2) AS is_me, \
                FLOOR(EXTRACT(EPOCH FROM m.created_at))::bigint AS created_at, \
                FLOOR(EXTRACT(EPOCH FROM m.updated_at))::bigint AS updated_at \
         FROM ticket_messages m LEFT JOIN users mu \
           ON mu.id = m.user_id AND mu.tenant_id = sevenboard_tenant_or_null() \
         WHERE m.tenant_id = sevenboard_tenant_or_null() \
           AND m.ticket_id = $1 ORDER BY m.id",
    )
    .bind(ticket_id)
    .bind(admin_id)
    .fetch_all(pool)
    .await;
    let Ok(messages) = messages else {
        return unavailable();
    };
    let messages: Vec<Value> = messages.iter().map(admin_message_json).collect();
    let compat_id = ticket
        .try_get::<Option<i64>, _>("user_compat_id")
        .ok()
        .flatten();
    let email = ticket
        .try_get::<Option<String>, _>("user_email")
        .ok()
        .flatten();
    passport_ok(json!({
        "id": ticket.try_get::<i64, _>("id").unwrap_or_default(),
        "user_id": compat_id,
        "subject": ticket.try_get::<String, _>("subject").unwrap_or_default(),
        "level": ticket.try_get::<i16, _>("level").unwrap_or_default(),
        "status": ticket.try_get::<i16, _>("status").unwrap_or_default(),
        "reply_status": ticket.try_get::<i16, _>("reply_status").unwrap_or_default(),
        "created_at": ticket.try_get::<i64, _>("created_at").unwrap_or_default(),
        "updated_at": ticket.try_get::<i64, _>("updated_at").unwrap_or_default(),
        "user": compat_user_json(compat_id, email),
        "messages": messages,
    }))
}

pub(crate) async fn xboard_admin_ticket_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let admin_id = match xboard_admin_access(&headers, pool, TICKET_PERMISSION).await {
        Ok(admin_id) => admin_id,
        Err(response) => return response,
    };
    let query = raw_query.unwrap_or_default();
    let map = parse_nested_query(&query);
    let request = match fetch_request_from_map(&map) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    respond_ticket_fetch(pool, admin_id, request).await
}

pub(crate) async fn xboard_admin_ticket_fetch_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let admin_id = match xboard_admin_access(&headers, pool, TICKET_PERMISSION).await {
        Ok(admin_id) => admin_id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let request = match fetch_request_from_map(&map) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    respond_ticket_fetch(pool, admin_id, request).await
}

pub(crate) async fn xboard_admin_ticket_reply(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let admin_id = match xboard_admin_access(&headers, pool, TICKET_PERMISSION).await {
        Ok(admin_id) => admin_id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let Some(ticket_id) = map.get("id").and_then(single_i64).filter(|id| *id > 0) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "工单ID不能为空");
    };
    let Some(message) = map
        .get("message")
        .and_then(Value::as_str)
        .and_then(validate_admin_message)
    else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "消息不能为空");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return unavailable(),
    };
    let ticket = db_query(
        "SELECT id, status FROM tickets \
         WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1 FOR UPDATE",
    )
    .bind(ticket_id)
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
    if db_query(
        "INSERT INTO ticket_messages (tenant_id, ticket_id, admin_user_id, message) \
         SELECT tenant_id, id, $2, $3 FROM tickets \
         WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1",
    )
    .bind(ticket_id)
    .bind(admin_id)
    .bind(&message)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return unavailable();
    }
    if db_query(
        "UPDATE tickets SET reply_status = 1, updated_at = now() \
         WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1",
    )
    .bind(ticket_id)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return unavailable();
    }
    // Audit records the action only; the reply text is never persisted there.
    if db_query(
        "INSERT INTO audit_events (actor_admin_id, action, resource_type, resource_id, outcome, details) \
         VALUES ($1, 'ticket.reply', 'ticket', $2, 'success', $3)",
    )
    .bind(admin_id)
    .bind(ticket_id.to_string())
    .bind(json!({"reply_status": 1}))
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

pub(crate) async fn xboard_admin_ticket_close(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let admin_id = match xboard_admin_access(&headers, pool, TICKET_PERMISSION).await {
        Ok(admin_id) => admin_id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let Some(ticket_id) = map.get("id").and_then(single_i64).filter(|id| *id > 0) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "工单ID不能为空");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return unavailable(),
    };
    let ticket = db_query(
        "SELECT id FROM tickets \
         WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1 FOR UPDATE",
    )
    .bind(ticket_id)
    .fetch_optional(&mut *tx)
    .await;
    match ticket {
        Ok(Some(_)) => {}
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "工单不存在"),
        Err(_) => return unavailable(),
    }
    if db_query(
        "UPDATE tickets SET status = 1, updated_at = now() \
         WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1",
    )
    .bind(ticket_id)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return unavailable();
    }
    if db_query(
        "INSERT INTO audit_events (actor_admin_id, action, resource_type, resource_id, outcome, details) \
         VALUES ($1, 'ticket.close', 'ticket', $2, 'success', $3)",
    )
    .bind(admin_id)
    .bind(ticket_id.to_string())
    .bind(json!({"status": 1}))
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
mod admin_ticket_validation_tests {
    use super::{
        clamp_page_number, clamp_page_size, escape_like, parse_reply_status_filter, single_i16,
        single_i64, sort_column, sort_desc_bool, validate_admin_message, value_to_i16_list,
        value_to_i64_list, value_to_text,
    };
    use serde_json::json;

    #[test]
    fn page_number_defaults_to_one() {
        assert_eq!(clamp_page_number(None), 1);
        assert_eq!(clamp_page_number(Some(0)), 1);
        assert_eq!(clamp_page_number(Some(-4)), 1);
        assert_eq!(clamp_page_number(Some(3)), 3);
    }

    #[test]
    fn page_size_defaults_to_ten_and_is_bounded() {
        assert_eq!(clamp_page_size(None), 10);
        assert_eq!(clamp_page_size(Some(0)), 1);
        assert_eq!(clamp_page_size(Some(1)), 1);
        assert_eq!(clamp_page_size(Some(200)), 200);
        assert_eq!(clamp_page_size(Some(201)), 200);
        assert_eq!(clamp_page_size(Some(-1)), 1);
    }

    #[test]
    fn reply_status_filter_parses_csv_and_rejects_others() {
        assert_eq!(parse_reply_status_filter("0"), Some(vec![0]));
        assert_eq!(parse_reply_status_filter("0,1"), Some(vec![0, 1]));
        assert_eq!(parse_reply_status_filter(" 1 , 0 "), Some(vec![1, 0]));
        assert_eq!(parse_reply_status_filter(""), Some(vec![]));
        assert_eq!(parse_reply_status_filter("2"), None);
        assert_eq!(parse_reply_status_filter("open"), None);
    }

    #[test]
    fn admin_message_is_one_to_10000_chars() {
        assert_eq!(validate_admin_message("hi").as_deref(), Some("hi"));
        assert_eq!(
            validate_admin_message("  reply  ").as_deref(),
            Some("reply")
        );
        let ok = "m".repeat(10_000);
        assert_eq!(validate_admin_message(&ok).as_deref(), Some(ok.as_str()));
        assert_eq!(validate_admin_message(&"m".repeat(10_001)), None);
        assert_eq!(validate_admin_message(""), None);
        assert_eq!(validate_admin_message("   "), None);
    }

    #[test]
    fn scalar_and_list_values_parse() {
        assert_eq!(single_i64(&json!("7")), Some(7));
        assert_eq!(single_i64(&json!(7)), Some(7));
        assert_eq!(single_i64(&json!("x")), None);
        assert_eq!(single_i16(&json!("2")), Some(2));
        assert_eq!(single_i16(&json!(70000)), None);
        assert_eq!(value_to_i64_list(&json!([1, "2"])), Some(vec![1, 2]));
        assert_eq!(value_to_i64_list(&json!("5")), Some(vec![5]));
        assert_eq!(value_to_i16_list(&json!("0,1")), Some(vec![0, 1]));
        assert_eq!(value_to_i16_list(&json!([0, 1])), Some(vec![0, 1]));
        assert_eq!(value_to_i16_list(&json!("2")), Some(vec![2]));
        assert_eq!(value_to_text(&json!("  a@b.c ")), Some("a@b.c".to_owned()));
        assert_eq!(value_to_text(&json!("  ")), None);
        assert_eq!(value_to_text(&json!(5)), None);
    }

    #[test]
    fn sort_columns_are_allowlisted() {
        assert_eq!(sort_column("id"), Some("t.id"));
        assert_eq!(sort_column("updated_at"), Some("t.updated_at"));
        assert_eq!(sort_column("reply_status"), Some("t.reply_status"));
        assert_eq!(sort_column("password"), None);
        assert_eq!(sort_column("1; DROP TABLE tickets"), None);
    }

    #[test]
    fn sort_direction_parses_bool_like_values() {
        assert_eq!(sort_desc_bool(&json!(true)), Some(true));
        assert_eq!(sort_desc_bool(&json!(false)), Some(false));
        assert_eq!(sort_desc_bool(&json!(1)), Some(true));
        assert_eq!(sort_desc_bool(&json!("true")), Some(true));
        assert_eq!(sort_desc_bool(&json!("DESC")), None);
    }

    #[test]
    fn like_wildcards_are_escaped() {
        assert_eq!(escape_like("a%b_c"), "a\\%b\\_c");
        assert_eq!(escape_like("plain"), "plain");
        assert_eq!(escape_like("back\\slash"), "back\\\\slash");
    }
}
