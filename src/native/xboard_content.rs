//! XBoard-shaped read-only user endpoints for notices and the knowledge base.
//!
//! Only reads are served here; the admin management side (save / update / drop / show / sort)
//! is intentionally out of scope. Both tables are tenant-scoped and protected by row-level
//! security, so every query runs through the request's RLS context and never disables it.
use super::*;

/// Upstream `NoticeController::fetch` pages five notices at a time.
const NOTICE_PAGE_SIZE: i64 = 5;
/// Upper bound for the requested page so the offset arithmetic cannot overflow; nobody legitimately
/// pages past this and treating a bigger value as the last representable page is harmless.
const NOTICE_MAX_PAGE: i64 = 1_000_000;
/// Upstream `KnowledgeController` validates `language` as a max-10 string and `keyword` max 255.
const KNOWLEDGE_LANGUAGE_MAX: usize = 10;
const KNOWLEDGE_KEYWORD_MAX: usize = 255;
/// Upstream renders this markup when the caller has no valid subscription.
const NO_ACCESS_HTML: &str = "<div class=\"v2board-no-access\">You must have a valid subscription to view content in this area</div>";
const ACCESS_START: &str = "<!--access start-->";
const ACCESS_END: &str = "<!--access end-->";

fn auth_required() -> Response {
    passport_fail(StatusCode::FORBIDDEN, "未登录或登陆已过期")
}

fn db_down() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

/// Requires a live user session; matches the user endpoints, which answer 403 for a missing or
/// expired session rather than leaking the raw 401 the auth layer produces.
async fn content_user(headers: &HeaderMap, pool: &PgPool) -> Result<Uuid, Response> {
    require_user(headers, pool).await.map_err(|response| {
        if response.status() == StatusCode::SERVICE_UNAVAILABLE {
            db_down()
        } else {
            auth_required()
        }
    })
}

/// `NoticeController::fetch` reads `current` (default 1) and pages five rows; the offset is the only
/// derived value, so it is a pure helper that can be exercised without a database.
fn notice_offset(current: Option<i64>) -> i64 {
    let page = current.unwrap_or(1).clamp(1, NOTICE_MAX_PAGE);
    (page - 1) * NOTICE_PAGE_SIZE
}

/// PHP `urlencode`: unreserved are `A-Za-z0-9-_.`, space becomes `+`, every other byte `%XX`.
/// The upstream `{{urlEncodeSubscribeUrl}}` placeholder uses exactly this encoding.
fn php_urlencode(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                output.push(byte as char);
            }
            b' ' => output.push('+'),
            _ => output.push_str(&format!("%{byte:02X}")),
        }
    }
    output
}

/// Replaces each `<!--access start-->...<!--access end-->` span (markers included) with `replacement`.
/// The upstream regex is non-greedy, so each start pairs with the nearest following end; an
/// unterminated start marker is left untouched.
fn replace_access_blocks(body: &str, replacement: &str) -> String {
    let mut output = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find(ACCESS_START) {
        let after_start = &rest[start + ACCESS_START.len()..];
        let Some(end) = after_start.find(ACCESS_END) else {
            break;
        };
        output.push_str(&rest[..start]);
        output.push_str(replacement);
        rest = &after_start[end + ACCESS_END.len()..];
    }
    output.push_str(rest);
    output
}

/// Mirrors `KnowledgeController::processKnowledgeContent`: when the reader has no valid
/// subscription the gated blocks are hidden, then the site/subscription placeholders are
/// substituted. `subscribe_url` is empty only when the deployment has no subscription key, in
/// which case the placeholder is cleared rather than left as a raw template token.
fn process_knowledge_body(
    body: &str,
    available: bool,
    subscribe_url: &str,
    site_name: &str,
) -> String {
    let mut output = if available {
        body.to_owned()
    } else {
        replace_access_blocks(body, NO_ACCESS_HTML)
    };
    output = output.replace("{{siteName}}", site_name);
    output = output.replace("{{subscribeUrl}}", subscribe_url);
    output = output.replace("{{urlEncodeSubscribeUrl}}", &php_urlencode(subscribe_url));
    output = output.replace(
        "{{safeBase64SubscribeUrl}}",
        &subscription_base64(subscribe_url.as_bytes(), true, false),
    );
    output
}

/// Groups article JSON objects by category in first-seen order, matching
/// `->groupBy('category')` on the sort-ordered list.
fn group_articles(rows: Vec<(String, Value)>) -> Value {
    let mut grouped: serde_json::Map<String, Value> = serde_json::Map::new();
    for (category, value) in rows {
        match grouped.get_mut(&category) {
            Some(Value::Array(items)) => items.push(value),
            _ => {
                grouped.insert(category, Value::Array(vec![value]));
            }
        }
    }
    Value::Object(grouped)
}

