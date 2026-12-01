//! 对照上游 V2/Admin/MailTemplateController::{list,get,save,reset,test} 与
//! ConfigController::{testSendMail,setTelegramWebhook}。
//! 有意差异：
//!   * 模板存 0018 的 mail_templates（按租户），占位符语法与上游 `{{var}}` / `{{var|默认}}` 一致；
//!     默认内容为上游 hardcodedDefault 版式，不读取 Blade 文件。save 的必需占位符检查接受两种
//!     写法，模板名先于字段校验解析（未知/缺失名 404），请求体沿用统一 64KB 上限，超限或无法
//!     解析一律 422，绝不写库。
//!   * 发信用内置 SMTP 客户端（outbound.rs），密码只以 env:/file: 引用保存；明文 SMTP 仅允许回环
//!     地址（测试夹具）。每次发送在 mail_outbox 记一行 sent/failed 作为上游 MailLog 的对应物，
//!     响应不返回 SMTP 配置（上游会回显 config('mail')，含密码）。
//!   * setTelegramWebhook 调 Telegram Bot API getMe/setWebhook/setMyCommands；API 基址可用
//!     SEVENBOARD_TELEGRAM_API_BASE 覆盖（仅 https 或回环，供本地夹具）。Bot token 只存引用。
use super::*;
use axum::body::Bytes;
use std::collections::HashMap;

pub(crate) const MAIL_TEMPLATES: [(&str, &str, &[&str]); 5] = [
    ("verify", "邮箱验证码", &["code"]),
    ("notify", "站点通知", &["content"]),
    ("remindExpire", "到期提醒", &[]),
    ("remindTraffic", "流量提醒", &[]),
    ("mailLogin", "邮件登录", &["link"]),
];
const OPTIONAL_VARS: [&str; 2] = ["name", "url"];

fn template_meta(name: &str) -> Option<(&'static str, &'static str, &'static [&'static str])> {
    MAIL_TEMPLATES.iter().find(|(n, _, _)| *n == name).copied()
}

pub(crate) async fn setting_values(
    pool: &PgPool,
    keys: &[&str],
) -> Result<HashMap<String, Value>, SqlxError> {
    let keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
    let rows = db_query("SELECT key,value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key = ANY($1)")
        .bind(&keys)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let v: Value = r.get("value");
            (!v.is_null()).then(|| (r.get::<String, _>("key"), v))
        })
        .collect())
}
fn text_of(map: &HashMap<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(|v| {
        v.as_str()
            .map(str::to_owned)
            .or_else(|| v.as_i64().map(|n| n.to_string()))
    })
}

pub(crate) async fn app_identity(pool: &PgPool) -> Result<(String, String), SqlxError> {
    let s = setting_values(pool, &["site.app_name", "site.app_url"]).await?;
    Ok((
        text_of(&s, "site.app_name").unwrap_or_else(|| "7Board".into()),
        text_of(&s, "site.app_url").unwrap_or_default(),
    ))
}

/// Loads the tenant SMTP settings. `Err` is a short static code safe to show.
pub(crate) async fn load_smtp(pool: &PgPool) -> Result<SmtpConfig, &'static str> {
    let s = setting_values(
        pool,
        &[
            "mail.host",
            "mail.port",
            "mail.username",
            "mail.password_ref",
            "mail.encryption",
            "mail.from_address",
            "site.app_name",
        ],
    )
    .await
    .map_err(|_| "database_unavailable")?;
    let host = text_of(&s, "mail.host").ok_or("smtp_not_configured")?;
    let encryption = text_of(&s, "mail.encryption").unwrap_or_default();
    let port = s
        .get("mail.port")
        .and_then(Value::as_i64)
        .unwrap_or(if encryption == "ssl" { 465 } else { 587 });
    let password = match text_of(&s, "mail.password_ref") {
        Some(reference) => {
            Some(resolve_system_secret(&reference).ok_or("smtp_secret_unavailable")?)
        }
        None => None,
    };
    Ok(SmtpConfig {
        host,
        port: u16::try_from(port).map_err(|_| "smtp_host_invalid")?,
        encryption,
        username: text_of(&s, "mail.username"),
        password,
        from: text_of(&s, "mail.from_address").ok_or("smtp_from_invalid")?,
        from_name: text_of(&s, "site.app_name").unwrap_or_else(|| "7Board".into()),
    })
}

