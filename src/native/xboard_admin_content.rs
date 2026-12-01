//! XBoard-shaped admin CRUD for notices and the knowledge base.
//!
//! Every handler gates on [`xboard_admin_access`] with `content.manage` (or `knowledge.manage` for knowledge routes) before
//! touching data, and every write runs in one transaction that also records an `audit_events`
//! row (metadata only — never titles, bodies or other content). Tenant scoping comes from RLS on
//! `notices` / `knowledge_articles`; the queries never disable it.
//!
//! 公告对照固定上游 V2/Admin/NoticeController 与 Admin/NoticeSave：列表不截断，
//! show 原子切换，sort 按输入顺序从 1 开始，任一记录不存在则整批回滚。
//! sort 逐条 `Notice::findOrFail($v)->update(['sort' => $k + 1])`：定位不到（含他租户 id）
//! 抛出的异常被上游 `catch (\Exception)` 收成 500「排序保存失败」并 `rollBack()`，所以本实现
//! 同样返回 500 且不留下部分写入。`Notice` 未关闭 `$timestamps`，每次 update 都会刷新
//! `updated_at`（与 `KnowledgeController::sort` 显式 `timestamps = false` 不同），`created_at`
//! 不变；本实现的 sort SQL 已带 `updated_at = now()`，与上游一致。
//! 排序的 `ids` 同时接受 JSON 数组、JSON 编码字符串与 Laravel 表单数组（`ids[]`、`ids[0]`），
//! 因为真实主题按表单提交；两种编码混用、稀疏下标、重复下标一律 422「参数有误」。
//! show 的 id 先按上游全局 TrimStrings 修剪，再按 `empty()` 与 `Notice::find()` 分流：
//! 缺省、null、false、空串、`" 0 "` 命中 `empty()` 返回 500「公告ID不能为空」；非空但定位不到
//! （非数字、负数、小数、不存在、他租户 ID）返回 400「公告不存在」。修剪后的数字等价于原值，
//! 因此 `" 9 "` 是 9 号公告而非“无法定位”。两条失败分支都不写行、不写审计。
//! drop 的 id 先按上游全局 TrimStrings 修剪（`" 5 "` 等价于 `5`）；修剪后为空串或 `"0"`
//! 走上游 `empty()` 分支返回 422「公告ID不能为空」，非数字、负数、不存在及他租户 ID
//! 一律走 `Notice::find()` 为空的分支返回 400「公告不存在」，绝不静默成功或删除他人记录。
//! save 的字段先过上游全局 `TrimStrings` + `ConvertEmptyStringsToNull`：每个字符串（含
//! `tags` 数组元素）首尾空白被修剪，修剪后为空串的字段变成 `null`。因此 `id` 的 `" 5 "`
//! 等价于 `5`（更新而非 500），`img_url` 只含空白等同于清空该列，`title`/`content` 以修剪
//! 后的值落库。`$request->only([...])` 的语义按“未提交字段保持原值”实现；`id` 为假值
//! （缺省、null、false、`""`、`"0"`、0）时新增，其他无法定位记录的 `id` 仍返回 500「保存失败」。
//! 有意差异：增加 content.manage、租户隔离及事务审计；请求有大小限制，排序最多
//! 500 个正整数且不接受重复 ID；保留额外的 update 路由。校验错误沿用本项目信封。
//! img_url 在既有长度限制内校验绝对 URL；标题/正文/标签保留数据库与请求大小限制。
//! 当前 notices 没有 popup 列，无法持久化上游 popup；本任务不新增迁移，故该缺口未补。
//! 上游 v2_notice.tags 可空，未提交 tags 的历史行列表返回 null；本项目 notices.tags
//! NOT NULL DEFAULT '[]'，同一行返回 []。字段集合、顺序（sort ASC、id DESC）、含隐藏行
//! 与截断到秒的 epoch 时间戳均与上游一致，已在 fetch 真实 loopback 契约中逐字断言。
//! 表单数组在排序（`ids[]`/`ids[0]`）已支持；`tags` 的 `tags[]` 表单编码仍不支持，
//! 该兼容缺口尚未补齐，tags 请使用 JSON 数组。
//! 数据库不可用及审计失败仍返回 503，不向客户端泄漏数据库细节。
//! 用户端 notice/fetch 不改动：顶层 {data,total}，只返回 show=true，sort ASC、id DESC。
//!
//! 知识库对照固定上游 V2/Admin/KnowledgeController、Admin/KnowledgeSave：列表字段、
//! 全量分类（包括隐藏文章）、save/drop/show 返回 true、sort 从 1 开始且不改时间戳。
//! 有意差异：知识库管理写入/读取/删除/显示切换统一要求 knowledge.manage，公告仍要求 content.manage；显式租户条件、事务审计、数据库/请求大小限制；语言
//! 长度 2–10、分类最多 160 字符、标题最多 255 字符；nullable show 存为 false。
//! 排序最多 500 个不重复的正整数，接受 JSON、编码数组及 ids[]/ids[0] 表单；
//! 空数组仍拒绝。相同 sort 按 id ASC，分类按首次文章 id 排序（上游未指定顺序）。
//! 缺失详情安全返回“知识不存在”，不复刻上游 find(null)->toArray() 的异常；
//! 错误信封沿用项目 HTTP 状态码，不新增上游 400202 业务码；数据库/审计故障返回 503。
//! 用户端 knowledge/fetch 与 getCategory 的路由、分组、正文处理及语言/可见性过滤
//! 均不改动；上游 V1 无 getCategory 方法，保留本项目已有分类数组扩展。
use super::*;
use axum::body::Bytes;

const CONTENT_TITLE_MAX: usize = 255;
const CONTENT_BODY_MAX_BYTES: usize = 262_144;
const LANGUAGE_MIN: usize = 2;
const LANGUAGE_MAX: usize = 10;
const CATEGORY_MAX: usize = 160;
const IMG_URL_MAX: usize = 2_048;
const TAGS_MAX_BYTES: usize = 65_536;
const SORT_IDS_MAX: usize = 500;
// 知识库与公告列表均按上游返回全部记录，不使用排序批量上限截断读取。

fn db_down() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

fn bad(message: &str) -> Response {
    passport_fail(StatusCode::UNPROCESSABLE_ENTITY, message)
}

fn knowledge_missing() -> Response {
    passport_fail(StatusCode::BAD_REQUEST, "知识不存在")
}

/// Single gate for every handler; the permission string is fixed here so no handler can widen it.
async fn content_admin(headers: &HeaderMap, pool: &PgPool) -> Result<i64, Response> {
    xboard_admin_access(headers, pool, "content.manage").await
}

/// Body accessor that preserves the exact text (no trimming) for titles and bodies.
fn text(map: &serde_json::Map<String, Value>, key: &str) -> String {
    match map.get(key) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}

fn parse_bool_value(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => Some(true),
        "" | "0" | "false" => Some(false),
        _ => None,
    }
}

/// `tags` may arrive as a JSON array or as a JSON-encoded string (form bodies).
fn parse_tags(value: &Value) -> Option<Value> {
    match value {
        Value::Array(_) => Some(value.clone()),
        // `nullable|array` upstream: an explicit null means "no tags", not a validation error.
        Value::Null => Some(json!([])),
        Value::String(encoded) => serde_json::from_str::<Value>(encoded)
            .ok()
            .filter(Value::is_array),
        _ => None,
    }
}

fn parse_id(map: &serde_json::Map<String, Value>) -> Option<i64> {
    let raw = text(map, "id");
    if raw.is_empty() {
        return None;
    }
    raw.parse::<i64>().ok().filter(|id| *id >= 1)
}