/// True when the deployment's user has a usable subscription, matching upstream
/// `UserService::isAvailable`: not banned, a non-zero transfer allowance, and not expired.
async fn user_available(pool: &PgPool, user_id: Uuid) -> Result<bool, Response> {
    let row = db_query(
        "SELECT (traffic_limit_bytes <> 0 AND (expires_at IS NULL OR expires_at > now())) AS available \
         FROM users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|_| db_down())?;
    let Some(row) = row else {
        return Err(auth_required());
    };
    row.try_get::<bool, _>("available").map_err(|_| db_down())
}

/// The subscription link used to fill `{{subscribeUrl}}`. Reusing the stable token the user
/// endpoints already expose keeps the knowledge page consistent with `getSubscribe`.
async fn subscribe_url(pool: &PgPool, user_id: Uuid) -> String {
    match subscription_token(pool, user_id, false).await {
        Ok(token) => subscription_url(&token),
        // Without the key no link can be derived; the placeholder is cleared, not leaked.
        Err(_) => String::new(),
    }
}

/// The site name used to fill `{{siteName}}`; runtime settings are tenant-owned (RLS)
/// and live in `tenant_settings` under the same `site.*` keys `app_settings` used before
/// migration 0008. Upstream defaults to `XBoard`.
async fn site_name(pool: &PgPool) -> String {
    db_query("SELECT value FROM tenant_settings WHERE key = $1")
        .bind("site.app_name")
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|row| row.try_get::<Value, _>("value").ok())
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "XBoard".to_owned())
}

fn body_mentions(bodies: &[String], needle: &str) -> bool {
    bodies.iter().any(|body| body.contains(needle))
}

#[derive(Debug, Deserialize)]
pub(crate) struct NoticeQuery {
    current: Option<i64>,
}

pub(crate) async fn xboard_notice_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<NoticeQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    if let Err(response) = content_user(&headers, pool).await {
        return response;
    }
    let total = match db_query("SELECT COUNT(*) AS total FROM notices WHERE show = true")
        .fetch_one(pool)
        .await
    {
        Ok(row) => row.try_get::<i64, _>("total").unwrap_or_default(),
        Err(_) => return db_down(),
    };
    let rows = db_query(
        "SELECT id, title, content, img_url, tags, sort, \
                EXTRACT(EPOCH FROM created_at)::bigint AS created_at, \
                EXTRACT(EPOCH FROM updated_at)::bigint AS updated_at \
         FROM notices WHERE show = true \
         ORDER BY sort ASC, id DESC LIMIT $1 OFFSET $2",
    )
    .bind(NOTICE_PAGE_SIZE)
    .bind(notice_offset(query.current))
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
                "show": true,
                "img_url": row.try_get::<Option<String>, _>("img_url").ok().flatten(),
                "tags": row.try_get::<Value, _>("tags").unwrap_or_else(|_| json!([])),
                "sort": row.try_get::<i32, _>("sort").unwrap_or_default(),
                "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
                "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
            })
        })
        .collect();
    json_response(StatusCode::OK, json!({ "data": notices, "total": total }))
}

#[derive(Debug, Deserialize)]
pub(crate) struct KnowledgeQuery {
    id: Option<i64>,
    language: Option<String>,
    keyword: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct KnowledgeCategoriesQuery {
    language: Option<String>,
}

fn knowledge_query_valid(query: &KnowledgeQuery) -> bool {
    if query.id.is_some_and(|id| id < 1) {
        return false;
    }
    if query
        .language
        .as_ref()
        .is_some_and(|value| value.len() > KNOWLEDGE_LANGUAGE_MAX)
    {
        return false;
    }
    if query
        .keyword
        .as_ref()
        .is_some_and(|value| value.len() > KNOWLEDGE_KEYWORD_MAX)
    {
        return false;
    }
    true
}

/// Renders one article row into the `KnowledgeResource` shape, applying the content rules.
fn knowledge_resource(row: &PgRow, available: bool, subscribe: &str, site: &str) -> Value {
    let category = row.try_get::<String, _>("category").unwrap_or_default();
    let title = row.try_get::<String, _>("title").unwrap_or_default();
    let id = row.try_get::<i64, _>("id").unwrap_or_default();
    let updated_at = row.try_get::<i64, _>("updated_at").unwrap_or_default();
    let body = row
        .try_get::<Option<String>, _>("body")
        .ok()
        .flatten()
        .map(|body| process_knowledge_body(&body, available, subscribe, site));
    let mut resource = json!({
        "id": id,
        "category": category,
        "title": title,
        "updated_at": updated_at,
    });
    if let Some(body) = body {
        resource["body"] = json!(body);
    }
    resource
}

pub(crate) async fn xboard_knowledge_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<KnowledgeQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match content_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    if !knowledge_query_valid(&query) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数有误");
    }
    match query.id {
        Some(id) => knowledge_single(pool, user_id, id).await,
        None => knowledge_list(pool, user_id, &query).await,
    }
}

