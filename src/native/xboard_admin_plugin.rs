//! 对照上游 V2/Admin/PluginController（types/getPlugins/upload/delete/install/uninstall/enable/
//! disable/config/upgrade）与 Services/Plugin/{PluginManager,PluginConfigService}。
//! 有意差异：7Board 不加载、不执行第三方 PHP 插件。插件集合是编译内置的受限注册表，对应上游
//! plugins-core 的七个核心插件（AlipayF2f、Btcpay、Coinbase、CoinPayments、Epay、Mgate、Telegram）。
//! * upload 先按上游 `file => required|file|mimes:zip|max:10240` 回 422 校验错误，合法 ZIP 才明确
//!   拒绝（400，不执行第三方 PHP）；delete 与上游对核心插件一致返回 403。
//! * upgrade 区分「未安装」与「已是最新」并沿用上游 `插件升级失败：` 前缀；上游 upgrade 内部
//!   disable→enable 会顺带重新启用已被关闭的插件，7Board 不改动 enabled（不假装启用无运行时插件）。
//! * 状态存于 plugin_states。缺行按上游 installDefaultPlugins 解释：有原生运行时的插件（epay，
//!   对应 payments.rs 的 EPay 驱动）默认已安装且启用；没有原生运行时的插件默认未安装。
//! * 没有原生运行时的插件可以安装并保存配置，但 enable 明确拒绝，列表以 runtime=false 标注，
//!   不假装生效。Telegram 的配置项沿用上游 config.json；Bot 命令处理尚未原生实现。
//! * 支付插件的商户参数在「支付配置」中按支付方式保存（上游 form()），插件自身配置为空。
//!
//! 已实现读取、安装、配置、启停、卸载与编译内置版本升级；每次写入与字段名审计同事务。
//! 参数校验按上游 `code => required|string` 的先后：缺失或空 code 一律 400「插件代码不能为空」，
//! 格式正确但不在编译注册表里才回 400「插件不存在」；GET config 缺 code 也走同一 JSON 包络，
//! 不再落到 axum 的纯文本 query 拒绝。配置值只按白名单落库，审计只记字段名。
//! EPay 开关限制新结账而保留已发起支付回调；runtime/payment_driver/installed_version 为原生扩展字段。
use super::*;

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

pub(crate) struct PluginSpec {
    pub code: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub description: &'static str,
    pub kind: &'static str,
    /// Native 7Board runtime that consumes this plugin's enabled state.
    pub runtime: Option<&'static str>,
    pub config: fn() -> Value,
}

fn no_config() -> Value {
    json!({})
}

fn telegram_config() -> Value {
    let text = |label: &str, desc: &str, default: &str| json!({"type": "text", "label": label, "description": desc, "default": default});
    json!({
        "enable_ticket_notify": {"type": "boolean", "default": true, "label": "开启工单通知", "description": "是否开启工单创建和回复的 Telegram 通知功能"},
        "enable_payment_notify": {"type": "boolean", "default": true, "label": "开启支付通知", "description": "是否开启支付成功的 Telegram 通知功能"},
        "start_welcome_title": {"type": "string", "default": "🎉 欢迎使用 XBoard Telegram Bot！", "label": "欢迎标题", "description": "/start 命令显示的欢迎标题"},
        "start_bot_description": text("机器人描述", "/start 命令显示的机器人功能介绍", "🤖 我是您的专属助手，可以帮助您：\\n• 绑定您的 XBoard 账号\\n• 查看流量使用情况\\n• 获取最新订阅链接\\n• 管理账号绑定状态"),
        "start_bind_guide": text("绑定指导", "未绑定用户显示的绑定指导文本", "🔗 请先绑定您的 XBoard 账号：\\n1. 登录您的 XBoard 账户\\n2. 复制您的订阅链接\\n3. 发送 /bind + 订阅链接"),
        "start_unbind_guide": text("已绑定用户命令列表", "已绑定用户显示的命令列表", "📋 可用命令：\\n/traffic - 查看流量使用情况\\n/getlatesturl - 获取订阅链接\\n/unbind - 解绑账号"),
        "start_bind_commands": text("未绑定用户命令列表", "未绑定用户显示的命令列表", "📋 可用命令：\\n/bind [订阅链接] - 绑定账号"),
        "start_footer": text("底部提示", "/start 命令底部的提示信息", "💡 提示：所有命令都需要在私聊中使用"),
        "help_text": text("帮助文本", "未知命令时显示的帮助文本", "请使用以下命令：\\n/bind - 绑定账号\\n/traffic - 查看流量\\n/getlatesturl - 获取最新链接"),
    })
}

