//! 对照上游 V2/Admin/ThemeController 与 Services/ThemeService（getThemes/upload/delete/
//! getThemeConfig/saveThemeConfig）。路由、参数名与信封一致。
//! 有意差异：
//! * 渲染注册表只有内置 ez-theme（官方 Xboard 主题已移除）；theme.active 缺省及未知配置都回落 ez-theme。
//!   getThemes 返回配置 active 与 effective；switchTheme 复用 settings.manage，事务内保存并审计。
//!   上传包仍只保存清单、不可激活。渲染器出于安全原因从不输出自定义 HTML。
//! * 上传主题包不解压、不执行 Blade：只在内存中校验 ZIP 中央目录（≤10MB、≤2000 条目、无绝对/
//!   `..` 路径、无符号链接、无加密）、读取 config.json 并要求同目录存在 dashboard.blade.php，然后把
//!   清单与 SHA-256 写入 theme_packages。上传主题可以保存配置，但不会被渲染（页面如实标注）。
//! * 主题配置按字段存到 tenant_settings `theme.{name}.{field}`（与渲染器同键），保存只接受清单中声明
//!   的字段，select 必须为声明的选项；所有写入在事务内审计（只记录字段名）。
//! * 未配置字段的默认值与上游 `initConfig` 一致取 `default_value ?? ''`（缺失时为空串而非 null）。
//! * 上游 `getThemeConfig` 对不存在的主题返回 `success(null)`（200），`delete` 的失败一律是 400
//!   ApiException（英文文案：System theme cannot be deleted / Theme not found）。7Board 统一用护照
//!   信封：未知主题 `404 主题不存在`、删除系统主题 `403 系统主题不能删除`、空名称 `422 主题名称不能为空`，
//!   状态码与中文文案属有意差异（与其它管理端路由一致）。
//! * `getThemes` 的 `themes` 是以主题名为键的对象，键序按名称排序（serde_json 默认 BTreeMap）；
//!   每个主题额外带 `renderable`/`package_bytes`/`package_sha256`/`updated_at` 自证字段（上游无）。
use super::*;
use axum::body::Bytes;

const MAX_CONFIG_FIELDS: usize = 50;

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}
fn unprocessable(message: &str) -> Response {
    passport_fail(StatusCode::UNPROCESSABLE_ENTITY, message)
}

/// Metadata matches the installed package verbatim; it has no tenant-editable
/// configuration or executable custom markup surface.
fn ez_builtin_manifest() -> Value {
    json!({
        "name": "ez-theme", "description": "ez-theme 前端主题",
        "version": "1.0.0", "images": [], "configs": []
    })
}

fn custom_markup_field(field: &str) -> bool {
    field.eq_ignore_ascii_case("custom_html") || field.eq_ignore_ascii_case("customHtml")
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn valid_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    v.len() <= 32
        && (1..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit()))
}
fn version_key(v: &str) -> Vec<u64> {
    let mut k: Vec<u64> = v.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    k.resize(4, 0);
    k
}

