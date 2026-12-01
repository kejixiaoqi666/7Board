//! 对照固定上游 V2/Admin/ConfigController::{fetch,save,getEmailTemplate,getThemeTemplate}
//! 与 Admin/ConfigSave；分组、字段和成功信封保持一致，未知 key 返回全部分组。
//! 有意差异：只写现有运行时消费的 tenant_settings 键（见 setting_key），不建立平行键。
//! 尚无消费者的字段只展示默认值：完整表单原样回传默认值可跳过，修改则422，绝不假装生效。
//! 邀请沿用既有整数范围与分销合计<=100；提现门槛按上游为主货币单位整数，提现方式为非空字符串数组，均由用户端提现消费。
//! 主题固定 ez-theme（官方 Xboard 主题已移除），不支持 sidebar/header；颜色和背景仍按旧键存到
//! theme.Xboard.*，保证旧字段读写不变，但 ez-theme 不读这两项。
//! 邮件模板发现返回上游约定的内置逻辑主题名；worker 属 P3，未在此实现。
//! 主题模板返回编译内置 ez-theme，而非 public/theme 的目录扫描。
//! email_* 与 telegram_bot_token/webhook_url 已有消费者（testSendMail、邮件模板测试、setTelegramWebhook，
//! 见 xboard_admin_mail.rs）；email_password/telegram_bot_token 只接受 env:SEVENBOARD_*/file: 引用。
//! 原生默认 app_name=7Board、描述为空、secure_path=admin（支持环境覆盖）；改后台路径需重启。
//! 保存使用 settings.manage/owner 权限，事务写入并仅审计字段名，不记录设置值或秘密。
use super::*;
use axum::body::Bytes;

#[derive(Deserialize, Default)]
pub(crate) struct AdminConfigQuery {
    pub key: Option<String>,
}

fn defaults() -> Value {
    json!({
        "invite": {"invite_force":false,"invite_commission":10,"invite_gen_limit":5,"invite_never_expire":false,"commission_first_time_enable":true,"commission_auto_check_enable":true,"commission_withdraw_limit":100,"commission_withdraw_method":["支付宝","微信"],"withdraw_close_enable":false,"commission_distribution_enable":false,"commission_distribution_l1":null,"commission_distribution_l2":null,"commission_distribution_l3":null},
        "site": {"logo":null,"force_https":0,"stop_register":0,"app_name":"7Board","app_description":"","app_url":null,"subscribe_url":null,"try_out_plan_id":0,"try_out_hour":1,"tos_url":null,"currency":"CNY","currency_symbol":"¥","ticket_must_wait_reply":false},
        "subscribe": {"plan_change_enable":true,"reset_traffic_method":0,"surplus_enable":true,"new_order_event_id":0,"renew_order_event_id":0,"change_order_event_id":0,"show_info_to_server_enable":false,"show_protocol_to_server_enable":false,"clash_fake_ip_enable":false,"default_remind_expire":true,"default_remind_traffic":true,"subscribe_path":"s"},
        "frontend": {"frontend_theme":"ez-theme","frontend_theme_sidebar":"light","frontend_theme_header":"dark","frontend_theme_color":"default","frontend_background_url":null},
        "server": {"server_token":null,"server_pull_interval":60,"server_push_interval":60,"device_limit_mode":0,"server_ws_enable":true,"server_ws_url":""},
        "email": {"email_host":null,"email_port":null,"email_username":null,"email_password":null,"email_encryption":null,"email_from_address":null,"remind_mail_enable":false},
        "telegram": {"telegram_bot_enable":false,"telegram_bot_token":null,"telegram_webhook_url":null,"telegram_discuss_link":null},
        "app": {"windows_version":"","windows_download_url":"","macos_version":"","macos_download_url":"","android_version":"","android_download_url":""},
        "safe": {"email_verify":false,"safe_mode_enable":false,"secure_path":"admin","email_whitelist_enable":false,"email_whitelist_suffix":["gmail.com","qq.com","163.com","126.com","yahoo.com","outlook.com","hotmail.com"],"email_gmail_limit_enable":false,"captcha_enable":false,"captcha_type":"recaptcha","recaptcha_key":"","recaptcha_site_key":"","recaptcha_v3_secret_key":"","recaptcha_v3_site_key":"","recaptcha_v3_score_threshold":0.5,"turnstile_secret_key":"","turnstile_site_key":"","register_limit_by_ip_enable":false,"register_limit_count":3,"register_limit_expire":60,"password_limit_enable":true,"password_limit_count":5,"password_limit_expire":60,"recaptcha_enable":false},
        "subscribe_template": {"subscribe_template_singbox":"","subscribe_template_clash":"","subscribe_template_clashmeta":"","subscribe_template_stash":"","subscribe_template_surge":"","subscribe_template_surfboard":""}
    })
}