const fn pay(code: &'static str, name: &'static str, runtime: Option<&'static str>) -> PluginSpec {
    PluginSpec {
        code,
        name,
        version: "1.0.0",
        description: "",
        kind: "payment",
        runtime,
        config: no_config,
    }
}

pub(crate) const PLUGIN_REGISTRY: [PluginSpec; 7] = [
    PluginSpec {
        description: "AlipayF2F payment plugin",
        ..pay("alipay_f2f", "AlipayF2F", None)
    },
    PluginSpec {
        description: "BTCPay payment plugin",
        ..pay("btcpay", "BTCPay", None)
    },
    PluginSpec {
        description: "Coinbase payment plugin",
        ..pay("coinbase", "Coinbase", None)
    },
    PluginSpec {
        description: "CoinPayments payment plugin",
        ..pay("coin_payments", "CoinPayments", None)
    },
    PluginSpec {
        description: "EPay payment plugin",
        ..pay("epay", "EPay", Some("EPay"))
    },
    PluginSpec {
        description: "MGate payment plugin",
        ..pay("mgate", "MGate", None)
    },
    PluginSpec {
        code: "telegram",
        name: "Telegram Bot 集成",
        version: "1.0.1",
        description: "Telegram Bot 消息处理和命令系统",
        kind: "feature",
        runtime: None,
        config: telegram_config,
    },
];

pub(crate) fn plugin_spec(code: &str) -> Option<&'static PluginSpec> {
    PLUGIN_REGISTRY.iter().find(|p| p.code == code)
}

/// Upstream validates `code => required|string` before touching the registry, so an absent or
/// empty code is its own error, distinct from a well-formed but unknown plugin code.
fn plugin_code(map: &serde_json::Map<String, Value>) -> Option<&str> {
    map.get("code")
        .and_then(Value::as_str)
        .filter(|code| !code.is_empty())
}

#[derive(Clone)]
pub(crate) struct PluginState {
    pub installed: bool,
    pub enabled: bool,
    pub version: String,
    pub config: Value,
}

fn default_state(spec: &PluginSpec) -> PluginState {
    let native = spec.runtime.is_some();
    PluginState {
        installed: native,
        enabled: native,
        version: spec.version.into(),
        config: json!({}),
    }
}

async fn load_states<
    'e,
    E: sqlx_core::executor::Executor<'e, Database = sqlx_postgres::Postgres>,
>(
    exec: E,
    code: Option<&str>,
) -> Result<Vec<(String, PluginState)>, SqlxError> {
    let rows = db_query(
        "SELECT code,installed,enabled,version,config FROM plugin_states \
         WHERE tenant_id=sevenboard_tenant_or_null() AND ($1::text IS NULL OR code=$1)",
    )
    .bind(code)
    .fetch_all(exec)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                r.get("code"),
                PluginState {
                    installed: r.get("installed"),
                    enabled: r.get("enabled"),
                    version: r.get("version"),
                    config: r.get("config"),
                },
            )
        })
        .collect())
}

/// Whether a plugin is enabled for the current tenant (missing row = registry default).
pub(crate) async fn plugin_enabled<
    'e,
    E: sqlx_core::executor::Executor<'e, Database = sqlx_postgres::Postgres>,