/// Upstream `renderPlaceholders`: `{{key}}` / `{{key|default}}`; unknown keys stay verbatim.
pub(crate) fn render_placeholders(template: &str, vars: &serde_json::Map<String, Value>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = &rest[start + 2..start + end];
        let (key, default) = match inner.split_once('|') {
            Some((k, d)) => (k.trim(), Some(d.trim())),
            None => (inner.trim(), None),
        };
        let valid = !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
        let value = vars.get(key).and_then(|v| match v {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Bool(b) => Some(if *b { "1".into() } else { "0".into() }),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
        match (valid, value, default) {
            (true, Some(v), _) => out.push_str(&v),
            (true, None, Some(d)) => out.push_str(d),
            _ => out.push_str(&rest[start..start + end + 2]),
        }
        rest = &rest[start + end + 2..];
    }
    out.push_str(rest);
    out
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#039;")
}

pub(crate) fn default_subject(name: &str, app: &str) -> String {
    let suffix = match name {
        "verify" => "邮箱验证码",
        "notify" => "站点通知",
        "remindExpire" => "服务即将到期",
        "remindTraffic" => "流量使用提醒",
        "mailLogin" => "邮件登录",
        _ => return app.to_owned(),
    };
    format!("{app} - {suffix}")
}

pub(crate) fn default_content(name: &str) -> String {
    let (title, body) = match name {
        "verify" => (
            "邮箱验证码",
            "您的验证码是：{{code}}，请在 5 分钟内进行验证。如果该验证码不为您本人申请，请无视。",
        ),
        "remindExpire" => (
            "服务到期提醒",
            "您的服务即将在24小时内到期，如需继续使用请及时续费。",
        ),
        "remindTraffic" => (
            "流量使用提醒",
            "您的流量使用已达到80%，请注意流量使用情况。",
        ),
        "mailLogin" => (
            "登入到{{name}}",
            "您正在登入到{{name}}, 请在 5 分钟内点击下方链接进行登入。如果您未授权该登入请求，请无视。<a href=\"{{link}}\">{{link}}</a>",
        ),
        _ => ("网站通知", "{{content}}"),
    };
    format!(
        "<div style=\"background: #eee\">\n<table width=\"600\" border=\"0\" align=\"center\" cellpadding=\"0\" cellspacing=\"0\"><tbody><tr><td>\n<div style=\"background:#fff\"><table width=\"100%\" border=\"0\" cellspacing=\"0\" cellpadding=\"0\">\n<thead><tr><td valign=\"middle\" style=\"padding-left:30px;background-color:#415A94;color:#fff;padding:20px 40px;font-size: 21px;\">{{{{name}}}}</td></tr></thead>\n<tbody><tr style=\"padding:40px 40px 0 40px;display:table-cell\"><td style=\"font-size:24px;line-height:1.5;color:#000;margin-top:40px\">{title}</td></tr>\n<tr><td style=\"font-size:14px;color:#333;padding:24px 40px 0 40px\">尊敬的用户您好！<br /><br />{body}</td></tr></tbody></table></div>\n<div><table width=\"100%\" border=\"0\" cellspacing=\"0\" cellpadding=\"0\"><tbody><tr><td style=\"padding:20px 40px;font-size:12px;color:#999;line-height:20px;background:#f7f7f7\"><a href=\"{{{{url}}}}\" style=\"font-size:14px;color:#929292\">返回{{{{name}}}}</a></td></tr></tbody></table></div>\n</td></tr></tbody></table>\n</div>"
    )
}

/// Renders (DB override or default) and sends; records a `mail_outbox` row with the outcome.
/// Variables are HTML-escaped except `content` (admin-authored, as upstream `buildSafeVars`).
pub(crate) async fn send_template_mail(
    pool: &PgPool,
    to: &str,
    name: &str,
    subject: &str,
    vars: Value,
) -> Result<String, &'static str> {
    let row = db_query("SELECT subject,content FROM mail_templates WHERE tenant_id=sevenboard_tenant_or_null() AND name=$1")
        .bind(name)
        .fetch_optional(pool)
        .await
        .map_err(|_| "database_unavailable")?;
    let mut safe = serde_json::Map::new();
    for (k, v) in vars.as_object().into_iter().flatten() {
        let text = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => {
                if *b {
                    "1".into()
                } else {
                    "0".into()
                }
            }
            _ => continue,
        };
        safe.insert(
            k.clone(),
            json!(if k == "content" {
                text
            } else {
                html_escape(&text)
            }),
        );
    }
    let (tpl_subject, content, tag) = match &row {
        Some(r) => (
            r.get::<String, _>("subject"),
            r.get::<String, _>("content"),
            format!("db:{name}"),
        ),
        None => (
            subject.to_owned(),
            default_content(name),
            format!("default:{name}"),
        ),
    };
    let rendered_subject = Some(render_placeholders(&tpl_subject, &safe))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| subject.to_owned());
    let html = render_placeholders(&content, &safe);
    let outcome = match load_smtp(pool).await {
        Ok(cfg) => smtp_send(&cfg, to, &rendered_subject, &html).await,
        Err(code) => Err(code),
    };
    let (status, error) = match outcome {
        Ok(()) => ("sent", None),
        Err(code) => ("failed", Some(code)),
    };
    db_query("INSERT INTO mail_outbox (id, recipient, subject, template, variables, status, attempts, last_error, sent_at) VALUES ($1,$2,$3,$4,'{}'::jsonb,$5,1,$6,CASE WHEN $5='sent' THEN now() END)")
        .bind(Uuid::new_v4())
        .bind(to)
        .bind(&rendered_subject)
        .bind(&tag)
        .bind(status)
        .bind(error)
        .execute(pool)
        .await
        .map_err(|_| "database_unavailable")?;
    match error {
        None => Ok(tag),
        Some(code) => Err(code),
    }
}

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}
async fn settings_admin(state: &AppState, headers: &HeaderMap) -> Result<(PgPool, i64), Response> {
    let pool = state.pool.clone().ok_or_else(unavailable)?;
    let admin = xboard_admin_access(headers, &pool, "settings.manage").await?;
    Ok((pool, admin))
}
async fn admin_email(pool: &PgPool, admin: i64) -> Option<String> {
    db_query("SELECT email FROM admin_users WHERE id=$1")
        .bind(admin)
        .fetch_optional(pool)
        .await
        .ok()?
        .map(|r| r.get("email"))
}
async fn audit(
    pool: &PgPool,
    admin: i64,
    action: &str,
    resource: &str,
    details: Value,
) -> Result<(), SqlxError> {
    db_query(
        "INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) \
         SELECT sevenboard_tenant_or_null(), $1, $2, 'settings', $3, 'success', $4 WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(admin)
    .bind(action)
    .bind(resource)
    .bind(details)
    .execute(pool)
    .await
    .map(|_| ())
}
fn mail_error_text(code: &str) -> String {
    let reason = match code {
        "smtp_not_configured" => "未配置 SMTP 服务器",
        "smtp_secret_unavailable" => "SMTP 密码引用无法解析",
        "smtp_plaintext_refused" => "未加密的 SMTP 只允许本机地址",
        "smtp_auth_failed" => "SMTP 认证失败",
        "smtp_recipient_invalid" | "smtp_recipient_rejected" => "收件人地址无效或被拒绝",
        "smtp_from_invalid" | "smtp_from_rejected" => "发件地址无效或被拒绝",
        c if c.starts_with("connect") || c.starts_with("tls") => "无法连接 SMTP 服务器",
        _ => "SMTP 服务器拒绝了邮件",
    };
    format!("发送失败: {reason}（{code}）")
}

/// `POST config/testSendMail`: sends the `notify` template to the current admin.
/// Upstream returns `{data: MailLog}`; we return the same keys minus the SMTP `config` (secrets).
pub(crate) async fn xboard_admin_config_test_send_mail(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let (pool, admin) = match settings_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(email) = admin_email(&pool, admin).await else {
        return unavailable();
    };
    let (app, url) = match app_identity(&pool).await {
        Ok(v) => v,
        Err(_) => return unavailable(),
    };
    let subject = "This is 7Board test email";
    let result = send_template_mail(
        &pool,
        &email,
        "notify",
        subject,
        json!({"name": app, "content": subject, "url": url}),
    )
    .await;
    let _ = audit(
        &pool,
        admin,
        "config.test_send_mail",
        "mail",
        json!({"ok": result.is_ok()}),
    )
    .await;
    let (template, error) = match result {
        Ok(tag) => (tag, None),
        Err(code) => (String::from("notify"), Some(mail_error_text(code))),
    };
    json_response(
        StatusCode::OK,
        json!({"data": {"email": email, "subject": subject, "template_name": template, "error": error}}),
    )
}

#[derive(Deserialize, Default)]
pub(crate) struct MailTemplateQuery {
    name: Option<String>,
}
#[cfg(test)]
impl MailTemplateQuery {
    pub(crate) fn for_name(name: &str) -> Self {
        Self {
            name: Some(name.to_owned()),
        }
    }
}

pub(crate) async fn xboard_admin_mail_template_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let (pool, _) = match settings_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    // Upstream reports `$db?->updated_at?->timestamp`, i.e. unix seconds truncated by Carbon's
    // `(int)` cast, so `floor(...)` (not the rounding `::bigint` cast) keeps timestamp parity.
    let rows = match db_query("SELECT name,subject,floor(EXTRACT(EPOCH FROM updated_at))::bigint AS updated FROM mail_templates WHERE tenant_id=sevenboard_tenant_or_null()").fetch_all(&pool).await {
        Ok(rows) => rows,
        Err(_) => return unavailable(),
    };
    let list: Vec<Value> = MAIL_TEMPLATES
        .iter()
        .map(|(name, label, _)| {
            let db = rows.iter().find(|r| r.get::<String, _>("name") == *name);
            json!({"name": name, "label": label, "customized": db.is_some(),
                "subject": db.map(|r| r.get::<String, _>("subject")), "updated_at": db.map(|r| r.get::<i64, _>("updated"))})
        })
        .collect();
    passport_ok(json!(list))
}