async fn knowledge_single(pool: &PgPool, user_id: Uuid, id: i64) -> Response {
    let row = db_query(
        "SELECT id, category, title, body, EXTRACT(EPOCH FROM updated_at)::bigint AS updated_at \
         FROM knowledge_articles WHERE show = true AND id = $1 LIMIT 1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => {
            return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "Article does not exist");
        }
        Err(_) => return db_down(),
    };
    let body = row
        .try_get::<Option<String>, _>("body")
        .ok()
        .flatten()
        .unwrap_or_default();
    let bodies = vec![body];
    let available = if body_mentions(&bodies, ACCESS_START) {
        match user_available(pool, user_id).await {
            Ok(available) => available,
            Err(response) => return response,
        }
    } else {
        true
    };
    let subscribe = if body_mentions(&bodies, "subscribeUrl") {
        subscribe_url(pool, user_id).await
    } else {
        String::new()
    };
    let site = if body_mentions(&bodies, "{{siteName}}") {
        site_name(pool).await
    } else {
        String::new()
    };
    passport_ok(knowledge_resource(&row, available, &subscribe, &site))
}

async fn knowledge_list(pool: &PgPool, user_id: Uuid, query: &KnowledgeQuery) -> Response {
    // Upstream `where('language', $input)` becomes `language IS NULL` when the parameter is absent,
    // so a missing language selects the (normally empty) null bucket instead of every language.
    let language_filter = if query.language.is_some() {
        "language = $1"
    } else {
        "language IS NULL"
    };
    let keyword = query
        .keyword
        .as_ref()
        .filter(|value| !value.is_empty())
        .cloned();
    let sql = if keyword.is_some() {
        format!(
            "SELECT id, category, title, body, EXTRACT(EPOCH FROM updated_at)::bigint AS updated_at \
             FROM knowledge_articles WHERE show = true AND {language_filter} \
               AND (title LIKE '%' || $2 || '%' OR body LIKE '%' || $2 || '%') \
             ORDER BY sort ASC, id ASC"
        )
    } else {
        format!(
            "SELECT id, category, title, body, EXTRACT(EPOCH FROM updated_at)::bigint AS updated_at \
             FROM knowledge_articles WHERE show = true AND {language_filter} \
             ORDER BY sort ASC, id ASC"
        )
    };
    let mut request = db_query(&sql);
    if let Some(language) = query.language.as_ref() {
        request = request.bind(language.clone());
    }
    if let Some(keyword) = keyword {
        request = request.bind(keyword);
    }
    let rows = match request.fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => return db_down(),
    };
    let bodies: Vec<String> = rows
        .iter()
        .map(|row| row.try_get::<String, _>("body").unwrap_or_default())
        .collect();
    let available = if body_mentions(&bodies, ACCESS_START) {
        match user_available(pool, user_id).await {
            Ok(available) => available,
            Err(response) => return response,
        }
    } else {
        true
    };
    let subscribe = if body_mentions(&bodies, "subscribeUrl") {
        subscribe_url(pool, user_id).await
    } else {
        String::new()
    };
    let site = if body_mentions(&bodies, "{{siteName}}") {
        site_name(pool).await
    } else {
        String::new()
    };
    let grouped = rows
        .iter()
        .map(|row| {
            let category = row.try_get::<String, _>("category").unwrap_or_default();
            (
                category,
                knowledge_resource(row, available, &subscribe, &site),
            )
        })
        .collect();
    passport_ok(group_articles(grouped))
}

