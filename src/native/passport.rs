//! XBoard-compatible passport endpoints (`/api/v1/passport/*`, `/api/v2/passport/*`).
//!
//! Responses use the upstream envelope `{status, message, data, error}`; request bodies may be
//! JSON or form-encoded like the upstream web client.  Verification codes and login tokens are
//! single-use and stored only as keyed digests.
use super::*;
use axum::body::Bytes;

const CODE_TTL_SECONDS: i64 = 300;
const CODE_RESEND_SECONDS: i64 = 60;
const CODE_MAX_ATTEMPTS: i32 = 5;
const MAIL_LINK_TTL_SECONDS: i64 = 300;
const QUICK_LOGIN_TTL_SECONDS: i64 = 60;

fn envelope(http: StatusCode, status: &'static str, message: &str, data: Value) -> Response {
    json_response(
        http,
        json!({"status": status, "message": message, "data": data, "error": null}),
    )
}

pub(crate) fn passport_ok(data: Value) -> Response {
    envelope(StatusCode::OK, "success", "操作成功", data)
}

pub(crate) fn passport_fail(http: StatusCode, message: &str) -> Response {
    envelope(http, "fail", message, Value::Null)
}

fn db_down() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

/// Accepts JSON or `application/x-www-form-urlencoded`, which is what the upstream theme sends.
pub(crate) fn parse_body(
    headers: &HeaderMap,
    body: &Bytes,
) -> Option<serde_json::Map<String, Value>> {
    if body.len() > 64 * 1024 {
        return None;
    }
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.starts_with("application/json") {
        return match serde_json::from_slice::<Value>(body).ok()? {
            Value::Object(map) => Some(map),
            _ => None,
        };
    }
    if content_type.starts_with("application/x-www-form-urlencoded") {
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body)
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        return Some(
            pairs
                .into_iter()
                .map(|(key, value)| (key, Value::String(value)))
                .collect(),
        );
    }
    None
}

pub(crate) fn field(map: &serde_json::Map<String, Value>, key: &str) -> String {
    match map.get(key) {
        Some(Value::String(value)) => value.trim().to_owned(),
        Some(Value::Number(value)) => value.to_string(),
        _ => String::new(),
    }
}

fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && email.len() <= 320
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !email.chars().any(|c| c.is_whitespace() || c.is_control())
        && email.matches('@').count() == 1
}

fn secret_key() -> Result<Vec<u8>, &'static str> {
    super::subscription::subscription_key().map_err(|_| "passport_key_unconfigured")
}

/// Keyed digest so a leaked table cannot be used to guess six-digit codes offline.
fn keyed_digest(purpose: &str, email: &str, value: &str) -> Result<Vec<u8>, &'static str> {
    use hmac::{Hmac, Mac};
    let key = secret_key()?;
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(&key).map_err(|_| "passport_key_unconfigured")?;
    mac.update(purpose.as_bytes());
    mac.update(&[0]);
    mac.update(email.as_bytes());
    mac.update(&[0]);
    mac.update(value.as_bytes());
    Ok(mac.finalize().into_bytes().to_vec())
}

pub(crate) async fn setting_flag(pool: &PgPool, key: &str) -> Result<bool, Response> {
    let row = db_query("SELECT value FROM tenant_settings WHERE key = $1")
        .bind(format!("passport.{key}"))
        .fetch_optional(pool)
        .await
        .map_err(|_| db_down())?;
    let value = row
        .map(|row| row.try_get::<Value, _>("value"))
        .transpose()
        .map_err(|_| db_down())?;
    Ok(value.is_some_and(|value| match value {
        Value::Bool(flag) => flag,
        Value::Number(number) => number.as_i64().unwrap_or(0) != 0,
        Value::String(text) => text == "1" || text.eq_ignore_ascii_case("true"),
        _ => false,
    }))
}

