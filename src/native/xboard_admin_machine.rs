//! XBoard admin machines (`/api/v2/{admin}/server/machine/*`).
//!
//! Mirrors upstream `V2/Admin/Server/MachineController` (`fetch`, `save`, `drop`,
//! `resetToken`, `getToken`, `installCommand`; `nodes`/`history` live in fabric_admin.rs)
//! over `machines` (0017, token columns 0019). `id` is the tenant-scoped `compat_machine_id`.
//!
//! Token lifecycle (docs/SCOPE_AND_STATUS.md §5.2): upstream stores the machine token in
//! plaintext. Here only `SHA-256(token)` is kept at rest.
//!   * `save` (create) returns the plaintext token and install command once; nothing
//!     plaintext is persisted.
//!   * `resetToken` rotates the hash, returns the new token, and parks it in `token_pending`
//!     so the follow-up `getToken`/`installCommand` can show it; the first such read clears it.
//!   * `getToken`/`installCommand` without a pending token answer 400 asking for a reset —
//!     a lost token can never be recovered, only rotated.
//!
//! Other deliberate divergences: owner-only permission; every write is audited (never with
//! the token); `drop` detaches nodes/members and removes load samples in one transaction.
//! The installer URL matches upstream; the panel URL comes from `site.app_url`, then
//! `SEVENBOARD_PUBLIC_URL`, then the request Host.
use super::*;
use axum::{body::Bytes, extract::RawQuery};

const INSTALLER_URL: &str =
    "https://raw.githubusercontent.com/cedar2025/xboard-node/dev/install.sh";
const DEFAULT_SECRET_REF: &str = "env:SEVENBOARD_MACHINE_DEFAULT";

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

pub(crate) fn generate_machine_token() -> Option<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut bytes = [0_u8; 48];
    random_fill(&mut bytes).ok()?;
    // 248 = 4*62 keeps the modulo unbiased; rejected bytes are redrawn.
    let mut out = String::with_capacity(48);
    let mut pool = bytes.to_vec();
    while out.len() < 48 {
        if pool.is_empty() {
            let mut more = [0_u8; 48];
            random_fill(&mut more).ok()?;
            pool.extend_from_slice(&more);
        }
        let b = pool.pop()?;
        if b < 248 {
            out.push(ALPHABET[(b % 62) as usize] as char);
        }
    }
    Some(out)
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

async fn panel_url(pool: &PgPool, headers: &HeaderMap) -> String {
    let configured = db_query(
        "SELECT value FROM tenant_settings WHERE tenant_id = sevenboard_tenant_or_null() AND key = 'site.app_url'",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .and_then(|r| r.try_get::<Value, _>("value").ok())
    .and_then(|v| v.as_str().map(str::to_owned))
    .filter(|s| s.starts_with("http://") || s.starts_with("https://"));
    if let Some(url) = configured {
        return url.trim_end_matches('/').to_owned();
    }
    if let Ok(env_url) = env::var("SEVENBOARD_PUBLIC_URL")
        && !env_url.trim().is_empty()
    {
        return env_url.trim().trim_end_matches('/').to_owned();
    }
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|h| {
            !h.is_empty()
                && h.len() <= 253
                && h.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
                })
        })
        .unwrap_or("localhost");
    format!("https://{host}")
}

pub(crate) fn install_command(panel: &str, token: &str, machine_id: i64) -> String {
    format!(
        "curl -fsSL {INSTALLER_URL} | sudo bash -s -- --mode machine --panel {} --token {} --machine-id {machine_id}",
        shell_quote(panel),
        shell_quote(token)
    )
}

fn query_id(raw: Option<String>, key: &str) -> Option<i64> {
    url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes())
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.trim().parse().ok())
}

/// `GET server/machine/fetch`
pub(crate) async fn xboard_admin_machine_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let (pool, _) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let rows = db_query(
        "SELECT m.compat_machine_id AS id, m.name, m.notes, m.is_active, m.load_status, \
                (m.token_pending IS NOT NULL) AS token_pending, (m.token_hash IS NOT NULL) AS has_token, \
                FLOOR(EXTRACT(EPOCH FROM m.last_seen_at))::bigint AS last_seen_at, \
                FLOOR(EXTRACT(EPOCH FROM m.created_at))::bigint AS created_at, \
                FLOOR(EXTRACT(EPOCH FROM m.updated_at))::bigint AS updated_at, \
                (SELECT count(*)::bigint FROM logical_nodes n WHERE n.tenant_id = sevenboard_tenant_or_null() \
                   AND n.machine_id = m.id) AS servers_count \
         FROM machines m WHERE m.tenant_id = sevenboard_tenant_or_null() ORDER BY m.compat_machine_id",
    )
    .fetch_all(&pool)
    .await;
    let Ok(rows) = rows else {
        return unavailable();
    };
    passport_ok(json!(
        rows.iter()
            .map(|r| json!({
                "id": r.get::<i64, _>("id"),
                "name": r.get::<String, _>("name"),
                "notes": r.get::<Option<String>, _>("notes"),
                "is_active": r.get::<bool, _>("is_active"),
                "last_seen_at": r.get::<Option<i64>, _>("last_seen_at"),
                "load_status": r.get::<Value, _>("load_status"),
                "servers_count": r.get::<i64, _>("servers_count"),
                "has_token": r.get::<bool, _>("has_token"),
                "token_pending": r.get::<bool, _>("token_pending"),
                "created_at": r.get::<i64, _>("created_at"),
                "updated_at": r.get::<i64, _>("updated_at"),
            }))
            .collect::<Vec<_>>()
    ))
}

