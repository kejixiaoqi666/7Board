//! User-side XBoard endpoints that were missing: `user/comm/config` (user shape),
//! `user/telegram/getBotInfo`, `client/app/getConfig`, `client/app/getVersion`.
//!
//! Upstream: `V1/User/CommController::config`, `V1/User/TelegramController::getBotInfo`,
//! `V1/Client/AppController::{getConfig,getVersion}` and the `Client` middleware (token query).
//!
//! Deliberate divergences:
//!   * Telegram: 7Board has no bot integration yet (SCOPE P3 3.3) and makes no outbound calls, so
//!     `getBotInfo` always answers an explicit "未配置" failure instead of a fabricated username, and
//!     `is_telegram` is reported as 0. Nothing pretends the bot exists.
//!   * `stripe_pk` comes from the payments table (first enabled Stripe method's public key in its
//!     non-secret config, if any) rather than a global `stripe_pk_live` admin setting.
//!   * `client/app/getConfig` renders the same mihomo/Clash projection as the subscription
//!     (`subscription_clash`), not PHP's `resources/rules/app.clash.yaml` template; every protocol
//!     the projection supports is included, not just ss/vmess/trojan.
//!   * Client token failures answer the envelope `fail` with 403, like upstream `ApiException(403)`.
//!   * `withdraw_methods` / `commission_withdraw_limit` / app versions come from `tenant_settings`
//!     (`invite.withdraw_methods`, `invite.withdraw_limit`, `app.*`) with the admin-config defaults.

// Handlers short-circuit with a ready axum `Response` (the convention every native module uses);
// boxing the error only here would diverge from the rest of the crate.
#![allow(clippy::result_large_err)]
use super::*;

const DEFAULT_WITHDRAW_METHODS: [&str; 2] = ["支付宝", "微信"];
const APP_VERSION_KEYS: [&str; 6] = [
    "windows_version",
    "windows_download_url",
    "macos_version",
    "macos_download_url",
    "android_version",
    "android_download_url",
];

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

async fn session_user(headers: &HeaderMap, pool: &PgPool) -> Result<Uuid, Response> {
    require_user(headers, pool).await.map_err(|response| {
        if response.status() == StatusCode::SERVICE_UNAVAILABLE {
            unavailable()
        } else {
            passport_fail(StatusCode::FORBIDDEN, "未登录或登陆已过期")
        }
    })
}

pub(crate) async fn tenant_setting(pool: &PgPool, key: &str) -> Result<Option<Value>, Response> {
    db_query("SELECT value FROM tenant_settings WHERE key = $1 AND tenant_id = sevenboard_tenant_or_null()")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map(|row| row.and_then(|row| row.try_get::<Value, _>("value").ok()))
        .map_err(|_| unavailable())
}

fn setting_int(value: Option<&Value>, default: i64) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(default),
        Some(Value::Bool(flag)) => i64::from(*flag),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(default),
        _ => default,
    }
}

/// Withdrawal methods offered to users: the stored list, else the admin-config default.
pub(crate) async fn withdraw_methods(pool: &PgPool) -> Result<Vec<String>, Response> {
    let stored = tenant_setting(pool, "invite.withdraw_methods").await?;
    let methods: Vec<String> = stored
        .as_ref()
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok(if methods.is_empty() {
        DEFAULT_WITHDRAW_METHODS
            .iter()
            .map(|m| (*m).to_owned())
            .collect()
    } else {
        methods
    })
}

/// Minimum commission (major currency units, upstream semantics) required to request a payout.
pub(crate) async fn withdraw_limit_major(pool: &PgPool) -> Result<i64, Response> {
    Ok(setting_int(
        tenant_setting(pool, "invite.withdraw_limit")
            .await?
            .as_ref(),
        100,
    )
    .max(0))
}

pub(crate) async fn withdraw_closed(pool: &PgPool) -> Result<bool, Response> {
    Ok(setting_int(
        tenant_setting(pool, "invite.withdraw_close")
            .await?
            .as_ref(),
        0,
    ) != 0)
}

async fn stripe_public_key(pool: &PgPool) -> Result<Value, Response> {
    let row = db_query(
        "SELECT config FROM payments WHERE enable AND driver = 'Stripe' \
           AND tenant_id = sevenboard_tenant_or_null() ORDER BY sort ASC, compat_payment_id ASC LIMIT 1",
    )
    .fetch_optional(pool)
    .await;
    match row {
        Ok(row) => Ok(row
            .and_then(|row| row.try_get::<Value, _>("config").ok())
            .and_then(|config| {
                ["stripe_pk_live", "public_key", "publishable_key"]
                    .iter()
                    .find_map(|key| config.get(*key).filter(|v| v.is_string()).cloned())
            })
            .unwrap_or(Value::Null)),
        Err(_) => Err(unavailable()),
    }
}