/// `ids` accepts a JSON array of integers (or numeric strings); rejects empty, duplicates,
/// more than 500 entries and any non-positive id. Everything else is bound as a parameter.
fn parse_ids(map: &serde_json::Map<String, Value>) -> Option<Vec<i64>> {
    let array = match map.get("ids")? {
        Value::Array(items) => items.clone(),
        Value::String(encoded) => match serde_json::from_str::<Value>(encoded).ok()? {
            Value::Array(items) => items,
            _ => return None,
        },
        _ => return None,
    };
    if array.is_empty() || array.len() > SORT_IDS_MAX {
        return None;
    }
    let mut ids = Vec::with_capacity(array.len());
    let mut seen = HashSet::with_capacity(array.len());
    for item in &array {
        let id = match item {
            Value::Number(number) => number.as_i64()?,
            Value::String(value) => value.parse::<i64>().ok()?,
            _ => return None,
        };
        if id < 1 || !seen.insert(id) {
            return None;
        }
        ids.push(id);
    }
    Some(ids)
}

#[derive(Debug)]
struct NoticeInput {
    title: String,
    content: String,
    img_url_present: bool,
    img_url: Option<String>,
    tags_present: bool,
    tags: Value,
    show_present: bool,
    show: bool,
}

/// Upstream runs Laravel's global `TrimStrings` and then `ConvertEmptyStringsToNull` before
/// `NoticeSave` and `$request->only([...])`. Both middleware walk the payload recursively, so every
/// string (including the entries of `tags`) is trimmed and any value that trims to empty becomes
/// `null`. Notice save/update therefore see exactly what the upstream controller would see.
fn trim_strings(map: &serde_json::Map<String, Value>) -> serde_json::Map<String, Value> {
    map.iter()
        .map(|(key, value)| (key.clone(), trim_value(value)))
        .collect()
}

fn trim_value(value: &Value) -> Value {
    match value {
        Value::String(text) => match text.trim() {
            "" => Value::Null,
            trimmed => Value::String(trimmed.to_owned()),
        },
        Value::Array(items) => Value::Array(items.iter().map(trim_value).collect()),
        Value::Object(fields) => Value::Object(trim_strings(fields)),
        other => other.clone(),
    }
}

fn validate_notice(map: &serde_json::Map<String, Value>) -> Result<NoticeInput, &'static str> {
    let title = text(map, "title");
    if title.trim().is_empty() {
        return Err("标题不能为空");
    }
    if title.chars().count() > CONTENT_TITLE_MAX {
        return Err("标题过长");
    }
    let content = text(map, "content");
    if content.trim().is_empty() {
        return Err("内容不能为空");
    }
    if content.len() > CONTENT_BODY_MAX_BYTES {
        return Err("内容过长");
    }
    let (img_url_present, img_url) = if map.contains_key("img_url") {
        let value = match map.get("img_url") {
            Some(Value::String(value)) => value.clone(),
            Some(Value::Null) => String::new(),
            _ => return Err("图片URL格式不正确"),
        };
        if value.is_empty() {
            (true, None)
        } else if value.chars().count() <= IMG_URL_MAX
            && url::Url::parse(&value).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https" | "ftp" | "ftps")
                    && url.host_str().is_some()
            })
        {
            (true, Some(value))
        } else {
            return Err("图片URL格式不正确");
        }
    } else {
        (false, None)
    };
    let (tags_present, tags) = if map.contains_key("tags") {
        let tags = parse_tags(map.get("tags").unwrap()).ok_or("标签格式不正确")?;
        if !bounded_json(&tags, TAGS_MAX_BYTES) {
            return Err("标签格式不正确");
        }
        (true, tags)
    } else {
        (false, json!([]))
    };
    let (show_present, show) = if map.contains_key("show") {
        (
            true,
            parse_bool_value(&text(map, "show")).ok_or("显示状态必须为布尔值")?,
        )
    } else {
        (false, false)
    };
    Ok(NoticeInput {
        title,
        content,
        img_url_present,
        img_url,
        tags_present,
        tags,
        show_present,
        show,
    })
}

/// 上游假值 ID 表示新增；其他非法 ID 不得退化为新增。
fn knowledge_save_id(map: &serde_json::Map<String, Value>) -> Result<Option<i64>, ()> {
    let create = match map.get("id") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => true,
        Some(Value::String(value)) => matches!(value.as_str(), "" | "0"),
        Some(Value::Number(value)) => value.as_i64() == Some(0),
        _ => false,
    };
    if create {
        Ok(None)
    } else {
        parse_id(map).map(Some).ok_or(())
    }
}

/// 排序请求适配 Laravel 表单数组（`ids[]=…` 与 `ids[0]=…`），公告与知识库共用。
/// JSON 与表单两种编码不得混用；稀疏或非连续下标、重复下标一律拒绝，避免排序含义不明确。
fn parse_sort_body(headers: &HeaderMap, body: &Bytes) -> Option<serde_json::Map<String, Value>> {
    let mut map = parse_body(headers, body)?;
    let content_type = headers.get(CONTENT_TYPE)?.to_str().ok()?;
    if !content_type
        .to_ascii_lowercase()
        .starts_with("application/x-www-form-urlencoded")
    {
        return Some(map);
    }
    let mut ids = Vec::new();
    let mut indexed = std::collections::BTreeMap::new();
    for (key, value) in url::form_urlencoded::parse(body) {
        if key == "ids[]" {
            ids.push(Value::String(value.into_owned()));
        } else if let Some(index) = key
            .strip_prefix("ids[")
            .and_then(|key| key.strip_suffix(']'))
        {
            let index = index.parse::<usize>().ok()?;
            if indexed
                .insert(index, Value::String(value.into_owned()))
                .is_some()
            {
                return None;
            }
        }
    }
    if !ids.is_empty() || !indexed.is_empty() {
        if map.contains_key("ids") || (!ids.is_empty() && !indexed.is_empty()) {
            return None;
        }
        if !indexed.is_empty() {
            // 标准连续数字下标；拒绝稀疏或混合表示，避免排序含义不明确。
            if indexed.keys().copied().ne(0..indexed.len()) {
                return None;
            }
            ids = indexed.into_values().collect();
        }
        map.insert("ids".into(), Value::Array(ids));
    }
    Some(map)
}

#[derive(Debug)]
struct KnowledgeInput {
    language: String,
    category: String,
    title: String,
    body: String,
    show_present: bool,
    show: bool,
}

fn validate_knowledge(
    map: &serde_json::Map<String, Value>,
) -> Result<KnowledgeInput, &'static str> {
    let language = text(map, "language");
    let language_len = language.chars().count();
    if language.trim().is_empty() {
        return Err("语言不能为空");
    }
    if !(LANGUAGE_MIN..=LANGUAGE_MAX).contains(&language_len) {
        return Err("语言过长或过短");
    }
    let category = text(map, "category");
    let category_len = category.chars().count();
    if category.trim().is_empty() {
        return Err("分类不能为空");
    }
    if category_len > CATEGORY_MAX {
        return Err("分类过长");
    }
    let title = text(map, "title");
    if title.trim().is_empty() {
        return Err("标题不能为空");
    }
    if title.chars().count() > CONTENT_TITLE_MAX {
        return Err("标题过长");
    }
    let body = text(map, "body");
    if body.trim().is_empty() {
        return Err("内容不能为空");
    }
    if body.len() > CONTENT_BODY_MAX_BYTES {
        return Err("内容过长");
    }
    let (show_present, show) = if map.contains_key("show") {
        let show = match map.get("show") {
            Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(Value::Number(value)) if value.as_i64() == Some(0) => false,
            Some(Value::Number(value)) if value.as_i64() == Some(1) => true,
            Some(Value::String(value)) if value == "0" => false,
            Some(Value::String(value)) if value == "1" => true,
            _ => return Err("显示状态必须为布尔值"),
        };
        (true, show)
    } else {
        (false, false)
    };
    Ok(KnowledgeInput {
        language,
        category,
        title,
        body,
        show_present,
        show,
    })
}