pub(crate) async fn xboard_admin_mail_template_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MailTemplateQuery>,
) -> Response {
    let (pool, _) = match settings_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    // Laravel's global TrimStrings middleware trims query input, so `?name=%20verify%20` resolves.
    let Some((name, label, required)) = q.name.as_deref().map(str::trim).and_then(template_meta)
    else {
        return passport_fail(StatusCode::NOT_FOUND, "模板不存在");
    };
    let row = match db_query("SELECT subject,content FROM mail_templates WHERE tenant_id=sevenboard_tenant_or_null() AND name=$1").bind(name).fetch_optional(&pool).await {
        Ok(row) => row,
        Err(_) => return unavailable(),
    };
    let app = app_identity(&pool)
        .await
        .map(|v| v.0)
        .unwrap_or_else(|_| "7Board".into());
    passport_ok(json!({
        "name": name, "label": label, "required_vars": required, "optional_vars": OPTIONAL_VARS,
        "customized": row.is_some(),
        "subject": row.as_ref().map(|r| r.get::<String, _>("subject")).unwrap_or_else(|| default_subject(name, &app)),
        "content": row.as_ref().map(|r| r.get::<String, _>("content")).unwrap_or_else(|| default_content(name)),
    }))
}

/// True when `content` uses the placeholder `var`, either bare (`{{var}}`) or with a fallback
/// (`{{var|默认}}`); the renderer expands both, so both satisfy the required-variable set.
fn has_placeholder(content: &str, var: &str) -> bool {
    let mut rest = content;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return false;
        };
        let inner = &after[..end];
        let key = inner.split_once('|').map_or(inner, |(key, _)| key).trim();
        if key == var {
            return true;
        }
        rest = &after[end + 2..];
    }
    false
}