fn setting_key(field: &str) -> Option<&'static str> {
    Some(match field {
        "invite_force" => "invite.force",
        "invite_commission" => "invite.commission",
        "invite_gen_limit" => "invite.gen_limit",
        "invite_never_expire" => "invite.never_expire",
        "commission_first_time_enable" => "invite.commission_first_time",
        "commission_auto_check_enable" => "invite.auto_check",
        "withdraw_close_enable" => "invite.withdraw_close",
        "commission_withdraw_limit" => "invite.withdraw_limit",
        "commission_withdraw_method" => "invite.withdraw_methods",
        "commission_distribution_enable" => "invite.distribution_enable",
        "commission_distribution_l1" => "invite.distribution_l1",
        "commission_distribution_l2" => "invite.distribution_l2",
        "commission_distribution_l3" => "invite.distribution_l3",
        "logo" => "site.logo",
        "app_name" => "site.app_name",
        "app_description" => "site.app_description",
        "app_url" => "site.app_url",
        "tos_url" => "site.tos_url",
        "ticket_must_wait_reply" => "site.ticket_must_wait_reply",
        "stop_register" => "passport.stop_register",
        "email_verify" => "passport.email_verify",
        "secure_path" => "site.secure_path",
        "frontend_theme_color" => "theme.Xboard.theme_color",
        "frontend_background_url" => "theme.Xboard.background_url",
        "email_host" => "mail.host",
        "email_port" => "mail.port",
        "email_username" => "mail.username",
        "email_password" => "mail.password_ref",
        "email_encryption" => "mail.encryption",
        "email_from_address" => "mail.from_address",
        "telegram_bot_token" => "telegram.bot_token_ref",
        "telegram_webhook_url" => "telegram.webhook_url",
        "show_info_to_server_enable" => "subscribe.show_info_to_server_enable",
        "show_protocol_to_server_enable" => "subscribe.show_protocol_to_server_enable",
        "clash_fake_ip_enable" => "subscribe.clash_fake_ip",
        _ => return None,
    })
}

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_bool().map(i64::from)).or_else(|| value.as_str()?.parse().ok())
}