/// Validates an uploaded `config.json` and returns a normalized manifest.
pub(crate) fn normalize_manifest(raw: &Value) -> Result<Value, &'static str> {
    let obj = raw.as_object().ok_or("主题配置文件格式不正确")?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .ok_or("主题未配置名称")?;
    if THEME_REGISTRY
        .iter()
        .any(|theme| name.eq_ignore_ascii_case(theme.name))
        || name.eq_ignore_ascii_case("v2board")
        || name.eq_ignore_ascii_case("Xboard")
    {
        return Err("不能上传与系统主题同名的主题");
    }
    if !valid_name(name) {
        return Err("主题名称只能包含字母、数字、下划线和中划线");
    }
    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("0.0.0");
    if !valid_version(version) {
        return Err("主题版本号格式不正确");
    }
    let text = |k: &str, max: usize| {
        obj.get(k)
            .and_then(Value::as_str)
            .map(|s| s.chars().take(max).collect::<String>())
            .unwrap_or_default()
    };
    let raw_configs = match obj.get("configs") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) if a.len() <= MAX_CONFIG_FIELDS => a.clone(),
        _ => return Err("主题配置项格式不正确"),
    };
    let mut configs = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for c in raw_configs {
        let field = c.get("field_name").and_then(Value::as_str).unwrap_or("");
        if !(1..=64).contains(&field.len())
            || !field
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !seen.insert(field.to_owned())
        {
            return Err("主题配置项字段名不正确");
        }
        // Stored executable markup is never offered, fetched or returned.
        if custom_markup_field(field) {
            continue;
        }
        let kind = c
            .get("field_type")
            .and_then(Value::as_str)
            .unwrap_or("input");
        if !matches!(kind, "input" | "textarea" | "select") {
            return Err("主题配置项类型只能为 input、textarea 或 select");
        }
        let mut out = json!({
            "label": c.get("label").and_then(Value::as_str).unwrap_or(field).chars().take(100).collect::<String>(),
            "placeholder": c.get("placeholder").and_then(Value::as_str).unwrap_or("").chars().take(200).collect::<String>(),
            "field_name": field, "field_type": kind,
        });
        if kind == "select" {
            let opts = c
                .get("select_options")
                .and_then(Value::as_object)
                .filter(|o| !o.is_empty() && o.len() <= 50)
                .ok_or("select 配置项缺少选项")?;
            let mut clean = serde_json::Map::new();
            for (k, v) in opts {
                clean.insert(
                    k.chars().take(64).collect(),
                    json!(
                        v.as_str()
                            .unwrap_or(k)
                            .chars()
                            .take(100)
                            .collect::<String>()
                    ),
                );
            }
            out["select_options"] = Value::Object(clean);
        }
        if let Some(d) = c.get("default_value").and_then(Value::as_str) {
            out["default_value"] = json!(d.chars().take(4096).collect::<String>());
        }
        configs.push(out);
    }
    Ok(
        json!({"name": name, "description": text("description", 1000), "version": version, "images": text("images", 2048), "configs": configs}),
    )
}

async fn manifest(pool: &PgPool, name: &str) -> Result<Option<Value>, ()> {
    if registered_theme(name).is_some() {
        return Ok(Some(ez_builtin_manifest()));
    }
    if !valid_name(name) {
        return Ok(None);
    }
    db_query("SELECT manifest FROM theme_packages WHERE tenant_id=sevenboard_tenant_or_null() AND name=$1")
        .bind(name)
        .fetch_optional(pool)
        .await
        .map(|r| r.map(|r| r.get("manifest")))
        .map_err(|_| ())
}

async fn theme_config(pool: &PgPool, name: &str, manifest: &Value) -> Result<Value, ()> {
    let mut out = serde_json::Map::new();
    for c in manifest["configs"].as_array().into_iter().flatten() {
        let field = c["field_name"].as_str().unwrap_or_default();
        if custom_markup_field(field) {
            continue;
        }
        // Exact-key reads only: never fetch a prefix containing stored custom_html.
        let key = format!("theme.{name}.{field}");
        let stored = db_query("SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key=$1")
            .bind(key)
            .fetch_optional(pool)
            .await
            .map_err(|_| ())?
            .map(|r| r.get::<Value, _>("value"));
        out.insert(
            field.to_owned(),
            stored.unwrap_or_else(|| c.get("default_value").cloned().unwrap_or_else(|| json!(""))),
        );
    }
    Ok(Value::Object(out))
}

async fn theme_admin(state: &AppState, headers: &HeaderMap) -> Result<(PgPool, i64), Response> {
    let pool = state.pool.clone().ok_or_else(unavailable)?;
    let actor = xboard_admin_access(headers, &pool, "settings.manage").await?;
    Ok((pool, actor))
}