/// Atomically consumes the live code if the digest matches.  A wrong guess burns an attempt,
/// and the code dies after `CODE_MAX_ATTEMPTS` wrong guesses.
pub(crate) async fn consume_email_code(
    pool: &PgPool,
    email: &str,
    code: &str,
) -> Result<bool, &'static str> {
    let digest = keyed_digest("email-code", email, code)?;
    let consumed = db_query(
        "UPDATE email_verification_codes SET consumed_at = now() \
         WHERE email_normalized = $1 AND consumed_at IS NULL AND expires_at > now() \
           AND attempts < $3 AND code_digest = $2",
    )
    .bind(email)
    .bind(digest)
    .bind(CODE_MAX_ATTEMPTS)
    .execute(pool)
    .await
    .map_err(|_| "database_unavailable")?
    .rows_affected();
    if consumed == 1 {
        return Ok(true);
    }
    db_query(
        "UPDATE email_verification_codes SET attempts = attempts + 1 \
         WHERE email_normalized = $1 AND consumed_at IS NULL AND expires_at > now() \
           AND attempts < $2",
    )
    .bind(email)
    .bind(CODE_MAX_ATTEMPTS)
    .execute(pool)
    .await
    .map_err(|_| "database_unavailable")?;
    Ok(false)
}

async fn queue_mail(
    pool: &PgPool,
    recipient: &str,
    subject: &str,
    template: &str,
    variables: Value,
) -> Result<(), &'static str> {
    db_query(
        "INSERT INTO mail_outbox (id, recipient, subject, template, variables) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(recipient)
    .bind(subject)
    .bind(template)
    .bind(variables)
    .execute(pool)
    .await
    .map_err(|_| "database_unavailable")?;
    Ok(())
}

fn auth_data(token: &str, user_token: &str, is_admin: bool) -> Value {
    json!({"token": user_token, "auth_data": format!("Bearer {token}"), "is_admin": is_admin})
}