/// Appends the audit row inside the caller's transaction. `Outcome` is always `success` because a
/// failed write never reaches here — the transaction is rolled back first.
async fn audit_write(
    conn: &mut sqlx_postgres::PgConnection,
    admin_id: i64,
    action: &str,
    resource_type: &str,
    resource_id: Option<&str>,
    details: Value,
) -> Result<(), ()> {
    db_query(
        "INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) \
         SELECT sevenboard_tenant_or_null(), $1, $2, $3, $4, 'success', $5 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(admin_id)
    .bind(action)
    .bind(resource_type)
    .bind(resource_id)
    .bind(details)
    .execute(conn)
    .await
    .map(|_| ())
    .map_err(|_| ())
}

#[derive(Debug, Deserialize)]
pub(crate) struct AdminEmptyQuery {}

#[derive(Debug, Deserialize)]
pub(crate) struct AdminKnowledgeFetchQuery {
    id: Option<i64>,
}

pub(crate) async fn xboard_admin_notice_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(_query): Query<AdminEmptyQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    if let Err(response) = content_admin(&headers, pool).await {
        return response;
    }
    let rows = db_query(
        "SELECT id, title, content, img_url, tags, show, sort, \
                FLOOR(EXTRACT(EPOCH FROM created_at))::bigint AS created_at, \
                FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint AS updated_at \
         FROM notices WHERE tenant_id = sevenboard_tenant_or_null() \
         ORDER BY sort ASC, id DESC",
    )
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return db_down(),
    };
    let notices: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.try_get::<i64, _>("id").unwrap_or_default(),
                "title": row.try_get::<String, _>("title").unwrap_or_default(),
                "content": row.try_get::<String, _>("content").unwrap_or_default(),
                "img_url": row.try_get::<Option<String>, _>("img_url").ok().flatten(),
                "tags": row.try_get::<Value, _>("tags").unwrap_or_else(|_| json!([])),
                "show": row.try_get::<bool, _>("show").unwrap_or(false),
                "sort": row.try_get::<i32, _>("sort").unwrap_or_default(),
                "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
                "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
            })
        })
        .collect();
    passport_ok(json!(notices))
}

async fn notice_write(
    pool: &PgPool,
    admin_id: i64,
    id: Option<i64>,
    input: NoticeInput,
) -> Response {
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    let (resource_id, action) = if let Some(id) = id {
        let updated = db_query(
            "UPDATE notices SET title = $2, content = $3, \
                 img_url = CASE WHEN $4 THEN $5 ELSE img_url END, \
                 tags = CASE WHEN $6 THEN $7 ELSE tags END, \
                 show = CASE WHEN $8 THEN $9 ELSE show END, \
                 updated_at = now() \
             WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() RETURNING id",
        )
        .bind(id)
        .bind(&input.title)
        .bind(&input.content)
        .bind(input.img_url_present)
        .bind(input.img_url.as_deref())
        .bind(input.tags_present)
        .bind(input.tags.clone())
        .bind(input.show_present)
        .bind(input.show)
        .fetch_optional(&mut *tx)
        .await;
        match updated {
            Ok(Some(row)) => (row.try_get::<i64, _>("id").unwrap_or(id), "notice.update"),
            Ok(None) => return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "保存失败"),
            Err(_) => return db_down(),
        }
    } else {
        let show = if input.show_present {
            input.show
        } else {
            false
        };
        let img_url = if input.img_url_present {
            input.img_url.as_deref()
        } else {
            None
        };
        let tags = if input.tags_present {
            input.tags.clone()
        } else {
            json!([])
        };
        let created = db_query(
            "INSERT INTO notices (tenant_id, title, content, show, img_url, tags) \
             SELECT sevenboard_tenant_or_null(), $1, $2, $3, $4, $5 \
             WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
        )
        .bind(&input.title)
        .bind(&input.content)
        .bind(show)
        .bind(img_url)
        .bind(tags)
        .fetch_one(&mut *tx)
        .await;
        match created {
            Ok(row) => (
                row.try_get::<i64, _>("id").unwrap_or_default(),
                "notice.create",
            ),
            Err(_) => return db_down(),
        }
    };
    let resource_id = resource_id.to_string();
    if audit_write(
        &mut tx,
        admin_id,
        action,
        "notice",
        Some(&resource_id),
        json!({}),
    )
    .await
    .is_err()
    {
        return db_down();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => db_down(),
    }
}

pub(crate) async fn xboard_admin_notice_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match content_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    // Laravel trims (and nulls empty strings) before the controller reads `id` and the fields.
    let map = trim_strings(&map);
    let input = match validate_notice(&map) {
        Ok(input) => input,
        Err(message) => return bad(message),
    };
    // 上游 id 缺省或为 0 时新增；其他非法 ID 不得静默变成新增。
    let id = match notice_write_id(&map) {
        NoticeWriteId::Create => None,
        NoticeWriteId::Id(id) => Some(id),
        NoticeWriteId::Unparsable => {
            return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
        }
    };
    notice_write(pool, admin_id, id, input).await
}

/// `notice/save` 与 `notice/update` 共用的 id 分类，保证同一请求体在两个入口不会分叉。
/// `save` 对假值 id 新增，`update` 对假值 id 报「公告ID不能为空」；但“非空却无法解析”
/// 这一分支两边必须一致地返回 500「保存失败」，否则 `id: "abc"` 会在两个入口得到不同语义。
enum NoticeWriteId {
    /// 上游 `!$request->input('id')`：缺省、null、false、空串、`"0"`、0。
    Create,
    Id(i64),
    /// 非空但无法解析成正整数（非数字、负数、小数）。
    Unparsable,
}

fn notice_write_id(map: &serde_json::Map<String, Value>) -> NoticeWriteId {
    let create = match map.get("id") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => true,
        Some(Value::String(value)) => matches!(value.as_str(), "" | "0"),
        Some(Value::Number(value)) => value.as_i64() == Some(0),
        _ => false,
    };
    if create {
        return NoticeWriteId::Create;
    }
    match parse_id(map) {
        Some(id) => NoticeWriteId::Id(id),
        None => NoticeWriteId::Unparsable,
    }
}

/// 本项目在固定上游之外保留 `POST /notice/update`（上游 `V2/Admin/NoticeController` 只有
/// fetch/save/show/drop/sort，`AdminRoute.php:162` 注册的 `update` 方法并不存在，真实上游命中
/// 该路由会抛 `BadMethodCallException` 以 500 失败）。保留它是为了方便“只改正文”的调用方，
/// 语义等价于带 id 的 `save`：只写提交的字段、未提交字段保持原值、留一条 `notice.update` 审计。
/// 与 `save` 的唯一差别是它从不新增——假值 id 属参数错误（422「公告ID不能为空」），
/// 无法解析的 id 与定位不到的 id 一律 500「保存失败」，都不写行、不写审计。
pub(crate) async fn xboard_admin_notice_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match content_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let map = trim_strings(&map);
    let id = match notice_write_id(&map) {
        NoticeWriteId::Id(id) => id,
        NoticeWriteId::Create => return bad("公告ID不能为空"),
        NoticeWriteId::Unparsable => {
            return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
        }
    };
    let input = match validate_notice(&map) {
        Ok(input) => input,
        Err(message) => return bad(message),
    };
    notice_write(pool, admin_id, Some(id), input).await
}

pub(crate) async fn xboard_admin_notice_drop(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match content_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    // 上游全局 `TrimStrings` 先把 id 修剪成 `" 5 "` -> `"5"`；`empty()` 命中的只有空串与 `"0"`
    // （422 公告ID不能为空），其余任何无法定位记录的 id（非数字、负数、不存在）都走
    // `Notice::find()` 返回 null 的 400「公告不存在」分支，不会静默变成新增/成功。
    let raw = text(&map, "id");
    let raw = raw.trim();
    if raw.is_empty() || raw == "0" {
        return bad("公告ID不能为空");
    }
    let Ok(id) = raw.parse::<i64>() else {
        return passport_fail(StatusCode::BAD_REQUEST, "公告不存在");
    };
    if id < 1 {
        return passport_fail(StatusCode::BAD_REQUEST, "公告不存在");
    }
    drop_row(
        pool,
        admin_id,
        "DELETE FROM notices WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() RETURNING id",
        "notice",
        "notice.drop",
        "公告不存在",
        id,
    )
    .await
}