>(
    executor: E,
    code: &str,
) -> Result<bool, SqlxError> {
    let Some(spec) = plugin_spec(code) else {
        return Ok(false);
    };
    let states = load_states(executor, Some(code)).await?;
    Ok(states
        .first()
        .map(|(_, s)| s.enabled)
        .unwrap_or_else(|| default_state(spec).enabled))
}

/// Upstream PluginConfigService::getConfig shape: key => {type,label,placeholder,description,value,options}.
fn config_view(spec: &PluginSpec, stored: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Value::Object(fields) = (spec.config)() {
        for (key, item) in fields {
            out.insert(key.clone(), json!({
                "type": item["type"], "label": item["label"], "placeholder": item.get("placeholder").cloned().unwrap_or(json!("")),
                "description": item["description"], "value": stored.get(&key).cloned().unwrap_or_else(|| item["default"].clone()),
                "options": item.get("options").cloned().unwrap_or(json!([])),
            }));
        }
    }
    Value::Object(out)
}

fn version_key(v: &str) -> Vec<u64> {
    let mut k: Vec<u64> = v.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    k.resize(4, 0);
    k
}

fn plugin_json(spec: &PluginSpec, state: &PluginState) -> Value {
    json!({
        "code": spec.code, "name": spec.name, "version": spec.version, "description": spec.description, "author": "XBoard Team",
        "type": spec.kind, "is_installed": state.installed, "is_enabled": state.enabled, "is_protected": true, "can_be_deleted": false,
        "config": config_view(spec, &state.config), "readme": "", "need_upgrade": state.installed && version_key(spec.version) > version_key(&state.version),
        "installed_version": state.installed.then(|| state.version.clone()),
        "runtime": spec.runtime.is_some(), "payment_driver": spec.runtime.filter(|_| spec.kind == "payment"),
        "admin_menus": null, "admin_crud": null,
    })
}

async fn plugin_admin(state: &AppState, headers: &HeaderMap) -> Result<PgPool, Box<Response>> {
    let pool = state.pool.clone().ok_or_else(|| Box::new(unavailable()))?;
    xboard_admin_access(headers, &pool, "settings.manage")
        .await
        .map_err(Box::new)?;
    Ok(pool)
}

pub(crate) async fn xboard_admin_plugin_types(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = plugin_admin(&state, &headers).await {
        return *response;
    }
    passport_ok(json!([
        {"value":"feature","label":"功能","description":"提供功能扩展的插件，如Telegram登录、邮件通知等","icon":"🔧"},
        {"value":"payment","label":"支付方式","description":"提供支付接口的插件，如支付宝、微信支付等","icon":"💳"}
    ]))
}

#[derive(Deserialize)]
pub(crate) struct PluginListQuery {
    #[serde(rename = "type")]
    kind: Option<String>,
}

pub(crate) async fn xboard_admin_plugin_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PluginListQuery>,
) -> Response {
    let pool = match plugin_admin(&state, &headers).await {
        Ok(pool) => pool,
        Err(response) => return *response,
    };
    let states = match load_states(&pool, None).await {
        Ok(states) => states,
        Err(_) => return unavailable(),
    };
    let plugins: Vec<Value> = PLUGIN_REGISTRY
        .iter()
        .filter(|spec| {
            query
                .kind
                .as_deref()
                .is_none_or(|kind| kind.is_empty() || spec.kind == kind)
        })
        .map(|spec| {
            let state = states
                .iter()
                .find(|(code, _)| code == spec.code)
                .map(|(_, state)| state.clone())
                .unwrap_or_else(|| default_state(spec));
            plugin_json(spec, &state)
        })
        .collect();
    passport_ok(json!(plugins))
}

#[derive(Deserialize)]
pub(crate) struct PluginCodeQuery {
    code: Option<String>,
}