async fn login_payload(pool: &PgPool, user_id: Uuid) -> Result<Value, Response> {
    let (session, _) = issue_user_session(pool, user_id)
        .await
        .map_err(|_| db_down())?;
    let subscription = subscription_token(pool, user_id, false)
        .await
        .map_err(|_| db_down())?;
    let is_admin = db_query("SELECT is_admin FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|row| row.try_get::<bool, _>("is_admin").ok())
        .unwrap_or(false);
    Ok(auth_data(&session, &subscription, is_admin))
}

pub(crate) async fn passport_register(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let email = field(&map, "email").to_lowercase();
    let password = field(&map, "password");
    if email.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "邮箱不能为空");
    }
    if !valid_email(&email) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "邮箱格式不正确");
    }
    if password.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "密码不能为空");
    }
    if password.len() < 8 || password.len() > 128 {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "密码必须大于 8 个字符");
    }
    // 邮箱验证码校验也会写库，不能等到创建用户时才检查密钥。
    if secret_key().is_err() {
        return db_down();
    }
    let stop_register = match setting_flag(pool, "stop_register").await {
        Ok(flag) => flag,
        Err(response) => return response,
    };
    if stop_register {
        return passport_fail(StatusCode::BAD_REQUEST, "本站已关闭注册");
    }
    let invite_code = field(&map, "invite_code");
    let inviter = if invite_code.is_empty() {
        None
    } else {
        match super::xboard_invite::resolve_invite_code(pool, &invite_code).await {
            Ok(found) => found,
            Err(_) => return db_down(),
        }
    };
    if inviter.is_none() {
        match super::xboard_invite::invite_force_enabled(pool).await {
            Ok(false) => {}
            Ok(true) if invite_code.is_empty() => {
                return passport_fail(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "You must use the invitation code to register",
                );
            }
            Ok(true) => return passport_fail(StatusCode::BAD_REQUEST, "邀请码无效"),
            Err(_) => return db_down(),
        }
    }
    let email_verify = match setting_flag(pool, "email_verify").await {
        Ok(flag) => flag,
        Err(response) => return response,
    };
    if email_verify {
        let code = field(&map, "email_code");
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "邮箱验证码不能为空");
        }
        match consume_email_code(pool, &email, &code).await {
            Ok(true) => {}
            Ok(false) => return passport_fail(StatusCode::BAD_REQUEST, "邮箱验证码有误"),
            Err(_) => return db_down(),
        }
    }
    match db_query("SELECT 1 FROM users WHERE email_normalized = $1 LIMIT 1")
        .bind(&email)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(_)) => return passport_fail(StatusCode::BAD_REQUEST, "邮箱已在系统中存在"),
        Ok(None) => {}
        Err(_) => return db_down(),
    }
    let password_hash = match hash(&password, DEFAULT_COST) {
        Ok(value) => value,
        Err(_) => return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "注册失败"),
    };
    let user_id = Uuid::new_v4();
    let Ok(mut tx) = pool.begin().await else {
        return db_down();
    };
    // 注册与邀请码消耗同事务；锁码后重新判定，避免两次注册共享一次性码。
    // 有意差异：非强制时提供无效/他租户码也拒绝，避免静默丢弃邀请关系。
    let locked_inviter = if invite_code.is_empty() {
        None
    } else {
        match db_query("SELECT user_id FROM invite_codes WHERE code=$1 AND status=0 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE").bind(&invite_code).fetch_optional(&mut *tx).await {Ok(row)=>row.and_then(|r|r.try_get::<Uuid,_>("user_id").ok()),Err(_)=>return db_down()}
    };
    let force=match db_query("SELECT value FROM tenant_settings WHERE key='invite.force' AND tenant_id=sevenboard_tenant_or_null()").fetch_optional(&mut *tx).await {Ok(row)=>row.and_then(|r|r.try_get::<Value,_>("value").ok()).is_some_and(|v|v.as_i64().unwrap_or(0)!=0 || v.as_bool().unwrap_or(false)),Err(_)=>return db_down()};
    if force && invite_code.is_empty() {
        return passport_fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "You must use the invitation code to register",
        );
    }
    if !invite_code.is_empty() && locked_inviter.is_none() {
        return passport_fail(StatusCode::BAD_REQUEST, "邀请码无效");
    }
    let created = db_query(
        "INSERT INTO users (id, email, email_normalized, password_hash, metadata, invite_user_id) \
         VALUES ($1, $2, $2, $3, $4, $5)",
    )
    .bind(user_id)
    .bind(&email)
    .bind(password_hash)
    .bind(json!({"registered_via": "passport"}))
    .bind(locked_inviter)
    .execute(&mut *tx)
    .await;
    if created.is_err() {
        return passport_fail(StatusCode::BAD_REQUEST, "邮箱已在系统中存在");
    }
    if locked_inviter.is_some() {
        let never = match super::xboard_invite::invite_never_expire_in_tx(&mut tx).await {
            Ok(v) => v,
            Err(_) => return db_down(),
        };
        if db_query("UPDATE invite_codes SET pv=pv+1,status=CASE WHEN $2 THEN status ELSE 1 END WHERE code=$1 AND status=0 AND tenant_id=sevenboard_tenant_or_null()").bind(&invite_code).bind(never).execute(&mut *tx).await.is_err() {return db_down();}
    }
    if db_query(
        "INSERT INTO node_user_credentials (user_id, credential_uuid) VALUES ($1, $1) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return db_down();
    }
    if tx.commit().await.is_err() {
        return db_down();
    }
    match login_payload(pool, user_id).await {
        Ok(data) => passport_ok(data),
        Err(response) => response,
    }
}

pub(crate) async fn passport_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let email = field(&map, "email").to_lowercase();
    let password = field(&map, "password");
    if email.is_empty() || !valid_email(&email) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "邮箱格式不正确");
    }
    if password.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "密码不能为空");
    }
    let limit_key = format!("login:{email}");
    if attempts_locked(pool, &limit_key).await {
        return passport_fail(
            StatusCode::TOO_MANY_REQUESTS,
            "密码错误次数过多，请 15 分钟后再试",
        );
    }
    let row = match db_query(
        "SELECT id, password_hash, status FROM users WHERE email_normalized = $1 LIMIT 1",
    )
    .bind(&email)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(_) => return db_down(),
    };
    let Some(row) = row else {
        return passport_fail(StatusCode::BAD_REQUEST, "邮箱或密码错误");
    };
    let stored = row
        .try_get::<String, _>("password_hash")
        .unwrap_or_default();
    let status = row.try_get::<i16, _>("status").unwrap_or_default();
    let Ok(user_id) = row.try_get::<Uuid, _>("id") else {
        return passport_fail(StatusCode::BAD_REQUEST, "邮箱或密码错误");
    };
    if !verify_password(&password, &stored) {
        return passport_fail(StatusCode::BAD_REQUEST, "邮箱或密码错误");
    }
    if status <= 0 {
        return passport_fail(StatusCode::BAD_REQUEST, "该账户已被停止使用");
    }
    attempts_clear(pool, &limit_key).await;
    match login_payload(pool, user_id).await {
        Ok(data) => passport_ok(data),
        Err(response) => response,
    }
}