/// `notice/show` 的 id 分支：先按上游 `TrimStrings` 修剪，再按 `empty()` 与 `find()` 分流。
#[derive(Debug, PartialEq, Eq)]
enum NoticeToggleId {
    /// 上游 `empty()` 命中（缺省、null、false、空串、`0`）→ 500「公告ID不能为空」。
    Blank,
    /// 非空但 `Notice::find()` 定位不到（非数字、负数、小数、不存在）→ 400「公告不存在」。
    Missing,
    Id(i64),
}

fn notice_toggle_id(map: &serde_json::Map<String, Value>) -> NoticeToggleId {
    // 上游 `empty()` 对布尔 false 也成立，因此它同样走 500 分支而不是“无法定位”。
    if matches!(map.get("id"), Some(Value::Bool(false))) {
        return NoticeToggleId::Blank;
    }
    let raw = text(map, "id");
    let raw = raw.trim();
    if raw.is_empty() || raw == "0" {
        return NoticeToggleId::Blank;
    }
    match raw.parse::<i64>() {
        Ok(id) if id >= 1 => NoticeToggleId::Id(id),
        _ => NoticeToggleId::Missing,
    }
}

pub(crate) async fn xboard_admin_notice_show(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match content_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    // 上游全局 `TrimStrings` 先修剪 id：`empty()` 命中的只有空串与 `"0"`（500 公告ID不能为空），
    // 其余任何 `Notice::find()` 定位不到的 id（非数字、负数、小数、不存在）都是 400「公告不存在」。
    let id = match notice_toggle_id(&map) {
        NoticeToggleId::Id(id) => id,
        NoticeToggleId::Blank => {
            return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "公告ID不能为空");
        }
        NoticeToggleId::Missing => {
            return passport_fail(StatusCode::BAD_REQUEST, "公告不存在");
        }
    };
    toggle_show(
        pool,
        admin_id,
        "UPDATE notices SET show = NOT show, updated_at = now() \
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() RETURNING id",
        "notice",
        "notice.show",
        "公告不存在",
        id,
    )
    .await
}

pub(crate) async fn xboard_admin_notice_sort(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match content_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_sort_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let Some(ids) = parse_ids(&map) else {
        return bad("参数有误");
    };
    content_sort(
        pool,
        admin_id,
        ids,
        "UPDATE notices SET sort = $2, updated_at = now() \
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
        "notice",
        "notice.sort",
    )
    .await
}

pub(crate) async fn xboard_admin_knowledge_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminKnowledgeFetchQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    if let Err(response) = xboard_admin_access(&headers, pool, "knowledge.manage").await {
        return response;
    }
    // 上游 id=0 为假值，走列表而不是查详情。
    if let Some(id) = query.id.filter(|id| *id != 0) {
        if id < 1 {
            return bad("参数有误");
        }
        let row = db_query(
            "SELECT id, language, category, title, body, show, sort, \
                    FLOOR(EXTRACT(EPOCH FROM created_at))::bigint AS created_at, \
                    FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint AS updated_at \
             FROM knowledge_articles WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() LIMIT 1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await;
        return match row {
            Ok(Some(row)) => passport_ok(json!({
                "id": row.try_get::<i64, _>("id").unwrap_or(id),
                "language": row.try_get::<String, _>("language").unwrap_or_default(),
                "category": row.try_get::<String, _>("category").unwrap_or_default(),
                "title": row.try_get::<String, _>("title").unwrap_or_default(),
                "body": row.try_get::<String, _>("body").unwrap_or_default(),
                "show": row.try_get::<bool, _>("show").unwrap_or(false),
                "sort": row.try_get::<i32, _>("sort").unwrap_or_default(),
                "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
                "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
            })),
            Ok(None) => knowledge_missing(),
            Err(_) => db_down(),
        };
    }
    let rows = db_query(
        "SELECT id, title, category, show, FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint AS updated_at \
         FROM knowledge_articles WHERE tenant_id = sevenboard_tenant_or_null() \
         ORDER BY sort ASC, id ASC",
    )
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return db_down(),
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.try_get::<i64, _>("id").unwrap_or_default(),
                "title": row.try_get::<String, _>("title").unwrap_or_default(),
                "category": row.try_get::<String, _>("category").unwrap_or_default(),
                "show": row.try_get::<bool, _>("show").unwrap_or(false),
                "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
            })
        })
        .collect();
    passport_ok(json!(items))
}

pub(crate) async fn xboard_admin_knowledge_get_category(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(_query): Query<AdminEmptyQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    if let Err(response) = xboard_admin_access(&headers, pool, "knowledge.manage").await {
        return response;
    }
    let rows = db_query(
        "SELECT category FROM knowledge_articles WHERE tenant_id = sevenboard_tenant_or_null() \
         GROUP BY category ORDER BY MIN(id) ASC",
    )
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return db_down(),
    };
    let categories: Vec<Value> = rows
        .iter()
        .map(|row| json!(row.try_get::<String, _>("category").unwrap_or_default()))
        .collect();
    passport_ok(json!(categories))
}

async fn knowledge_write(
    pool: &PgPool,
    admin_id: i64,
    id: Option<i64>,
    input: KnowledgeInput,
) -> Response {
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    let (resource_id, action) = if let Some(id) = id {
        let updated = db_query(
            "UPDATE knowledge_articles SET language = $2, category = $3, title = $4, body = $5, \
                 show = CASE WHEN $6 THEN $7 ELSE show END, updated_at = now() \
             WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() RETURNING id",
        )
        .bind(id)
        .bind(&input.language)
        .bind(&input.category)
        .bind(&input.title)
        .bind(&input.body)
        .bind(input.show_present)
        .bind(input.show)
        .fetch_optional(&mut *tx)
        .await;
        match updated {
            Ok(Some(row)) => (
                row.try_get::<i64, _>("id").unwrap_or(id),
                "knowledge.update",
            ),
            Ok(None) => return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "创建失败"),
            Err(_) => return db_down(),
        }
    } else {
        let created = db_query(
            "INSERT INTO knowledge_articles (tenant_id, language, category, title, body, show) \
             SELECT sevenboard_tenant_or_null(), $1, $2, $3, $4, $5 \
             WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
        )
        .bind(&input.language)
        .bind(&input.category)
        .bind(&input.title)
        .bind(&input.body)
        .bind(input.show)
        .fetch_one(&mut *tx)
        .await;
        match created {
            Ok(row) => (
                row.try_get::<i64, _>("id").unwrap_or_default(),
                "knowledge.create",
            ),
            Err(_) => return db_down(),
        }
    };
    let resource_id = resource_id.to_string();
    if audit_write(
        &mut tx,
        admin_id,
        action,
        "knowledge",
        Some(&resource_id),
        json!({}),
    )
    .await
    .is_err()
    {
        return db_down();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => db_down(),
    }
}

pub(crate) async fn xboard_admin_knowledge_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match xboard_admin_access(&headers, pool, "knowledge.manage").await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let input = match validate_knowledge(&map) {
        Ok(input) => input,
        Err(message) => return bad(message),
    };
    let id = match knowledge_save_id(&map) {
        Ok(id) => id,
        Err(()) => return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "创建失败"),
    };
    knowledge_write(pool, admin_id, id, input).await
}

pub(crate) async fn xboard_admin_knowledge_drop(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match xboard_admin_access(&headers, pool, "knowledge.manage").await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let Some(id) = parse_id(&map) else {
        return bad("知识库ID不能为空");
    };
    drop_row(
        pool,
        admin_id,
        "DELETE FROM knowledge_articles WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() RETURNING id",
        "knowledge",
        "knowledge.drop",
        "知识不存在",
        id,
    )
    .await
}