pub(crate) async fn xboard_admin_theme_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let (pool, _) = match theme_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rows = match db_query(
        "SELECT name,manifest,package_bytes,encode(package_sha256,'hex') AS sha,EXTRACT(EPOCH FROM updated_at)::bigint AS updated_at \
         FROM theme_packages WHERE tenant_id=sevenboard_tenant_or_null() ORDER BY name",
    )
    .fetch_all(&pool)
    .await
    {
        Ok(r) => r,
        Err(_) => return unavailable(),
    };
    let mut themes = serde_json::Map::new();
    for theme in THEME_REGISTRY {
        let mut builtin = ez_builtin_manifest();
        builtin["can_delete"] = json!(false);
        builtin["is_system"] = json!(true);
        builtin["renderable"] = json!(theme.renderable);
        themes.insert(theme.name.into(), builtin);
    }
    for r in rows {
        // Legacy uploaded rows cannot shadow a reserved registry entry.
        if registered_theme(r.get::<String, _>("name").as_str()).is_some() {
            continue;
        }
        let mut m: Value = r.get("manifest");
        m["can_delete"] = json!(true);
        m["is_system"] = json!(false);
        m["renderable"] = json!(false);
        m["package_bytes"] = json!(r.get::<i64, _>("package_bytes"));
        m["package_sha256"] = json!(r.get::<String, _>("sha"));
        m["updated_at"] = json!(r.get::<i64, _>("updated_at"));
        themes.insert(r.get("name"), m);
    }
    let active = match active_theme(&pool).await {
        Ok(name) => name,
        Err(()) => return unavailable(),
    };
    passport_ok(json!({"themes": themes, "active": active, "effective": effective_theme(active)}))
}

async fn audit(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    actor: i64,
    action: &str,
    name: &str,
    details: Value,
) -> Result<(), SqlxError> {
    db_query(
        "INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) \
         VALUES(sevenboard_tenant_or_null(),$1,$2,'theme',$3,'success',$4)",
    )
    .bind(actor)
    .bind(action)
    .bind(name)
    .bind(details)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

fn name_param(map: &serde_json::Map<String, Value>) -> Option<String> {
    map.get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|n| !n.is_empty())
}

/// Selection and audit commit atomically. Only installed registry entries can
/// be selected; unknown persisted selections still render the official fallback.
pub(crate) async fn xboard_admin_theme_switch(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, actor) = match theme_admin(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(name) = parse_body(&headers, &body).as_ref().and_then(name_param) else {
        return unprocessable("主题名称不能为空");
    };
    if registered_theme(&name).is_none() {
        return unprocessable("主题不在允许列表中");
    }
    let result: Result<(), SqlxError> = async {
        let mut tx = pool.begin().await?;
        // Lock a tenant row even when the setting is absent, so concurrent first
        // switches have a truthful previous value in their audit events.
        db_query("SELECT id FROM tenants WHERE id=sevenboard_tenant_or_null() FOR UPDATE")
            .fetch_one(&mut *tx).await?;
        let previous = db_query("SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key=$1")
            .bind(THEME_ACTIVE_KEY).fetch_optional(&mut *tx).await?
            .map(|row| row.get::<Value, _>("value"));
        let previous = configured_theme(previous.as_ref());
        db_query("INSERT INTO tenant_settings(tenant_id,key,value) VALUES(sevenboard_tenant_or_null(),$1,$2) ON CONFLICT(tenant_id,key) DO UPDATE SET value=EXCLUDED.value,revision=tenant_settings.revision+1,updated_at=now() WHERE tenant_settings.tenant_id=sevenboard_tenant_or_null()")
            .bind(THEME_ACTIVE_KEY).bind(json!(name)).execute(&mut *tx).await?;
        audit(&mut tx, actor, "theme.switch", &name,
            json!({"from": previous, "to": name, "effective": effective_theme(&name)})).await?;
        tx.commit().await
    }.await;
    if result.is_err() {
        return unavailable();
    }
    passport_ok(json!(true))
}

pub(crate) async fn xboard_admin_theme_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, _) = match theme_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(name) = parse_body(&headers, &body).as_ref().and_then(name_param) else {
        return unprocessable("主题名称不能为空");
    };
    let m = match manifest(&pool, &name).await {
        Ok(Some(m)) => m,
        Ok(None) => return passport_fail(StatusCode::NOT_FOUND, "主题不存在"),
        Err(()) => return unavailable(),
    };
    match theme_config(&pool, &name, &m).await {
        Ok(c) => passport_ok(c),
        Err(()) => unavailable(),
    }
}