pub(crate) async fn passport_send_email_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let email = field(&map, "email").to_lowercase();
    if email.is_empty() || !valid_email(&email) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "邮箱格式不正确");
    }
    let mut raw = [0_u8; 4];
    if random_fill(&mut raw).is_err() {
        return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "操作失败");
    }
    let code = format!("{:06}", 100_000 + u32::from_be_bytes(raw) % 900_000);
    let Ok(digest) = keyed_digest("email-code", &email, &code) else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    let claim_key = format!(
        "passport.email_code_last.{}",
        hex_encode(&Sha256::digest(email.as_bytes()))
    );
    let claimed = db_query(
        "INSERT INTO tenant_settings(key, value) VALUES ($1, '1'::jsonb) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET revision = tenant_settings.revision + 1, updated_at = now() \
         WHERE tenant_settings.updated_at <= now() - ($2::bigint * interval '1 second') RETURNING key",
    )
    .bind(claim_key)
    .bind(CODE_RESEND_SECONDS)
    .fetch_optional(&mut *tx)
    .await;
    match claimed {
        Ok(Some(_)) => {}
        Ok(None) => {
            return passport_fail(StatusCode::BAD_REQUEST, "验证码已发送，请过一会儿再请求");
        }
        Err(_) => return db_down(),
    }
    // Preserve resend windows created before durable claims were introduced.
    let recently_sent = db_query(
        "SELECT 1 FROM email_verification_codes \
         WHERE email_normalized = $1 AND created_at > now() - ($2::bigint * interval '1 second') LIMIT 1",
    )
    .bind(&email)
    .bind(CODE_RESEND_SECONDS)
    .fetch_optional(&mut *tx)
    .await;
    match recently_sent {
        Ok(Some(_)) => {
            return passport_fail(StatusCode::BAD_REQUEST, "验证码已发送，请过一会儿再请求");
        }
        Ok(None) => {}
        Err(_) => return db_down(),
    }
    let stored = async {
        db_query(
            "UPDATE email_verification_codes SET consumed_at = now() \
             WHERE email_normalized = $1 AND consumed_at IS NULL",
        )
        .bind(&email)
        .execute(&mut *tx)
        .await?;
        db_query(
            "INSERT INTO email_verification_codes (id, email_normalized, code_digest, expires_at) \
             VALUES ($1, $2, $3, now() + make_interval(secs => $4))",
        )
        .bind(Uuid::new_v4())
        .bind(&email)
        .bind(digest)
        .bind(CODE_TTL_SECONDS as f64)
        .execute(&mut *tx)
        .await?;
        db_query(
            "INSERT INTO mail_outbox (id, recipient, subject, template, variables) VALUES ($1, $2, $3, 'verify', $4)",
        )
        .bind(Uuid::new_v4())
        .bind(&email)
        .bind("邮箱验证码")
        .bind(json!({"code": code}))
        .execute(&mut *tx)
        .await?;
        Ok::<(), SqlxError>(())
    }
    .await;
    match stored {
        Ok(()) => match tx.commit().await {
            Ok(()) => passport_ok(json!(true)),
            Err(_) => db_down(),
        },
        Err(_) => db_down(),
    }
}