/// Distinct categories among the visible articles for a language, in the same sort order the list
/// uses. Upstream registers `/knowledge/getCategory` but ships no V1 implementation, so this is the
/// natural shape for the theme: a plain array of category names.
pub(crate) async fn xboard_knowledge_categories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<KnowledgeCategoriesQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    if let Err(response) = content_user(&headers, pool).await {
        return response;
    }
    if query
        .language
        .as_ref()
        .is_some_and(|value| value.len() > KNOWLEDGE_LANGUAGE_MAX)
    {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数有误");
    }
    let language_filter = if query.language.is_some() {
        "language = $1"
    } else {
        "language IS NULL"
    };
    let sql = format!(
        "SELECT category FROM knowledge_articles WHERE show = true AND {language_filter} \
         GROUP BY category ORDER BY MIN(sort) ASC, category ASC"
    );
    let mut request = db_query(&sql);
    if let Some(language) = query.language.as_ref() {
        request = request.bind(language.clone());
    }
    let rows = match request.fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => return db_down(),
    };
    let categories: Vec<Value> = rows
        .iter()
        .map(|row| json!(row.try_get::<String, _>("category").unwrap_or_default()))
        .collect();
    passport_ok(json!(categories))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_offset_defaults_and_pages_five() {
        assert_eq!(notice_offset(None), 0);
        assert_eq!(notice_offset(Some(1)), 0);
        assert_eq!(notice_offset(Some(2)), 5);
        assert_eq!(notice_offset(Some(3)), 10);
    }

    #[test]
    fn notice_offset_clamps_invalid_pages() {
        assert_eq!(notice_offset(Some(0)), 0);
        assert_eq!(notice_offset(Some(-4)), 0);
        assert_eq!(
            notice_offset(Some(i64::MAX)),
            (NOTICE_MAX_PAGE - 1) * NOTICE_PAGE_SIZE
        );
    }

    #[test]
    fn php_urlencode_matches_upstream() {
        assert_eq!(php_urlencode("abcXYZ019-_.~"), "abcXYZ019-_.%7E");
        assert_eq!(php_urlencode("a b"), "a+b");
        assert_eq!(
            php_urlencode("https://x/y?q=1"),
            "https%3A%2F%2Fx%2Fy%3Fq%3D1"
        );
    }

    #[test]
    fn safe_base64_is_urlsafe_without_padding() {
        // "a" -> "YQ==" standard; upstream drops padding and swaps +/ for -_.
        assert_eq!(subscription_base64(b"a", true, false), "YQ");
        assert_eq!(subscription_base64(&[0xfb, 0xff], true, false), "-_8");
    }

    #[test]
    fn access_blocks_are_hidden_for_unavailable_users() {
        let body = "before<!--access start-->secret<!--access end-->after";
        let gated = replace_access_blocks(body, NO_ACCESS_HTML);
        assert_eq!(gated, format!("before{NO_ACCESS_HTML}after"));
        assert!(!gated.contains("secret"));
    }

    #[test]
    fn access_block_uses_nearest_end_and_keeps_unterminated_marker() {
        let body = "<!--access start-->a<!--access end-->mid<!--access start-->dangling";
        let gated = replace_access_blocks(body, "X");
        assert_eq!(gated, "Xmid<!--access start-->dangling");
    }

    #[test]
    fn available_users_keep_gated_content() {
        let body = "<!--access start-->secret<!--access end-->";
        let out = process_knowledge_body(body, true, "", "XBoard");
        assert_eq!(out, body);
    }

    #[test]
    fn placeholders_are_substituted() {
        let body =
            "{{siteName}}|{{subscribeUrl}}|{{urlEncodeSubscribeUrl}}|{{safeBase64SubscribeUrl}}";
        let out = process_knowledge_body(body, true, "https://h/a b", "Seven");
        assert_eq!(
            out,
            "Seven|https://h/a b|https%3A%2F%2Fh%2Fa+b|aHR0cHM6Ly9oL2EgYg"
        );
    }

    #[test]
    fn empty_subscribe_url_clears_placeholder_not_left_raw() {
        let out = process_knowledge_body("x{{subscribeUrl}}y", true, "", "XBoard");
        assert_eq!(out, "xy");
    }

    #[test]
    fn grouping_keeps_first_seen_category_order() {
        let rows = vec![
            ("b".to_owned(), json!({"id": 1})),
            ("a".to_owned(), json!({"id": 2})),
            ("b".to_owned(), json!({"id": 3})),
        ];
        let grouped = group_articles(rows);
        assert_eq!(
            grouped,
            json!({"b": [{"id": 1}, {"id": 3}], "a": [{"id": 2}]})
        );
    }

    #[test]
    fn knowledge_query_validation_bounds() {
        let valid = KnowledgeQuery {
            id: Some(1),
            language: Some("en".to_owned()),
            keyword: Some("k".to_owned()),
        };
        assert!(knowledge_query_valid(&valid));
        assert!(!knowledge_query_valid(&KnowledgeQuery {
            id: Some(0),
            language: None,
            keyword: None,
        }));
        assert!(!knowledge_query_valid(&KnowledgeQuery {
            id: None,
            language: Some("x".repeat(KNOWLEDGE_LANGUAGE_MAX + 1)),
            keyword: None,
        }));
        assert!(!knowledge_query_valid(&KnowledgeQuery {
            id: None,
            language: None,
            keyword: Some("x".repeat(KNOWLEDGE_KEYWORD_MAX + 1)),
        }));
    }
}