/// `POST server/machine/save {id?, name, notes?, is_active?}`
pub(crate) async fn xboard_admin_machine_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if name.is_empty() || name.chars().count() > 255 || name.chars().any(char::is_control) {
        return passport_fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "名称不能为空且最多255个字符",
        );
    }
    let notes_present = map.contains_key("notes");
    let notes = match map.get("notes") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.len() <= 10_000 => Some(s.clone()).filter(|s| !s.is_empty()),
        _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "备注格式有误"),
    };
    // 上游 `is_active: nullable|boolean` 是 Laravel 的严格布尔规则：
    // 只接受 true/false/1/0/"1"/"0"，"on"/"yes"/" 1 " 之类都会被拒（422）。
    let is_active = match map.get("is_active") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "状态格式有误"),
        },
        Some(Value::String(s)) => match s.as_str() {
            "1" => Some(true),
            "0" => Some(false),
            _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "状态格式有误"),
        },
        _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "状态格式有误"),
    };
    let id = match map.get("id") {
        None | Some(Value::Null) => None,
        Some(_) => match body_i64(&map, "id").filter(|n| *n > 0) {
            Some(id) => Some(id),
            None => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在"),
        },
    };
    if let Some(id) = id {
        let result = async {
            let mut tx = pool.begin().await?;
            let row = db_query(
                "UPDATE machines SET name = $2, notes = CASE WHEN $3 THEN $4 ELSE notes END, \
                        is_active = COALESCE($5, is_active) \
                 WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1 RETURNING id",
            )
            .bind(id)
            .bind(&name)
            .bind(notes_present)
            .bind(&notes)
            .bind(is_active)
            .fetch_optional(&mut *tx)
            .await?;
            if row.is_none() {
                return Ok::<_, sqlx_core::Error>(false);
            }
            server_audit(&mut tx, admin, "machine.update", "machine", id.to_string(), json!({"is_active": is_active})).await?;
            tx.commit().await?;
            Ok(true)
        }
        .await;
        return match result {
            Ok(true) => passport_ok(json!(true)),
            Ok(false) => passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在"),
            Err(_) => unavailable(),
        };
    }
    let Some(token) = generate_machine_token() else {
        return unavailable();
    };
    let result = async {
        let mut tx = pool.begin().await?;
        let row = db_query(
            "INSERT INTO machines (tenant_id, name, notes, is_active, secret_ref, token_hash, token_rotated_at) \
             SELECT sevenboard_tenant_or_null(), $1, $2, COALESCE($3, true), $4, $5, now() \
             WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING compat_machine_id",
        )
        .bind(&name)
        .bind(&notes)
        .bind(is_active)
        .bind(DEFAULT_SECRET_REF)
        .bind(token_hash(&token))
        .fetch_one(&mut *tx)
        .await?;
        let compat = row.get::<i64, _>("compat_machine_id");
        server_audit(&mut tx, admin, "machine.create", "machine", compat.to_string(), json!({})).await?;
        tx.commit().await?;
        Ok::<_, sqlx_core::Error>(compat)
    }
    .await;
    match result {
        Ok(compat) => {
            let panel = panel_url(&pool, &headers).await;
            passport_ok(json!({
                "id": compat,
                "token": token,
                "install_command": install_command(&panel, &token, compat),
            }))
        }
        Err(_) => unavailable(),
    }
}