pub(crate) async fn xboard_admin_knowledge_show(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match xboard_admin_access(&headers, pool, "knowledge.manage").await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let Some(id) = parse_id(&map) else {
        return bad("知识库ID不能为空");
    };
    toggle_show(
        pool,
        admin_id,
        "UPDATE knowledge_articles SET show = NOT show, updated_at = now() \
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() RETURNING id",
        "knowledge",
        "knowledge.show",
        "知识不存在",
        id,
    )
    .await
}

pub(crate) async fn xboard_admin_knowledge_sort(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match xboard_admin_access(&headers, pool, "knowledge.manage").await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_sort_body(&headers, &body) else {
        return bad("参数有误");
    };
    let Some(ids) = parse_ids(&map) else {
        return bad("参数有误");
    };
    content_sort(
        pool,
        admin_id,
        ids,
        "UPDATE knowledge_articles SET sort = $2 WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
        "knowledge",
        "knowledge.sort",
    )
    .await
}

/// Deletes exactly one tenant-scoped row (RLS enforces the tenant) and audits the removal.
async fn drop_row(
    pool: &PgPool,
    admin_id: i64,
    sql: &'static str,
    resource_type: &'static str,
    action: &'static str,
    missing_message: &'static str,
    id: i64,
) -> Response {
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    let deleted = db_query(sql).bind(id).fetch_optional(&mut *tx).await;
    let resource_id = match deleted {
        Ok(Some(row)) => row.try_get::<i64, _>("id").unwrap_or(id).to_string(),
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, missing_message),
        Err(_) => return db_down(),
    };
    if audit_write(
        &mut tx,
        admin_id,
        action,
        resource_type,
        Some(&resource_id),
        json!({}),
    )
    .await
    .is_err()
    {
        return db_down();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => db_down(),
    }
}

/// Atomically flips visibility in the database, so two concurrent toggles cannot read the same
/// value; the audit row commits with the toggle.
async fn toggle_show(
    pool: &PgPool,
    admin_id: i64,
    sql: &'static str,
    resource_type: &'static str,
    action: &'static str,
    missing_message: &'static str,
    id: i64,
) -> Response {
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    let updated = db_query(sql).bind(id).fetch_optional(&mut *tx).await;
    let resource_id = match updated {
        Ok(Some(row)) => row.try_get::<i64, _>("id").unwrap_or(id).to_string(),
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, missing_message),
        Err(_) => return db_down(),
    };
    if audit_write(
        &mut tx,
        admin_id,
        action,
        resource_type,
        Some(&resource_id),
        json!({}),
    )
    .await
    .is_err()
    {
        return db_down();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => db_down(),
    }
}