pub(crate) async fn xboard_admin_mail_template_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match settings_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    // The shared request envelope refuses bodies above 64 KiB and malformed payloads; that is
    // invalid input (422), never "template not found".
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求体无效或超过64KB");
    };
    let field = |k: &str| {
        map.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    // Laravel's global TrimStrings middleware trims request input, so `" verify "` saves `verify`.
    // The template name is resolved before field validation, matching `get`/`reset`: an unknown or
    // missing name answers 404 and never 422.
    let Some((name, _, required)) = template_meta(field("name").trim()) else {
        return passport_fail(StatusCode::NOT_FOUND, "模板不存在");
    };
    let (subject, content) = (
        field("subject").trim().to_owned(),
        field("content").trim().to_owned(),
    );
    if subject.is_empty()
        || subject.chars().count() > 255
        || content.is_empty()
        || content.len() > 65536
    {
        return passport_fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "主题必填且不超过255字符，内容必填且不超过64KB",
        );
    }
    let missing: Vec<String> = required
        .iter()
        .filter(|v| !has_placeholder(&content, v))
        .map(|v| format!("缺少必要占位符: {{{{{v}}}}}"))
        .collect();
    if !missing.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, &missing.join("; "));
    }
    let result = async {
        let mut tx = pool.begin().await?;
        db_query("INSERT INTO mail_templates(tenant_id,name,subject,content) VALUES(sevenboard_tenant_or_null(),$1,$2,$3) ON CONFLICT(tenant_id,name) DO UPDATE SET subject=EXCLUDED.subject,content=EXCLUDED.content")
            .bind(name).bind(&subject).bind(&content).execute(&mut *tx).await?;
        db_query("INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) SELECT sevenboard_tenant_or_null(),$1,'mail_template.save','mail_template',$2,'success','{}'::jsonb WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(admin).bind(name).execute(&mut *tx).await?;
        tx.commit().await
    }.await;
    match result {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => unavailable(),
    }
}