/// `POST server/machine/drop {id}` — detaches nodes, then deletes.
pub(crate) async fn xboard_admin_machine_drop(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let Some(id) = body_i64(&map, "id") else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在");
    };
    let result = async {
        let mut tx = pool.begin().await?;
        let row = db_query(
            "SELECT id FROM machines WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok::<_, sqlx_core::Error>(None);
        };
        let uuid = row.get::<Uuid, _>("id");
        let detached = db_query(
            "UPDATE logical_nodes SET machine_id = NULL, desired_revision = desired_revision + 1, updated_at = now() \
             WHERE tenant_id = sevenboard_tenant_or_null() AND machine_id = $1",
        )
        .bind(uuid)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        db_query("UPDATE node_members SET machine_id = NULL WHERE tenant_id = sevenboard_tenant_or_null() AND machine_id = $1")
            .bind(uuid)
            .execute(&mut *tx)
            .await?;
        db_query("DELETE FROM machine_load_samples WHERE tenant_id = sevenboard_tenant_or_null() AND machine_id = $1")
            .bind(uuid)
            .execute(&mut *tx)
            .await?;
        db_query("DELETE FROM machines WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1")
            .bind(uuid)
            .execute(&mut *tx)
            .await?;
        server_audit(&mut tx, admin, "machine.drop", "machine", id.to_string(), json!({"detached_nodes": detached})).await?;
        tx.commit().await?;
        Ok(Some(()))
    }
    .await;
    match result {
        Ok(Some(())) => passport_ok(json!(true)),
        Ok(None) => passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在"),
        Err(_) => unavailable(),
    }
}

/// `POST server/machine/resetToken {id}`
pub(crate) async fn xboard_admin_machine_reset_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let Some(id) = body_i64(&map, "id") else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在");
    };
    let Some(token) = generate_machine_token() else {
        return unavailable();
    };
    let result = async {
        let mut tx = pool.begin().await?;
        let row = db_query(
            "UPDATE machines SET token_hash = $2, token_pending = $3, token_rotated_at = now() \
             WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1 RETURNING id",
        )
        .bind(id)
        .bind(token_hash(&token))
        .bind(&token)
        .fetch_optional(&mut *tx)
        .await?;
        if row.is_none() {
            return Ok::<_, sqlx_core::Error>(false);
        }
        server_audit(
            &mut tx,
            admin,
            "machine.token.reset",
            "machine",
            id.to_string(),
            json!({}),
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }
    .await;
    match result {
        Ok(true) => passport_ok(json!({"token": token})),
        Ok(false) => passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在"),
        Err(_) => unavailable(),
    }
}

/// Atomically takes the pending plaintext token (clearing it). `Err(true)` = machine missing.
async fn take_pending(
    pool: &PgPool,
    admin: i64,
    id: i64,
    action: &str,
) -> Result<Option<String>, Result<bool, ()>> {
    let result = async {
        let mut tx = pool.begin().await?;
        let row = db_query(
            "SELECT token_pending FROM machines WHERE tenant_id = sevenboard_tenant_or_null() \
             AND compat_machine_id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok::<_, sqlx_core::Error>(Err(true));
        };
        let Some(token) = row.get::<Option<String>, _>("token_pending") else {
            return Ok(Ok(None));
        };
        db_query("UPDATE machines SET token_pending = NULL WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        server_audit(&mut tx, admin, action, "machine", id.to_string(), json!({})).await?;
        tx.commit().await?;
        Ok(Ok(Some(token)))
    }
    .await;
    match result {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(missing)) => Err(Ok(missing)),
        Err(_) => Err(Err(())),
    }
}

pub(crate) const TOKEN_GONE: &str = "Token 仅在创建或重置后展示一次，请重置 Token 后再获取";

/// `GET server/machine/getToken?id=` — show-once.
pub(crate) async fn xboard_admin_machine_get_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let Some(id) = query_id(raw, "id") else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在");
    };
    match take_pending(&pool, admin, id, "machine.token.reveal").await {
        Ok(Some(token)) => passport_ok(json!({"token": token})),
        Ok(None) => passport_fail(StatusCode::BAD_REQUEST, TOKEN_GONE),
        Err(Ok(_)) => passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在"),
        Err(Err(())) => unavailable(),
    }
}

/// `GET server/machine/installCommand?id=` — consumes the pending token like getToken.
pub(crate) async fn xboard_admin_machine_install_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let Some(id) = query_id(raw, "id") else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在");
    };
    match take_pending(&pool, admin, id, "machine.install_command").await {
        Ok(Some(token)) => {
            let panel = panel_url(&pool, &headers).await;
            passport_ok(json!({"command": install_command(&panel, &token, id)}))
        }
        Ok(None) => passport_fail(StatusCode::BAD_REQUEST, TOKEN_GONE),
        Err(Ok(_)) => passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "机器不存在"),
        Err(Err(())) => unavailable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_and_command_shape() {
        let t = generate_machine_token().unwrap();
        assert_eq!(t.len(), 48);
        assert!(t.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_ne!(t, generate_machine_token().unwrap());
        let cmd = install_command("https://p.example", "abc", 7);
        assert!(cmd.ends_with("--panel 'https://p.example' --token 'abc' --machine-id 7"));
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }
}
