//! PostgreSQL-native 7Board application.
//!
//! This is the only compiled default runtime. The former XBoard-compatible
//! monolith remains as an uncompiled source archive for migration reference;
//! the compiled service adds a narrow XBoard wire adapter backed by
//! PostgreSQL, so existing 7Node/XBNode data-plane binaries can be migrated.

use axum::{
    Router,
    extract::{
        Json, Path, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{
        HeaderMap, StatusCode,
        header::{
            AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_TYPE, ETAG, HeaderValue, IF_NONE_MATCH,
            USER_AGENT,
        },
    },
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use bcrypt::{DEFAULT_COST, hash, verify};
use futures_util::StreamExt;
use getrandom::fill as random_fill;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx_core::{Error as SqlxError, query::query as db_query, raw_sql::raw_sql, row::Row};
use sqlx_postgres::{PgPool, PgPoolOptions, PgRow};
use std::{
    collections::HashSet,
    env,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[path = "protocols.rs"]
mod protocols;

#[path = "native/config_check.rs"]
mod config_check;

#[path = "native/util.rs"]
mod util;
pub(crate) use util::*;

#[path = "native/migrations.rs"]
mod migrations;
use migrations::CURRENT_SCHEMA_VERSION;

/// SQL fragment for node-member lookups (aliases `m` = node_members, `n` = logical_nodes).
/// Members provisioned from a machine token (`member_key` = `machine:<uuid>`) are only
/// valid while that machine is active, still owns the node, and its current token hash
/// equals the member's, so rotation, deactivation, deletion and reassignment revoke them.
macro_rules! machine_member_guard {
    () => {
        "AND (m.member_key NOT LIKE 'machine:%' OR EXISTS (SELECT 1 FROM machines mc \
         WHERE mc.id = m.machine_id AND mc.tenant_id = m.tenant_id AND mc.is_active \
           AND mc.token_hash = m.report_token_hash AND n.machine_id = mc.id)) "
    };
}

#[path = "native/metering.rs"]
mod metering;
pub(crate) use metering::*;

#[path = "native/node_wire.rs"]
mod node_wire;
pub(crate) use node_wire::*;

#[path = "native/subscription.rs"]
mod subscription;
pub(crate) use subscription::*;

#[path = "native/sub_render/mod.rs"]
mod sub_render;
pub(crate) use sub_render::*;

#[path = "native/fabric_admin.rs"]
mod fabric_admin;
pub(crate) use fabric_admin::*;

#[path = "native/guards.rs"]
mod guards;
pub(crate) use guards::*;

#[path = "native/passport.rs"]
mod passport;
pub(crate) use passport::*;

#[path = "native/xboard_user.rs"]
mod xboard_user;
pub(crate) use xboard_user::*;

#[path = "native/xboard_user_app.rs"]
mod xboard_user_app;
pub(crate) use xboard_user_app::*;

#[path = "native/xboard_plans.rs"]
mod xboard_plans;
pub(crate) use xboard_plans::*;

#[path = "native/xboard_dashboard.rs"]
mod xboard_dashboard;
pub(crate) use xboard_dashboard::*;

#[path = "native/user_account.rs"]
mod user_account;
pub(crate) use user_account::*;

#[path = "native/xboard_theme.rs"]
mod xboard_theme;
pub(crate) use xboard_theme::*;

#[path = "native/admin_skin.rs"]
mod admin_skin;


#[path = "native/xboard_content.rs"]
mod xboard_content;
pub(crate) use xboard_content::*;

#[path = "native/xboard_ticket.rs"]
mod xboard_ticket;
pub(crate) use xboard_ticket::*;

#[path = "native/xboard_admin.rs"]
mod xboard_admin;
pub(crate) use xboard_admin::*;

#[path = "native/outbound.rs"]
mod outbound;
pub(crate) use outbound::*;

#[path = "native/xboard_admin_mail.rs"]
mod xboard_admin_mail;
pub(crate) use xboard_admin_mail::*;

#[path = "native/xboard_admin_system.rs"]
mod xboard_admin_system;
pub(crate) use xboard_admin_system::*;

#[path = "native/xboard_admin_package.rs"]
mod xboard_admin_package;

#[path = "native/xboard_admin_theme.rs"]
mod xboard_admin_theme;
pub(crate) use xboard_admin_theme::*;
#[path = "native/xboard_admin_plugin.rs"]
mod xboard_admin_plugin;
pub(crate) use xboard_admin_plugin::*;

#[path = "native/xboard_admin_config.rs"]
mod xboard_admin_config;
pub(crate) use xboard_admin_config::*;

#[path = "native/xboard_admin_stat.rs"]
mod xboard_admin_stat;
pub(crate) use xboard_admin_stat::*;

#[path = "native/xboard_admin_audit.rs"]
mod xboard_admin_audit;
pub(crate) use xboard_admin_audit::*;

#[path = "native/xboard_admin_system_log.rs"]
mod xboard_admin_system_log;

#[path = "native/xboard_admin_content.rs"]
mod xboard_admin_content;
pub(crate) use xboard_admin_content::*;

#[path = "native/xboard_admin_ticket.rs"]
mod xboard_admin_ticket;
pub(crate) use xboard_admin_ticket::*;

#[path = "native/admin_console.rs"]
mod admin_console;
pub(crate) use admin_console::*;

#[path = "native/commerce.rs"]
mod commerce;

#[path = "native/payments.rs"]
mod payments;

#[path = "native/payment_reconcile.rs"]
mod payment_reconcile;

#[path = "native/xboard_orders.rs"]
mod xboard_orders;
pub(crate) use xboard_orders::*;

#[path = "native/xboard_admin_orders.rs"]
mod xboard_admin_orders;
pub(crate) use xboard_admin_orders::*;
#[path = "native/xboard_admin_traffic_reset.rs"]
mod xboard_admin_traffic_reset;
pub(crate) use xboard_admin_traffic_reset::*;
#[path = "native/xboard_admin_server_group.rs"]
mod xboard_admin_server_group;
pub(crate) use xboard_admin_server_group::*;
#[path = "native/xboard_admin_server_route.rs"]
mod xboard_admin_server_route;
pub(crate) use xboard_admin_server_route::*;
#[path = "native/xboard_admin_machine.rs"]
mod xboard_admin_machine;
pub(crate) use xboard_admin_machine::*;
#[path = "native/xboard_admin_node_editor.rs"]
mod xboard_admin_node_editor;
pub(crate) use xboard_admin_node_editor::*;

#[path = "native/xboard_coupon.rs"]
mod xboard_coupon;
pub(crate) use xboard_coupon::*;

#[path = "native/xboard_invite.rs"]
mod xboard_invite;
pub(crate) use xboard_invite::*;

#[path = "native/xboard_giftcard.rs"]
mod xboard_giftcard;
pub(crate) use xboard_giftcard::*;

const INITIAL_MIGRATION: &str = include_str!("../deploy/postgres/migrations/0001_initial.sql");
const MIGRATION_SUPPORT: &str =
    include_str!("../deploy/postgres/migrations/0002_migration_support.sql");
const MIGRATION_NODE_COMPAT: &str =
    include_str!("../deploy/postgres/migrations/0003_node_compat.sql");
const MIGRATION_TRAFFIC_MODE: &str =
    include_str!("../deploy/postgres/migrations/0004_member_traffic_mode.sql");
const MIGRATION_SUBSCRIPTION_GENERATION: &str =
    include_str!("../deploy/postgres/migrations/0005_subscription_token_generation.sql");
const MIGRATION_TENANT_ISOLATION: &str =
    include_str!("../deploy/postgres/migrations/0006_tenant_isolation.sql");
const MIGRATION_PASSPORT: &str =
    include_str!("../deploy/postgres/migrations/0007_passport_support.sql");
const MIGRATION_TENANT_SETTINGS: &str =
    include_str!("../deploy/postgres/migrations/0008_tenant_settings.sql");
const MIGRATION_CONTENT: &str = include_str!("../deploy/postgres/migrations/0009_content.sql");
const MIGRATION_TICKETS: &str = include_str!("../deploy/postgres/migrations/0010_tickets.sql");
const MIGRATION_AUTH_ATTEMPTS: &str =
    include_str!("../deploy/postgres/migrations/0011_auth_attempts.sql");
const MIGRATION_COMMERCE_CORE: &str =
    include_str!("../deploy/postgres/migrations/0012_commerce_core.sql");
const MIGRATION_PAYMENTS: &str = include_str!("../deploy/postgres/migrations/0013_payments.sql");
const MIGRATION_INVITE_COMMISSION: &str =
    include_str!("../deploy/postgres/migrations/0014_invite_commission.sql");
const MIGRATION_GIFT_CARDS: &str =
    include_str!("../deploy/postgres/migrations/0015_gift_cards.sql");
const MIGRATION_ADMIN_USER_PROFILE: &str =
    include_str!("../deploy/postgres/migrations/0016_admin_console_gaps.sql");
const DEFAULT_TENANT_ID: &str = "00000000-0000-0000-0000-000000000001";
const ADMIN_HTML: &str = include_str!("../web/native_admin.html");
const USER_HTML: &str = include_str!("../web/native_user.html");

#[derive(Clone)]
pub(crate) struct AppState {
    pool: Option<PgPool>,
    build_id: Arc<str>,
    db_error: Option<Arc<str>>,
    migration_applied: bool,
}

#[derive(Debug, Clone)]
struct SchemaState {
    connected: bool,
    version: i64,
    error: Option<String>,
}

impl AppState {
    async fn schema_state(&self) -> SchemaState {
        let Some(pool) = &self.pool else {
            return SchemaState {
                connected: false,
                version: 0,
                error: self.db_error.as_deref().map(str::to_owned),
            };
        };

        let row = db_query(
            "SELECT COALESCE((value->>'version')::bigint, 0) AS version \
             FROM app_settings WHERE key = 'schema' LIMIT 1",
        )
        .fetch_optional(pool)
        .await;

        match row {
            Ok(Some(row)) => {
                let version = row.try_get::<i64, _>("version").unwrap_or(0);
                let error = match migrations::validate_migration_history(pool).await {
                    Ok(recorded) if recorded == version && version == CURRENT_SCHEMA_VERSION => {
                        None
                    }
                    Ok(_) => Some("migration_version_unsupported".to_owned()),
                    Err(error) => Some(error.code().to_owned()),
                };
                SchemaState {
                    connected: true,
                    version,
                    error,
                }
            }
            Ok(None) => SchemaState {
                connected: true,
                version: 0,
                error: Some("schema_marker_missing".to_owned()),
            },
            Err(error) => SchemaState {
                connected: false,
                version: 0,
                error: Some(database_error_kind(&error)),
            },
        }
    }
}

async fn healthz(State(state): State<AppState>) -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "status": "ok",
            "service": "7board",
            "runtime": "rust",
            "build_id": state.build_id,
        }),
    )
}