pub(crate) async fn passport_forget(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let email = field(&map, "email").to_lowercase();
    let code = field(&map, "email_code");
    let password = field(&map, "password");
    if email.is_empty() || !valid_email(&email) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "邮箱格式不正确");
    }
    if code.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "邮箱验证码不能为空");
    }
    if password.len() < 8 || password.len() > 128 {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "密码必须大于 8 个字符");
    }
    let limit_key = format!("forget:{email}");
    if attempts_locked(pool, &limit_key).await {
        return passport_fail(StatusCode::TOO_MANY_REQUESTS, "重置失败，请稍后再试");
    }
    match consume_email_code(pool, &email, &code).await {
        Ok(true) => {}
        Ok(false) => {
            return passport_fail(StatusCode::BAD_REQUEST, "邮箱验证码有误");
        }
        Err(_) => return db_down(),
    }
    let new_hash = match hash(&password, DEFAULT_COST) {
        Ok(value) => value,
        Err(_) => return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "重置失败"),
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    let updated = db_query(
        "UPDATE users SET password_hash = $2, updated_at = now() WHERE email_normalized = $1 RETURNING id",
    )
    .bind(&email)
    .bind(new_hash)
    .fetch_optional(&mut *tx)
    .await;
    let user_id = match updated {
        Ok(Some(row)) => row.try_get::<Uuid, _>("id").ok(),
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "该邮箱不存在系统中"),
        Err(_) => return db_down(),
    };
    let Some(user_id) = user_id else {
        return db_down();
    };
    // A reset means the old credentials may be compromised: every session ends.
    let revoked = db_query(
        "UPDATE user_sessions SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await;
    match revoked {
        Ok(_) => match tx.commit().await {
            Ok(()) => {
                attempts_clear(pool, &limit_key).await;
                passport_ok(json!(true))
            }
            Err(_) => db_down(),
        },
        Err(_) => db_down(),
    }
}

async fn issue_login_token(
    pool: &PgPool,
    user_id: Uuid,
    kind: &'static str,
    ttl_seconds: i64,
) -> Result<String, &'static str> {
    let mut raw = [0_u8; 24];
    random_fill(&mut raw).map_err(|_| "token_generation_failed")?;
    let token = hex_encode(&raw);
    let digest = keyed_digest("login-token", "", &token)?;
    db_query(
        "INSERT INTO login_tokens (id, user_id, token_digest, kind, expires_at) \
         VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5))",
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(digest)
    .bind(kind)
    .bind(ttl_seconds as f64)
    .execute(pool)
    .await
    .map_err(|_| "database_unavailable")?;
    Ok(token)
}

fn login_link(redirect: &str, token: &str) -> String {
    let base = env::var("SEVENBOARD_PUBLIC_URL").unwrap_or_default();
    let base = base.trim().trim_end_matches('/');
    let redirect: String = url::form_urlencoded::byte_serialize(redirect.as_bytes()).collect();
    format!("{base}/#/login?verify={token}&redirect={redirect}")
}

fn safe_redirect(value: String) -> String {
    let value = value.trim().to_owned();
    if value.is_empty()
        || value.len() > 128
        || value.starts_with("//")
        || value.contains("://")
        || value.contains('\\')
        || value.chars().any(|c| c.is_control())
    {
        return "dashboard".to_owned();
    }
    value
}

pub(crate) async fn passport_login_with_mail_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let email = field(&map, "email").to_lowercase();
    if email.is_empty() || !valid_email(&email) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "邮箱格式不正确");
    }
    let enabled = match setting_flag(pool, "login_with_mail_link_enable").await {
        Ok(flag) => flag,
        Err(response) => return response,
    };
    if !enabled {
        return envelope(StatusCode::NOT_FOUND, "fail", "", Value::Null);
    }
    // One request per address per minute, tracked durably so it survives restarts and
    // also covers unknown addresses.
    let claimed = db_query(
        "INSERT INTO tenant_settings (key, value) VALUES ($1, '1'::jsonb) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET revision = tenant_settings.revision + 1, updated_at = now() \
         WHERE tenant_settings.updated_at < now() - make_interval(secs => $2) \
         RETURNING key",
    )
    .bind(format!("passport.mail_link_last.{email}"))
    .bind(CODE_RESEND_SECONDS as f64)
    .fetch_optional(pool)
    .await;
    match claimed {
        Ok(Some(_)) => {}
        Ok(None) => return passport_fail(StatusCode::TOO_MANY_REQUESTS, "发送频繁，请稍后再试"),
        Err(_) => return db_down(),
    }
    let user = db_query("SELECT id FROM users WHERE email_normalized = $1 AND status > 0 LIMIT 1")
        .bind(&email)
        .fetch_optional(pool)
        .await;
    let Ok(user) = user else {
        return db_down();
    };
    // Unknown addresses get the same success answer so the endpoint cannot enumerate users.
    let Some(user_id) = user.and_then(|row| row.try_get::<Uuid, _>("id").ok()) else {
        return passport_ok(json!(true));
    };
    let redirect = safe_redirect(field(&map, "redirect"));
    let token = match issue_login_token(pool, user_id, "mail_link", MAIL_LINK_TTL_SECONDS).await {
        Ok(token) => token,
        Err(_) => return db_down(),
    };
    let link = login_link(&redirect, &token);
    if queue_mail(pool, &email, "登录链接", "mailLogin", json!({"link": link}))
        .await
        .is_err()
    {
        return db_down();
    }
    passport_ok(json!(true))
}