pub(crate) fn validate(field: &str, value: &Value) -> Result<Value, String> {
    let invalid = || format!("设置字段 {field} 无效");
    if matches!(
        field,
        "email_host" | "email_port" | "email_username" | "email_password" | "email_encryption"
            | "email_from_address" | "telegram_bot_token" | "telegram_webhook_url"
    ) {
        return validate_outbound(field, value).ok_or_else(invalid);
    }
    if matches!(field, "commission_distribution_l1" | "commission_distribution_l2" | "commission_distribution_l3") && value.is_null() {
        return Ok(Value::Null);
    }
    // 提现门槛（主货币单位）与提现方式由 user/ticket/withdraw 与 user/comm/config 消费。
    if field == "commission_withdraw_limit" {
        return integer(value).filter(|n| (0..=1_000_000).contains(n)).map(|n| json!(n)).ok_or_else(invalid);
    }
    if field == "commission_withdraw_method" {
        let items = value.as_array().filter(|items| !items.is_empty() && items.len() <= 20).ok_or_else(invalid)?;
        return items.iter().all(|item| item.as_str().is_some_and(|text| bounded_text(text, 64))).then(|| value.clone()).ok_or_else(invalid);
    }
    if setting_key(field).is_some_and(|key| key.starts_with("invite.")) {
        let max = match field { "invite_gen_limit" => 1000, "invite_commission" | "commission_distribution_l1" | "commission_distribution_l2" | "commission_distribution_l3" => 100, _ => 1 };
        return integer(value).filter(|n| (0..=max).contains(n)).map(|n| json!(n)).ok_or_else(invalid);
    }
    // 订阅渲染开关（信息节点、协议前缀、Clash Meta fake-ip），存布尔。
    if matches!(field, "show_info_to_server_enable" | "show_protocol_to_server_enable" | "clash_fake_ip_enable") {
        return integer(value).filter(|n| matches!(n, 0 | 1)).map(|n| json!(n == 1)).ok_or_else(invalid);
    }
    if matches!(field, "stop_register" | "email_verify" | "ticket_must_wait_reply") {
        return integer(value).filter(|n| matches!(n, 0 | 1)).map(|n| json!(n)).ok_or_else(invalid);
    }
    if value.is_null() && matches!(field, "logo" | "app_url" | "tos_url" | "frontend_background_url") {
        return Ok(Value::Null);
    }
    let text = value.as_str().ok_or_else(invalid)?;
    if text.len() > 4096 { return Err(invalid()); }
    match field {
        // Native 默认路由仍是 `admin`；允许该内部兼容值以保证 fetch 后原样 save 可往返。
        "secure_path" if text != "admin" && !(8..=64).contains(&text.len()) => return Err("后台路径长度为8至64位".into()),
        "secure_path" if !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') || matches!(text, "api" | "theme" | "user" | "healthz" | "readyz" | "ws" | "s") => return Err("后台路径只能为字母、数字、下划线或连字符".into()),
        "frontend_theme_color" if !matches!(text, "default" | "blue" | "black" | "darkblue") => return Err(invalid()),
        "logo" | "app_url" | "tos_url" | "frontend_background_url" => {
            let url = url::Url::parse(text).map_err(|_| invalid())?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() { return Err(invalid()); }
        }
        _ => {}
    }
    Ok(value.clone())
}

/// Mail/Telegram fields. Empty string and null both clear the setting (stored as JSON null).
/// Passwords/tokens are only accepted as `env:SEVENBOARD_*` / `file:/abs` references.
fn validate_outbound(field: &str, value: &Value) -> Option<Value> {
    if value.is_null() || value.as_str() == Some("") {
        return Some(Value::Null);
    }
    if field == "email_port" {
        return integer(value).filter(|n| (1..=65535).contains(n)).map(|n| json!(n));
    }
    let text = value.as_str()?.trim();
    let ok = match field {
        "email_host" => text.len() <= 253 && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')),
        "email_username" => text.len() <= 254 && !text.bytes().any(|b| b.is_ascii_control()),
        "email_password" | "telegram_bot_token" => valid_system_secret_ref(text),
        "email_encryption" => matches!(text, "ssl" | "tls"),
        "email_from_address" => text.len() <= 254 && text.contains('@') && !text.bytes().any(|b| b.is_ascii_control() || b == b' ' || b == b'<' || b == b'>'),
        "telegram_webhook_url" => url::Url::parse(text).is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some()),
        _ => false,
    };
    ok.then(|| json!(text))
}

pub(crate) async fn xboard_admin_config_fetch(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<AdminConfigQuery>) -> Response {
    let Some(pool) = &state.pool else { return unavailable(); };
    if let Err(response) = xboard_admin_access(&headers, pool, "settings.manage").await { return response; }
    let rows = match db_query("SELECT key,value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null()").fetch_all(pool).await { Ok(rows) => rows, Err(_) => return unavailable() };
    let mut config = defaults();
    for group in config.as_object_mut().unwrap().values_mut() {
        for (field, value) in group.as_object_mut().unwrap() {
            if let Some(key) = setting_key(field) {
                if let Some(row) = rows.iter().find(|row| row.get::<String,_>("key") == key) {
                    let stored: Value = row.get("value");
                    *value = if value.is_boolean() { json!(integer(&stored).unwrap_or(0) != 0) } else { stored };
                } else if field == "secure_path"
                    && let Some(row) = rows.iter().find(|row| row.get::<String,_>("key") == "site.frontend_admin_path")
                {
                    *value = row.get("value");
                }
            }
        }
    }
    if let Ok(path) = env::var("SEVENBOARD_ADMIN_PATH") { config["safe"]["secure_path"] = json!(path); }
    if let Some(key) = query.key.filter(|key| config.get(key).is_some()) { return passport_ok(json!({key.clone():config[&key]})); }
    passport_ok(config)
}