fn validate_value(spec: &Value, value: &Value) -> Result<Value, String> {
    let field = spec["field_name"].as_str().unwrap_or_default();
    let label = spec["label"].as_str().unwrap_or(field);
    if value.is_null() || value.as_str() == Some("") {
        return Ok(Value::Null);
    }
    let text = value
        .as_str()
        .ok_or_else(|| format!("「{label}」必须是字符串"))?;
    if text.len() > 4096 {
        return Err(format!("「{label}」过长"));
    }
    match spec["field_type"].as_str() {
        Some("select") if spec["select_options"].get(text).is_none() => {
            Err(format!("「{label}」不是可选值"))
        }
        _ if field == "background_url" => {
            let url =
                url::Url::parse(text).map_err(|_| format!("「{label}」必须是 http(s) 地址"))?;
            if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() {
                Ok(json!(text))
            } else {
                Err(format!("「{label}」必须是 http(s) 地址"))
            }
        }
        _ => Ok(json!(text)),
    }
}

pub(crate) async fn xboard_admin_theme_save_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, actor) = match theme_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return unprocessable("请求格式不正确");
    };
    let Some(name) = name_param(&map) else {
        return unprocessable("主题名称不能为空");
    };
    // Upstream accepts `config` as an object; form clients may send it as a JSON string.
    let config = match map.get("config") {
        Some(Value::Object(o)) => o.clone(),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Object(o)) => o,
            _ => return unprocessable("配置格式不正确"),
        },
        _ => return unprocessable("配置不能为空"),
    };
    let m = match manifest(&pool, &name).await {
        Ok(Some(m)) => m,
        Ok(None) => return passport_fail(StatusCode::NOT_FOUND, "主题不存在"),
        Err(()) => return unavailable(),
    };
    let mut writes = Vec::new();
    for spec in m["configs"].as_array().into_iter().flatten() {
        let field = spec["field_name"].as_str().unwrap_or_default();
        if custom_markup_field(field) {
            continue;
        }
        // Upstream silently drops unknown fields (`->only($validFields)`); we do the same.
        if let Some(v) = config.get(field) {
            match validate_value(spec, v) {
                Ok(v) => writes.push((format!("theme.{name}.{field}"), v)),
                Err(message) => return unprocessable(&message),
            }
        }
    }
    let result: Result<(), SqlxError> = async {
        let mut tx = pool.begin().await?;
        for (key, value) in &writes {
            if value.is_null() {
                db_query("DELETE FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key=$1").bind(key).execute(&mut *tx).await?;
            } else {
                db_query("INSERT INTO tenant_settings(tenant_id,key,value) VALUES(sevenboard_tenant_or_null(),$1,$2) ON CONFLICT(tenant_id,key) DO UPDATE SET value=EXCLUDED.value,revision=tenant_settings.revision+1,updated_at=now()")
                    .bind(key).bind(value).execute(&mut *tx).await?;
            }
        }
        audit(&mut tx, actor, "theme.config.save", &name, json!({"fields": writes.iter().map(|(k, _)| k).collect::<Vec<_>>()})).await?;
        tx.commit().await
    }
    .await;
    if result.is_err() {
        return unavailable();
    }
    match theme_config(&pool, &name, &m).await {
        Ok(c) => passport_ok(c),
        Err(()) => unavailable(),
    }
}

pub(crate) async fn xboard_admin_theme_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, actor) = match theme_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(name) = parse_body(&headers, &body).as_ref().and_then(name_param) else {
        return unprocessable("主题名称不能为空");
    };
    if THEME_REGISTRY
        .iter()
        .any(|theme| name.eq_ignore_ascii_case(theme.name))
        || name.eq_ignore_ascii_case("v2board")
        || name.eq_ignore_ascii_case("Xboard")
    {
        return passport_fail(StatusCode::FORBIDDEN, "系统主题不能删除");
    }
    if !valid_name(&name) {
        return passport_fail(StatusCode::NOT_FOUND, "主题不存在");
    }
    let result: Result<bool, SqlxError> = async {
        let mut tx = pool.begin().await?;
        let gone = db_query("DELETE FROM theme_packages WHERE tenant_id=sevenboard_tenant_or_null() AND name=$1").bind(&name).execute(&mut *tx).await?.rows_affected();
        if gone == 0 {
            return Ok(false);
        }
        db_query("DELETE FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND left(key, length($1))=$1").bind(format!("theme.{name}.")).execute(&mut *tx).await?;
        audit(&mut tx, actor, "theme.delete", &name, json!({})).await?;
        tx.commit().await.map(|_| true)
    }
    .await;
    match result {
        Ok(true) => passport_ok(json!(true)),
        Ok(false) => passport_fail(StatusCode::NOT_FOUND, "主题不存在"),
        Err(_) => unavailable(),
    }
}