pub(crate) async fn passport_get_quick_login_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    // The upstream client may pass the credential as `auth_data` instead of a header.
    let mut effective = headers.clone();
    if effective.get(AUTHORIZATION).is_none() {
        let supplied = field(&map, "auth_data");
        if let Ok(value) = HeaderValue::from_str(&supplied) {
            effective.insert(AUTHORIZATION, value);
        }
    }
    let user_id = match require_user(&effective, pool).await {
        Ok(id) => id,
        Err(_) => return passport_fail(StatusCode::UNAUTHORIZED, "未登录或登陆已过期"),
    };
    let redirect = safe_redirect(field(&map, "redirect"));
    match issue_login_token(pool, user_id, "quick_login", QUICK_LOGIN_TTL_SECONDS).await {
        Ok(token) => passport_ok(json!(login_link(&redirect, &token))),
        Err(_) => db_down(),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Token2LoginQuery {
    verify: Option<String>,
    token: Option<String>,
    redirect: Option<String>,
}

pub(crate) async fn passport_token2_login(
    State(state): State<AppState>,
    Query(query): Query<Token2LoginQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    // Upstream: `?token=` only bounces the browser to the theme's verify route; it grants nothing.
    if let Some(token) = query
        .token
        .filter(|value| !value.is_empty() && value.len() <= 128)
    {
        if !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return json_response(StatusCode::BAD_REQUEST, json!({"message": "无效的请求"}));
        }
        let link = login_link(&safe_redirect(query.redirect.unwrap_or_default()), &token);
        let Ok(location) = HeaderValue::from_str(&link) else {
            return json_response(StatusCode::BAD_REQUEST, json!({"message": "无效的请求"}));
        };
        return (
            StatusCode::FOUND,
            [(axum::http::header::LOCATION, location)],
        )
            .into_response();
    }
    let Some(token) = query
        .verify
        .filter(|value| !value.is_empty() && value.len() <= 128)
    else {
        return json_response(StatusCode::BAD_REQUEST, json!({"message": "无效的请求"}));
    };
    let Ok(digest) = keyed_digest("login-token", "", &token) else {
        return db_down();
    };
    // One statement both validates and burns the token, so a replay cannot win a race.
    let consumed = db_query(
        "UPDATE login_tokens t SET consumed_at = now() FROM users u \
         WHERE t.token_digest = $1 AND t.consumed_at IS NULL AND t.expires_at > now() \
           AND u.id = t.user_id AND u.status > 0 RETURNING t.user_id",
    )
    .bind(digest)
    .fetch_optional(pool)
    .await;
    let user_id = match consumed {
        Ok(Some(row)) => row.try_get::<Uuid, _>("user_id").ok(),
        Ok(None) => None,
        Err(_) => return db_down(),
    };
    let Some(user_id) = user_id else {
        return json_response(StatusCode::BAD_REQUEST, json!({"message": "令牌有误"}));
    };
    match login_payload(pool, user_id).await {
        Ok(data) => json_response(StatusCode::OK, json!({"data": data})),
        Err(response) => response,
    }
}

/// Upstream `CommController::pv`: counts a visit on an existing invite code, always succeeds.
pub(crate) async fn passport_pv(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let code = field(&map, "invite_code");
    if bounded_text(&code, 64)
        && db_query(
            "UPDATE invite_codes SET pv = pv + 1, updated_at = now() \
             WHERE code = $1 AND tenant_id = sevenboard_tenant_or_null()",
        )
        .bind(&code)
        .execute(pool)
        .await
        .is_err()
    {
        return db_down();
    }
    passport_ok(json!(true))
}