/// Reassigns `sort` for the given ids in order (1-based) in a single transaction; if any id is not
/// in the caller's tenant the whole batch aborts with no partial writes.
async fn content_sort(
    pool: &PgPool,
    admin_id: i64,
    ids: Vec<i64>,
    sql: &'static str,
    resource_type: &'static str,
    action: &'static str,
) -> Response {
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    for (index, id) in ids.iter().enumerate() {
        let sort = i32::try_from(index + 1).unwrap_or(i32::MAX);
        let updated = db_query(sql).bind(*id).bind(sort).execute(&mut *tx).await;
        match updated {
            Ok(done) if done.rows_affected() > 0 => {}
            Ok(_) => {
                let message = if resource_type == "knowledge" {
                    "保存失败"
                } else {
                    "排序保存失败"
                };
                let status = if resource_type == "knowledge" {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                };
                return passport_fail(status, message);
            }
            Err(_) => return db_down(),
        }
    }
    if audit_write(
        &mut tx,
        admin_id,
        action,
        resource_type,
        None,
        json!({ "count": ids.len() }),
    )
    .await
    .is_err()
    {
        return db_down();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => db_down(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(value: Value) -> serde_json::Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn notice_ok() -> serde_json::Map<String, Value> {
        map(json!({"title": "t", "content": "c"}))
    }

    #[test]
    fn parse_bool_accepts_upstream_forms() {
        assert_eq!(parse_bool_value("1"), Some(true));
        assert_eq!(parse_bool_value("true"), Some(true));
        assert_eq!(parse_bool_value(" TRUE "), Some(true));
        assert_eq!(parse_bool_value("0"), Some(false));
        assert_eq!(parse_bool_value(""), Some(false));
        assert_eq!(parse_bool_value("yes"), None);
    }

    #[test]
    fn parse_tags_accepts_array_and_encoded_string() {
        assert_eq!(parse_tags(&json!(["a", "b"])), Some(json!(["a", "b"])));
        assert_eq!(parse_tags(&json!("[\"x\"]")), Some(json!(["x"])));
        assert_eq!(parse_tags(&json!("not json")), None);
        assert_eq!(parse_tags(&json!({"a": 1})), None);
    }

    #[test]
    fn notice_validation_requires_title_and_content() {
        assert!(validate_notice(&notice_ok()).is_ok());
        assert!(validate_notice(&map(json!({"title": "", "content": "c"}))).is_err());
        assert!(validate_notice(&map(json!({"title": "t", "content": ""}))).is_err());
        let long_title = "x".repeat(CONTENT_TITLE_MAX + 1);
        assert!(validate_notice(&map(json!({"title": long_title, "content": "c"}))).is_err());
        let long_content = "x".repeat(CONTENT_BODY_MAX_BYTES + 1);
        assert!(validate_notice(&map(json!({"title": "t", "content": long_content}))).is_err());
    }

    #[test]
    fn notice_validation_tracks_optional_fields() {
        let input = validate_notice(&notice_ok()).unwrap();
        assert!(!input.tags_present && !input.show_present && !input.img_url_present);
        let input = validate_notice(&map(json!({
            "title": "t", "content": "c", "img_url": "", "tags": ["a"], "show": "1"
        })))
        .unwrap();
        assert!(input.img_url_present && input.img_url.is_none());
        assert!(input.tags_present && input.show_present && input.show);
        assert!(
            validate_notice(&map(json!({"title": "t", "content": "c", "tags": "nope"}))).is_err()
        );
        assert!(validate_notice(&map(json!({"title": "t", "content": "c", "show": "x"}))).is_err());
    }

    #[test]
    fn notice_validation_rejects_non_string_images_and_blank_text() {
        for image in [
            json!({"url":"https://example.invalid/a"}),
            json!([]),
            json!(1),
            json!(false),
        ] {
            assert!(
                validate_notice(&map(json!({
                    "title":"t", "content":"c", "img_url":image
                })))
                .is_err()
            );
        }
        assert!(validate_notice(&map(json!({"title":"   ","content":"c"}))).is_err());
        assert!(validate_notice(&map(json!({"title":"t","content":"\n\t"}))).is_err());
        let input = validate_notice(&map(json!({"title":" t ","content":" c "}))).unwrap();
        assert_eq!(input.title, " t ");
        assert_eq!(input.content, " c ");
    }

    #[test]
    fn notice_validation_checks_url_and_visibility_preservation() {
        for url in [
            "https://example.invalid/image.png",
            "http://example.invalid/a",
        ] {
            assert!(
                validate_notice(&map(json!({
                    "title": "t", "content": "c", "img_url": url
                })))
                .is_ok()
            );
        }
        for url in ["not a url", "/relative.png", "javascript:alert(1)"] {
            assert_eq!(
                validate_notice(&map(json!({
                    "title": "t", "content": "c", "img_url": url
                })))
                .unwrap_err(),
                "图片URL格式不正确"
            );
        }
        let omitted = validate_notice(&notice_ok()).unwrap();
        assert!(!omitted.show_present);
        for show in [json!(false), json!(0), json!("0")] {
            let hidden = validate_notice(&map(json!({
                "title": "t", "content": "c", "show": show
            })))
            .unwrap();
            assert!(hidden.show_present && !hidden.show);
        }
        assert_eq!(
            validate_notice(&map(json!({"content": "c"}))).unwrap_err(),
            "标题不能为空"
        );
        assert_eq!(
            validate_notice(&map(json!({"title": "t"}))).unwrap_err(),
            "内容不能为空"
        );
    }

    #[test]
    fn knowledge_validation_bounds_language_and_category() {
        let base = |language: &str, category: &str| {
            map(json!({
                "language": language, "category": category, "title": "t", "body": "b"
            }))
        };
        assert!(validate_knowledge(&base("en", "faq")).is_ok());
        assert!(validate_knowledge(&base("e", "faq")).is_err());
        assert!(validate_knowledge(&base(&"x".repeat(LANGUAGE_MAX + 1), "faq")).is_err());
        assert!(validate_knowledge(&base("en", "")).is_err());
        assert!(validate_knowledge(&base("en", &"c".repeat(CATEGORY_MAX + 1))).is_err());
    }

    #[test]
    fn parse_ids_rejects_bad_batches() {
        let ids = |value: Value| parse_ids(&map(json!({ "ids": value })));
        assert_eq!(ids(json!([3, 1, 2])), Some(vec![3, 1, 2]));
        assert_eq!(ids(json!(["4", 5])), Some(vec![4, 5]));
        assert_eq!(ids(json!("[7,8]")), Some(vec![7, 8]));
        assert_eq!(ids(json!([])), None);
        assert_eq!(ids(json!([1, 1])), None);
        assert_eq!(ids(json!([0])), None);
        assert_eq!(ids(json!([-2])), None);
        assert_eq!(ids(json!([1.5])), None);
        assert_eq!(ids(json!({"a": 1})), None);
        assert_eq!(parse_ids(&map(json!({}))), None);
        let too_many: Vec<i64> = (1..=(SORT_IDS_MAX as i64 + 1)).collect();
        assert_eq!(ids(json!(too_many)), None);
        let at_limit: Vec<i64> = (1..=SORT_IDS_MAX as i64).collect();
        assert_eq!(ids(json!(at_limit)).map(|v| v.len()), Some(SORT_IDS_MAX));
    }

    async fn response_json(response: Response) -> Value {
        serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap()
    }

    async fn notice_admin_headers(pool: &PgPool) -> (i64, HeaderMap) {
        let id: i64 = db_query(
            "INSERT INTO admin_users (tenant_id, email, email_normalized, password_hash, roles) \
             SELECT sevenboard_tenant_or_null(), 'notice@example.invalid', 'notice@example.invalid', \
             'test-only', $1 WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id",
        )
        .bind(json!(["content.manage", "knowledge.manage"]))
        .fetch_one(pool)
        .await
        .unwrap()
        .get("id");
        let token = Uuid::new_v4().to_string();
        db_query(
            "INSERT INTO admin_sessions (tenant_id, id, admin_user_id, token_hash, expires_at) \
             SELECT sevenboard_tenant_or_null(), $1, $2, $3, now() + interval '1 hour' \
             WHERE sevenboard_tenant_or_null() IS NOT NULL",
        )
        .bind(Uuid::new_v4())
        .bind(id)
        .bind(Sha256::digest(token.as_bytes()).to_vec())
        .execute(pool)
        .await
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        (id, headers)
    }

    #[tokio::test]
    #[ignore = "explicit disposable PostgreSQL required"]
    async fn postgres_notice_admin_crud_visibility_sort_and_tenants() {
        use super::super::commerce_tests::{domain_env, drop_env};
        let (admin, schema, pool, other, _) = domain_env().await;
        let (actor, headers) = notice_admin_headers(&pool).await;
        let (_, other_headers) = notice_admin_headers(&other).await;
        let state = AppState {
            pool: Some(pool.clone()),
            build_id: "notice-regression".into(),
            db_error: None,
            migration_applied: true,
        };
        let other_state = AppState {
            pool: Some(other.clone()),
            ..state.clone()
        };
        let payload = |value: Value| Bytes::from(serde_json::to_vec(&value).unwrap());
        let create = xboard_admin_notice_save(
            State(state.clone()),
            headers.clone(),
            payload(json!({"title":"t","content":"c"})),
        )
        .await;
        assert_eq!(create.status(), StatusCode::OK);
        let id: i64 =
            db_query("SELECT id FROM notices WHERE tenant_id = sevenboard_tenant_or_null()")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("id");
        let user = Uuid::new_v4();
        db_query("INSERT INTO users (tenant_id, id, email, email_normalized, password_hash) \
                  SELECT sevenboard_tenant_or_null(), $1, 'notice-user@example.invalid', \
                  'notice-user@example.invalid', 'test-only' WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(user).execute(&pool).await.unwrap();
        let (token, _) = issue_user_session(&pool, user).await.unwrap();
        let mut user_headers = HeaderMap::new();
        user_headers.insert(AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        let fetch_user = || {
            xboard_notice_fetch(
                State(state.clone()),
                user_headers.clone(),
                Query(serde_json::from_value(json!({"current":1})).unwrap()),
            )
        };
        assert_eq!(
            response_json(fetch_user().await).await,
            json!({"data":[],"total":0})
        );
        let show = xboard_admin_notice_show(
            State(state.clone()),
            headers.clone(),
            payload(json!({"id":id})),
        )
        .await;
        assert_eq!(show.status(), StatusCode::OK);
        let visible = response_json(fetch_user().await).await;
        assert_eq!(visible.as_object().unwrap().len(), 2);
        assert_eq!(visible["total"], 1);
        assert_eq!(visible["data"][0]["show"], true);
        let update = xboard_admin_notice_save(
            State(state.clone()),
            headers.clone(),
            payload(json!({"id":id,"title":"updated","content":"c"})),
        )
        .await;
        assert_eq!(update.status(), StatusCode::OK);
        assert_eq!(response_json(fetch_user().await).await["total"], 1);
        for invalid_id in [json!("invalid"), json!([id]), json!({"id":id})] {
            let invalid = xboard_admin_notice_save(
                State(state.clone()),
                headers.clone(),
                payload(json!({"id":invalid_id,"title":"t","content":"c"})),
            )
            .await;
            assert_eq!(invalid.status(), StatusCode::INTERNAL_SERVER_ERROR);
        }
        let count: i64 = db_query("SELECT count(*)::bigint AS n FROM notices WHERE tenant_id = sevenboard_tenant_or_null()")
            .fetch_one(&pool).await.unwrap().get("n");
        assert_eq!(count, 1);
        let second: i64 = db_query("INSERT INTO notices (tenant_id,title,content,show) \
            SELECT sevenboard_tenant_or_null(),'second','c',true WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id")
            .fetch_one(&pool).await.unwrap().get("id");
        let foreign: i64 = db_query("INSERT INTO notices (tenant_id,title,content,show) \
            SELECT sevenboard_tenant_or_null(),'foreign','c',true WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id")
            .fetch_one(&other).await.unwrap().get("id");
        let sorted = xboard_admin_notice_sort(
            State(state.clone()),
            headers.clone(),
            payload(json!({"ids":[second,id]})),
        )
        .await;
        assert_eq!(sorted.status(), StatusCode::OK);
        let ordered = response_json(fetch_user().await).await;
        assert_eq!(ordered["data"][0]["id"], second);
        assert_eq!(ordered["data"][1]["id"], id);
        let failed = xboard_admin_notice_sort(
            State(state.clone()),
            headers.clone(),
            payload(json!({"ids":[id,foreign]})),
        )
        .await;
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response_json(fetch_user().await).await, ordered);
        let denied =
            xboard_admin_notice_show(State(other_state), other_headers, payload(json!({"id":id})))
                .await;
        assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
        // 同 sort 时按 id DESC；后台时间戳截断而不是四舍五入。
        db_query(
            "UPDATE notices SET sort=0, created_at=to_timestamp(1700000000.9) \
                  WHERE tenant_id = sevenboard_tenant_or_null()",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            response_json(fetch_user().await).await["data"][0]["id"],
            second
        );
        let listed = response_json(
            xboard_admin_notice_fetch(
                State(state.clone()),
                headers.clone(),
                Query(AdminEmptyQuery {}),
            )
            .await,
        )
        .await;
        assert_eq!(listed["data"][0]["created_at"], 1700000000_i64);
        db_query(
            "INSERT INTO notices (tenant_id,title,content) \
            SELECT sevenboard_tenant_or_null(),'bulk','c' FROM generate_series(1,501) \
            WHERE sevenboard_tenant_or_null() IS NOT NULL",
        )
        .execute(&pool)
        .await
        .unwrap();
        let listed = response_json(
            xboard_admin_notice_fetch(
                State(state.clone()),
                headers.clone(),
                Query(AdminEmptyQuery {}),
            )
            .await,
        )
        .await;
        assert_eq!(listed["data"].as_array().unwrap().len(), 503);
        let hidden = xboard_admin_notice_show(
            State(state.clone()),
            headers.clone(),
            payload(json!({"id":id})),
        )
        .await;
        assert_eq!(hidden.status(), StatusCode::OK);
        assert_eq!(response_json(fetch_user().await).await["total"], 1);
        let dropped = xboard_admin_notice_drop(
            State(state.clone()),
            headers.clone(),
            payload(json!({"id":second})),
        )
        .await;
        assert_eq!(dropped.status(), StatusCode::OK);
        assert_eq!(response_json(fetch_user().await).await["total"], 0);
        let audits: i64 = db_query("SELECT count(*)::bigint AS n FROM audit_events \
            WHERE tenant_id = sevenboard_tenant_or_null() AND actor_admin_id=$1 AND resource_type='notice'")
            .bind(actor).fetch_one(&pool).await.unwrap().get("n");
        assert_eq!(audits, 6);
        drop(state);
        drop_env(admin, schema, vec![pool, other]).await;
    }

    #[test]
    fn knowledge_save_id_never_creates_for_invalid_update() {
        for id in [json!(null), json!(false), json!(0), json!("0"), json!("")] {
            assert_eq!(knowledge_save_id(&map(json!({"id":id}))), Ok(None));
        }
        assert_eq!(knowledge_save_id(&map(json!({}))), Ok(None));
        assert_eq!(knowledge_save_id(&map(json!({"id":"7"}))), Ok(Some(7)));
        for id in [json!("invalid"), json!(-1), json!([]), json!(true)] {
            assert_eq!(knowledge_save_id(&map(json!({"id":id}))), Err(()));
        }
    }

    #[test]
    fn knowledge_required_messages_and_nullable_visibility() {
        let base = json!({"language":"en","category":"faq","title":" t ","body":" b "});
        let input = validate_knowledge(&map(base.clone())).unwrap();
        assert!(!input.show_present);
        assert_eq!(input.title, " t ");
        assert_eq!(input.body, " b ");
        for (key, message) in [
            ("language", "语言不能为空"),
            ("category", "分类不能为空"),
            ("title", "标题不能为空"),
            ("body", "内容不能为空"),
        ] {
            let mut value = base.clone();
            value[key] = json!("   ");
            assert_eq!(validate_knowledge(&map(value)).unwrap_err(), message);
        }
        for show in [json!(null), json!(false), json!(0), json!("0")] {
            let mut value = base.clone();
            value["show"] = show;
            let input = validate_knowledge(&map(value)).unwrap();
            assert!(input.show_present && !input.show);
        }
        for show in [json!([]), json!({}), json!("true"), json!(2)] {
            let mut value = base.clone();
            value["show"] = show;
            assert_eq!(
                validate_knowledge(&map(value)).unwrap_err(),
                "显示状态必须为布尔值"
            );
        }
    }

    #[test]
    fn sort_supports_laravel_form_arrays() {
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        for body in ["ids[]=7&ids[]=3", "ids[1]=3&ids[0]=7", "ids=%5B7,3%5D"] {
            let parsed = parse_sort_body(&headers, &Bytes::from(body)).unwrap();
            assert_eq!(parse_ids(&parsed), Some(vec![7, 3]));
        }
        for body in [
            "ids[]=7&ids[0]=3",
            "ids[1]=7",
            "ids[0]=7&ids[0]=3",
            "ids=7&ids[]=3",
        ] {
            assert!(parse_sort_body(&headers, &Bytes::from(body)).is_none());
        }
    }

    #[tokio::test]
    #[ignore = "explicit disposable PostgreSQL required"]
    async fn postgres_knowledge_admin_crud_categories_sort_and_user_contract() {
        use super::super::commerce_tests::{domain_env, drop_env};
        let (admin, schema, pool, other, _) = domain_env().await;
        let (actor, headers) = notice_admin_headers(&pool).await;
        let (_, other_headers) = notice_admin_headers(&other).await;
        let state = AppState {
            pool: Some(pool.clone()),
            build_id: "knowledge-regression".into(),
            db_error: None,
            migration_applied: true,
        };
        let other_state = AppState {
            pool: Some(other.clone()),
            ..state.clone()
        };
        let payload = |value: Value| Bytes::from(serde_json::to_vec(&value).unwrap());
        for (category, title, language, show) in [
            ("faq", "first", "en", true),
            ("hidden", "second", "en", false),
            ("other-language", "third", "zh-CN", true),
        ] {
            let response = xboard_admin_knowledge_save(State(state.clone()), headers.clone(),
                payload(json!({"language":language,"category":category,"title":title,"body":"正文 {{siteName}}","show":show}))).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response_json(response).await["data"], true);
        }
        let listed = response_json(
            xboard_admin_knowledge_fetch(
                State(state.clone()),
                headers.clone(),
                Query(AdminKnowledgeFetchQuery { id: None }),
            )
            .await,
        )
        .await;
        assert_eq!(listed["data"].as_array().unwrap().len(), 3);
        assert_eq!(listed["data"][0].as_object().unwrap().len(), 5);
        let zero_id = response_json(
            xboard_admin_knowledge_fetch(
                State(state.clone()),
                headers.clone(),
                Query(AdminKnowledgeFetchQuery { id: Some(0) }),
            )
            .await,
        )
        .await;
        assert_eq!(zero_id, listed);
        let first = listed["data"][0]["id"].as_i64().unwrap();
        let second = listed["data"][1]["id"].as_i64().unwrap();
        let categories = response_json(
            xboard_admin_knowledge_get_category(
                State(state.clone()),
                headers.clone(),
                Query(AdminEmptyQuery {}),
            )
            .await,
        )
        .await;
        assert_eq!(
            categories["data"],
            json!(["faq", "hidden", "other-language"])
        );
        let user = Uuid::new_v4();
        db_query("INSERT INTO users (tenant_id,id,email,email_normalized,password_hash) \
            SELECT sevenboard_tenant_or_null(),$1,'knowledge@example.invalid','knowledge@example.invalid','test-only' \
            WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(user).execute(&pool).await.unwrap();
        let (token, _) = issue_user_session(&pool, user).await.unwrap();
        let mut user_headers = HeaderMap::new();
        user_headers.insert(AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        let fetch_user = |query: Value| {
            xboard_knowledge_fetch(
                State(state.clone()),
                user_headers.clone(),
                Query(serde_json::from_value(query).unwrap()),
            )
        };
        let user_categories = || {
            xboard_knowledge_categories(
                State(state.clone()),
                user_headers.clone(),
                Query(serde_json::from_value(json!({"language":"en"})).unwrap()),
            )
        };
        let initial = response_json(fetch_user(json!({"language":"en"})).await).await;
        assert_eq!(initial["data"]["faq"][0]["id"], first);
        assert_eq!(initial["data"].as_object().unwrap().len(), 1);
        assert!(
            initial["data"]["faq"][0]["body"]
                .as_str()
                .unwrap()
                .starts_with("正文 ")
        );
        assert!(
            !initial["data"]["faq"][0]["body"]
                .as_str()
                .unwrap()
                .contains("{{siteName}}")
        );
        assert_eq!(
            response_json(user_categories().await).await["data"],
            json!(["faq"])
        );
        let hidden = fetch_user(json!({"id":second})).await;
        assert_eq!(hidden.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let updated = xboard_admin_knowledge_save(
            State(state.clone()),
            headers.clone(),
            payload(json!({
            "id":first,"language":"en","category":"renamed","title":"updated","body":"新正文"})),
        )
        .await;
        assert_eq!(updated.status(), StatusCode::OK);
        let detail = response_json(fetch_user(json!({"id":first})).await).await;
        assert_eq!(
            detail["data"],
            json!({"id":first,"category":"renamed","title":"updated","body":"新正文","updated_at":detail["data"]["updated_at"]})
        );
        assert_eq!(
            response_json(user_categories().await).await["data"],
            json!(["renamed"])
        );
        for id in [json!("invalid"), json!(-1)] {
            let failed = xboard_admin_knowledge_save(
                State(state.clone()),
                headers.clone(),
                payload(json!({
                "id":id,"language":"en","category":"faq","title":"t","body":"b"})),
            )
            .await;
            assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(response_json(failed).await["message"], "创建失败");
        }
        let show = xboard_admin_knowledge_show(
            State(state.clone()),
            headers.clone(),
            payload(json!({"id":second})),
        )
        .await;
        assert_eq!(show.status(), StatusCode::OK);
        db_query("UPDATE knowledge_articles SET updated_at=to_timestamp(1700000000.9), created_at=to_timestamp(1700000000.9) \
            WHERE tenant_id = sevenboard_tenant_or_null()")
            .execute(&pool).await.unwrap();
        let sorted = xboard_admin_knowledge_sort(
            State(state.clone()),
            headers.clone(),
            payload(json!({"ids":[second,first]})),
        )
        .await;
        assert_eq!(sorted.status(), StatusCode::OK);
        let detail = response_json(
            xboard_admin_knowledge_fetch(
                State(state.clone()),
                headers.clone(),
                Query(AdminKnowledgeFetchQuery { id: Some(first) }),
            )
            .await,
        )
        .await;
        assert_eq!(detail["data"]["updated_at"], 1700000000_i64);
        assert_eq!(detail["data"]["created_at"], 1700000000_i64);
        let epoch: f64 = db_query("SELECT EXTRACT(EPOCH FROM updated_at)::double precision AS epoch FROM knowledge_articles \
            WHERE id=$1 AND tenant_id = sevenboard_tenant_or_null()")
            .bind(first).fetch_one(&pool).await.unwrap().get("epoch");
        assert!((epoch - 1700000000.9).abs() < 0.0001);
        assert_eq!(
            response_json(user_categories().await).await["data"],
            json!(["hidden", "renamed"])
        );
        let foreign: i64 = db_query("INSERT INTO knowledge_articles (tenant_id,language,category,title,body) \
            SELECT sevenboard_tenant_or_null(),'en','foreign','foreign','b' WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING id")
            .fetch_one(&other).await.unwrap().get("id");
        let failed = xboard_admin_knowledge_sort(
            State(state.clone()),
            headers.clone(),
            payload(json!({"ids":[first,foreign]})),
        )
        .await;
        assert_eq!(failed.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(failed).await["message"], "保存失败");
        let listed = response_json(
            xboard_admin_knowledge_fetch(
                State(state.clone()),
                headers.clone(),
                Query(AdminKnowledgeFetchQuery { id: None }),
            )
            .await,
        )
        .await;
        // 未排序的第三篇 sort=0；失败批次不能把 first 改成 sort=1。
        assert_eq!(listed["data"][1]["id"], second);
        assert_eq!(listed["data"][2]["id"], first);
        let denied = xboard_admin_knowledge_fetch(
            State(other_state.clone()),
            other_headers.clone(),
            Query(AdminKnowledgeFetchQuery { id: Some(first) }),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
        let denied = xboard_admin_knowledge_save(
            State(other_state.clone()),
            other_headers.clone(),
            payload(
                json!({"id":first,"language":"en","category":"foreign","title":"t","body":"b"}),
            ),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response_json(denied).await["message"], "创建失败");
        let denied = xboard_admin_knowledge_drop(
            State(other_state.clone()),
            other_headers.clone(),
            payload(json!({"id":first})),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
        let denied = xboard_admin_knowledge_show(
            State(other_state),
            other_headers,
            payload(json!({"id":first})),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
        let deleted = xboard_admin_knowledge_drop(
            State(state.clone()),
            headers.clone(),
            payload(json!({"id":second})),
        )
        .await;
        assert_eq!(deleted.status(), StatusCode::OK);
        assert_eq!(
            response_json(user_categories().await).await["data"],
            json!(["renamed"])
        );
        db_query("INSERT INTO knowledge_articles (tenant_id,language,category,title,body) \
            SELECT sevenboard_tenant_or_null(),'en','bulk-' || n,'t','b' FROM generate_series(1,501) AS n \
            WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .execute(&pool).await.unwrap();
        let listed = response_json(
            xboard_admin_knowledge_fetch(
                State(state.clone()),
                headers.clone(),
                Query(AdminKnowledgeFetchQuery { id: None }),
            )
            .await,
        )
        .await;
        assert_eq!(listed["data"].as_array().unwrap().len(), 503);
        let categories = response_json(
            xboard_admin_knowledge_get_category(
                State(state.clone()),
                headers.clone(),
                Query(AdminEmptyQuery {}),
            )
            .await,
        )
        .await;
        assert_eq!(categories["data"].as_array().unwrap().len(), 503);
        let audits: i64 = db_query("SELECT count(*)::bigint AS n FROM audit_events \
            WHERE tenant_id = sevenboard_tenant_or_null() AND actor_admin_id=$1 AND resource_type='knowledge'")
            .bind(actor).fetch_one(&pool).await.unwrap().get("n");
        assert_eq!(audits, 7);
        drop(state);
        drop_env(admin, schema, vec![pool, other]).await;
    }

    #[test]
    fn parse_id_requires_positive_integer() {
        assert_eq!(parse_id(&map(json!({"id": 5}))), Some(5));
        assert_eq!(parse_id(&map(json!({"id": "6"}))), Some(6));
        assert_eq!(parse_id(&map(json!({"id": -1}))), None);
        assert_eq!(parse_id(&map(json!({"id": "x"}))), None);
        assert_eq!(parse_id(&map(json!({}))), None);
    }

    #[test]
    fn notice_toggle_id_matches_upstream_empty_and_find() {
        let toggle = |value: Value| notice_toggle_id(&map(json!({ "id": value })));
        // `empty()` hits only the blank and zero forms -> 500.
        for blank in [
            json!(null),
            json!(""),
            json!("  "),
            json!(0),
            json!("0"),
            json!(" 0 "),
            json!(false),
        ] {
            assert_eq!(toggle(blank.clone()), NoticeToggleId::Blank, "{blank}");
        }
        // Everything else reaches `find()`, so a non-locatable id is a 400, never a 500.
        for missing in [json!("abc"), json!(-1), json!(1.5), json!("9x")] {
            assert_eq!(
                toggle(missing.clone()),
                NoticeToggleId::Missing,
                "{missing}"
            );
        }
        assert_eq!(toggle(json!(5)), NoticeToggleId::Id(5));
        assert_eq!(toggle(json!("6")), NoticeToggleId::Id(6));
        assert_eq!(toggle(json!(" 7 ")), NoticeToggleId::Id(7));
        // `TrimStrings` runs before `find()`, so a padded number is the row it names.
        assert_eq!(toggle(json!(" 9 ")), NoticeToggleId::Id(9));
    }
}