/// Validates a theme ZIP fully in memory; returns (normalized manifest, entry count).
pub(crate) fn inspect_theme_zip(data: &[u8]) -> Result<(Value, usize), &'static str> {
    let entries = xboard_admin_package::zip_entries(data)?;
    let config = entries
        .iter()
        .filter(|e| e.name.rsplit('/').next() == Some("config.json"))
        .min_by_key(|e| e.name.matches('/').count())
        .ok_or("主题包缺少 config.json")?;
    let dir = config
        .name
        .strip_suffix("config.json")
        .unwrap_or_default()
        .to_owned();
    if xboard_admin_package::zip_sibling(&entries, &dir, "dashboard.blade.php").is_none() {
        return Err("主题包缺少必需文件 dashboard.blade.php");
    }
    let raw = xboard_admin_package::zip_read(data, config)?;
    let json: Value = serde_json::from_slice(&raw).map_err(|_| "主题配置文件格式不正确")?;
    Ok((normalize_manifest(&json)?, entries.len()))
}

pub(crate) async fn xboard_admin_theme_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, actor) = match theme_admin(&state, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if body.len() > xboard_admin_package::PACKAGE_MAX_BYTES + 64 * 1024 {
        return unprocessable("主题包大小不能超过10MB");
    }
    let file = match xboard_admin_package::multipart_file(&headers, &body, "file") {
        Ok(f) => f,
        Err(m) => return unprocessable(m),
    };
    let fname_ok = file.filename.len() <= 128
        && file.filename.to_ascii_lowercase().ends_with(".zip")
        && file
            .filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !fname_ok {
        return unprocessable("主题包文件名只能包含字母、数字、下划线、中划线和点");
    }
    if file.data.is_empty() {
        return unprocessable("请选择主题包文件");
    }
    if file.data.len() > xboard_admin_package::PACKAGE_MAX_BYTES {
        return unprocessable("主题包大小不能超过10MB");
    }
    let (m, entry_count) = match inspect_theme_zip(&file.data) {
        Ok(v) => v,
        Err(message) => return unprocessable(message),
    };
    let name = m["name"].as_str().unwrap_or_default().to_owned();
    let version = m["version"].as_str().unwrap_or_default().to_owned();
    let sha = xboard_admin_package::sha256_bytes(&file.data);
    let result: Result<Result<&'static str, &'static str>, SqlxError> = async {
        let mut tx = pool.begin().await?;
        let existing: Option<String> = db_query("SELECT version FROM theme_packages WHERE tenant_id=sevenboard_tenant_or_null() AND name=$1 FOR UPDATE")
            .bind(&name).fetch_optional(&mut *tx).await?.map(|r| r.get("version"));
        let action = match existing {
            Some(old) if version_key(&version) <= version_key(&old) => return Ok(Err("主题已存在且不是更新的版本")),
            Some(_) => {
                db_query("UPDATE theme_packages SET version=$2,description=$3,manifest=$4,package_sha256=$5,package_bytes=$6,entry_count=$7,uploaded_by=$8 WHERE tenant_id=sevenboard_tenant_or_null() AND name=$1")
                    .bind(&name).bind(&version).bind(m["description"].as_str()).bind(&m).bind(&sha).bind(file.data.len() as i64).bind(entry_count as i32).bind(actor)
                    .execute(&mut *tx).await?;
                "theme.upgrade"
            }
            None => {
                db_query("INSERT INTO theme_packages(name,version,description,manifest,package_sha256,package_bytes,entry_count,uploaded_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
                    .bind(&name).bind(&version).bind(m["description"].as_str()).bind(&m).bind(&sha).bind(file.data.len() as i64).bind(entry_count as i32).bind(actor)
                    .execute(&mut *tx).await?;
                "theme.upload"
            }
        };
        audit(&mut tx, actor, action, &name, json!({"version": version, "bytes": file.data.len(), "entries": entry_count})).await?;
        tx.commit().await?;
        Ok(Ok(action))
    }
    .await;
    match result {
        Ok(Ok(_)) => passport_ok(json!(true)),
        Ok(Err(message)) => unprocessable(message),
        Err(_) => unavailable(),
    }
}