pub(crate) async fn xboard_admin_mail_template_reset(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match settings_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    // Laravel's global TrimStrings middleware trims request input, so `" verify "` resets `verify`.
    let Some((name, _, _)) = map
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .and_then(template_meta)
    else {
        return passport_fail(StatusCode::NOT_FOUND, "模板不存在");
    };
    let result = async {
        let mut tx = pool.begin().await?;
        db_query("DELETE FROM mail_templates WHERE tenant_id=sevenboard_tenant_or_null() AND name=$1").bind(name).execute(&mut *tx).await?;
        db_query("INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) SELECT sevenboard_tenant_or_null(),$1,'mail_template.reset','mail_template',$2,'success','{}'::jsonb WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(admin).bind(name).execute(&mut *tx).await?;
        tx.commit().await
    }.await;
    match result {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => unavailable(),
    }
}

pub(crate) async fn xboard_admin_mail_template_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match settings_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    // Laravel's global TrimStrings middleware trims request input, so `" verify "` resolves and
    // `" probe@example.invalid "` is delivered to the trimmed address. As in get/reset/save the
    // template name is resolved first, so an unknown or absent name answers 404.
    let Some((name, _, _)) = map
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .and_then(template_meta)
    else {
        return passport_fail(StatusCode::NOT_FOUND, "模板不存在");
    };
    let email = match map
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(e) => e.to_owned(),
        None => match admin_email(&pool, admin).await {
            Some(e) => e,
            None => return unavailable(),
        },
    };
    // A configuration that cannot deliver is a request precondition (422) and is decided before
    // `send_template_mail`, so a refused send never inserts a `mail_outbox` row that would read as
    // a delivery attempt (upstream throws before its MailLog row exists).
    match load_smtp(&pool).await {
        Ok(cfg) => {
            if !matches!(cfg.encryption.as_str(), "ssl" | "tls") && !is_loopback_host(&cfg.host) {
                return passport_fail(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &mail_error_text("smtp_plaintext_refused"),
                );
            }
        }
        Err(code) => {
            return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, &mail_error_text(code));
        }
    }
    let (app, url) = match app_identity(&pool).await {
        Ok(v) => v,
        Err(_) => return unavailable(),
    };
    let base = if url.is_empty() {
        "https://example.com".to_owned()
    } else {
        url.clone()
    };
    let vars = match name {
        "verify" => json!({"name": app, "code": "123456", "url": base}),
        "notify" => json!({"name": app, "content": "这是一封测试通知邮件。", "url": base}),
        "mailLogin" => {
            json!({"name": app, "link": format!("{base}/login?token=test-token"), "url": base})
        }
        _ => json!({"name": app, "url": base}),
    };
    let label = match name {
        "verify" => "验证码测试",
        "notify" => "通知测试",
        "remindExpire" => "到期提醒测试",
        "remindTraffic" => "流量提醒测试",
        _ => "登录链接测试",
    };
    let result = send_template_mail(&pool, &email, name, &format!("{app} - {label}"), vars).await;
    let _ = audit(
        &pool,
        admin,
        "mail_template.test",
        name,
        json!({"ok": result.is_ok()}),
    )
    .await;
    match result {
        Ok(_) => passport_ok(json!(true)),
        // Only transport failures reach this branch; unusable configurations were refused above.
        Err(code) => passport_fail(StatusCode::INTERNAL_SERVER_ERROR, &mail_error_text(code)),
    }
}