pub(crate) async fn xboard_admin_plugin_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PluginCodeQuery>,
) -> Response {
    let pool = match plugin_admin(&state, &headers).await {
        Ok(pool) => pool,
        Err(response) => return *response,
    };
    let Some(code) = query.code.filter(|code| !code.is_empty()) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件代码不能为空");
    };
    let Some(spec) = plugin_spec(&code) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件不存在");
    };
    match load_states(&pool, Some(spec.code)).await {
        Ok(states) => passport_ok(config_view(
            spec,
            &states
                .first()
                .map(|(_, state)| state.config.clone())
                .unwrap_or(json!({})),
        )),
        Err(_) => unavailable(),
    }
}

pub(crate) async fn xboard_admin_plugin_save_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(pool) = state.pool else {
        return unavailable();
    };
    let actor = match xboard_admin_access(&headers, &pool, "settings.manage").await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::BAD_REQUEST, "配置参数无效");
    };
    let Some(code) = plugin_code(&map) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件代码不能为空");
    };
    let Some(spec) = plugin_spec(code) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件不存在");
    };
    let schema = (spec.config)();
    let Some(fields) = schema.as_object().filter(|fields| !fields.is_empty()) else {
        return passport_fail(StatusCode::BAD_REQUEST, "配置更新失败：插件配置结构不存在");
    };
    let Some(values) = map.get("config").and_then(Value::as_object) else {
        return passport_fail(StatusCode::BAD_REQUEST, "配置参数无效");
    };
    // Native configuration is typed, unlike PHP's permissive runtime casting.
    // Reject composite values instead of storing values the runtime cannot consume.
    for (key, value) in values {
        let Some(field) = fields.get(key) else {
            continue;
        };
        let valid = match field["type"].as_str() {
            Some("boolean") => value.is_boolean(),
            Some("text" | "string") => value.as_str().is_some_and(|text| text.len() <= 4096),
            _ => false,
        };
        if !valid {
            return passport_fail(StatusCode::BAD_REQUEST, "配置字段类型无效");
        }
    }
    let config: serde_json::Map<String, Value> = values
        .iter()
        .filter(|(key, _)| fields.contains_key(*key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if serde_json::to_vec(&config).map_or(true, |bytes| bytes.len() > 65536) {
        return passport_fail(StatusCode::BAD_REQUEST, "配置过大");
    }
    let names: Vec<&String> = config.keys().collect();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return unavailable(),
    };
    if db_query("SELECT pg_advisory_xact_lock(hashtextextended(sevenboard_tenant_or_null()::text || ':' || $1, 0))")
        .bind(spec.code).execute(&mut *tx).await.is_err() { return unavailable(); }
    let changed = db_query("UPDATE plugin_states SET config=$2 WHERE tenant_id=sevenboard_tenant_or_null() AND code=$1 AND installed")
        .bind(spec.code).bind(json!(config)).execute(&mut *tx).await;
    match changed {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => return passport_fail(StatusCode::BAD_REQUEST, "配置更新失败：插件未安装"),
        Err(_) => return unavailable(),
    }
    if db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) \
        VALUES(sevenboard_tenant_or_null(),$1,'plugin.config','plugin',$2,'success',$3)")
        .bind(actor).bind(spec.code).bind(json!({"fields":names}))
        .execute(&mut *tx).await.is_err() { return unavailable(); }
    if tx.commit().await.is_err() {
        return unavailable();
    }
    passport_ok(json!(true))
}

pub(crate) async fn xboard_admin_plugin_enable(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    plugin_transition(state, headers, body, "enable").await
}

pub(crate) async fn xboard_admin_plugin_disable(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    plugin_transition(state, headers, body, "disable").await
}

pub(crate) async fn xboard_admin_plugin_uninstall(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    plugin_transition(state, headers, body, "uninstall").await
}

pub(crate) async fn xboard_admin_plugin_upgrade(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    plugin_transition(state, headers, body, "upgrade").await
}

pub(crate) async fn xboard_admin_plugin_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Err(response) = plugin_admin(&state, &headers).await {
        return *response;
    }
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件代码不能为空");
    };
    let Some(code) = plugin_code(&map) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件代码不能为空");
    };
    if plugin_spec(code).is_none() {
        return passport_fail(StatusCode::BAD_REQUEST, "插件不存在");
    }
    passport_fail(StatusCode::FORBIDDEN, "该插件为系统核心插件，不允许删除")
}