/// `GET /api/v1/user/comm/config`: the user-side config (upstream shape, not the guest shape).
pub(crate) async fn xboard_user_comm_config(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    if let Err(response) = session_user(&headers, pool).await {
        return response;
    }
    let result = async {
        let mut distribution = Vec::new();
        for key in ["distribution_l1", "distribution_l2", "distribution_l3"] {
            distribution.push(
                tenant_setting(pool, &format!("invite.{key}"))
                    .await?
                    .filter(|value| !value.is_null()),
            );
        }
        let distribution_enable = setting_int(
            tenant_setting(pool, "invite.distribution_enable")
                .await?
                .as_ref(),
            0,
        );
        Ok::<_, Response>(json!({
            "is_telegram": 0,
            "telegram_discuss_link": null,
            "stripe_pk": stripe_public_key(pool).await?,
            "withdraw_methods": withdraw_methods(pool).await?,
            "withdraw_close": i64::from(withdraw_closed(pool).await?),
            "currency": "CNY",
            "currency_symbol": "¥",
            "commission_distribution_enable": i64::from(distribution_enable != 0),
            "commission_distribution_l1": distribution[0],
            "commission_distribution_l2": distribution[1],
            "commission_distribution_l3": distribution[2],
            "commission_withdraw_limit": withdraw_limit_major(pool).await?,
        }))
    }
    .await;
    match result {
        Ok(data) => passport_ok(data),
        Err(response) => response,
    }
}

/// `GET /api/v1/user/telegram/getBotInfo`: no bot integration exists, so say so explicitly.
pub(crate) async fn xboard_telegram_bot_info(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    if let Err(response) = session_user(&headers, pool).await {
        return response;
    }
    passport_fail(StatusCode::BAD_REQUEST, "Telegram 机器人未配置")
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct ClientTokenQuery {
    pub(crate) token: Option<String>,
}

/// Mirrors the upstream `Client` middleware: `token` is required and must be a live link token.
async fn client_user(pool: &PgPool, token: Option<&str>) -> Result<PgRow, Response> {
    let Some(token) = token.filter(|token| !token.is_empty()) else {
        return Err(passport_fail(StatusCode::FORBIDDEN, "token is null"));
    };
    subscription_user(pool, Some(token), &HeaderMap::new())
        .await
        .map_err(|response| {
            if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                unavailable()
            } else {
                passport_fail(StatusCode::FORBIDDEN, "token is error")
            }
        })
}

/// `GET /api/v1/client/app/getConfig?token=`: Clash YAML of the servers this user may use; an
/// unavailable account (banned, expired, no traffic) gets the template with no proxies.
pub(crate) async fn client_app_get_config(
    State(state): State<AppState>,
    Query(query): Query<ClientTokenQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    let row = match client_user(pool, query.token.as_deref()).await {
        Ok(row) => row,
        Err(response) => return response,
    };
    let available = row.try_get::<i16, _>("status").unwrap_or_default() > 0
        && !row.try_get::<bool, _>("expired").unwrap_or(true)
        && row
            .try_get::<i64, _>("traffic_limit_bytes")
            .unwrap_or_default()
            > 0;
    let nodes = if available {
        let user_id = row.try_get::<Uuid, _>("id").unwrap_or_default();
        let credential = row
            .try_get::<Uuid, _>("credential_uuid")
            .unwrap_or(user_id)
            .to_string();
        match subscription_nodes(pool, user_id, &credential).await {
            Ok(nodes) => nodes,
            Err(_) => return unavailable(),
        }
    } else {
        Vec::new()
    };
    (
        StatusCode::OK,
        [(CONTENT_TYPE, "text/yaml; charset=utf-8")],
        subscription_clash(&nodes),
    )
        .into_response()
}

/// `GET /api/v1/client/app/getVersion?token=`: the Tidalab/Tunnelab desktop clients get the
/// single-platform pair, everyone else the full table.
pub(crate) async fn client_app_get_version(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ClientTokenQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return unavailable();
    };
    if let Err(response) = client_user(pool, query.token.as_deref()).await {
        return response;
    }
    let mut values = serde_json::Map::new();
    for key in APP_VERSION_KEYS {
        let value = match tenant_setting(pool, &format!("app.{key}")).await {
            Ok(value) => value.filter(Value::is_string).unwrap_or_else(|| json!("")),
            Err(response) => return response,
        };
        values.insert(key.to_owned(), value);
    }
    let agent = headers
        .get(USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let data = if agent.contains("tidalab/4.0.0") || agent.contains("tunnelab/4.0.0") {
        let platform = if agent.contains("Win64") {
            "windows"
        } else {
            "macos"
        };
        json!({
            "version": values[&format!("{platform}_version")],
            "download_url": values[&format!("{platform}_download_url")],
        })
    } else {
        Value::Object(values)
    };
    passport_ok(data)
}