fn unavailable() -> Response { passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用") }

pub(crate) async fn xboard_admin_config_save(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(pool) = &state.pool else { return unavailable(); };
    let actor = match xboard_admin_access(&headers, pool, "settings.manage").await { Ok(actor) => actor, Err(response) => return response };
    let Some(map) = parse_body(&headers, &body) else { return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确"); };
    let default = defaults();
    let mut writes = Vec::new();
    for (field, value) in &map {
        if let Some(key) = setting_key(field) {
            match validate(field, value) { Ok(value) => writes.push((key, value)), Err(message) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, &message) }
        } else {
            let original = default.as_object().unwrap().values().find_map(|group| group.get(field));
            if original != Some(value) { return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, &format!("设置字段 {field} 尚无运行时支持")); }
        }
    }
    let result: Result<(), sqlx_core::Error> = async {
        let mut tx = pool.begin().await?;
        db_query("SELECT id FROM tenants WHERE id=sevenboard_tenant_or_null() FOR UPDATE").fetch_one(&mut *tx).await?;
        let mut total = 0;
        for key in ["invite.distribution_l1", "invite.distribution_l2", "invite.distribution_l3"] {
            let value = if let Some((_, value)) = writes.iter().find(|(k, _)| *k == key) { value.clone() } else {
                db_query("SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key=$1").bind(key).fetch_optional(&mut *tx).await?.map(|row| row.get("value")).unwrap_or(json!(0))
            };
            total += integer(&value).unwrap_or(0);
        }
        if total > 100 { return Err(sqlx_core::Error::InvalidArgument("分销比例合计不能超过100".into())); }
        for (key, value) in &writes {
            db_query("INSERT INTO tenant_settings(tenant_id,key,value) VALUES(sevenboard_tenant_or_null(),$1,$2) ON CONFLICT(tenant_id,key) DO UPDATE SET value=EXCLUDED.value,revision=tenant_settings.revision+1,updated_at=now() WHERE tenant_settings.tenant_id=sevenboard_tenant_or_null()").bind(key).bind(value).execute(&mut *tx).await?;
        }
        db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) VALUES(sevenboard_tenant_or_null(),$1,'config.save','settings','config','success',$2)").bind(actor).bind(json!({"keys": writes.iter().map(|(key,_)| key).collect::<Vec<_>>()})).execute(&mut *tx).await?;
        tx.commit().await
    }.await;
    match result {
        Ok(()) => passport_ok(json!(true)),
        Err(sqlx_core::Error::InvalidArgument(message)) => passport_fail(StatusCode::UNPROCESSABLE_ENTITY, &message),
        Err(_) => unavailable(),
    }
}

async fn templates(state: AppState, headers: HeaderMap, names: Value) -> Response {
    let Some(pool) = &state.pool else { return unavailable(); };
    if let Err(response) = xboard_admin_access(&headers, pool, "settings.manage").await { return response; }
    passport_ok(names)
}
pub(crate) async fn xboard_admin_config_email_templates(State(state): State<AppState>, headers: HeaderMap) -> Response { templates(state, headers, json!(["default"])).await }
pub(crate) async fn xboard_admin_config_theme_templates(State(state): State<AppState>, headers: HeaderMap) -> Response { templates(state, headers, json!(["ez-theme"])).await }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_supported_field_boundaries() {
        for (field, value) in [("invite_commission",json!(101)),("invite_gen_limit",json!(-1)),("secure_path",json!("short")),("secure_path",json!("bad/path")),("app_url",json!("file:///tmp/a")),("email_verify",json!(2)),("frontend_theme_color",json!("red"))] { assert!(validate(field,&value).is_err()); }
        assert_eq!(validate("invite_force",&json!(true)).unwrap(),json!(1));
        for field in ["commission_distribution_l1", "commission_distribution_l2", "commission_distribution_l3"] {
            assert_eq!(validate(field, &Value::Null).unwrap(), Value::Null);
        }
        assert!(validate("secure_path",&json!("admin_123")).is_ok());
    }
}