pub(crate) async fn xboard_admin_plugin_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Err(response) = plugin_admin(&state, &headers).await {
        return *response;
    }
    // Upstream validates `file => required|file|mimes:zip|max:10240` (422 with its own messages)
    // before `PluginManager::upload` ever runs, so an invalid package is a validation error and
    // only a well-formed ZIP reaches the deliberate "no third-party PHP" refusal.
    if body.len() > xboard_admin_package::PACKAGE_MAX_BYTES + 64 * 1024 {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "插件包大小不能超过10MB");
    }
    let file = match xboard_admin_package::multipart_file(&headers, &body, "file") {
        Ok(file) => file,
        Err(_) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请选择插件包文件"),
    };
    if !file.filename.to_ascii_lowercase().ends_with(".zip") {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "插件包必须是zip格式");
    }
    if file.data.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请选择插件包文件");
    }
    if file.data.len() > xboard_admin_package::PACKAGE_MAX_BYTES {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "插件包大小不能超过10MB");
    }
    passport_fail(
        StatusCode::BAD_REQUEST,
        "插件上传失败：仅支持编译内置的原生插件，不执行第三方 PHP",
    )
}

async fn plugin_transition(
    state: AppState,
    headers: HeaderMap,
    body: axum::body::Bytes,
    action: &str,
) -> Response {
    let Some(pool) = state.pool else {
        return unavailable();
    };
    let actor = match xboard_admin_access(&headers, &pool, "settings.manage").await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件代码不能为空");
    };
    let Some(code) = plugin_code(&map) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件代码不能为空");
    };
    let Some(spec) = plugin_spec(code) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件不存在");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return unavailable(),
    };
    if db_query("SELECT pg_advisory_xact_lock(hashtextextended(sevenboard_tenant_or_null()::text || ':' || $1, 0))")
        .bind(spec.code).execute(&mut *tx).await.is_err() { return unavailable(); }
    // All mutators serialize both absent-row defaults and persisted tenant/plugin state.
    let states = match load_states(&mut *tx, Some(spec.code)).await {
        Ok(states) => states,
        Err(_) => return unavailable(),
    };
    let mut current = states
        .first()
        .map(|(_, state)| state.clone())
        .unwrap_or_else(|| default_state(spec));
    let before = current.clone();
    match action {
        "enable" => {
            if !current.installed {
                return passport_fail(StatusCode::BAD_REQUEST, "插件启用失败：插件未安装");
            }
            if spec.runtime.is_none() {
                return passport_fail(StatusCode::BAD_REQUEST, "插件启用失败：无原生运行时");
            }
            current.enabled = true;
        }
        "upgrade" => {
            // Upstream `PluginManager::update` looks the row up before comparing versions and
            // prefixes both failures with 「插件升级失败：」, so "not installed" and "already
            // current" stay distinguishable.
            if !current.installed {
                return passport_fail(
                    StatusCode::BAD_REQUEST,
                    &format!("插件升级失败：Plugin not installed: {}", spec.code),
                );
            }
            if version_key(spec.version) <= version_key(&current.version) {
                return passport_fail(
                    StatusCode::BAD_REQUEST,
                    "插件升级失败：Plugin is already up to date",
                );
            }
            // Upstream disables then re-enables around the migration, which silently re-enables a
            // plugin the admin had switched off. 7Board keeps `enabled` untouched: upgrading must
            // not turn a feature back on (and enable is refused for plugins without a runtime).
            current.version = spec.version.to_owned();
        }
        "disable" => current.enabled = false,
        "uninstall" => {
            if current.enabled {
                return passport_fail(StatusCode::BAD_REQUEST, "请先禁用插件后再卸载");
            }
            current.installed = false;
            current.config = json!({});
        }
        _ => return passport_fail(StatusCode::BAD_REQUEST, "无效操作"),
    }
    // Never delete the row: absent epay rows intentionally default to installed+enabled.
    if db_query("INSERT INTO plugin_states(tenant_id,code,installed,enabled,version,config,installed_at) \
        VALUES(sevenboard_tenant_or_null(),$1,$2,$3,$4,$5,CASE WHEN $2 THEN now() ELSE NULL END) \
        ON CONFLICT(tenant_id,code) DO UPDATE SET installed=EXCLUDED.installed,enabled=EXCLUDED.enabled,version=EXCLUDED.version,config=EXCLUDED.config, \
        installed_at=CASE WHEN EXCLUDED.installed THEN plugin_states.installed_at ELSE NULL END")
        .bind(spec.code).bind(current.installed).bind(current.enabled).bind(&current.version).bind(&current.config)
        .execute(&mut *tx).await.is_err() { return unavailable(); }
    let mut fields = Vec::new();
    if before.installed != current.installed {
        fields.extend(["installed", "installed_at"]);
    }
    if before.enabled != current.enabled {
        fields.push("enabled");
    }
    if before.version != current.version {
        fields.push("version");
    }
    if before.config != current.config {
        fields.push("config");
    }
    if db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) \
        VALUES(sevenboard_tenant_or_null(),$1,$2,'plugin',$3,'success',$4)")
        .bind(actor).bind(format!("plugin.{action}")).bind(spec.code).bind(json!({"fields":fields}))
        .execute(&mut *tx).await.is_err() { return unavailable(); }
    if tx.commit().await.is_err() {
        return unavailable();
    }
    passport_ok(json!(true))
}