async fn admin_page() -> Html<&'static str> {
    Html(ADMIN_HTML)
}

async fn user_page() -> Html<&'static str> {
    Html(USER_HTML)
}

async fn readyz(State(state): State<AppState>) -> Response {
    let schema = state.schema_state().await;
    let ready =
        schema.connected && schema.version == CURRENT_SCHEMA_VERSION && schema.error.is_none();
    json_response(
        if ready {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        json!({
            "status": if ready { "ready" } else { "blocked" },
            "service": "7board",
            "build_id": state.build_id,
            "database": if schema.connected { "connected" } else { "unavailable" },
            "schema_version": schema.version,
            "reason": if ready { Value::Null } else { json!(schema.error.unwrap_or_else(|| "schema_version_requires_4".to_owned())) },
        }),
    )
}

async fn meta(State(state): State<AppState>) -> Response {
    let schema = state.schema_state().await;
    json_response(
        StatusCode::OK,
        json!({
            "service": "7board",
            "runtime": "rust",
            "build_id": state.build_id,
            "database_engine": "postgresql",
            "database_connected": schema.connected,
            "schema_version": schema.version,
            "schema_error": schema.error,
            "migration_applied_on_start": state.migration_applied,
            "legacy_xboard_compatibility": true,
            "api_namespace": "/api/v1",
            "subscription": {
                "issue_path": "/api/v1/user/getSubscribe",
                "content_path": "/api/v1/client/subscribe",
                "targets": ["base64", "raw", "json"]
            },
            "websocket": {
                "admin_path": "/ws/admin",
                "node_path": "/ws/node",
                "bounded_events": 256,
                "payload": "heartbeat-and-change-snapshot",
                "node_payload": "auth.success plus sync.config/sync.users hints"
            }
        }),
    )
}

/// Every pooled connection is bound to one tenant at startup; row level security
/// fails closed when the binding is absent or malformed.
fn tenant_binding() -> Result<Uuid, SqlxError> {
    let raw = env::var("SEVENBOARD_TENANT_ID").unwrap_or_else(|_| DEFAULT_TENANT_ID.to_owned());
    Uuid::parse_str(raw.trim()).map_err(|_| SqlxError::Configuration("invalid tenant id".into()))
}

async fn connect_pool(url: &str, max_connections: u32) -> Result<PgPool, SqlxError> {
    connect_tenant_pool(url, max_connections, tenant_binding()?).await
}

async fn connect_tenant_pool(
    url: &str,
    max_connections: u32,
    tenant: Uuid,
) -> Result<PgPool, SqlxError> {
    let options = url
        .parse::<sqlx_postgres::PgConnectOptions>()?
        .options([("sevenboard.tenant_id", tenant.to_string())]);
    PgPoolOptions::new()
        .min_connections(0)
        .max_connections(max_connections.clamp(1, 16))
        .acquire_timeout(Duration::from_secs(5))
        .idle_timeout(Duration::from_secs(300))
        .max_lifetime(Duration::from_secs(1800))
        .test_before_acquire(true)
        .connect_with(options)
        .await
}

#[cfg(test)]
async fn apply_initial_migration(pool: &PgPool) -> Result<(), migrations::MigrationError> {
    migrations::run_migrations(pool, false).await
}

async fn build_state() -> AppState {
    let build_id: Arc<str> = env::var("SEVENBOARD_BUILD_ID")
        .unwrap_or_else(|_| "local-native".to_owned())
        .into();
    let max_connections = env::var("SEVENBOARD_DB_MAX_CONNECTIONS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(4)
        .clamp(1, 16);
    let migrate_on_start = env::var("SEVENBOARD_DB_MIGRATE")
        .map(|value| value.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let url = env::var("SEVENBOARD_DATABASE_URL").ok();

    match url {
        Some(url) if !url.trim().is_empty() => match connect_pool(&url, max_connections).await {
            Ok(pool) => {
                if migrate_on_start {
                    let adopt = env::var("SEVENBOARD_DB_ADOPT_BASELINE")
                        .is_ok_and(|value| value.eq_ignore_ascii_case("true"));
                    match migrations::run_migrations(&pool, adopt).await {
                        Ok(()) => AppState {
                            pool: Some(pool),
                            build_id,
                            db_error: None,
                            migration_applied: true,
                        },
                        Err(error) => AppState {
                            pool: None,
                            build_id,
                            db_error: Some(error.code().into()),
                            migration_applied: false,
                        },
                    }
                } else {
                    AppState {
                        pool: Some(pool),
                        build_id,
                        db_error: None,
                        migration_applied: false,
                    }
                }
            }
            Err(error) => AppState {
                pool: None,
                build_id,
                db_error: Some(database_error_kind(&error).into()),
                migration_applied: false,
            },
        },
        _ => AppState {
            pool: None,
            build_id,
            db_error: Some("database_url_missing".into()),
            migration_applied: false,
        },
    }
}

pub async fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    config_check::check_startup()?;
    let state = build_state().await;
    let bind: SocketAddr = env::var("SEVENBOARD_BIND")
        .unwrap_or_else(|_| "127.0.0.1:18120".to_owned())
        .parse()?;
    let admin_path = configured_admin_path(state.pool.as_ref()).await?;
    let admin_uri = format!("/{admin_path}");
    mark_process_started();
    let admin_api = Router::new()
        .merge(payment_reconcile::router())
        .route("/system/getSystemStatus", get(xboard_admin_system_status))
        .route("/system/config-check", get(xboard_admin_config_check))
        .route("/system/getQueueStats", get(xboard_admin_queue_stats))
        .route("/system/getQueueWorkload", get(xboard_admin_queue_workload))
        .route("/system/getQueueMasters", get(xboard_admin_queue_masters))
        .route(
            "/system/getHorizonFailedJobs",
            get(xboard_admin_failed_jobs),
        )
        .route("/update/check", get(xboard_admin_update_refused))
        .route("/update/execute", post(xboard_admin_update_refused))
        .route("/plugin/types", get(xboard_admin_plugin_types))
        .route("/plugin/getPlugins", get(xboard_admin_plugin_list))
        .route("/plugin/install", post(xboard_admin_plugin_install))
        .route("/plugin/enable", post(xboard_admin_plugin_enable))
        .route("/plugin/disable", post(xboard_admin_plugin_disable))
        .route("/plugin/uninstall", post(xboard_admin_plugin_uninstall))
        .route("/plugin/upgrade", post(xboard_admin_plugin_upgrade))
        .route("/plugin/delete", post(xboard_admin_plugin_delete))
        .route(
            "/plugin/upload",
            post(xboard_admin_plugin_upload).layer(axum::extract::DefaultBodyLimit::max(
                xboard_admin_package::PACKAGE_MAX_BYTES + 64 * 1024,
            )),
        )
        .route(
            "/plugin/config",
            get(xboard_admin_plugin_config).post(xboard_admin_plugin_save_config),
        )
        .route("/theme/getThemes", get(xboard_admin_theme_list))
        .route(
            "/theme/upload",
            post(xboard_admin_theme_upload).layer(axum::extract::DefaultBodyLimit::max(
                xboard_admin_package::PACKAGE_MAX_BYTES + 64 * 1024,
            )),
        )
        .route("/theme/delete", post(xboard_admin_theme_delete))
        .route("/theme/switchTheme", post(xboard_admin_theme_switch))
        .route("/theme/getThemeConfig", post(xboard_admin_theme_config))
        .route(
            "/theme/saveThemeConfig",
            post(xboard_admin_theme_save_config),
        )
        .route("/config/fetch", get(xboard_admin_config_fetch))
        .route("/config/save", post(xboard_admin_config_save))
        .route(
            "/config/getEmailTemplate",
            get(xboard_admin_config_email_templates),
        )
        .route(
            "/config/testSendMail",
            post(xboard_admin_config_test_send_mail),
        )
        .route(
            "/config/setTelegramWebhook",
            post(xboard_admin_config_set_telegram_webhook),
        )
        .route("/mail/template/list", get(xboard_admin_mail_template_list))
        .route("/mail/template/get", get(xboard_admin_mail_template_get))
        .route("/mail/template/save", post(xboard_admin_mail_template_save))
        .route(
            "/mail/template/reset",
            post(xboard_admin_mail_template_reset),
        )
        .route("/mail/template/test", post(xboard_admin_mail_template_test))
        .route(
            "/config/getThemeTemplate",
            get(xboard_admin_config_theme_templates),
        )
        .route("/stat/getOverride", get(xboard_admin_stat_override))
        .route("/stat/getStats", get(xboard_admin_stat_stats))
        .route("/stat/getServerLastRank", get(xboard_admin_stat_last_rank))
        .route(
            "/stat/getServerYesterdayRank",
            get(xboard_admin_stat_yesterday_rank),
        )
        .route("/stat/getOrder", get(xboard_admin_stat_order))
        .route(
            "/stat/getStatUser",
            get(xboard_admin_stat_user).post(xboard_admin_stat_user_post),
        )
        .route("/stat/getRanking", get(xboard_admin_stat_ranking))
        .route("/stat/getStatRecord", get(xboard_admin_stat_record))
        .route("/stat/getTrafficRank", get(xboard_admin_stat_traffic_rank))
        .route(
            "/system/getAuditLog",
            get(xboard_admin_audit_get).post(xboard_admin_audit_post),
        )
        .route(
            "/system/getSystemLog",
            get(xboard_admin_system_log::xboard_admin_system_log_get),
        )
        .route(
            "/system/getLogClearStats",
            get(xboard_admin_system_log::xboard_admin_log_clear_stats),
        )
        .route(
            "/system/clearSystemLog",
            post(xboard_admin_system_log::xboard_admin_system_log_clear),
        )
        .route(
            "/order/fetch",
            get(xboard_admin_order_fetch).post(xboard_admin_order_fetch_post),
        )
        .route(
            "/order/detail",
            get(xboard_admin_order_detail).post(xboard_admin_order_detail_post),
        )
        .route("/order/paid", post(xboard_admin_order_paid))
        .route("/order/cancel", post(xboard_admin_order_cancel))
        .route("/order/assign", post(xboard_admin_order_assign))
        .route("/order/update", post(xboard_admin_order_update))
        .route("/traffic-reset/logs", get(xboard_admin_traffic_reset_logs))
        .route(
            "/traffic-reset/stats",
            get(xboard_admin_traffic_reset_stats),
        )
        .route(
            "/traffic-reset/user/{user_id}/history",
            get(xboard_admin_traffic_reset_user_history),
        )
        .route(
            "/traffic-reset/reset-user",
            post(xboard_admin_traffic_reset_user),
        )
        .route("/notice/fetch", get(xboard_admin_notice_fetch))
        .route("/notice/save", post(xboard_admin_notice_save))
        .route("/notice/update", post(xboard_admin_notice_update))
        .route("/notice/drop", post(xboard_admin_notice_drop))
        .route("/notice/show", post(xboard_admin_notice_show))
        .route("/notice/sort", post(xboard_admin_notice_sort))
        .route("/knowledge/fetch", get(xboard_admin_knowledge_fetch))
        .route(
            "/knowledge/getCategory",
            get(xboard_admin_knowledge_get_category),
        )
        .route("/knowledge/save", post(xboard_admin_knowledge_save))
        .route("/knowledge/drop", post(xboard_admin_knowledge_drop))
        .route("/knowledge/show", post(xboard_admin_knowledge_show))
        .route("/knowledge/sort", post(xboard_admin_knowledge_sort))
        .route(
            "/ticket/fetch",
            get(xboard_admin_ticket_fetch).post(xboard_admin_ticket_fetch_post),
        )
        .route("/ticket/reply", post(xboard_admin_ticket_reply))
        .route("/ticket/close", post(xboard_admin_ticket_close))
        .route("/payment/fetch", get(payments::xboard_admin_payment_fetch))
        .route(
            "/payment/save",
            post(payments::xboard_admin_payment_save_skin_contract),
        )
        .route("/payment/show", post(payments::xboard_admin_payment_show))
        .route("/payment/drop", post(payments::xboard_admin_payment_drop))
        .route("/payment/sort", post(payments::xboard_admin_payment_sort))
        .route(
            "/payment/getPaymentMethods",
            get(payments::xboard_admin_payment_methods),
        )
        .route(
            "/payment/getPaymentForm",
            get(payments::xboard_admin_payment_form).post(payments::xboard_admin_payment_form_post),
        )
        .route(
            "/invite/settings",
            get(xboard_admin_invite_settings).post(xboard_admin_invite_settings_save),
        )
        .route(
            "/coupon/fetch",
            get(xboard_admin_coupon_fetch).post(xboard_admin_coupon_fetch_post),
        )
        .route("/coupon/generate", post(xboard_admin_coupon_generate))
        .route("/coupon/drop", post(xboard_admin_coupon_drop))
        .route("/coupon/show", post(xboard_admin_coupon_show))
        .route("/coupon/update", post(xboard_admin_coupon_update))
        .route(
            "/gift-card/templates",
            get(xboard_admin_gift_templates).post(xboard_admin_gift_templates_post),
        )
        .route("/gift-card/detail", get(xboard_admin_gift_detail))
        .route(
            "/gift-card/statistics",
            get(xboard_admin_gift_statistics).post(xboard_admin_gift_statistics_post),
        )
        .route("/gift-card/types", get(xboard_admin_gift_types))
        .route("/gift-card/create-template", post(xboard_admin_gift_create))
        .route("/gift-card/update-template", post(xboard_admin_gift_update))
        .route(
            "/gift-card/delete-template",
            post(xboard_admin_gift_delete_template),
        )
        .route("/gift-card/generate", post(xboard_admin_gift_generate))
        .route(
            "/gift-card/generate-codes",
            post(xboard_admin_gift_generate),
        )
        .route(
            "/gift-card/codes",
            get(xboard_admin_gift_codes).post(xboard_admin_gift_codes_post),
        )
        .route("/gift-card/toggle-code", post(xboard_admin_gift_toggle))
        .route(
            "/gift-card/update-code",
            post(xboard_admin_gift_update_code),
        )
        .route(
            "/gift-card/delete-code",
            post(xboard_admin_gift_delete_code),
        )
        .route("/gift-card/export-codes", get(xboard_admin_gift_export))
        .route(
            "/gift-card/history",
            get(xboard_admin_gift_history).post(xboard_admin_gift_history_post),
        )
        .route(
            "/gift-card/usages",
            get(xboard_admin_gift_history).post(xboard_admin_gift_history_post),
        )
        .route("/plan/fetch", get(xboard_admin_plan_fetch))
        .route("/plan/save", post(xboard_admin_plan_save))
        .route("/plan/copy", post(xboard_admin_plan_copy))
        .route("/server/manage/getNodes", get(xboard_admin_node_get_nodes))
        .route("/server/manage/fetch", get(xboard_admin_node_get_nodes))
        .route("/server/manage/save", post(xboard_admin_node_save))
        .route("/server/manage/update", post(xboard_admin_node_update))
        .route(
            "/server/manage/trafficMode",
            post(xboard_admin_node_traffic_mode),
        )
        .route("/server/manage/drop", post(xboard_admin_node_drop))
        .route(
            "/server/manage/generateEchKey",
            get(xboard_admin_node_generate_ech_key),
        )
        .route("/server/manage/copy", post(xboard_admin_node_copy))
        .route("/server/manage/sort", post(xboard_admin_node_sort))
        .route(
            "/server/manage/batchDelete",
            post(xboard_admin_node_batch_delete),
        )
        .route(
            "/server/manage/batchUpdate",
            post(xboard_admin_node_batch_update),
        )
        .route(
            "/server/manage/resetTraffic",
            post(xboard_admin_node_reset_traffic),
        )
        .route(
            "/server/manage/batchResetTraffic",
            post(xboard_admin_node_batch_reset_traffic),
        )
        .route("/server/machine/history", get(xboard_admin_machine_history))
        .route("/server/machine/nodes", get(xboard_admin_machine_nodes))
        .route("/server/group/fetch", get(xboard_admin_group_fetch))
        .route("/server/group/save", post(xboard_admin_group_save))
        .route("/server/group/drop", post(xboard_admin_group_drop))
        .route("/server/route/fetch", get(xboard_admin_route_fetch))
        .route("/server/route/save", post(xboard_admin_route_save))
        .route("/server/route/drop", post(xboard_admin_route_drop))
        .route("/server/route/sort", post(xboard_admin_route_sort))
        .route("/server/machine/fetch", get(xboard_admin_machine_fetch))
        .route("/server/machine/save", post(xboard_admin_machine_save))
        .route("/server/machine/drop", post(xboard_admin_machine_drop))
        .route(
            "/server/machine/resetToken",
            post(xboard_admin_machine_reset_token),
        )
        .route(
            "/server/machine/getToken",
            get(xboard_admin_machine_get_token),
        )
        .route(
            "/server/machine/installCommand",
            get(xboard_admin_machine_install_command),
        )
        .route("/plan/update", post(xboard_admin_plan_update))
        .route("/plan/drop", post(xboard_admin_plan_drop))
        .route("/plan/sort", post(xboard_admin_plan_sort))
        .route(
            "/user/fetch",
            get(xboard_admin_user_fetch_get).post(xboard_admin_user_fetch),
        )
        .route("/user/update", post(xboard_admin_user_update))
        .route("/user/getUserInfoById", get(xboard_admin_user_detail))
        .route("/user/generate", post(xboard_admin_user_generate))
        .route("/user/sendMail", post(xboard_admin_user_send_mail))
        .route("/user/destroy", post(xboard_admin_user_destroy))
        .route("/user/save", post(xboard_admin_user_save))
        .route("/user/ban", post(xboard_admin_user_ban))
        .route("/user/resetTraffic", post(xboard_admin_user_reset_traffic))
        .route("/user/batchUpdate", post(xboard_admin_user_batch_update))
        .route("/user/batchDelete", post(xboard_admin_user_batch_delete))
        .route("/user/setInviteUser", post(xboard_admin_user_set_invite))
        .route("/user/resetSecret", post(xboard_admin_user_reset_secret))
        .route(
            "/user/dumpCSV",
            get(xboard_admin_user_dump_csv_get).post(xboard_admin_user_dump_csv),
        )
        .route("/user/history", get(xboard_admin_user_history));
    let reconcile_pool = state.pool.clone();
    let app = Router::new()
        .nest(&format!("/api/v2/{admin_path}"), admin_api)
        .route("/", get(ez_theme_page))
        .route("/theme/ez-theme", get(ez_theme_page))
        .route("/theme/ez-theme/", get(ez_theme_page))
        .route("/theme/{name}/{*path}", get(registered_theme_asset))
        .route(&admin_uri, get(admin_page))
        .merge(admin_skin::router(&admin_path))
        .route("/user", get(user_page))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/api/v1/meta", get(meta))
        .route("/ws/admin", get(ws_admin))
        .route("/ws/node", get(ws_node))
        // XBoard/7Node wire adapter. It is backed by the PostgreSQL-native
        // tables above and does not reintroduce the old MySQL application.
        .route("/api/v2/server/handshake", post(legacy_handshake))
        .route("/api/v2/server/traffic/batches", post(legacy_traffic_batch))
        .route("/api/v2/server/machine/nodes", post(legacy_machine_nodes))
        .route("/api/v2/server/config", get(legacy_config))
        .route("/api/v2/server/user", get(legacy_users_endpoint))
        .route("/api/v2/server/report", post(legacy_report))
        .route("/api/v2/server/machine/status", post(legacy_status))
        .route("/api/v1/server/UniProxy/config", get(legacy_config))
        .route("/api/v1/server/UniProxy/user", get(legacy_users_endpoint))
        .route("/api/v1/server/UniProxy/push", post(legacy_push))
        .route("/api/v1/server/UniProxy/alive", post(legacy_alive))
        .route("/api/v1/server/UniProxy/alivelist", get(legacy_alivelist))
        .route("/api/v1/server/UniProxy/status", post(legacy_status))
        .route("/api/v1/admin/login", post(admin_login))
        .route("/api/v1/admin/logout", post(admin_logout))
        .route("/api/v1/admin/me", get(admin_me))
        .route("/api/v1/admin/summary", get(admin_summary))
        .route("/api/v1/admin/traffic/summary", get(admin_traffic_summary))
        .route("/api/v1/admin/capabilities", get(admin_capabilities))
        .route("/api/v1/admin/schema", get(admin_schema))
        .route("/api/v1/admin/audit", get(list_audit_events))
        .route("/api/v1/admin/protocols", get(list_protocols))
        .route("/api/v1/auth/register", post(user_register))
        .route("/api/v1/auth/login", post(user_login))
        .route("/api/v1/auth/logout", post(user_logout))
        .route("/api/v1/auth/me", get(user_me))
        .route("/api/v1/user/info", get(xboard_user_info))
        .route("/api/v2/user/info", get(xboard_user_info))
        .route("/api/v1/user/checkLogin", get(user_me))
        .route("/api/v1/user/getSubscribe", get(xboard_dashboard_subscribe))
        .route("/api/v1/user/getStat", get(xboard_dashboard_stat))
        .route("/api/v1/user/server/fetch", get(xboard_dashboard_servers))
        .route("/api/v2/user/getSubscribe", get(xboard_dashboard_subscribe))
        .route("/api/v2/user/getStat", get(xboard_dashboard_stat))
        .route("/api/v2/user/server/fetch", get(xboard_dashboard_servers))
        .route("/api/v1/user/subscription/link", get(user_get_subscribe))
        .route("/api/v1/user/resetSecurity", get(xboard_reset_security))
        .route("/api/v2/user/resetSecurity", get(xboard_reset_security))
        .route("/api/v1/user/getActiveSession", get(xboard_active_sessions))
        .route(
            "/api/v1/user/removeActiveSession",
            post(xboard_remove_active_session),
        )
        .route("/api/v1/user/update", post(xboard_user_update))
        .route("/api/v1/user/stat/getTrafficLog", get(xboard_traffic_log))
        .route("/api/v1/user/plan/fetch", get(xboard_plan_user_fetch))
        .route("/api/v1/user/comm/config", get(xboard_user_comm_config))
        .route(
            "/api/v1/user/telegram/getBotInfo",
            get(xboard_telegram_bot_info),
        )
        .route(
            "/api/v1/user/getQuickLoginUrl",
            post(passport_get_quick_login_url),
        )
        .route("/api/v1/user/ticket/withdraw", post(xboard_ticket_withdraw))
        .route("/api/v1/user/coupon/check", post(xboard_coupon_check))
        .route("/api/v1/user/gift-card/types", get(xboard_giftcard_types))
        .route("/api/v1/user/gift-card/check", post(xboard_giftcard_check))
        .route(
            "/api/v1/user/gift-card/redeem",
            post(xboard_giftcard_redeem),
        )
        .route(
            "/api/v1/user/gift-card/history",
            get(xboard_giftcard_history),
        )
        .route("/api/v1/user/gift-card/detail", get(xboard_giftcard_detail))
        .route("/api/v1/user/invite/save", get(xboard_invite_save))
        .route("/api/v1/user/invite/fetch", get(xboard_invite_fetch))
        .route("/api/v1/user/invite/details", get(xboard_invite_details))
        .route("/api/v1/user/transfer", post(xboard_user_transfer))
        .route("/api/v1/user/order/save", post(xboard_order_save))
        .route("/api/v1/user/order/fetch", get(xboard_order_fetch))
        .route("/api/v1/user/order/detail", get(xboard_order_detail))
        .route("/api/v1/user/order/cancel", post(xboard_order_cancel))
        .route("/api/v1/user/order/check", get(xboard_order_check))
        .route(
            "/api/v1/user/order/getPaymentMethod",
            get(xboard_order_payment_methods),
        )
        .route("/api/v1/user/order/checkout", post(xboard_order_checkout))
        .route(
            "/api/v1/guest/payment/notify/{method}/{uuid}",
            get(payments::payment_notify).post(payments::payment_notify),
        )
        .route("/api/v1/guest/comm/config", get(xboard_comm_config))
        .route("/api/v1/guest/plan/fetch", get(xboard_plan_guest_fetch))
        .route("/api/v1/user/notice/fetch", get(xboard_notice_fetch))
        .route("/api/v1/user/knowledge/fetch", get(xboard_knowledge_fetch))
        .route(
            "/api/v1/user/knowledge/getCategory",
            get(xboard_knowledge_categories),
        )
        .route("/api/v1/user/ticket/fetch", get(xboard_ticket_fetch))
        .route("/api/v1/user/ticket/save", post(xboard_ticket_save))
        .route("/api/v1/user/ticket/reply", post(xboard_ticket_reply))
        .route("/api/v1/user/ticket/close", post(xboard_ticket_close))
        .route("/api/v1/user/changePassword", post(user_change_password))
        .route("/api/v1/passport/auth/register", post(passport_register))
        .route("/api/v1/passport/auth/login", post(passport_login))
        .route("/api/v1/passport/auth/forget", post(passport_forget))
        .route(
            "/api/v1/passport/auth/getQuickLoginUrl",
            post(passport_get_quick_login_url),
        )
        .route(
            "/api/v1/passport/auth/loginWithMailLink",
            post(passport_login_with_mail_link),
        )
        .route(
            "/api/v1/passport/auth/token2Login",
            get(passport_token2_login),
        )
        .route(
            "/api/v1/passport/comm/sendEmailVerify",
            post(passport_send_email_verify),
        )
        .route("/api/v1/passport/comm/pv", post(passport_pv))
        .route("/api/v2/passport/auth/register", post(passport_register))
        .route("/api/v2/passport/auth/login", post(passport_login))
        .route("/api/v2/passport/auth/forget", post(passport_forget))
        .route(
            "/api/v2/passport/auth/getQuickLoginUrl",
            post(passport_get_quick_login_url),
        )
        .route(
            "/api/v2/passport/auth/loginWithMailLink",
            post(passport_login_with_mail_link),
        )
        .route(
            "/api/v2/passport/auth/token2Login",
            get(passport_token2_login),
        )
        .route(
            "/api/v2/passport/comm/sendEmailVerify",
            post(passport_send_email_verify),
        )
        .route("/api/v2/passport/comm/pv", post(passport_pv))
        .route("/api/v1/client/subscribe", get(client_subscribe))
        .route(
            "/{subscribe_path}/{token}",
            get(client_subscribe_legacy_path),
        )
        .route("/api/v1/client/app/getConfig", get(client_app_get_config))
        .route("/api/v1/client/app/getVersion", get(client_app_get_version))
        .route("/api/v1/admin/nodes", get(list_nodes).post(create_node))
        .route("/api/v1/admin/nodes/copy", post(copy_node))
        .route(
            "/api/v1/admin/nodes/{logical_id}",
            get(get_node).post(update_node),
        )
        .route(
            "/api/v1/admin/nodes/{logical_id}/members",
            post(create_node_member),
        )
        .route("/api/v1/admin/users", get(list_users))
        .route(
            "/api/v1/admin/users/{user_id}/status",
            post(update_user_status),
        )
        .route("/api/v1/admin/plans", get(list_plans).post(save_plan))
        .route("/api/v1/admin/plans/copy", post(copy_plan))
        .route("/api/v1/admin/orders", get(list_orders))
        .route("/api/v1/admin/orders/{trade_no}/action", post(order_action))
        .route("/api/v1/admin/subscriptions", get(list_subscriptions))
        .route("/api/v1/admin/certificates", get(list_certificates))
        .route("/api/v1/admin/fabric/logical-nodes", get(list_fabric_nodes))
        .route(
            "/api/v1/admin/fabric/logical-nodes/{logical_id}",
            get(fabric_node_detail),
        )
        .route(
            "/api/v1/admin/fabric/runtime/heartbeat",
            post(runtime_heartbeat),
        )
        .route("/api/v1/node/traffic/batches", post(traffic_batch))
        .route(
            "/api/v1/admin/fabric/traffic/batches",
            post(admin_traffic_batch),
        )
        .route("/api/v1/node/config/pull", post(node_config_pull))
        .route(
            "/api/v1/node/certificates/report",
            post(node_certificate_report),
        )
        .layer(axum::middleware::from_fn(origin_guard))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let _worker = payment_reconcile::start(reconcile_pool, payment_reconcile::Config::from_env());
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
#[path = "native_user_app_tests.rs"]
mod user_app_tests;

#[cfg(test)]
#[path = "native_postgres_tests.rs"]
mod postgres_tests;

#[cfg(test)]
#[path = "native_commerce_tests.rs"]
mod commerce_tests;

#[cfg(test)]
#[path = "native_node_wire_tests.rs"]
mod node_wire_tests;

#[cfg(test)]
#[path = "native_admin_orders_tests.rs"]
mod admin_orders_tests;
#[cfg(test)]
#[path = "native_admin_user_parity_tests.rs"]
mod admin_user_parity_tests;

#[cfg(test)]
#[path = "native_payment_tests.rs"]
mod payment_tests;

#[cfg(test)]
#[path = "native_invite_tests.rs"]
mod invite_tests;

#[cfg(test)]
#[path = "native_giftcard_tests.rs"]
mod giftcard_tests;

#[cfg(test)]
#[path = "native_admin_skin_tests.rs"]
mod admin_skin_tests;

#[cfg(test)]
#[path = "native_admin_tests.rs"]
mod admin_tests;

#[cfg(test)]
#[path = "native_admin_config_tests.rs"]
mod admin_config_tests;

#[cfg(test)]
#[path = "native_admin_stat_tests.rs"]
mod admin_stat_tests;

#[cfg(test)]
#[path = "native_admin_stat_http_tests.rs"]
mod admin_stat_http_tests;

#[cfg(test)]
#[path = "native_admin_audit_tests.rs"]
mod admin_audit_tests;

#[cfg(test)]
#[path = "native_admin_tickets_tests.rs"]
mod admin_tickets_tests;

#[cfg(test)]
#[path = "native_admin_coupons_tests.rs"]
mod admin_coupons_tests;

#[cfg(test)]
#[path = "native_admin_order_assign_tests.rs"]
mod admin_order_assign_tests;

#[cfg(test)]
#[path = "native_admin_order_assign_http_tests.rs"]
mod admin_order_assign_http_tests;

#[cfg(test)]
#[path = "native_admin_order_paid_http_tests.rs"]
mod admin_order_paid_http_tests;

#[cfg(test)]
#[path = "native_admin_order_update_http_tests.rs"]
mod admin_order_update_http_tests;

#[cfg(test)]
#[path = "native_admin_traffic_reset_tests.rs"]
mod admin_traffic_reset_tests;

#[cfg(test)]
#[path = "native_admin_traffic_reset_user_http_tests.rs"]
mod admin_traffic_reset_user_http_tests;

#[cfg(test)]
#[path = "native_admin_giftcard_http_tests.rs"]
mod admin_giftcard_http_tests;

#[cfg(test)]
#[path = "native_admin_server_group_tests.rs"]
mod admin_server_group_tests;

#[cfg(test)]
#[path = "native_admin_server_route_tests.rs"]
mod admin_server_route_tests;

#[cfg(test)]
#[path = "native_admin_machine_tests.rs"]
mod admin_machine_tests;

#[cfg(test)]
#[path = "native_admin_node_editor_tests.rs"]
mod admin_node_editor_tests;

#[cfg(test)]
#[path = "native_admin_manage_tests.rs"]
mod admin_manage_tests;

#[cfg(test)]
#[path = "native_admin_server_admin_tests.rs"]
mod admin_server_admin_tests;

#[cfg(test)]
#[path = "native_admin_notice_tests.rs"]
mod admin_notice_tests;

#[cfg(test)]
#[path = "native_admin_knowledge_tests.rs"]
mod admin_knowledge_tests;

#[cfg(test)]
#[path = "native_admin_payment_tests.rs"]
mod admin_payment_tests;

#[cfg(test)]
#[path = "native_admin_csv_http_tests.rs"]
mod admin_csv_http_tests;

#[cfg(test)]
#[path = "native_admin_plan_tests.rs"]
mod admin_plan_tests;

#[cfg(test)]
#[path = "native_admin_mail_tests.rs"]
mod admin_mail_tests;

#[cfg(test)]
#[path = "native_admin_system_tests.rs"]
mod admin_system_tests;

#[cfg(test)]
#[path = "native_subscription_http_tests.rs"]
mod subscription_http_tests;

#[cfg(test)]
#[path = "native_admin_system_http_tests.rs"]
mod admin_system_http_tests;

#[cfg(test)]
#[path = "native_admin_theme_http_tests.rs"]
mod admin_theme_http_tests;

#[cfg(test)]
#[path = "native_admin_theme_tests.rs"]
mod admin_theme_tests;

#[cfg(test)]
#[path = "native_admin_plugin_tests.rs"]
mod admin_plugin_tests;

#[cfg(test)]
mod tests {
    use super::{
        INITIAL_MIGRATION, LegacyNodeAuth, MIGRATION_NODE_COMPAT, MIGRATION_SUPPORT,
        MIGRATION_TRAFFIC_MODE, SqlxError, TrafficRecordRequest, database_error_kind,
        legacy_activity_present, legacy_auth_from_body_or_query, legacy_load_status,
        legacy_online_user_ids, legacy_session_devices, legacy_traffic_source_id, subscription_uri,
        traffic_record_totals,
    };
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn error_kind_does_not_emit_database_details() {
        let error = SqlxError::PoolClosed;
        assert_eq!(database_error_kind(&error), "database_pool_closed");
    }

    #[test]
    fn initial_migration_is_postgresql_native_and_has_schema_marker() {
        assert!(INITIAL_MIGRATION.contains("CREATE TABLE IF NOT EXISTS app_settings"));
        assert!(INITIAL_MIGRATION.contains("INSERT INTO app_settings"));
        assert!(INITIAL_MIGRATION.contains("timestamptz"));
        assert!(INITIAL_MIGRATION.contains("jsonb"));
        assert!(!INITIAL_MIGRATION.contains("v2_user"));
        assert!(!INITIAL_MIGRATION.contains("AUTO_INCREMENT"));
    }

    #[test]
    fn native_contract_migrations_add_compatibility_projection_without_mysql() {
        assert!(MIGRATION_SUPPORT.contains("CREATE TABLE IF NOT EXISTS migration_runs"));
        assert!(MIGRATION_NODE_COMPAT.contains("node_user_credentials"));
        assert!(MIGRATION_NODE_COMPAT.contains("subscription_tokens"));
        assert!(MIGRATION_NODE_COMPAT.contains("compat_machine_id"));
        assert!(MIGRATION_NODE_COMPAT.contains("sevenboard_compat_user_id_seq"));
        assert!(!MIGRATION_NODE_COMPAT.contains("AUTO_INCREMENT"));
        assert!(MIGRATION_TRAFFIC_MODE.contains("traffic_mode text NOT NULL DEFAULT 'legacy'"));
        assert!(MIGRATION_TRAFFIC_MODE.contains("'batch_v1'"));
        assert!(MIGRATION_TRAFFIC_MODE.contains("\"version\":4"));
    }

    #[test]
    fn legacy_activity_refresh_requires_a_snapshot() {
        assert!(!legacy_activity_present(&json!({"status": {"cpu": 0.2}})));
        assert!(!legacy_activity_present(&json!({"traffic": {"7": [2, 3]}})));
        assert!(legacy_activity_present(&json!({"alive": {}})));
        assert!(legacy_activity_present(&json!({"online": {"7": 1}})));
    }

    #[test]
    fn legacy_online_snapshot_omits_empty_devices() {
        let alive = BTreeMap::from([
            ("7".to_owned(), Vec::new()),
            ("8".to_owned(), vec!["192.0.2.8".to_owned()]),
        ]);
        let online = BTreeMap::new();
        assert_eq!(legacy_online_user_ids(&alive, &online).len(), 1);
        assert!(legacy_online_user_ids(&alive, &online).contains(&"8".to_owned()));
        let online = BTreeMap::from([("7".to_owned(), 1), ("8".to_owned(), 0)]);
        assert!(legacy_online_user_ids(&alive, &online).contains(&"7".to_owned()));
        assert_eq!(legacy_online_user_ids(&alive, &online).len(), 1);
    }

    #[test]
    fn legacy_online_count_creates_bounded_fallback_sessions() {
        assert_eq!(legacy_session_devices(&[], 3).len(), 3);
        assert_eq!(legacy_session_devices(&[], 500).len(), 256);
        assert_eq!(
            legacy_session_devices(&["192.0.2.1".to_owned()], 3).len(),
            1
        );
    }

    #[test]
    fn legacy_auth_merges_body_with_query_field_by_field() {
        let query = LegacyNodeAuth {
            token: Some("query-token".to_owned()),
            node_id: None,
            machine_id: None,
            node_type: None,
        };
        let merged =
            legacy_auth_from_body_or_query(&json!({"node_id": 9, "machine_id": 3}), query).unwrap();
        assert_eq!(merged.token.as_deref(), Some("query-token"));
        assert_eq!(merged.node_id, Some(9));
        assert_eq!(merged.machine_id, Some(3));
        let conflicting = LegacyNodeAuth {
            token: Some("query-token".to_owned()),
            node_id: Some(10),
            machine_id: None,
            node_type: None,
        };
        assert!(legacy_auth_from_body_or_query(&json!({"node_id": 9}), conflicting).is_err());
    }

    #[test]
    fn legacy_status_and_activity_preserve_unreported_load_fields() {
        let previous = json!({
            "connections": 4, "online_user_count": 2,
            "cpu_millis": 330, "memory_millis": 450,
        });
        let (status, _) = legacy_load_status(
            &previous,
            Some(&json!({"cpu": 0.7, "mem": {"total": 100, "used": 80}})),
            None,
        );
        assert_eq!(status["connections"], 4);
        assert_eq!(status["online_user_count"], 2);
        assert_eq!(status["cpu_millis"], 700);
        assert_eq!(status["memory_millis"], 800);
        let (activity, _) = legacy_load_status(&status, None, Some((1, 1)));
        assert_eq!(activity["connections"], 1);
        assert_eq!(activity["online_user_count"], 1);
        assert_eq!(activity["cpu_millis"], 700);
        assert_eq!(activity["memory_millis"], 800);
    }

    #[test]
    fn legacy_traffic_fingerprint_preserves_existing_wire_identity() {
        let auth = LegacyNodeAuth {
            token: Some("local-test".to_owned()),
            node_id: Some(9),
            machine_id: Some(3),
            node_type: None,
        };
        let traffic = BTreeMap::from([("7".to_owned(), [2, 3])]);
        let alive = BTreeMap::new();
        let online = BTreeMap::new();
        let first = legacy_traffic_source_id(&auth, &traffic, &alive, &online, 7).unwrap();
        assert_eq!(
            first,
            legacy_traffic_source_id(&auth, &traffic, &alive, &online, 7).unwrap()
        );
        assert_ne!(
            first,
            legacy_traffic_source_id(&auth, &traffic, &alive, &online, 8).unwrap()
        );
        assert_ne!(
            first,
            legacy_traffic_source_id(
                &auth,
                &BTreeMap::from([("7".to_owned(), [2, 4])]),
                &alive,
                &online,
                7
            )
            .unwrap()
        );
    }

    #[test]
    fn native_traffic_totals_reject_overflow_and_duplicate_users() {
        let user = uuid::Uuid::new_v4();
        let record = |bytes_up, bytes_down| TrafficRecordRequest {
            user_id: user,
            bytes_up,
            bytes_down,
        };
        assert_eq!(traffic_record_totals(&[record(2, 3)]), Ok((2, 3)));
        assert_eq!(
            traffic_record_totals(&[record(1, 0), record(2, 0)]),
            Err("invalid_traffic_records")
        );
        assert_eq!(
            traffic_record_totals(&[record(i64::MAX as u64 + 1, 0)]),
            Err("traffic_total_too_large")
        );
        assert_eq!(
            traffic_record_totals(&[record(i64::MAX as u64, 1)]),
            Err("traffic_total_too_large")
        );
        let other = TrafficRecordRequest {
            user_id: uuid::Uuid::new_v4(),
            bytes_up: 1,
            bytes_down: 0,
        };
        assert_eq!(
            traffic_record_totals(&[record(i64::MAX as u64, 0), other]),
            Err("traffic_total_too_large")
        );
    }

    #[test]
    fn subscription_projection_keeps_ws_transport_and_hides_secret_refs() {
        let uri = subscription_uri(
            "vless",
            "AT WS",
            "2001:db8::7",
            443,
            &json!({
                "network": "ws",
                "network_settings": {"path": "/edge", "host": "cdn.example"},
                "tls": 2,
                "tls_settings": {
                    "server_name": "cdn.example",
                    "public_key": "public",
                    "private_key_ref": "vault://private"
                }
            }),
            "00000000-0000-0000-0000-000000000007",
        )
        .expect("vless subscription URI");
        assert!(uri.starts_with("vless://00000000-0000-0000-0000-000000000007@[2001:db8::7]:443?"));
        assert!(uri.contains("type=ws"));
        assert!(uri.contains("path=%2Fedge"));
        assert!(!uri.contains("vault://private"));
    }
}