fn telegram_api_base() -> Option<String> {
    let base = env::var("SEVENBOARD_TELEGRAM_API_BASE")
        .unwrap_or_else(|_| "https://api.telegram.org".into());
    let url = url::Url::parse(&base).ok()?;
    let host = url.host_str()?;
    (url.scheme() == "https" || (url.scheme() == "http" && is_loopback_host(host)))
        .then(|| base.trim_end_matches('/').to_owned())
}

async fn telegram_call(
    base: &str,
    token: &str,
    method: &str,
    query: &[(&str, &str)],
) -> Result<Value, &'static str> {
    let mut url = url::Url::parse(&format!("{base}/bot{token}/{method}"))
        .map_err(|_| "telegram_token_invalid")?;
    for (k, v) in query {
        url.query_pairs_mut().append_pair(k, v);
    }
    let (status, body) = http_get(url.as_str()).await?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| "telegram_reply_invalid")?;
    if status != 200 || value["ok"] != json!(true) {
        return Err("telegram_rejected");
    }
    Ok(value)
}

/// `POST config/setTelegramWebhook` (upstream ConfigController): webhook base is
/// `telegram_webhook_url` or `app_url`; `access_token` = md5(bot token) as upstream's guest webhook
/// expects. The returned URL contains only the md5 digest, never the token.
pub(crate) async fn xboard_admin_config_set_telegram_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match settings_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let s = match setting_values(
        &pool,
        &[
            "telegram.webhook_url",
            "site.app_url",
            "telegram.bot_token_ref",
        ],
    )
    .await
    {
        Ok(s) => s,
        Err(_) => return unavailable(),
    };
    let Some(base_url) = text_of(&s, "telegram.webhook_url")
        .or_else(|| text_of(&s, "site.app_url"))
        .map(|u| u.trim_end_matches('/').to_owned())
        .filter(|u| !u.is_empty())
    else {
        return passport_fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Telegram Webhook地址未配置",
        );
    };
    let reference = text_of(&s, "telegram.bot_token_ref").or_else(|| {
        map.get("telegram_bot_token")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let Some(token) = reference.as_deref().and_then(resolve_system_secret) else {
        return passport_fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Telegram Bot Token 引用未配置或无法解析",
        );
    };
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
        || token.len() > 128
    {
        return passport_fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Telegram Bot Token 格式无效",
        );
    }
    let Some(api) = telegram_api_base() else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "Telegram API 地址无效");
    };
    let hook_base = if base_url.contains("/api/v1/guest/telegram/webhook") {
        base_url.clone()
    } else {
        format!("{base_url}/api/v1/guest/telegram/webhook")
    };
    let digest = {
        use md5::{Digest as _, Md5};
        hex_encode(&Md5::digest(token.as_bytes()))
    };
    let hook = format!("{hook_base}?access_token={digest}");
    let result = async {
        telegram_call(&api, &token, "getMe", &[]).await?;
        telegram_call(&api, &token, "setWebhook", &[("url", &hook)]).await?;
        let commands = json!([{"command": "start", "description": "开始使用"}, {"command": "bind", "description": "绑定账号"}, {"command": "traffic", "description": "查询流量"}, {"command": "getlatesturl", "description": "获取最新站点地址"}, {"command": "unbind", "description": "解除绑定"}]).to_string();
        // Upstream logs and ignores command registration failures.
        let _ = telegram_call(&api, &token, "setMyCommands", &[("commands", &commands), ("scope", r#"{"type":"default"}"#)]).await;
        Ok::<(), &'static str>(())
    }.await;
    let _ = audit(
        &pool,
        admin,
        "config.set_telegram_webhook",
        "telegram",
        json!({"ok": result.is_ok()}),
    )
    .await;
    match result {
        Ok(()) => {
            passport_ok(json!({"success": true, "webhook_url": hook, "webhook_base_url": base_url}))
        }
        Err(code) => passport_fail(
            StatusCode::BAD_GATEWAY,
            &format!("Telegram 接口调用失败（{code}）"),
        ),
    }
}