pub(crate) async fn xboard_admin_plugin_install(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(pool) = state.pool else {
        return unavailable();
    };
    let actor = match xboard_admin_access(&headers, &pool, "settings.manage").await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件代码不能为空");
    };
    let Some(code) = plugin_code(&map) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件代码不能为空");
    };
    let Some(spec) = plugin_spec(code) else {
        return passport_fail(StatusCode::BAD_REQUEST, "插件不存在");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return unavailable(),
    };
    if db_query("SELECT pg_advisory_xact_lock(hashtextextended(sevenboard_tenant_or_null()::text || ':' || $1, 0))")
        .bind(spec.code).execute(&mut *tx).await.is_err() { return unavailable(); }
    let states = match load_states(&mut *tx, Some(spec.code)).await {
        Ok(states) => states,
        Err(_) => return unavailable(),
    };
    let installed = states
        .first()
        .map(|(_, state)| state.installed)
        .unwrap_or_else(|| default_state(spec).installed);
    if installed {
        return passport_fail(
            StatusCode::BAD_REQUEST,
            "插件安装失败：Plugin already installed",
        );
    }
    // The conditional upsert is also a race guard: only one concurrent installation wins.
    let inserted = db_query("INSERT INTO plugin_states(tenant_id,code,installed,enabled,version,config,installed_at) \
        VALUES(sevenboard_tenant_or_null(),$1,true,false,$2,'{}'::jsonb,now()) \
        ON CONFLICT(tenant_id,code) DO UPDATE SET installed=true,enabled=false,version=EXCLUDED.version,config='{}'::jsonb,installed_at=now() \
        WHERE NOT plugin_states.installed RETURNING code")
        .bind(spec.code).bind(spec.version).fetch_optional(&mut *tx).await;
    match inserted {
        Ok(Some(_)) => {}
        Ok(None) => {
            return passport_fail(
                StatusCode::BAD_REQUEST,
                "插件安装失败：Plugin already installed",
            );
        }
        Err(_) => return unavailable(),
    }
    if db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) \
        VALUES(sevenboard_tenant_or_null(),$1,'plugin.install','plugin',$2,'success',$3)")
        .bind(actor).bind(spec.code).bind(json!({"fields":["installed","enabled","version","config"]}))
        .execute(&mut *tx).await.is_err() {
        return unavailable();
    }
    if tx.commit().await.is_err() {
        return unavailable();
    }
    passport_ok(json!(true))
}
